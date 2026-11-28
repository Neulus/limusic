//! Search fallbacks for `commands::{search, search_all, search_videos}`.
//!
//! When YouTube Music's song search answers empty (as in Korea without Premium), we query Deezer
//! and MusicBrainz, rank canonical hits by [`text::relevance`] + [`text::coverage`], resolve them
//! to YouTube `SongItem`s, and top up with YouTube `WEB` video search if needed. A brief
//! singleflight/TTL cache lets `/search`'s simultaneous `search_all` and `search` share one pass.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use innertube::{SearchResults, SongItem};
use tokio::sync::Mutex;

use super::sources::Candidate;
use super::{resolve, set_last_source, sources, text, youtube, Ctx, Mode, RecsConfig, SHARED};
use crate::db::Db;
use crate::state::AppState;

const SONG_LIMIT: usize = 12;
const VIDEO_LIMIT: usize = 12;
const MEMO_TTL: Duration = Duration::from_secs(20);

type MemoMap = HashMap<String, (Instant, Vec<SongItem>)>;

static MEMO: LazyLock<Mutex<MemoMap>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn fallback_enabled(db: &Db) -> bool {
    let cfg = RecsConfig::load(db);
    cfg.mode != Mode::Off && cfg.search_fallback
}

/// `commands::search` with third-party + WEB fallback when `FILTER_SONG` comes back empty.
pub async fn search(
    state: &AppState,
    query: &str,
    record_history: bool,
) -> Result<Vec<SongItem>, String> {
    let remix = state.clients.get(innertube::METADATA_CLIENT).ok_or("metadata client missing")?;
    let res =
        state.it.search_songs(remix, query, record_history).await.map_err(|e| e.to_string())?;
    if !res.items.is_empty() || !fallback_enabled(&state.db) || query.trim().is_empty() {
        return Ok(res.items);
    }
    Ok(fallback_songs(Ctx::of(state), query).await)
}

/// `commands::search_all` with songs (and top result, when empty or song-relevant) populated from
/// the song fallback when YouTube Music's unfiltered search returned no songs.
pub async fn search_all(
    state: &AppState,
    query: &str,
    record_history: bool,
) -> Result<SearchResults, String> {
    let remix = state.clients.get(innertube::METADATA_CLIENT).ok_or("metadata client missing")?;
    let mut res =
        state.it.search_all(remix, query, record_history).await.map_err(|e| e.to_string())?;
    let has_audio_songs = res.songs.iter().any(|s| !s.is_video);
    if has_audio_songs || !fallback_enabled(&state.db) || query.trim().is_empty() {
        return Ok(res);
    }
    let ctx = Ctx::of(state);
    // In Korea, unfiltered search often leaks a single cover tagged as a podcast episode into
    // `res.songs` (which sets `is_video: true`). Only treat video-only `res.songs` as empty when
    // YouTube Music is actually restricted on this network.
    if !res.songs.is_empty() && !super::probe_restricted(ctx).await {
        return Ok(res);
    }
    let songs = fallback_songs(ctx, query).await;
    if songs.is_empty() {
        return Ok(res);
    }
    res.songs = songs.iter().take(5).map(youtube::song_to_card).collect();
    if let Some(first) = songs.first() {
        let strong_song = text::relevance(query, &first.title, &first.artists) >= 0.75;
        if res.top.is_empty() || strong_song {
            let card = youtube::song_to_card(first);
            if res.top.first().map(|t| t.id.as_str()) != Some(card.id.as_str()) {
                res.top.insert(0, card);
            }
        }
    }
    Ok(res)
}

/// `commands::search_videos` falling back to YouTube `WEB` video search when `FILTER_VIDEO` is empty.
pub async fn search_videos(state: &AppState, query: &str) -> Result<Vec<SongItem>, String> {
    if youtube::hide_videos(&state.db) {
        return Ok(Vec::new());
    }
    let remix = state.clients.get(innertube::METADATA_CLIENT).ok_or("metadata client missing")?;
    let res = state.it.search_videos(remix, query).await.map_err(|e| e.to_string())?;
    if !res.items.is_empty() || !fallback_enabled(&state.db) || query.trim().is_empty() {
        return Ok(res.items);
    }
    let ctx = Ctx::of(state);
    let Some(web) = ctx.web() else { return Ok(Vec::new()) };
    let Ok(videos) = youtube::limited(ctx.it.web_search_videos(web, query)).await else {
        return Ok(Vec::new());
    };
    let only_videos: Vec<_> = videos.into_iter().filter(|v| !v.topic).collect();
    let mut items = youtube::hydrate_many(ctx, &only_videos, None, VIDEO_LIMIT).await;
    for item in &mut items {
        item.is_video = true;
    }
    if !items.is_empty() {
        set_last_source("youtube");
    }
    Ok(items)
}

async fn fallback_songs(ctx: Ctx<'_>, query: &str) -> Vec<SongItem> {
    let key = format!(
        "{}\u{1f}{}\u{1f}{}",
        text::norm(query),
        youtube::hide_videos(ctx.db),
        crate::state::wants_video(ctx.db)
    );
    {
        let mut guard = MEMO.lock().await;
        guard.retain(|_, (at, _)| at.elapsed() < MEMO_TTL);
        if let Some((_, cached)) = guard.get(&key) {
            return cached.clone();
        }
    }

    SHARED.probed.store(true, Ordering::Relaxed);
    SHARED.restricted.store(true, Ordering::Relaxed);

    // Hold per-query work only long enough across parallel `search_all` + `search` by checking memo
    // again on insert; computing outside the global lock keeps unrelated typeahead queries parallel.
    let (dz, mb) = tokio::join!(
        sources::deezer::search_tracks(query, 12),
        sources::musicbrainz::search_recordings(query, 8),
    );
    let has_dz = !dz.is_empty();
    let ranked = rank_candidates(query, dz, mb);
    let mut songs = resolve::resolve_many(ctx, &ranked, SONG_LIMIT).await;
    let mut source = if has_dz && !songs.is_empty() { "deezer" } else { "musicbrainz" };

    if songs.len() < 5 {
        if let Some(web) = ctx.web() {
            if let Ok(videos) = youtube::limited(ctx.it.web_search_videos(web, query)).await {
                let asked = text::version_words(query);
                let clean: Vec<_> = videos
                    .into_iter()
                    .filter(|v| {
                        text::version_words(&v.title).iter().all(|w| asked.contains(w))
                            && text::coverage(query, &format!("{} {}", v.title, v.channel)) >= 0.5
                    })
                    .collect();
                let extra = youtube::hydrate_many(ctx, &clean, None, SONG_LIMIT).await;
                let mut seen_ids: HashSet<String> =
                    songs.iter().map(|s| s.video_id.clone()).collect();
                let mut seen_keys: HashSet<String> =
                    songs.iter().map(|s| text::song_key(&s.title, &s.artists)).collect();
                for s in extra {
                    if seen_ids.insert(s.video_id.clone())
                        && seen_keys.insert(text::song_key(&s.title, &s.artists))
                    {
                        if songs.is_empty() {
                            source = "youtube";
                        }
                        songs.push(s);
                        if songs.len() >= SONG_LIMIT {
                            break;
                        }
                    }
                }
            }
        }
    }

    if !songs.is_empty() {
        set_last_source(source);
        MEMO.lock().await.insert(key, (Instant::now(), songs.clone()));
    }
    songs
}

pub(crate) fn rank_candidates(
    query: &str,
    deezer: Vec<Candidate>,
    mb: Vec<Candidate>,
) -> Vec<Candidate> {
    let asked = text::version_words(query);
    let mut seen = HashSet::new();
    let mut scored: Vec<((u8, f64, f64, usize), Candidate)> = Vec::new();

    for (idx, c) in deezer.into_iter().chain(mb).enumerate() {
        if text::version_words(&c.title).iter().any(|w| !asked.contains(w)) {
            continue;
        }
        let key = resolve::candidate_key(&c);
        if !seen.insert(key) {
            continue;
        }
        let rel = text::relevance(query, &c.title, &c.artist);
        let cov = text::coverage(query, &format!("{} {}", c.title, c.artist));
        if rel == 0.0 && cov < 0.5 {
            continue;
        }
        let tier = u8::from(rel > 0.0);
        scored.push(((tier, rel, cov, usize::MAX - idx), c));
    }

    scored.sort_by(|(a, _), (b, _)| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.total_cmp(&a.1))
            .then_with(|| b.2.total_cmp(&a.2))
            .then_with(|| b.3.cmp(&a.3))
    });
    scored.into_iter().map(|(_, c)| c).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(title: &str, artist: &str) -> Candidate {
        Candidate {
            title: title.into(),
            artist: artist.into(),
            album: None,
            duration_secs: None,
            thumbnail: None,
        }
    }

    #[test]
    fn ranks_exact_song_ahead_of_artist_tracks_and_drops_remixes() {
        let dz = vec![
            cand("Supernova (Grimes Remix)", "aespa"),
            cand("Armageddon", "aespa"),
            cand("Supernova", "aespa"),
        ];
        let ranked = rank_candidates("aespa supernova", dz, Vec::new());
        let titles: Vec<&str> = ranked.iter().map(|c| c.title.as_str()).collect();
        // Remix dropped; Supernova (tier 1, relevance 1.0) ranks ahead of Armageddon (tier 0, coverage 0.5).
        assert_eq!(titles, ["Supernova", "Armageddon"]);
    }

    #[test]
    fn artist_only_query_keeps_artist_hits() {
        let dz = vec![cand("Supernova", "aespa"), cand("Whiplash", "aespa")];
        let ranked = rank_candidates("aespa", dz, Vec::new());
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].title, "Supernova");
    }
}
