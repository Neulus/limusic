//! Radio and autoplay fallbacks:
//! - [`hydrate_radio`]: `play_song`'s up-next mix (`RDAMVM<videoId>`)
//! - [`artist_seed`]: seed lookup for an artist page with no radio button or songs shelf
//! - [`start_radio`]: explicit radio start (`song` | `artist` | `album` | `playlist`)
//! - [`autoplay_batch`]: queue tail extension when autoplay nears the end

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use innertube::{ArtistPage, SongItem};

use super::{resolve, set_last_source, sources, text, youtube, Ctx, Mode, RecsConfig, SHARED};
use crate::state::AppState;

const RADIO_BATCH: usize = 24;

#[derive(Default)]
struct SeedInfo {
    video_id: Option<String>,
    playlist_id: String,
    title: Option<String>,
    artist: Option<String>,
}

/// Up-next hydration for `AppState::play_song`.
pub async fn hydrate_radio(
    state: &AppState,
    video_id: &str,
    title: &str,
    artists: &str,
) -> Result<Vec<SongItem>, String> {
    let cfg = RecsConfig::load(&state.db);
    let radio_id = format!("RDAMVM{video_id}");
    let remix = state.clients.get(innertube::METADATA_CLIENT).ok_or("metadata client missing")?;

    if cfg.mode == Mode::Off {
        return state
            .it
            .next(remix, Some(video_id), Some(&radio_id))
            .await
            .map(|n| n.items)
            .map_err(|e| e.to_string());
    }

    let ctx = Ctx::of(state);
    let seed = SeedInfo {
        video_id: Some(video_id.to_owned()),
        playlist_id: radio_id.clone(),
        title: (!title.is_empty()).then(|| title.to_owned()),
        artist: (!artists.is_empty()).then(|| artists.to_owned()),
    };
    let mut exclude = HashSet::from([video_id.to_owned()]);
    let before = [text::primary_artist(artists)];

    if cfg.mode == Mode::Prefer {
        let (seed_row, third) = tokio::join!(
            state.it.next(remix, Some(video_id), None),
            run_sources(ctx, &cfg, &seed, &mut exclude, &before, true, RADIO_BATCH)
        );
        let mut out: Vec<SongItem> = seed_row
            .ok()
            .and_then(|n| n.items.into_iter().find(|i| i.video_id == video_id))
            .into_iter()
            .collect();
        if !third.is_empty() {
            out.extend(third);
            return Ok(out);
        }
        if cfg.enabled_sources().contains(&"youtube") {
            if let Ok(next) = state.it.next(remix, Some(video_id), Some(&radio_id)).await {
                if next.items.len() > 1 {
                    return Ok(next.items);
                }
                note_seed_only();
            }
            let web =
                web_radio_items(ctx, Some(video_id), &radio_id, &exclude, &before, RADIO_BATCH)
                    .await;
            if !web.is_empty() {
                set_last_source("youtube");
                out.extend(web);
            }
        }
        return Ok(out);
    }

    // `Mode::Auto`: YouTube Music first; engage fallback only when it returns the seed alone (or fails).
    let ytm = state.it.next(remix, Some(video_id), Some(&radio_id)).await;
    let seed_row = match ytm {
        Ok(next) if next.items.len() > 1 => return Ok(next.items),
        Ok(next) => {
            note_seed_only();
            next.items.into_iter().find(|i| i.video_id == video_id)
        }
        Err(e) => {
            tracing::debug!(error = %e, "ytm radio hydration failed, trying fallback");
            None
        }
    };

    let tail = run_sources(ctx, &cfg, &seed, &mut exclude, &before, false, RADIO_BATCH).await;
    let mut out: Vec<SongItem> = seed_row.into_iter().collect();
    out.extend(tail);
    Ok(out)
}

/// Resolve an artist page with no `radio_playlist_id` to `(Some(video_id), "RDAMVM…")`.
/// In Korea, artist pages omit `top_songs` too, so we inspect the artist's albums/singles shelf
/// (`MPRE…`), then Deezer / YouTube WEB search.
pub async fn artist_seed(
    state: &AppState,
    page: &ArtistPage,
) -> Result<(Option<String>, String), String> {
    if let Some(top) = page.top_songs.first() {
        return Ok((Some(top.video_id.clone()), format!("RDAMVM{}", top.video_id)));
    }
    if RecsConfig::load(&state.db).mode == Mode::Off {
        return Err("This artist has no radio.".into());
    }
    let ctx = Ctx::of(state);
    if let Some(remix) = ctx.remix() {
        let release = page
            .sections
            .iter()
            .flat_map(|s| &s.items)
            .find(|i| i.kind == "album" && i.id.starts_with("MPRE"));
        if let Some(album_card) = release {
            if let Ok(album) = youtube::limited(ctx.it.album(remix, &album_card.id)).await {
                if let Some(first) = album.items.first() {
                    return Ok((Some(first.video_id.clone()), format!("RDAMVM{}", first.video_id)));
                }
            }
        }
    }
    if let Some(name) = page.name.as_deref().filter(|s| !s.trim().is_empty()) {
        let cands = sources::deezer::artist_radio(&state.db, name, 3).await;
        for c in &cands {
            if let Some(song) = resolve::resolve_one(ctx, c).await {
                return Ok((Some(song.video_id.clone()), format!("RDAMVM{}", song.video_id)));
            }
        }
        if let Some(web) = ctx.web() {
            if let Ok(videos) = youtube::limited(ctx.it.web_search_videos(web, name)).await {
                if let Some(song) =
                    youtube::hydrate_many(ctx, &videos, None, 1).await.into_iter().next()
                {
                    return Ok((Some(song.video_id.clone()), format!("RDAMVM{}", song.video_id)));
                }
            }
        }
    }
    Err("This artist has no radio.".into())
}

/// First page of an explicit `start_radio` command.
pub async fn start_radio(
    state: &Arc<AppState>,
    video_id: Option<&str>,
    playlist_id: &str,
    name: Option<&str>,
) -> Result<(Vec<SongItem>, String), String> {
    let cfg = RecsConfig::load(&state.db);
    if cfg.mode == Mode::Off {
        return state.fetch_radio(video_id, playlist_id).await;
    }

    let ctx = Ctx::of(state);
    if cfg.mode == Mode::Auto {
        if let Ok(res) = state.fetch_radio(video_id, playlist_id).await {
            return Ok(res);
        }
        note_seed_only();
        return fallback_start_radio(ctx, &cfg, video_id, playlist_id, name, false).await;
    }

    // `Mode::Prefer`: third-party sources first, then YouTube Music / WEB mix if needed.
    if let Ok(res) = fallback_start_radio(ctx, &cfg, video_id, playlist_id, name, true).await {
        return Ok(res);
    }
    if cfg.enabled_sources().contains(&"youtube") {
        if let Ok(res) = state.fetch_radio(video_id, playlist_id).await {
            return Ok(res);
        }
        if let Ok(res) = fallback_start_radio_web_only(ctx, video_id, playlist_id).await {
            return Ok(res);
        }
    }
    Err("YouTube has no radio for this.".into())
}

async fn fallback_start_radio(
    ctx: Ctx<'_>,
    cfg: &RecsConfig,
    video_id: Option<&str>,
    playlist_id: &str,
    name: Option<&str>,
    third_party_only: bool,
) -> Result<(Vec<SongItem>, String), String> {
    let seed_song = match video_id {
        Some(vid) => youtube::hydrate_id(ctx, vid).await,
        None => None,
    };
    let artist = seed_song
        .as_ref()
        .map(|s| s.artists.clone())
        .or_else(|| name.map(str::to_owned))
        .filter(|s| !s.trim().is_empty());
    let title = seed_song.as_ref().map(|s| s.title.clone());

    let mut exclude = HashSet::new();
    if let Some(vid) = video_id {
        exclude.insert(vid.to_owned());
    }
    let before: Vec<String> = artist.iter().map(|a| text::primary_artist(a)).collect();
    let seed = SeedInfo {
        video_id: video_id.map(str::to_owned),
        playlist_id: playlist_id.to_owned(),
        title,
        artist,
    };

    let batch =
        run_sources(ctx, cfg, &seed, &mut exclude, &before, third_party_only, RADIO_BATCH).await;
    if batch.is_empty() {
        return Err("YouTube has no radio for this.".into());
    }
    let mut items: Vec<SongItem> = seed_song.into_iter().collect();
    items.extend(batch);
    Ok((items, playlist_id.to_owned()))
}

async fn fallback_start_radio_web_only(
    ctx: Ctx<'_>,
    video_id: Option<&str>,
    playlist_id: &str,
) -> Result<(Vec<SongItem>, String), String> {
    let seed_song = match video_id {
        Some(vid) => youtube::hydrate_id(ctx, vid).await,
        None => None,
    };
    let mut exclude = HashSet::new();
    if let Some(vid) = video_id {
        exclude.insert(vid.to_owned());
    }
    let before: Vec<String> = seed_song.iter().map(|s| text::primary_artist(&s.artists)).collect();
    let batch = web_radio_items(ctx, video_id, playlist_id, &exclude, &before, RADIO_BATCH).await;
    if batch.is_empty() {
        return Err("YouTube has no radio for this.".into());
    }
    set_last_source("youtube");
    let mut items: Vec<SongItem> = seed_song.into_iter().collect();
    items.extend(batch);
    Ok((items, playlist_id.to_owned()))
}

/// Autoplay queue-tail continuation. When `prefer_only` is true, runs only under `Mode::Prefer`
/// (third-party sources ahead of YouTube Music); when false, runs as the fallback after YouTube
/// Music's own `next` added nothing.
pub async fn autoplay_batch(
    state: &AppState,
    last: &SongItem,
    seed_playlist: &str,
    existing: &HashSet<String>,
    tail_artists: &[String],
    cap: usize,
    prefer_only: bool,
) -> Vec<SongItem> {
    let cfg = RecsConfig::load(&state.db);
    if cfg.mode == Mode::Off {
        return Vec::new();
    }
    if prefer_only && cfg.mode != Mode::Prefer {
        return Vec::new();
    }
    if !prefer_only {
        note_seed_only();
    }
    let ctx = Ctx::of(state);
    let seed = SeedInfo {
        video_id: Some(last.video_id.clone()),
        playlist_id: seed_playlist.to_owned(),
        title: (!last.title.is_empty()).then(|| last.title.clone()),
        artist: (!last.artists.is_empty()).then(|| last.artists.clone()),
    };
    let mut exclude = existing.clone();
    exclude.insert(last.video_id.clone());

    let tail_norm: Vec<String> = tail_artists.iter().map(|a| text::primary_artist(a)).collect();

    if !prefer_only && cfg.mode == Mode::Prefer {
        // Third-party sources already ran before YTM and returned nothing; only WEB mix remains.
        if cfg.enabled_sources().contains(&"youtube") {
            let web = web_radio_items(
                ctx,
                Some(&last.video_id),
                seed_playlist,
                &exclude,
                &tail_norm,
                cap,
            )
            .await;
            if !web.is_empty() {
                set_last_source("youtube");
            }
            return web;
        }
        return Vec::new();
    }

    run_sources(ctx, &cfg, &seed, &mut exclude, &tail_norm, prefer_only, cap).await
}

async fn run_sources(
    ctx: Ctx<'_>,
    cfg: &RecsConfig,
    seed: &SeedInfo,
    exclude: &mut HashSet<String>,
    before: &[String],
    third_party_only: bool,
    limit: usize,
) -> Vec<SongItem> {
    let primary = seed.artist.as_deref().map(primary_artist_display);
    for src in cfg.enabled_sources() {
        if third_party_only && src == "youtube" {
            continue;
        }
        let items = match src {
            "youtube" => {
                web_radio_items(
                    ctx,
                    seed.video_id.as_deref(),
                    &seed.playlist_id,
                    exclude,
                    before,
                    limit,
                )
                .await
            }
            "deezer" => {
                let Some(artist) = primary.as_deref() else { continue };
                let cands = sources::deezer::artist_radio(ctx.db, artist, limit + 8).await;
                resolve_filtered(ctx, &cands, seed, exclude, before, limit).await
            }
            "lastfm" => {
                let Some(artist) = primary.as_deref() else { continue };
                let cands =
                    sources::lastfm::similar_tracks(seed.title.as_deref(), artist, limit + 8).await;
                resolve_filtered(ctx, &cands, seed, exclude, before, limit).await
            }
            "listenbrainz" => {
                let Some(artist) = primary.as_deref() else { continue };
                let cands = sources::listenbrainz::artist_radio(ctx.db, artist, limit + 8).await;
                resolve_filtered(ctx, &cands, seed, exclude, before, limit).await
            }
            _ => Vec::new(),
        };
        if !items.is_empty() {
            for s in &items {
                exclude.insert(s.video_id.clone());
            }
            set_last_source(src);
            return items;
        }
    }
    Vec::new()
}

async fn web_radio_items(
    ctx: Ctx<'_>,
    video_id: Option<&str>,
    playlist_id: &str,
    exclude: &HashSet<String>,
    before: &[String],
    limit: usize,
) -> Vec<SongItem> {
    let Some(web) = ctx.web() else { return Vec::new() };
    let fetched = match video_id {
        Some(vid) => youtube::limited(ctx.it.web_mix(web, vid, Some(playlist_id))).await,
        None => youtube::limited(ctx.it.web_radio(web, playlist_id)).await,
    };
    let Ok(videos) = fetched else { return Vec::new() };
    let filtered: Vec<_> = videos.into_iter().filter(|v| !exclude.contains(&v.video_id)).collect();
    let hydrated = youtube::hydrate_many(ctx, &filtered, None, limit).await;
    let deduped: Vec<SongItem> =
        hydrated.into_iter().filter(|s| !exclude.contains(&s.video_id)).collect();
    text::spread_artists(deduped, before, 2)
}

async fn resolve_filtered(
    ctx: Ctx<'_>,
    cands: &[sources::Candidate],
    seed: &SeedInfo,
    exclude: &HashSet<String>,
    before: &[String],
    limit: usize,
) -> Vec<SongItem> {
    let seed_key = match (&seed.title, &seed.artist) {
        (Some(t), Some(a)) => Some(text::song_key(t, a)),
        _ => None,
    };
    let filtered: Vec<sources::Candidate> = cands
        .iter()
        .filter(|c| seed_key.as_deref() != Some(text::song_key(&c.title, &c.artist).as_str()))
        .cloned()
        .collect();
    let resolved = resolve::resolve_many(ctx, &filtered, limit + 4).await;
    let kept: Vec<SongItem> = resolved
        .into_iter()
        .filter(|s| {
            !exclude.contains(&s.video_id)
                && seed_key.as_deref() != Some(text::song_key(&s.title, &s.artists).as_str())
        })
        .take(limit)
        .collect();
    text::spread_artists(kept, before, 2)
}

/// First credited artist keeping its display spelling ("IVE, Jay Park" → "IVE").
fn primary_artist_display(artists: &str) -> String {
    let lower = artists.to_lowercase();
    let mut end = artists.len();
    for sep in [", ", " & ", " x ", " feat", " ft.", " with ", " and ", "、"] {
        if let Some(i) = lower.find(sep) {
            end = end.min(i);
        }
    }
    artists.get(..end).unwrap_or(artists).trim().to_owned()
}

fn note_seed_only() {
    SHARED.probed.store(true, Ordering::Relaxed);
    SHARED.restricted.store(true, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_display_primary_artist() {
        assert_eq!(primary_artist_display("IVE, Jay Park"), "IVE");
        assert_eq!(primary_artist_display("Tame Impala & JENNIE"), "Tame Impala");
        assert_eq!(primary_artist_display("아이유"), "아이유");
    }
}
