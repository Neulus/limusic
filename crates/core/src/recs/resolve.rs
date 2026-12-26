//! Canonical track → YouTube `SongItem` resolver:
//! 1. `recs_match` SQLite cache
//! 2. YouTube Music album page (`MPRE…`, works in restricted regions)
//! 3. YouTube Music song search (`FILTER_SONG`, when unrestricted)
//! 4. YouTube `WEB` video search (`web_search_videos`), hydrated through bare `next(videoId)`

use std::collections::HashSet;

use futures_util::StreamExt;
use innertube::{SongItem, WebVideo};

use super::sources::Candidate;
use super::{cache, restricted, text, youtube, Ctx};

const RESOLVE_CONCURRENCY: usize = 4;
const MIN_SONG_SCORE: f64 = 0.65;
const MIN_VIDEO_SCORE: f64 = 0.58;

pub fn candidate_key(c: &Candidate) -> String {
    let mut vers: Vec<&str> = text::version_words(&c.title).into_iter().collect();
    vers.sort_unstable();
    let base = text::song_key(&c.title, &c.artist);
    if vers.is_empty() {
        base
    } else {
        format!("{base}\u{1f}{}", vers.join(","))
    }
}

fn search_query(c: &Candidate) -> String {
    let base = text::strip_brackets(&c.title);
    let mut vers: Vec<&str> = text::version_words(&c.title).into_iter().collect();
    vers.sort_unstable();
    let mut q = base;
    for v in vers {
        q.push(' ');
        q.push_str(v);
    }
    q.push(' ');
    q.push_str(&c.artist);
    q
}

/// Resolve one third-party [`Candidate`] to a playable YouTube [`SongItem`].
pub async fn resolve_one(ctx: Ctx<'_>, cand: &Candidate) -> Option<SongItem> {
    let key = candidate_key(cand);
    if let Some(entry) = cache::matched(ctx.db, &key) {
        match entry {
            Some(mut s) if !s.is_episode => {
                crate::state::prefer_version(&mut s, crate::state::wants_video(ctx.db));
                return Some(s);
            }
            Some(_) => {} // stale podcast-episode match: re-resolve
            None => return None,
        }
    }

    // 1. Album page (`MPRE…`), which still returns clean ATV tracks in restricted regions.
    if let Some(mut song) = resolve_via_album(ctx, cand).await {
        finish_resolved(ctx, &key, cand, &mut song);
        return Some(song);
    }

    // 2. YouTube Music `FILTER_SONG` search when this network is not known to be restricted.
    if !restricted() {
        if let Some(mut song) = resolve_via_song_search(ctx, cand).await {
            finish_resolved(ctx, &key, cand, &mut song);
            return Some(song);
        }
    }

    // 3. Plain YouTube `WEB` video search, then bare `next(videoId)` hydration.
    let (found, reached) = resolve_via_web_videos(ctx, cand).await;
    if let Some(mut song) = found {
        finish_resolved(ctx, &key, cand, &mut song);
        return Some(song);
    }
    if reached {
        cache::store_match(ctx.db, &key, None);
    }
    None
}

/// Find the official studio audio (`MUSIC_VIDEO_TYPE_ATV`) video id for a track whose current
/// seed is an MV/video upload, so YouTube's `WEB` mix clusters around studio songs instead of
/// other music videos and fan uploads. Cached in `recs_lookup`.
pub async fn find_atv_id(ctx: Ctx<'_>, title: &str, artist: &str) -> Option<String> {
    let title = title.trim();
    let artist = artist.trim();
    if title.is_empty() || artist.is_empty() {
        return None;
    }
    let cand = Candidate {
        title: title.to_owned(),
        artist: artist.to_owned(),
        album: Some(title.to_owned()),
        duration_secs: None,
        thumbnail: None,
    };
    let lookup_key = format!("atv:{}", candidate_key(&cand));
    if let Some(cached) = cache::lookup(ctx.db, &lookup_key) {
        return cached;
    }

    let found = if let Some(song) = resolve_via_album(ctx, &cand).await {
        (!song.is_video && !song.is_episode).then_some(song.video_id)
    } else {
        None
    };
    let found = match found {
        Some(id) => Some(id),
        None => find_atv_via_provided_search(ctx, &cand).await.map(|s| s.video_id),
    };
    cache::store_lookup(ctx.db, &lookup_key, found.as_deref());
    found
}

/// Resolve an OMV/video track's `(title, artist)` to its official studio audio (`ATV`)
/// [`SongItem`], reusing the `atv:` and `recs_song` caches.
pub async fn find_atv_song(ctx: Ctx<'_>, title: &str, artist: &str) -> Option<SongItem> {
    let id = find_atv_id(ctx, title, artist).await?;
    let song = youtube::hydrate_id(ctx, &id).await?;
    (!song.is_video && !song.is_episode).then_some(song)
}

fn finish_resolved(ctx: Ctx<'_>, key: &str, cand: &Candidate, song: &mut SongItem) {
    if song.album.is_none() {
        song.album = cand.album.clone();
    }
    if song.thumbnail.is_none() {
        song.thumbnail = cand.thumbnail.clone();
    }
    cache::store_song(ctx.db, song);
    cache::store_match(ctx.db, key, Some(song));
    crate::state::prefer_version(song, crate::state::wants_video(ctx.db));
}

async fn resolve_via_album(ctx: Ctx<'_>, cand: &Candidate) -> Option<SongItem> {
    let album_title = cand.album.as_deref()?.trim();
    if album_title.is_empty() {
        return None;
    }
    let remix = ctx.remix()?;
    let norm_album = text::norm(&text::strip_brackets(album_title));
    let norm_artist = text::primary_artist(&cand.artist);
    if norm_album.is_empty() || norm_artist.is_empty() {
        return None;
    }
    let asked_v = text::version_words(&cand.title);
    let lookup_key = format!("album:{norm_album}\u{1f}{norm_artist}");
    let album_id = match cache::lookup(ctx.db, &lookup_key) {
        Some(cached) => cached?,
        None => {
            let q = format!("{} {}", text::strip_brackets(album_title), cand.artist);
            let cards = youtube::limited(ctx.it.search_cards(remix, &q, "albums")).await.ok()?;
            let picked = cards
                .items
                .into_iter()
                .filter(|c| c.kind == "album" && c.id.starts_with("MPRE"))
                .find(|c| {
                    if text::version_words(&c.title).iter().any(|w| !asked_v.contains(w)) {
                        return false;
                    }
                    let t = text::norm(&text::strip_brackets(&c.title));
                    t == norm_album || strsim::sorensen_dice(&t, &norm_album) >= 0.75
                })
                .map(|c| c.id);
            cache::store_lookup(ctx.db, &lookup_key, picked.as_deref());
            picked?
        }
    };

    let page = youtube::limited(ctx.it.album(remix, &album_id)).await.ok()?;
    let mut best: Option<(f64, SongItem)> = None;
    for mut item in page.items {
        if item.is_episode {
            continue;
        }
        if item.album.is_none() {
            item.album = page.title.clone().or_else(|| Some(album_title.to_owned()));
        }
        if item.thumbnail.is_none() {
            item.thumbnail = page.thumbnail.clone();
        }
        cache::store_song(ctx.db, &item);
        let item_cand = Candidate {
            title: item.title.clone(),
            artist: item.artists.clone(),
            album: item.album.clone(),
            duration_secs: None,
            thumbnail: item.thumbnail.clone(),
        };
        let item_key = candidate_key(&item_cand);
        if cache::matched(ctx.db, &item_key).is_none() {
            cache::store_match(ctx.db, &item_key, Some(&item));
        }
        let s = score_song(cand, &item);
        if s >= MIN_SONG_SCORE && !matches!(best, Some((b, _)) if b >= s) {
            best = Some((s, item));
        }
    }
    best.map(|(_, s)| s)
}

async fn resolve_via_song_search(ctx: Ctx<'_>, cand: &Candidate) -> Option<SongItem> {
    let remix = ctx.remix()?;
    let res =
        youtube::limited(ctx.it.search_songs(remix, &search_query(cand), false)).await.ok()?;
    let mut best: Option<(f64, SongItem)> = None;
    for (idx, item) in res.items.into_iter().take(8).enumerate() {
        if item.is_episode {
            continue;
        }
        let s = score_song(cand, &item) + if idx == 0 { 0.02 } else { 0.0 };
        if s >= MIN_SONG_SCORE && !matches!(best, Some((b, _)) if b >= s) {
            best = Some((s, item));
        }
    }
    best.map(|(_, s)| s)
}

async fn find_atv_via_provided_search(ctx: Ctx<'_>, cand: &Candidate) -> Option<SongItem> {
    let web = ctx.web()?;
    let q = format!("{} \"Provided to YouTube\"", search_query(cand));
    let videos = youtube::limited(ctx.it.web_search_videos(web, &q)).await.ok()?;
    let mut best: Option<(f64, SongItem)> = None;
    for v in videos.iter().take(4) {
        if v.duration_secs().is_none_or(|s| s == 0 || s > 15 * 60) {
            continue;
        }
        let Some(song) = youtube::hydrate_id(ctx, &v.video_id).await else { continue };
        if song.is_video || song.is_episode {
            continue;
        }
        let s = score_song(cand, &song);
        if s >= MIN_SONG_SCORE && !matches!(best, Some((b, _)) if b >= s) {
            best = Some((s, song));
        }
    }
    best.map(|(_, s)| s)
}

async fn resolve_via_web_videos(ctx: Ctx<'_>, cand: &Candidate) -> (Option<SongItem>, bool) {
    let Some(web) = ctx.web() else { return (None, false) };
    let Ok(videos) = youtube::limited(ctx.it.web_search_videos(web, &search_query(cand))).await
    else {
        return (None, false);
    };
    let mut ranked: Vec<(f64, &WebVideo)> = videos
        .iter()
        .take(10)
        .enumerate()
        .filter_map(|(i, v)| {
            let s = score_web_video(cand, v) + if i == 0 { 0.02 } else { 0.0 };
            (s >= MIN_VIDEO_SCORE).then_some((s, v))
        })
        .collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut best_atv: Option<(f64, SongItem)> = None;
    let mut best_vid: Option<(f64, SongItem)> = None;
    let mut topic_fallback: Option<&WebVideo> = None;

    for (_, v) in ranked.iter().take(4) {
        if v.topic && topic_fallback.is_none() {
            topic_fallback = Some(v);
        }
        let Some(song) = youtube::hydrate_id(ctx, &v.video_id).await else { continue };
        if song.is_episode {
            continue;
        }
        let s = score_song(cand, &song);
        if s < MIN_SONG_SCORE {
            continue;
        }
        if !song.is_video {
            if !matches!(best_atv, Some((b, _)) if b >= s) {
                best_atv = Some((s, song));
            }
        } else if !matches!(best_vid, Some((b, _)) if b >= s) {
            best_vid = Some((s, song));
        }
    }

    if let Some((_, song)) = best_atv {
        return (Some(song), true);
    }
    if !crate::state::wants_video(ctx.db) {
        if let Some(atv) = find_atv_via_provided_search(ctx, cand).await {
            return (Some(atv), true);
        }
    }
    if let Some((_, song)) = best_vid {
        if !youtube::hide_videos(ctx.db) {
            return (Some(song), true);
        }
    }
    if let Some(v) = topic_fallback {
        return (Some(youtube::fallback_song(v)), true);
    }
    (None, true)
}

/// Resolve up to `limit` candidates concurrently, preserving order and dropping duplicates,
/// blocked artists, and hidden videos.
pub async fn resolve_many(ctx: Ctx<'_>, candidates: &[Candidate], limit: usize) -> Vec<SongItem> {
    if candidates.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut unique: Vec<Candidate> = Vec::with_capacity(limit.saturating_add(6));
    let mut seen_cand = HashSet::new();
    for c in candidates {
        if seen_cand.insert(candidate_key(c)) {
            unique.push(c.clone());
            if unique.len() >= limit.saturating_add(6) {
                break;
            }
        }
    }

    let resolved: Vec<Option<SongItem>> = futures_util::stream::iter(unique)
        .map(|c| async move { resolve_one(ctx, &c).await })
        .buffered(RESOLVE_CONCURRENCY)
        .collect()
        .await;

    let hide_videos = youtube::hide_videos(ctx.db);
    let blocked = crate::blocked::block_list(ctx.db);
    let mut seen_ids = HashSet::new();
    let mut seen_songs = HashSet::new();
    let mut out = Vec::with_capacity(limit);

    for s in resolved.into_iter().flatten() {
        if s.is_episode {
            continue;
        }
        if hide_videos && s.is_video {
            continue;
        }
        if blocked.blocks_song(&s) {
            continue;
        }
        if !seen_ids.insert(s.video_id.clone()) {
            continue;
        }
        if !seen_songs.insert(text::song_key(&s.title, &s.artists)) {
            continue;
        }
        out.push(s);
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn parse_secs(d: Option<&str>) -> Option<u64> {
    d?.split(':').try_fold(0u64, |acc, p| p.trim().parse::<u64>().ok().map(|n| acc * 60 + n))
}

fn duration_bonus(want: Option<u64>, got: Option<u64>) -> f64 {
    let (Some(w), Some(g)) = (want, got) else { return 0.0 };
    let diff = w.abs_diff(g);
    if diff <= 4 {
        0.10
    } else if diff <= 12 {
        0.04
    } else if diff > 35 {
        -0.25
    } else {
        0.0
    }
}

pub(crate) fn score_song(cand: &Candidate, item: &SongItem) -> f64 {
    let asked_v = text::version_words(&cand.title);
    let item_v = text::version_words(&item.title);
    if item_v != asked_v {
        return 0.0;
    }
    let want_title = text::norm(&text::strip_brackets(&cand.title));
    let got_title = text::norm(&text::strip_brackets(&item.title));
    let title_sim =
        strsim::sorensen_dice(&want_title, &got_title).max(text::coverage(&want_title, &got_title));

    let want_artist = text::primary_artist(&cand.artist);
    let got_artist = text::primary_artist(&item.artists);
    let hay_artist = format!(" {} {} ", text::norm(&item.artists), text::norm(&item.title));
    let artist_sim = if !want_artist.is_empty() && hay_artist.contains(&format!(" {want_artist} "))
    {
        1.0
    } else {
        strsim::jaro_winkler(&want_artist, &got_artist)
    };

    let base = 0.55 * title_sim + 0.45 * artist_sim;
    (base + duration_bonus(cand.duration_secs, parse_secs(item.duration.as_deref())))
        .clamp(0.0, 1.0)
}

pub(crate) fn score_web_video(cand: &Candidate, v: &WebVideo) -> f64 {
    let Some(secs) = v.duration_secs() else { return 0.0 };
    if secs == 0 || secs > 15 * 60 {
        return 0.0;
    }
    let asked_v = text::version_words(&cand.title);
    let video_v = text::version_words(&v.title);
    if video_v.iter().any(|w| !asked_v.contains(w)) {
        return 0.0;
    }

    let want_title = text::strip_brackets(&cand.title);
    let title_cov = text::coverage(&want_title, &v.title);
    if title_cov < 0.75 {
        return 0.0;
    }

    let want_artist = text::primary_artist(&cand.artist);
    let chan_artist = text::norm(v.channel.trim_end_matches(" - Topic"));
    let hay = format!(" {} {} ", text::norm(&v.title), chan_artist);
    let artist_match = if !want_artist.is_empty() && hay.contains(&format!(" {want_artist} ")) {
        1.0
    } else if v.artist_channel || v.topic {
        strsim::jaro_winkler(&want_artist, &chan_artist).max(0.75 * title_cov)
    } else {
        strsim::jaro_winkler(&want_artist, &chan_artist) * 0.8
    };

    let channel_bonus = if v.topic {
        0.14
    } else if v.artist_channel {
        0.08
    } else {
        0.0
    };
    let base = 0.50 * title_cov + 0.36 * artist_match + channel_bonus;
    (base + duration_bonus(cand.duration_secs, Some(secs))).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(title: &str, artist: &str, dur: Option<u64>) -> Candidate {
        Candidate {
            title: title.into(),
            artist: artist.into(),
            album: None,
            duration_secs: dur,
            thumbnail: None,
        }
    }

    #[test]
    fn scores_topic_and_mv_above_covers() {
        let c = cand("Supernova", "aespa", Some(179));
        let topic = WebVideo {
            video_id: "t1".into(),
            title: "Supernova".into(),
            channel: "aespa - Topic".into(),
            channel_id: None,
            duration: Some("2:59".into()),
            thumbnail: None,
            artist_channel: false,
            topic: true,
        };
        let mv = WebVideo {
            video_id: "m1".into(),
            title: "aespa 에스파 'Supernova' MV".into(),
            channel: "SMTOWN".into(),
            channel_id: None,
            duration: Some("3:14".into()),
            thumbnail: None,
            artist_channel: false,
            topic: false,
        };
        let cover = WebVideo {
            video_id: "c1".into(),
            title: "aespa - Supernova (Acoustic Cover)".into(),
            channel: "7clouds".into(),
            channel_id: None,
            duration: Some("3:01".into()),
            thumbnail: None,
            artist_channel: false,
            topic: false,
        };
        assert!(score_web_video(&c, &topic) > score_web_video(&c, &mv));
        assert!(score_web_video(&c, &mv) >= MIN_VIDEO_SCORE);
        assert_eq!(score_web_video(&c, &cover), 0.0);
    }

    #[test]
    fn candidate_key_separates_versions() {
        let orig = cand("Supernova", "aespa", None);
        let remix = cand("Supernova (Grimes Remix)", "aespa", None);
        assert_ne!(candidate_key(&orig), candidate_key(&remix));
    }
}
