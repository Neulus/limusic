//! Radio and autoplay fallbacks:
//! - [`hydrate_radio`]: `play_song`'s up-next mix (`RDAMVM<videoId>`)
//! - [`artist_seed`]: seed lookup for an artist page with no radio button or songs shelf
//! - [`start_radio`]: explicit radio start (`song` | `artist` | `album` | `playlist`)
//! - [`autoplay_batch`]: queue tail extension when autoplay nears the end

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use innertube::{ArtistPage, SongItem};

use super::{
    profile, ranker, resolve, set_last_source, sources, text, youtube, Ctx, Mode, RecsConfig,
    SHARED,
};
use crate::state::AppState;

const RADIO_BATCH: usize = 24;
/// Minimum fresh tracks from a pinned radio playlist before drifting to `RDAMVM<mix_vid>`.
const MIN_YOUTUBE_BATCH: usize = 3;
/// Per-source timeouts so a slow external API never stalls radio startup.
const YT_TIMEOUT: Duration = Duration::from_secs(7);
const THIRD_PARTY_TIMEOUT: Duration = Duration::from_millis(4500);
const EXPAND_TIMEOUT: Duration = Duration::from_millis(3500);
/// Maximum non-seed OMV tracks from YouTube's mix upgraded to studio ATV per batch.
const MAX_OMV_UPGRADES: usize = 4;

#[derive(Default)]
struct SeedInfo {
    video_id: Option<String>,
    playlist_id: String,
    title: Option<String>,
    artist: Option<String>,
    seed_song: Option<SongItem>,
}

/// Drop leaked `MUSIC_VIDEO_TYPE_PODCAST_EPISODE` rows from a YouTube Music radio response.
/// In Korea (Premium-only), `WEB_REMIX next` strips every real music track from radio playlists
/// and leaves the seed plus a few covers/MVs misclassified as podcast episodes.
fn strip_radio_episodes(items: Vec<SongItem>, seed_id: Option<&str>) -> Vec<SongItem> {
    items
        .into_iter()
        .filter(|i| !i.is_episode || seed_id.is_some_and(|s| i.video_id == s))
        .collect()
}

/// True when a filtered `WEB_REMIX` radio response carries at least one recommended song beyond
/// the seed itself.
fn has_radio_tracks(items: &[SongItem], seed_id: Option<&str>) -> bool {
    items.iter().any(|i| !i.is_episode && seed_id.is_none_or(|s| i.video_id != s))
}

/// Hook for `AppState::extend_queue_radio`: strip leaked podcast-episode rows from YouTube
/// Music's autoplay response unless fallback is explicitly turned off.
pub fn filter_ytm_radio(
    state: &AppState,
    items: Vec<SongItem>,
    seed_id: Option<&str>,
) -> Vec<SongItem> {
    if RecsConfig::load(&state.db).mode == Mode::Off {
        return items;
    }
    strip_radio_episodes(items, seed_id)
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
    let mut seed = SeedInfo {
        video_id: Some(video_id.to_owned()),
        playlist_id: radio_id.clone(),
        title: (!title.is_empty()).then(|| title.to_owned()),
        artist: (!artists.is_empty()).then(|| artists.to_owned()),
        seed_song: None,
    };
    let mut exclude = HashSet::from([video_id.to_owned()]);
    let before = [text::primary_artist(artists)];

    if cfg.mode == Mode::Prefer {
        let (seed_row, third) = tokio::join!(
            state.it.next(remix, Some(video_id), None),
            run_sources(ctx, &cfg, &seed, &mut exclude, &before, true, RADIO_BATCH)
        );
        let seed_item =
            seed_row.ok().and_then(|n| n.items.into_iter().find(|i| i.video_id == video_id));
        let mut out: Vec<SongItem> = seed_item.clone().into_iter().collect();
        if !third.is_empty() {
            out.extend(third);
            return Ok(out);
        }
        if cfg.enabled_sources().contains(&"youtube") {
            if let Ok(next) = state.it.next(remix, Some(video_id), Some(&radio_id)).await {
                let items = strip_radio_episodes(next.items, Some(video_id));
                if has_radio_tracks(&items, Some(video_id)) {
                    return Ok(items);
                }
                note_seed_only();
            }
            seed.absorb_song(seed_item);
            let (web, web_backup) =
                web_radio_items(ctx, &seed, &mut exclude, &before, RADIO_BATCH).await;
            let chosen = if !web.is_empty() { web } else { web_backup };
            if !chosen.is_empty() {
                set_last_source("youtube");
                out.extend(chosen);
            }
        }
        return Ok(out);
    }

    // `Mode::Auto`: YouTube Music first; engage fallback only when it returns no real songs
    // beyond the seed (or only leaked podcast episodes, or fails).
    let ytm = state.it.next(remix, Some(video_id), Some(&radio_id)).await;
    let seed_row = match ytm {
        Ok(next) => {
            let items = strip_radio_episodes(next.items, Some(video_id));
            if has_radio_tracks(&items, Some(video_id)) {
                return Ok(items);
            }
            note_seed_only();
            items.into_iter().find(|i| i.video_id == video_id)
        }
        Err(e) => {
            tracing::debug!(error = %e, "ytm radio hydration failed, trying fallback");
            None
        }
    };

    seed.absorb_song(seed_row.clone());
    let before_artist = seed.artist.as_deref().map(text::primary_artist).unwrap_or_default();
    let before = [before_artist];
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
                if let Some(first) = album
                    .items
                    .iter()
                    .find(|i| !i.is_video && !i.is_episode)
                    .or_else(|| album.items.first())
                {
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
                let hydrated = youtube::hydrate_radio_videos(ctx, &videos, 1).await;
                if let Some(song) = hydrated.songs.into_iter().chain(hydrated.video_backup).next() {
                    return Ok((Some(song.video_id.clone()), format!("RDAMVM{}", song.video_id)));
                }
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
        let mut seed_row = None;
        if let Ok((items, seed)) = state.fetch_radio(video_id, playlist_id).await {
            let items = strip_radio_episodes(items, video_id);
            if has_radio_tracks(&items, video_id) {
                return Ok((items, seed));
            }
            seed_row = video_id.and_then(|vid| items.into_iter().find(|i| i.video_id == vid));
        }
        note_seed_only();
        return fallback_start_radio(ctx, &cfg, video_id, playlist_id, name, seed_row, false).await;
    }

    // `Mode::Prefer`: third-party sources first, then YouTube Music / WEB mix if needed.
    if let Ok(res) = fallback_start_radio(ctx, &cfg, video_id, playlist_id, name, None, true).await
    {
        return Ok(res);
    }
    if cfg.enabled_sources().contains(&"youtube") {
        let mut seed_row = None;
        if let Ok((items, seed)) = state.fetch_radio(video_id, playlist_id).await {
            let items = strip_radio_episodes(items, video_id);
            if has_radio_tracks(&items, video_id) {
                return Ok((items, seed));
            }
            seed_row = video_id.and_then(|vid| items.into_iter().find(|i| i.video_id == vid));
        }
        if let Ok(res) = fallback_start_radio_web_only(ctx, video_id, playlist_id, seed_row).await {
            return Ok(res);
        }
    }
    Err("YouTube has no radio for this.".into())
}

impl SeedInfo {
    fn absorb_song(&mut self, song: Option<SongItem>) {
        let Some(s) = song else { return };
        if self.title.is_none() && !s.title.is_empty() {
            self.title = Some(s.title.clone());
        }
        if self.artist.is_none() && !s.artists.is_empty() {
            self.artist = Some(s.artists.clone());
        }
        self.seed_song = Some(s);
    }
}

/// For album/playlist explicit radios (`RDAMPL<pl>`, `video_id = None`), plain `WEB` `next`
/// returns 0 rows and `name` is the album/playlist title rather than an artist. Pull one real
/// track from `VL<pl>` (preferring a studio ATV track) so both `web_mix` and third-party sources
/// have a genuine seed song and artist.
async fn playlist_seed_track(ctx: Ctx<'_>, playlist_id: &str) -> Option<SongItem> {
    let pl = playlist_id.strip_prefix("RDAMPL")?;
    let remix = ctx.remix()?;
    let page = youtube::limited(ctx.it.playlist(remix, &format!("VL{pl}"), None)).await.ok()?;
    page.items
        .iter()
        .find(|i| !i.is_video && !i.is_episode)
        .or_else(|| page.items.iter().find(|i| !i.is_episode))
        .cloned()
}

async fn fallback_start_radio(
    ctx: Ctx<'_>,
    cfg: &RecsConfig,
    video_id: Option<&str>,
    playlist_id: &str,
    name: Option<&str>,
    known_seed: Option<SongItem>,
    third_party_only: bool,
) -> Result<(Vec<SongItem>, String), String> {
    let seed_song = match (video_id, known_seed) {
        (_, Some(s)) => Some(s),
        (Some(vid), None) => youtube::hydrate_id(ctx, vid).await,
        (None, None) => None,
    };
    let pl_track =
        if video_id.is_none() { playlist_seed_track(ctx, playlist_id).await } else { None };
    let effective_song = seed_song.as_ref().or(pl_track.as_ref());

    // Only fall back to `name` as an artist when this is not an album/playlist radio (whose
    // `name` is the album or playlist title, not an artist).
    let fallback_artist =
        (!playlist_id.starts_with("RDAMPL")).then_some(name).flatten().map(str::to_owned);
    let artist = effective_song
        .map(|s| s.artists.clone())
        .filter(|s| !s.trim().is_empty())
        .or(fallback_artist)
        .filter(|s| !s.trim().is_empty());
    let title = effective_song.map(|s| s.title.clone()).filter(|s| !s.trim().is_empty());

    let mut exclude = HashSet::new();
    if let Some(vid) = video_id {
        exclude.insert(vid.to_owned());
    }
    let before: Vec<String> = artist.iter().map(|a| text::primary_artist(a)).collect();
    let seed = SeedInfo {
        video_id: video_id
            .map(str::to_owned)
            .or_else(|| pl_track.as_ref().map(|s| s.video_id.clone())),
        playlist_id: playlist_id.to_owned(),
        title,
        artist,
        seed_song: effective_song.cloned(),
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
    known_seed: Option<SongItem>,
) -> Result<(Vec<SongItem>, String), String> {
    let seed_song = match (video_id, known_seed) {
        (_, Some(s)) => Some(s),
        (Some(vid), None) => youtube::hydrate_id(ctx, vid).await,
        (None, None) => None,
    };
    let pl_track =
        if video_id.is_none() { playlist_seed_track(ctx, playlist_id).await } else { None };
    let effective_song = seed_song.as_ref().or(pl_track.as_ref());
    let mut exclude = HashSet::new();
    if let Some(vid) = video_id {
        exclude.insert(vid.to_owned());
    }
    let before: Vec<String> =
        effective_song.iter().map(|s| text::primary_artist(&s.artists)).collect();
    let seed = SeedInfo {
        video_id: video_id
            .map(str::to_owned)
            .or_else(|| pl_track.as_ref().map(|s| s.video_id.clone())),
        playlist_id: playlist_id.to_owned(),
        title: effective_song.map(|s| s.title.clone()),
        artist: effective_song.map(|s| s.artists.clone()),
        seed_song: effective_song.cloned(),
    };
    let (batch, backup) = web_radio_items(ctx, &seed, &mut exclude, &before, RADIO_BATCH).await;
    let chosen = if !batch.is_empty() { batch } else { backup };
    if chosen.is_empty() {
        return Err("YouTube has no radio for this.".into());
    }
    set_last_source("youtube");
    let mut items: Vec<SongItem> = seed_song.into_iter().collect();
    items.extend(chosen);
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
        seed_song: Some(last.clone()),
    };
    let mut exclude = existing.clone();
    exclude.insert(last.video_id.clone());

    let tail_norm: Vec<String> = tail_artists.iter().map(|a| text::primary_artist(a)).collect();

    if !prefer_only && cfg.mode == Mode::Prefer {
        // Third-party sources already ran before YTM and returned nothing; only WEB mix remains.
        if cfg.enabled_sources().contains(&"youtube") {
            let (web, backup) = web_radio_items(ctx, &seed, &mut exclude, &tail_norm, cap).await;
            let chosen = if !web.is_empty() { web } else { backup };
            if !chosen.is_empty() {
                set_last_source("youtube");
            }
            return chosen;
        }
        return Vec::new();
    }

    run_sources(ctx, &cfg, &seed, &mut exclude, &tail_norm, prefer_only, cap).await
}

struct PendingCandidate {
    cand: sources::Candidate,
    artist_norm: String,
    scores: Vec<(&'static str, f64)>,
}

impl PendingCandidate {
    fn add_score(&mut self, src: &'static str, score: f64) {
        let s = score.clamp(0.01, 0.99);
        if let Some(prev) = self.scores.iter_mut().find(|(k, _)| *k == src) {
            prev.1 = prev.1.max(s);
        } else {
            self.scores.push((src, s));
        }
    }

    fn noisy_or(&self) -> f64 {
        let mut miss = 1.0;
        for &(_, s) in &self.scores {
            miss *= 1.0 - s;
        }
        1.0 - miss
    }
}

fn is_artist_blocked(bl: &innertube::BlockList, artist: &str) -> bool {
    !bl.is_empty() && bl.blocks_song(&SongItem { artists: artist.to_owned(), ..Default::default() })
}

fn session_rng_seed(seed: &SeedInfo) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    seed.video_id.hash(&mut h);
    seed.playlist_id.hash(&mut h);
    (crate::db::now_secs() / 60).hash(&mut h);
    h.finish()
}

/// Multi-source probabilistic radio generator:
/// 1. Loads local listening-history [`profile::UserProfile`] (artist affinity, session SPPMI,
///    Beta-Binomial completion/skip satisfaction, recency fatigue).
/// 2. Fans out in parallel across enabled sources (YouTube mix + non-seed OMV→ATV recovery,
///    ListenBrainz Labs session CF + authenticated user CF/similar-taste peers, Last.fm
///    `track.getSimilar`/`artist.getSimilar`/`user.getTopArtists`, Deezer radio/related).
/// 3. Builds a Noisy-OR [`ranker::ArtistGraph`], expands top CF similar artists underrepresented
///    in YouTube's mix, resolves the highest-potential third-party candidates, and draws the final
///    queue via diversity-penalized Plackett-Luce / Gumbel-Max sampling.
async fn run_sources(
    ctx: Ctx<'_>,
    cfg: &RecsConfig,
    seed: &SeedInfo,
    exclude: &mut HashSet<String>,
    before: &[String],
    third_party_only: bool,
    limit: usize,
) -> Vec<SongItem> {
    let mut profile = profile::UserProfile::load(ctx.db);
    profile.index_song_recency(ctx.db);

    let primary =
        seed.artist.as_deref().map(text::primary_artist_display).filter(|s| !s.is_empty());
    let seed_artist_norm = primary.as_deref().map(text::primary_artist).unwrap_or_default();
    let seed_key = match (&seed.title, &seed.artist) {
        (Some(t), Some(a)) => Some(text::song_key(t, a)),
        _ => None,
    };

    let enabled = cfg.enabled_sources();
    let use_yt = !third_party_only && enabled.contains(&"youtube");
    let use_dz = enabled.contains(&"deezer");
    let use_lb = enabled.contains(&"listenbrainz");
    let use_lfm = enabled.contains(&"lastfm") && sources::lastfm::available();
    let has_lb_token =
        ctx.db.get_setting("listenbrainz_token").is_some_and(|s| !s.trim().is_empty());
    let wants_video = crate::state::wants_video(ctx.db);
    let hide_videos = youtube::hide_videos(ctx.db);
    let blocked = crate::blocked::block_list(ctx.db);

    // 1. Parallel retrieval across all enabled sources.
    let yt_fut = async {
        if !use_yt {
            return (Vec::new(), Vec::new(), Vec::new());
        }
        tokio::time::timeout(YT_TIMEOUT, async {
            let (mut songs, backup, extra_ex) = web_radio_raw(ctx, seed, exclude, limit).await;
            // Upgrade up to `MAX_OMV_UPGRADES` non-seed-artist OMV rows from YouTube's mix to
            // studio ATV songs: YouTube's anonymous mix often returns other-artist songs as OMV
            // while returning the seed artist as ATV.
            if !wants_video && !backup.is_empty() {
                let mut have_keys: HashSet<String> =
                    songs.iter().map(|s| text::song_key(&s.title, &s.artists)).collect();
                if let Some(k) = &seed_key {
                    have_keys.insert(k.clone());
                }
                let mut to_upgrade: Vec<SongItem> = Vec::new();
                for s in &backup {
                    if to_upgrade.len() >= MAX_OMV_UPGRADES {
                        break;
                    }
                    if s.is_episode || text::is_karaoke_or_cover_spam(&s.title) {
                        continue;
                    }
                    let anorm = text::primary_artist(&s.artists);
                    if anorm.is_empty() || anorm == seed_artist_norm {
                        continue;
                    }
                    let key = text::song_key(&s.title, &s.artists);
                    if have_keys.insert(key) {
                        to_upgrade.push(s.clone());
                    }
                }
                if !to_upgrade.is_empty() {
                    let upgraded: Vec<Option<SongItem>> =
                        futures_util::stream::iter(to_upgrade)
                            .map(|s| async move {
                                resolve::find_atv_song(ctx, &s.title, &s.artists).await
                            })
                            .buffer_unordered(MAX_OMV_UPGRADES)
                            .collect()
                            .await;
                    for s in upgraded.into_iter().flatten() {
                        if !exclude.contains(&s.video_id)
                            && !extra_ex.contains(&s.video_id)
                            && !blocked.blocks_song(&s)
                            && seed_key.as_deref()
                                != Some(text::song_key(&s.title, &s.artists).as_str())
                        {
                            songs.push(s);
                        }
                    }
                }
            }
            (songs, backup, extra_ex)
        })
        .await
        .unwrap_or_default()
    };

    let dz_fut = async {
        let Some(artist) = primary.as_deref().filter(|_| use_dz) else {
            return (Vec::new(), Vec::new());
        };
        tokio::time::timeout(THIRD_PARTY_TIMEOUT, async {
            // Prime artist_id once so radio + related share the cached Deezer id.
            let _ = sources::deezer::artist_id(ctx.db, artist).await;
            tokio::join!(
                sources::deezer::artist_radio(ctx.db, artist, 18),
                sources::deezer::related_artists_scored(ctx.db, artist, 20),
            )
        })
        .await
        .unwrap_or_default()
    };

    let lb_fut = async {
        if !use_lb {
            return (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        }
        let artist_and_recs = async {
            let Some(artist) = primary.as_deref() else {
                return (Vec::new(), Vec::new(), Vec::new());
            };
            // Similar artists first (1 MusicBrainz lookup -> 80+ CF artists), then optional
            // recording CF + authed lb-radio so a slow recording lookup never starves artist CF.
            let sim_artists = tokio::time::timeout(
                THIRD_PARTY_TIMEOUT,
                sources::listenbrainz::similar_artists_scored(ctx.db, artist, 30),
            )
            .await
            .unwrap_or_default();
            let (sim_recs, lb_radio) = tokio::join!(
                async {
                    let Some(title) = seed.title.as_deref() else { return Vec::new() };
                    tokio::time::timeout(
                        Duration::from_millis(2800),
                        sources::listenbrainz::similar_recordings_scored(ctx.db, title, artist, 12),
                    )
                    .await
                    .unwrap_or_default()
                },
                async {
                    if !has_lb_token {
                        return Vec::new();
                    }
                    tokio::time::timeout(
                        Duration::from_millis(2800),
                        sources::listenbrainz::artist_radio(ctx.db, artist, 16),
                    )
                    .await
                    .unwrap_or_default()
                },
            );
            (sim_artists, sim_recs, lb_radio)
        };
        let user_taste = tokio::time::timeout(
            THIRD_PARTY_TIMEOUT,
            sources::listenbrainz::user_similar_taste_artists(ctx.db, 30),
        );
        let user_cf = tokio::time::timeout(
            THIRD_PARTY_TIMEOUT,
            sources::listenbrainz::user_cf_candidates(ctx.db, 15),
        );
        let ((sim_artists, sim_recs, lb_radio), taste, cf) =
            tokio::join!(artist_and_recs, user_taste, user_cf);
        (sim_artists, sim_recs, lb_radio, taste.unwrap_or_default(), cf.unwrap_or_default())
    };

    let lfm_fut = async {
        if !use_lfm {
            return (Vec::new(), Vec::new(), Vec::new());
        }
        tokio::time::timeout(THIRD_PARTY_TIMEOUT, async {
            let (tracks, artists) = match primary.as_deref() {
                Some(artist) => tokio::join!(
                    sources::lastfm::similar_tracks_scored(
                        ctx.db,
                        seed.title.as_deref(),
                        artist,
                        16
                    ),
                    sources::lastfm::similar_artists_scored(ctx.db, artist, 25),
                ),
                None => (Vec::new(), Vec::new()),
            };
            let user_top = sources::lastfm::user_top_artists(ctx.db, 30).await;
            (tracks, artists, user_top)
        })
        .await
        .unwrap_or_default()
    };

    let (
        (yt_songs, yt_backup, yt_extra_exclude),
        (dz_radio, dz_artists),
        (lb_artists, lb_recs, lb_radio, lb_user_taste, lb_user_cf),
        (lfm_tracks, lfm_artists, lfm_user_top),
    ) = tokio::join!(yt_fut, dz_fut, lb_fut, lfm_fut);

    for id in yt_extra_exclude {
        exclude.insert(id);
    }

    // 2. Enrich user profile with connected Last.fm / ListenBrainz taste neighbors.
    profile.merge_external_artists(&lfm_user_top);
    profile.merge_external_artists(&lb_user_taste);

    // 3. Build cross-source Noisy-OR artist similarity graph + preserve display spellings.
    let mut graph = ranker::ArtistGraph::default();
    let mut display_by_norm: HashMap<String, String> = HashMap::new();
    let mut record_artist = |name: &str, src: &'static str, score: f64| {
        let norm = text::primary_artist(name);
        if !norm.is_empty() {
            display_by_norm.entry(norm).or_insert_with(|| name.trim().to_owned());
            graph.add(name, src, score);
        }
    };
    for (name, score) in &lb_artists {
        record_artist(name, "listenbrainz", *score);
    }
    for (name, score) in &lfm_artists {
        record_artist(name, "lastfm", *score);
    }
    for (name, score) in &dz_artists {
        record_artist(name, "deezer", *score);
    }
    for (idx, song) in yt_songs.iter().enumerate() {
        let anorm = text::primary_artist(&song.artists);
        if !anorm.is_empty() && anorm != seed_artist_norm {
            record_artist(&song.artists, "youtube", ranker::rank_score(idx, 0.72));
        }
    }

    // 4. Build resolved YouTube ScoredTracks and index them by song_key so corroborating
    //    third-party hits boost existing YouTube tracks without wasting resolve calls.
    let mut atv_pool: Vec<ranker::ScoredTrack> = Vec::new();
    let mut backup_pool: Vec<ranker::ScoredTrack> = Vec::new();
    let mut yt_idx_by_key: HashMap<String, usize> = HashMap::new();
    let mut artist_track_counts: HashMap<String, usize> = HashMap::new();

    for (idx, song) in yt_songs.into_iter().enumerate() {
        let key = text::song_key(&song.title, &song.artists);
        let score = ranker::rank_score(idx, 0.78);
        let track = ranker::ScoredTrack::new(song, "youtube", score);
        *artist_track_counts.entry(track.artist_norm.clone()).or_insert(0) += 1;
        yt_idx_by_key.entry(key).or_insert(atv_pool.len());
        atv_pool.push(track);
    }
    for (idx, song) in yt_backup.into_iter().enumerate() {
        backup_pool.push(ranker::ScoredTrack::new(song, "youtube", ranker::rank_score(idx, 0.58)));
    }

    // 5. Collect third-party unresolved candidates, merging cross-source item evidence.
    let mut pending: Vec<PendingCandidate> = Vec::new();
    let mut pending_by_key: HashMap<String, usize> = HashMap::new();

    let mut push_cand = |cand: sources::Candidate,
                         src: &'static str,
                         score: f64,
                         atv_pool: &mut [ranker::ScoredTrack],
                         artist_track_counts: &mut HashMap<String, usize>| {
        let key = text::song_key(&cand.title, &cand.artist);
        if key.is_empty() || seed_key.as_deref() == Some(key.as_str()) {
            return;
        }
        if text::is_karaoke_or_cover_spam(&cand.title) {
            return;
        }
        if let Some(&yt_idx) = yt_idx_by_key.get(&key) {
            atv_pool[yt_idx].merge_evidence(src, score);
            return;
        }
        if let Some(&p_idx) = pending_by_key.get(&key) {
            pending[p_idx].add_score(src, score);
        } else {
            let artist_norm = text::primary_artist(&cand.artist);
            if artist_norm.is_empty() {
                return;
            }
            *artist_track_counts.entry(artist_norm.clone()).or_insert(0) += 1;
            let idx = pending.len();
            pending_by_key.insert(key, idx);
            pending.push(PendingCandidate {
                cand,
                artist_norm,
                scores: vec![(src, score.clamp(0.01, 0.99))],
            });
        }
    };

    for (idx, c) in dz_radio.into_iter().enumerate() {
        push_cand(
            c,
            "deezer",
            ranker::rank_score(idx, 0.74),
            &mut atv_pool,
            &mut artist_track_counts,
        );
    }
    for (c, s) in lfm_tracks {
        push_cand(c, "lastfm", s, &mut atv_pool, &mut artist_track_counts);
    }
    for (c, s) in lb_recs {
        push_cand(c, "listenbrainz", s, &mut atv_pool, &mut artist_track_counts);
    }
    for (idx, c) in lb_radio.into_iter().enumerate() {
        push_cand(
            c,
            "listenbrainz",
            ranker::rank_score(idx, 0.78),
            &mut atv_pool,
            &mut artist_track_counts,
        );
    }
    for (c, s) in lb_user_cf {
        let anorm = text::primary_artist(&c.artist);
        let (art_sim, _) = graph.similarity(&anorm);
        // Only inject user-CF recordings that connect to this radio's artist graph or session PMI.
        if art_sim > 0.15 || profile.session_pmi(&seed_artist_norm, &anorm) > 0.10 {
            push_cand(
                c,
                "listenbrainz",
                (s * 0.90).clamp(0.20, 0.85),
                &mut atv_pool,
                &mut artist_track_counts,
            );
        }
    }

    // 6. Expand tracks from the top CF similar artists (ListenBrainz / Last.fm / Deezer + user
    //    taste) whenever they are underrepresented in our candidate pool.
    if use_dz || use_lb || use_lfm {
        let top_cf_artists: Vec<(String, String, &'static str, f64)> = graph
            .top_artists(&seed_artist_norm, &profile, 10)
            .into_iter()
            .filter(|(norm, _)| artist_track_counts.get(norm).copied().unwrap_or(0) < 2)
            .filter_map(|(norm, _)| {
                let display = display_by_norm.get(&norm)?.clone();
                if is_artist_blocked(&blocked, &display) {
                    return None;
                }
                let (sim, _) = graph.similarity(&norm);
                let src = graph.primary_source(&norm).unwrap_or("listenbrainz");
                Some((norm, display, src, sim))
            })
            .take(4)
            .collect();

        if !top_cf_artists.is_empty() {
            let expanded = tokio::time::timeout(
                EXPAND_TIMEOUT,
                futures_util::future::join_all(top_cf_artists.into_iter().map(
                    |(_, display, src, sim)| async move {
                        let tracks = sources::deezer::artist_top_tracks(ctx.db, &display, 3).await;
                        (src, sim, tracks)
                    },
                )),
            )
            .await
            .unwrap_or_default();

            for (src, sim, tracks) in expanded {
                for (rank, c) in tracks.into_iter().enumerate() {
                    let s = (sim * (0.90 - 0.08 * rank as f64)).clamp(0.25, 0.88);
                    push_cand(c, src, s, &mut atv_pool, &mut artist_track_counts);
                }
            }
        }
    }

    // 7. Pre-rank unresolved third-party candidates using the same probabilistic signals, cap per
    //    artist to maximize diversity per resolve call, and resolve the top batch concurrently.
    let resolve_budget = if atv_pool.len() >= 8 { 10 } else { limit.saturating_add(4) };
    if !pending.is_empty() && resolve_budget > 0 {
        let yt_has_seed_tracks = atv_pool
            .iter()
            .any(|t| !seed_artist_norm.is_empty() && t.artist_norm == seed_artist_norm);
        let mut ranked_pending: Vec<(f64, PendingCandidate)> = pending
            .into_iter()
            .filter(|p| !is_artist_blocked(&blocked, &p.cand.artist))
            .map(|p| {
                let item_s = p.noisy_or();
                let (art_s, art_k) = graph.similarity(&p.artist_norm);
                let cons = (1.0 + (p.scores.len() + art_k) as f64).ln();
                let user_aff = profile.artist_affinity(&p.artist_norm);
                let pmi = profile.session_pmi(&seed_artist_norm, &p.artist_norm);
                let fatigue = profile.recency_fatigue("", &p.cand.title, &p.cand.artist);
                let is_seed = !seed_artist_norm.is_empty() && p.artist_norm == seed_artist_norm;
                let seed_pen = if is_seed && yt_has_seed_tracks {
                    1.4
                } else if is_seed {
                    0.4
                } else {
                    0.0
                };
                let score = 1.6 * item_s + 1.4 * art_s + 0.65 * cons + 1.1 * user_aff + 0.85 * pmi
                    - fatigue
                    - seed_pen;
                (score, p)
            })
            .collect();
        ranked_pending.sort_by(|a, b| b.0.total_cmp(&a.0));

        let mut per_artist_pick: HashMap<String, usize> = HashMap::new();
        let mut to_resolve: Vec<PendingCandidate> = Vec::with_capacity(resolve_budget);
        for (_, p) in ranked_pending {
            let c = per_artist_pick.entry(p.artist_norm.clone()).or_insert(0);
            if *c >= 2 {
                continue;
            }
            *c += 1;
            to_resolve.push(p);
            if to_resolve.len() >= resolve_budget {
                break;
            }
        }

        let resolved: Vec<(Vec<(&'static str, f64)>, Option<SongItem>)> =
            futures_util::stream::iter(to_resolve)
                .map(|p: PendingCandidate| async move {
                    let song = resolve::resolve_one(ctx, &p.cand).await;
                    (p.scores, song)
                })
                .buffered(4)
                .collect()
                .await;

        for (scores, song) in resolved {
            let Some(song) = song else { continue };
            if song.is_episode || blocked.blocks_song(&song) || exclude.contains(&song.video_id) {
                continue;
            }
            if seed_key.as_deref() == Some(text::song_key(&song.title, &song.artists).as_str()) {
                continue;
            }
            if hide_videos && song.is_video {
                continue;
            }
            let mut iter = scores.into_iter();
            let Some((first_src, first_score)) = iter.next() else { continue };
            let mut st = ranker::ScoredTrack::new(song, first_src, first_score);
            for (src, sc) in iter {
                st.merge_evidence(src, sc);
            }
            if st.song.is_video && !wants_video {
                backup_pool.push(st);
            } else {
                atv_pool.push(st);
            }
        }
    }

    // 8. Probabilistic fusion + diversity-penalized Plackett-Luce sequential sampling.
    let rng_seed = session_rng_seed(seed);
    let chosen_pool = if !atv_pool.is_empty() { atv_pool } else { backup_pool };
    let mut source_hits: HashMap<&'static str, usize> = HashMap::new();
    for t in &chosen_pool {
        for &(src, _) in &t.item_scores {
            *source_hits.entry(src).or_insert(0) += 1;
        }
    }

    let items = ranker::rank_and_sample(
        chosen_pool,
        &seed_artist_norm,
        before,
        &graph,
        &profile,
        limit,
        rng_seed,
        ranker::default_temperature(),
    );

    if !items.is_empty() {
        for s in &items {
            exclude.insert(s.video_id.clone());
        }
        let mut srcs: Vec<(&'static str, usize)> = source_hits.into_iter().collect();
        srcs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let label = srcs.into_iter().map(|(s, _)| s).collect::<Vec<_>>().join("+");
        set_last_source(if label.is_empty() { "youtube" } else { &label });
    }
    items
}

/// Upgrade an MV/UGC/episode seed to its official ATV `video_id` so YouTube's `WEB` mix clusters
/// around studio audio songs instead of music videos and fan uploads.
async fn effective_mix_seed(
    ctx: Ctx<'_>,
    seed: &SeedInfo,
    extra_exclude: &mut Vec<String>,
) -> Option<String> {
    let vid = seed.video_id.as_deref()?;
    if crate::state::wants_video(ctx.db) {
        return Some(vid.to_owned());
    }
    let hydrated = match &seed.seed_song {
        Some(s) => Some(s.clone()),
        None => youtube::hydrate_id(ctx, vid).await,
    };
    if let Some(s) = &hydrated {
        if s.video_id != vid && !s.is_video && !s.is_episode {
            extra_exclude.push(s.video_id.clone());
            return Some(s.video_id.clone());
        }
        if !s.is_video && !s.is_episode {
            return Some(vid.to_owned());
        }
        if let Some(twin) = &s.counterpart {
            if s.is_video && !twin.is_empty() {
                extra_exclude.push(twin.clone());
                return Some(twin.clone());
            }
        }
    }
    let title = hydrated
        .as_ref()
        .map(|s| s.title.as_str())
        .filter(|s| !s.is_empty())
        .or(seed.title.as_deref())?;
    let artist = hydrated
        .as_ref()
        .map(|s| s.artists.as_str())
        .filter(|s| !s.is_empty())
        .or(seed.artist.as_deref())?;
    if let Some(atv_id) = resolve::find_atv_id(ctx, title, artist).await {
        extra_exclude.push(atv_id.clone());
        return Some(atv_id);
    }
    Some(vid.to_owned())
}

async fn web_radio_raw(
    ctx: Ctx<'_>,
    seed: &SeedInfo,
    exclude: &HashSet<String>,
    limit: usize,
) -> (Vec<SongItem>, Vec<SongItem>, Vec<String>) {
    let Some(web) = ctx.web() else { return (Vec::new(), Vec::new(), Vec::new()) };
    let mut extra_exclude = Vec::new();
    let is_excluded =
        |id: &str, extra: &[String]| exclude.contains(id) || extra.iter().any(|x| x == id);

    let filtered = if let Some(mix_vid) = effective_mix_seed(ctx, seed, &mut extra_exclude).await {
        let same_vid = seed.video_id.as_deref() == Some(mix_vid.as_str());
        let direct_mix_id = format!("RDAMVM{mix_vid}");
        let use_playlist = same_vid
            && seed.playlist_id.starts_with("RD")
            && !seed.playlist_id.starts_with("RDAMPL")
            && seed.playlist_id != direct_mix_id;
        let mut fresh: Vec<_> = if use_playlist {
            youtube::limited(ctx.it.web_mix(web, &mix_vid, Some(&seed.playlist_id)))
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|v| !is_excluded(&v.video_id, &extra_exclude))
                .collect()
        } else {
            Vec::new()
        };
        if fresh.len() < MIN_YOUTUBE_BATCH {
            let drifted =
                youtube::limited(ctx.it.web_mix(web, &mix_vid, None)).await.unwrap_or_default();
            for v in drifted {
                if !is_excluded(&v.video_id, &extra_exclude)
                    && fresh.iter().all(|have| have.video_id != v.video_id)
                {
                    fresh.push(v);
                }
            }
        }
        fresh
    } else {
        youtube::limited(ctx.it.web_radio(web, &seed.playlist_id))
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|v| !is_excluded(&v.video_id, &extra_exclude))
            .collect()
    };

    if filtered.is_empty() {
        return (Vec::new(), Vec::new(), extra_exclude);
    }
    let hydrated = youtube::hydrate_radio_videos(ctx, &filtered, limit).await;
    let seed_key = match (&seed.title, &seed.artist) {
        (Some(t), Some(a)) => Some(text::song_key(t, a)),
        _ => None,
    };
    let clean = |items: Vec<SongItem>| -> Vec<SongItem> {
        items
            .into_iter()
            .filter(|s| {
                !is_excluded(&s.video_id, &extra_exclude)
                    && seed_key.as_deref() != Some(text::song_key(&s.title, &s.artists).as_str())
            })
            .collect()
    };
    (clean(hydrated.songs), clean(hydrated.video_backup), extra_exclude)
}

async fn web_radio_items(
    ctx: Ctx<'_>,
    seed: &SeedInfo,
    exclude: &mut HashSet<String>,
    before: &[String],
    limit: usize,
) -> (Vec<SongItem>, Vec<SongItem>) {
    let (songs, backup, extra) = web_radio_raw(ctx, seed, exclude, limit).await;
    for id in extra {
        exclude.insert(id);
    }
    let mut profile = profile::UserProfile::load(ctx.db);
    profile.index_song_recency(ctx.db);
    let seed_artist_norm = seed.artist.as_deref().map(text::primary_artist).unwrap_or_default();
    let graph = ranker::ArtistGraph::default();
    let rng_seed = session_rng_seed(seed);
    let rank_vec = |items: Vec<SongItem>, max_s: f64| {
        let scored: Vec<ranker::ScoredTrack> = items
            .into_iter()
            .enumerate()
            .map(|(i, s)| ranker::ScoredTrack::new(s, "youtube", ranker::rank_score(i, max_s)))
            .collect();
        ranker::rank_and_sample(
            scored,
            &seed_artist_norm,
            before,
            &graph,
            &profile,
            limit,
            rng_seed,
            ranker::default_temperature(),
        )
    };
    (rank_vec(songs, 0.78), rank_vec(backup, 0.58))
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
        assert_eq!(text::primary_artist_display("IVE, Jay Park"), "IVE");
        assert_eq!(text::primary_artist_display("Tame Impala & JENNIE"), "Tame Impala");
        assert_eq!(text::primary_artist_display("Orangestar (feat. 夏背)"), "Orangestar");
        assert_eq!(text::primary_artist_display("아이유"), "아이유");
    }

    #[test]
    fn rejects_leaked_podcast_episode_only_ytm_radio() {
        let mk = |id: &str, is_episode: bool| SongItem {
            video_id: id.into(),
            title: id.into(),
            is_episode,
            ..Default::default()
        };
        // Korea WEB_REMIX next(RDAMVMP3HiFyh_Ikk): seed ATV + 3 leaked podcast-episode covers.
        let leaked = vec![
            mk("P3HiFyh_Ikk", false),
            mk("k1d3E1zeVzI", true),
            mk("3g-ZzwsUf48", true),
            mk("gcCqclvIcn4", true),
        ];
        let stripped = strip_radio_episodes(leaked, Some("P3HiFyh_Ikk"));
        assert_eq!(stripped.len(), 1);
        assert_eq!(stripped[0].video_id, "P3HiFyh_Ikk");
        assert!(!has_radio_tracks(&stripped, Some("P3HiFyh_Ikk")));

        // Seed itself misclassified as podcast episode (e.g. Supernova MV in Korea).
        let mv_leaked = vec![mk("phuiiNCxRMg", true), mk("jWQx2f-CErU", true)];
        let mv_stripped = strip_radio_episodes(mv_leaked, Some("phuiiNCxRMg"));
        assert_eq!(mv_stripped.len(), 1);
        assert!(!has_radio_tracks(&mv_stripped, Some("phuiiNCxRMg")));

        // Normal radio keeps real songs while dropping stray podcast episodes.
        let mixed = vec![mk("seed", false), mk("ep1", true), mk("song2", false)];
        let kept = strip_radio_episodes(mixed, Some("seed"));
        let ids: Vec<&str> = kept.iter().map(|s| s.video_id.as_str()).collect();
        assert_eq!(ids, ["seed", "song2"]);
        assert!(has_radio_tracks(&kept, Some("seed")));

        // Seedless (artist/album) radio with only episodes is empty.
        let artist_leaked = vec![mk("ep1", true), mk("ep2", true)];
        let artist_kept = strip_radio_episodes(artist_leaked, None);
        assert!(artist_kept.is_empty());
        assert!(!has_radio_tracks(&artist_kept, None));
    }

    #[tokio::test]
    #[ignore]
    async fn live_radio_returns_proper_atv_songs_for_vocaloid_and_mv_seeds() {
        let dir = std::env::temp_dir().join(format!("limusic-recs-live-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db = crate::db::Db::open(&dir.join("db.sqlite")).unwrap();
        db.with_raw_conn(|c| super::super::cache::create(c).unwrap());
        let clients = innertube::Clients::bundled();
        let it = innertube::InnerTube::new(innertube::Session::default(), None).unwrap();
        let ctx = Ctx { it: &it, clients: &clients, db: &db };
        let cfg = RecsConfig::default();
        let remix = ctx.remix().unwrap();

        let cases = [
            ("Petals ATV", "P3HiFyh_Ikk", "Petals (feat. 夏背)", "Orangestar"),
            ("Petals MV", "WDeVDNg6lSE", "Petals (feat. Kase)", "Orangestar"),
            ("Supernova MV", "phuiiNCxRMg", "Supernova", "aespa"),
            ("One Voice MV", "5GUaMOpfmr8", "ただ声一つ - One Voice", "Rokudenashi"),
        ];

        for (label, vid, title, artist) in cases {
            let radio_id = format!("RDAMVM{vid}");
            let ytm = it.next(remix, Some(vid), Some(&radio_id)).await.unwrap();
            let filtered = strip_radio_episodes(ytm.items, Some(vid));
            assert!(
                !has_radio_tracks(&filtered, Some(vid)),
                "{label}: expected Korea WEB_REMIX to have no usable non-episode tracks, got {:?}",
                filtered.iter().map(|s| (&s.video_id, &s.title, s.is_episode)).collect::<Vec<_>>()
            );

            let mut seed = SeedInfo {
                video_id: Some(vid.to_owned()),
                playlist_id: radio_id,
                title: Some(title.to_owned()),
                artist: Some(artist.to_owned()),
                seed_song: None,
            };
            seed.absorb_song(filtered.into_iter().find(|i| i.video_id == vid));
            let mut exclude = HashSet::from([vid.to_owned()]);
            let before = [text::primary_artist(artist)];
            let items =
                run_sources(ctx, &cfg, &seed, &mut exclude, &before, false, RADIO_BATCH).await;
            let distinct_artists: HashSet<String> =
                items.iter().map(|s| text::primary_artist(&s.artists)).collect();
            let seed_norm = text::primary_artist(artist);
            let same_artist_count =
                items.iter().filter(|s| text::primary_artist(&s.artists) == seed_norm).count();
            eprintln!(
                "\n=== {label} ({vid}) -> {} proper songs ({} distinct artists, {} same-artist, source={:?}) ===",
                items.len(),
                distinct_artists.len(),
                same_artist_count,
                super::super::status().last_source,
            );
            for s in items.iter().take(12) {
                eprintln!(
                    "  [{}] {:?} — {:?} (album={:?}, video={}, ep={})",
                    s.video_id, s.title, s.artists, s.album, s.is_video, s.is_episode
                );
            }
            assert!(items.len() >= 5, "{label}: expected >= 5 proper songs, got {}", items.len());
            assert!(
                items.iter().all(|s| !s.is_video && !s.is_episode),
                "{label}: leaked a video or episode into radio!"
            );
            assert!(
                distinct_artists.len() >= 4,
                "{label}: expected >= 4 distinct artists, got {}",
                distinct_artists.len()
            );
            assert!(
                same_artist_count * 2 <= items.len(),
                "{label}: seed artist dominated queue ({same_artist_count}/{})",
                items.len()
            );
        }

        // Edge case: album explicit radio (`RDAMPLOLAK5uy_...`, `video_id = None`, `name` = album title).
        let (alb_items, _) = fallback_start_radio(
            ctx,
            &cfg,
            None,
            "RDAMPLOLAK5uy_lBL0QAOHMXbcwIkrFHey4zNb6okGnyhsU",
            Some("And So Henceforth,"),
            None,
            false,
        )
        .await
        .expect("album radio should succeed");
        eprintln!("\n=== Album radio (RDAMPLOLAK5uy_...) -> {} songs ===", alb_items.len());
        for s in alb_items.iter().take(5) {
            eprintln!(
                "  [{}] {:?} — {:?} (video={}, ep={})",
                s.video_id, s.title, s.artists, s.is_video, s.is_episode
            );
        }
        assert!(alb_items.len() >= 5);
        assert!(alb_items.iter().all(|s| !s.is_video && !s.is_episode));

        // Edge case: long radio autoplay continuation when pinned mix tracks are already played.
        let mut played: HashSet<String> = alb_items.iter().map(|s| s.video_id.clone()).collect();
        played.insert("P3HiFyh_Ikk".into());
        let last = alb_items.last().unwrap();
        let cont_seed = SeedInfo {
            video_id: Some(last.video_id.clone()),
            playlist_id: "RDAMVMP3HiFyh_Ikk".into(),
            title: Some(last.title.clone()),
            artist: Some(last.artists.clone()),
            seed_song: Some(last.clone()),
        };
        let cont = run_sources(
            ctx,
            &cfg,
            &cont_seed,
            &mut played,
            &[text::primary_artist(&last.artists)],
            false,
            20,
        )
        .await;
        eprintln!("\n=== Autoplay continuation on pinned radio -> {} fresh songs ===", cont.len());
        assert!(cont.len() >= 5);
        assert!(cont.iter().all(|s| !s.is_video && !s.is_episode));

        // Edge case: older OMV-only Vocaloid track (`wowaka - Rollin Girl`) never returns empty.
        let (omv_items, _) = fallback_start_radio(
            ctx,
            &cfg,
            Some("vnw8zURAxkU"),
            "RDAMVMvnw8zURAxkU",
            Some("Rollin Girl"),
            None,
            false,
        )
        .await
        .expect("OMV-only Vocaloid radio should not fail");
        eprintln!("\n=== OMV-only Vocaloid (wowaka) -> {} songs ===", omv_items.len());
        for s in omv_items.iter().take(5) {
            eprintln!(
                "  [{}] {:?} — {:?} (video={}, ep={})",
                s.video_id, s.title, s.artists, s.is_video, s.is_episode
            );
        }
        assert!(omv_items.len() >= 5);
        assert!(omv_items.iter().skip(1).all(|s| !s.is_episode));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
