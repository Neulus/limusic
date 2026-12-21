//! Browse fallbacks for restricted regions where YouTube Music strips content:
//! - [`artist`]: populates an artist page's missing Top Songs shelf from Deezer top tracks and the
//!   artist's own album/single releases (`MPRE…`, which still work in Korea).
//! - [`playlist`]: hydrates empty curated playlists (`RDCLAK…` / `VLRDCLAK…` and `RD…` mixes)
//!   through YouTube's plain `WEB` client (`web_playlist`) and bare `WEB_REMIX next(videoId)`.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use innertube::{ArtistPage, PlaylistPage, PlaylistSort, SongItem};
use tokio::sync::Mutex;

use super::{probe_restricted, resolve, restricted, sources, text, youtube, Ctx, Mode, RecsConfig};
use crate::state::AppState;

const ARTIST_TOP_SONGS: usize = 10;
const ARTIST_MAX_RELEASES: usize = 5;
const PLAYLIST_HYDRATE_LIMIT: usize = 50;
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_ARTIST_CACHE: usize = 64;
const MAX_PLAYLIST_CACHE: usize = 32;

struct Cached<T> {
    at: Instant,
    value: T,
}

type ViewKey = (String, bool, bool); // (id, hide_videos, wants_video)

static ARTIST_SONGS_CACHE: LazyLock<Mutex<HashMap<ViewKey, Cached<Vec<SongItem>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static PLAYLIST_CACHE: LazyLock<Mutex<HashMap<ViewKey, Cached<PlaylistPage>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// True when `id` (with or without a `VL` browse prefix) is a YouTube-curated / generated `RD…`
/// playlist (such as `RDCLAK…` editorial playlists or `RDEM…`/`RDAO…` mixes) that YouTube Music
/// empties in Premium-only regions.
pub(crate) fn is_curated_playlist_id(id: &str) -> bool {
    let raw = id.strip_prefix("VL").unwrap_or(id);
    raw.starts_with("RDCLAK")
        || raw.starts_with("RDEM")
        || raw.starts_with("RDAO")
        || raw.starts_with("RDAM")
}

/// Artist page (`commands::get_artist`): runs upstream's `artist()`, and when `top_songs` comes
/// back empty in a restricted region, builds a Top Songs shelf from Deezer top tracks + the
/// artist's own `MPRE…` releases.
pub async fn artist(state: &AppState, id: &str) -> Result<ArtistPage, String> {
    let remix = state.clients.get(innertube::METADATA_CLIENT).ok_or("metadata client missing")?;
    let mut page = state.it.artist(remix, id).await.map_err(|e| e.to_string())?;
    if !page.top_songs.is_empty() {
        return Ok(page);
    }

    let cfg = RecsConfig::load(&state.db);
    if cfg.mode == Mode::Off {
        return Ok(page);
    }

    let ctx = Ctx::of(state);
    if cfg.mode == Mode::Auto && !restricted() && !probe_restricted(ctx).await {
        return Ok(page);
    }

    let hide_videos = youtube::hide_videos(ctx.db);
    let wants_video = crate::state::wants_video(ctx.db);
    let cache_key = (page.channel_id.clone(), hide_videos, wants_video);
    {
        let guard = ARTIST_SONGS_CACHE.lock().await;
        if let Some(hit) = guard.get(&cache_key) {
            if hit.at.elapsed() < CACHE_TTL {
                page.top_songs = hit.value.clone();
                return Ok(page);
            }
        }
    }

    let songs = build_artist_top_songs(ctx, &page, hide_videos, wants_video).await;
    if !songs.is_empty() {
        let mut guard = ARTIST_SONGS_CACHE.lock().await;
        if guard.len() >= MAX_ARTIST_CACHE {
            guard.retain(|_, v| v.at.elapsed() < CACHE_TTL);
            if guard.len() >= MAX_ARTIST_CACHE {
                guard.clear();
            }
        }
        guard.insert(cache_key, Cached { at: Instant::now(), value: songs.clone() });
        page.top_songs = songs;
    }

    Ok(page)
}

/// Playlist page (`commands::get_playlist`): runs upstream's `playlist()`, and when a curated
/// `RDCLAK…` / `RD…` playlist comes back empty, hydrates it through YouTube's `WEB` client.
pub async fn playlist(
    state: &AppState,
    id: &str,
    sort: Option<(PlaylistSort, bool)>,
) -> Result<PlaylistPage, String> {
    let remix = state.clients.get(innertube::METADATA_CLIENT).ok_or("metadata client missing")?;
    let mut page = state.it.playlist(remix, id, sort).await.map_err(|e| e.to_string())?;
    if !page.items.is_empty() {
        return Ok(page);
    }

    let cfg = RecsConfig::load(&state.db);
    if cfg.mode == Mode::Off || !is_curated_playlist_id(id) {
        return Ok(page);
    }

    let ctx = Ctx::of(state);
    let Some(web) = ctx.web() else { return Ok(page) };

    let raw_id = id.strip_prefix("VL").unwrap_or(id).to_owned();
    let hide_videos = youtube::hide_videos(ctx.db);
    let wants_video = crate::state::wants_video(ctx.db);
    let cache_key = (raw_id, hide_videos, wants_video);
    {
        let guard = PLAYLIST_CACHE.lock().await;
        if let Some(hit) = guard.get(&cache_key) {
            if hit.at.elapsed() < CACHE_TTL {
                return Ok(merge_playlist_fallback(page, hit.value.clone(), ctx.korean()));
            }
        }
    }

    let Ok(web_pl) = youtube::limited(ctx.it.web_playlist(web, id)).await else {
        return Ok(page);
    };
    if web_pl.items.is_empty() {
        return Ok(page);
    }

    let items = youtube::hydrate_many(ctx, &web_pl.items, None, PLAYLIST_HYDRATE_LIMIT).await;
    if items.is_empty() {
        return Ok(page);
    }

    let fallback = PlaylistPage {
        title: web_pl.title,
        subtitle: web_pl.subtitle,
        thumbnail: web_pl.thumbnail.or_else(|| items.first().and_then(|s| s.thumbnail.clone())),
        description: web_pl.description,
        privacy: None,
        cover: None,
        items,
        continuation: None,
        owned: false,
        collaborative: false,
        contributor: false,
        sort_menu: None,
        suggestions: None,
        owner: None,
        owner_thumbnail: None,
    };

    {
        let mut guard = PLAYLIST_CACHE.lock().await;
        if guard.len() >= MAX_PLAYLIST_CACHE {
            guard.retain(|_, v| v.at.elapsed() < CACHE_TTL);
            if guard.len() >= MAX_PLAYLIST_CACHE {
                guard.clear();
            }
        }
        guard.insert(cache_key, Cached { at: Instant::now(), value: fallback.clone() });
    }

    page = merge_playlist_fallback(page, fallback, ctx.korean());
    Ok(page)
}

fn merge_playlist_fallback(
    mut page: PlaylistPage,
    fallback: PlaylistPage,
    korean: bool,
) -> PlaylistPage {
    if page.title.is_none() {
        page.title = fallback.title;
    }
    if page.description.is_none() {
        page.description = fallback.description;
    }
    if page.thumbnail.is_none() {
        page.thumbnail = fallback.thumbnail;
    }
    page.items = fallback.items;
    page.continuation = None;
    if page.subtitle.is_none() {
        page.subtitle =
            fallback.subtitle.or_else(|| Some(format_song_count(page.items.len(), korean)));
    }
    page
}

fn format_song_count(n: usize, korean: bool) -> String {
    if korean {
        format!("{n}곡")
    } else if n == 1 {
        "1 song".into()
    } else {
        format!("{n} songs")
    }
}

async fn build_artist_top_songs(
    ctx: Ctx<'_>,
    page: &ArtistPage,
    hide_videos: bool,
    wants_video: bool,
) -> Vec<SongItem> {
    let artist_name = page.name.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let release_ids = collect_artist_releases(page, ARTIST_MAX_RELEASES);

    let album_fut = async {
        let Some(remix) = ctx.remix() else { return Vec::new() };
        let tasks = release_ids
            .iter()
            .map(|aid| async move { youtube::limited(ctx.it.album(remix, aid)).await.ok() });
        let mut per_release: Vec<Vec<SongItem>> = Vec::new();
        for album in join_all(tasks).await.into_iter().flatten() {
            let mut tracks = Vec::new();
            for mut s in album.items {
                if s.is_episode {
                    continue;
                }
                if s.album.is_none() {
                    s.album = album.title.clone();
                }
                if s.thumbnail.is_none() {
                    s.thumbnail = album.thumbnail.clone();
                }
                if s.artists.trim().is_empty() {
                    if let Some(name) = artist_name {
                        s.artists = name.to_owned();
                    }
                }
                crate::state::prefer_version(&mut s, wants_video);
                if hide_videos && s.is_video {
                    continue;
                }
                tracks.push(s);
            }
            if !tracks.is_empty() {
                per_release.push(tracks);
            }
        }
        per_release
    };

    let deezer_fut = async {
        match artist_name {
            Some(name) => sources::deezer::artist_top_tracks(ctx.db, name, ARTIST_TOP_SONGS).await,
            None => Vec::new(),
        }
    };

    let (releases, deezer_top) = tokio::join!(album_fut, deezer_fut);

    let mut out: Vec<SongItem> = Vec::with_capacity(ARTIST_TOP_SONGS);
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    let push_song = |song: SongItem,
                     out: &mut Vec<SongItem>,
                     seen_ids: &mut HashSet<String>,
                     seen_keys: &mut HashSet<String>| {
        if out.len() >= ARTIST_TOP_SONGS {
            return;
        }
        if song.is_episode || (hide_videos && song.is_video) {
            return;
        }
        if !seen_ids.insert(song.video_id.clone()) {
            return;
        }
        let key = text::song_key(&song.title, &song.artists);
        if !seen_keys.insert(key) {
            return;
        }
        out.push(song);
    };

    // 1. Deezer popularity ranking: match against already-fetched releases first (free & exact),
    //    then resolve any remaining top tracks via `resolve_many` filtered to this artist.
    let flat_release_tracks: Vec<&SongItem> = releases.iter().flat_map(|r| r.iter()).collect();
    let mut to_resolve: Vec<sources::Candidate> = Vec::new();
    for cand in deezer_top {
        let want = text::norm(&text::strip_brackets(&cand.title));
        if let Some(hit) = flat_release_tracks.iter().find(|s| {
            let have = text::norm(&text::strip_brackets(&s.title));
            !want.is_empty() && (have == want || strsim::sorensen_dice(&have, &want) >= 0.85)
        }) {
            push_song((*hit).clone(), &mut out, &mut seen_ids, &mut seen_keys);
        } else if to_resolve.len() < 6 {
            to_resolve.push(cand);
        }
    }

    if out.len() < ARTIST_TOP_SONGS && !to_resolve.is_empty() {
        let want_more = ARTIST_TOP_SONGS - out.len();
        let resolved = resolve::resolve_many(ctx, &to_resolve, want_more).await;
        for song in resolved {
            if matches_artist(&song, &page.channel_id, artist_name) {
                push_song(song, &mut out, &mut seen_ids, &mut seen_keys);
            }
        }
    }

    // 2. Fill remaining slots from the artist's own albums/singles: prefer play-count-ranked tracks
    //    when YouTube supplied counts, otherwise interleave across releases so title tracks lead.
    if out.len() < ARTIST_TOP_SONGS && !releases.is_empty() {
        for song in rank_release_tracks(&releases) {
            if out.len() >= ARTIST_TOP_SONGS {
                break;
            }
            push_song(song, &mut out, &mut seen_ids, &mut seen_keys);
        }
    }

    // 3. Last resort when the channel has no album shelves and no Deezer match: YouTube WEB search
    //    scoped to the artist's own / official / Topic uploads.
    if out.is_empty() {
        if let (Some(web), Some(name)) = (ctx.web(), artist_name) {
            if let Ok(videos) = youtube::limited(ctx.it.web_search_videos(web, name)).await {
                let matching: Vec<_> = videos
                    .into_iter()
                    .filter(|v| {
                        v.channel_id.as_deref() == Some(page.channel_id.as_str())
                            || v.artist_channel
                            || v.topic
                    })
                    .collect();
                let hydrated =
                    youtube::hydrate_radio_videos(ctx, &matching, ARTIST_TOP_SONGS).await;
                for song in hydrated.songs.into_iter().chain(hydrated.video_backup) {
                    if matches_artist(&song, &page.channel_id, artist_name) {
                        push_song(song, &mut out, &mut seen_ids, &mut seen_keys);
                    }
                }
            }
        }
    }

    out
}

/// Collect up to `limit` unique `MPRE…` release IDs from an artist page's carousels, putting
/// Singles/EPs and Albums ahead of other shelves so signature tracks come first.
fn collect_artist_releases(page: &ArtistPage, limit: usize) -> Vec<String> {
    let mut preferred = Vec::new();
    let mut other = Vec::new();
    let mut seen = HashSet::new();

    for sec in &page.sections {
        let lower = sec.title.to_lowercase();
        let is_primary = lower.contains("single")
            || lower.contains("album")
            || lower.contains("싱글")
            || lower.contains("앨범");
        for item in &sec.items {
            if item.kind == "album" && item.id.starts_with("MPRE") && seen.insert(item.id.clone()) {
                if is_primary {
                    preferred.push(item.id.clone());
                } else {
                    other.push(item.id.clone());
                }
            }
        }
    }

    preferred.into_iter().chain(other).take(limit).collect()
}

/// Order tracks from an artist's fetched releases: tracks with YouTube play counts come first
/// (highest count first), followed by round-robin interleaving across releases so lead tracks from
/// multiple singles/albums surface instead of a single album's entire tracklist.
fn rank_release_tracks(releases: &[Vec<SongItem>]) -> Vec<SongItem> {
    let mut with_counts: Vec<(u64, SongItem)> = Vec::new();
    let mut interleaved: Vec<SongItem> = Vec::new();

    let max_len = releases.iter().map(Vec::len).max().unwrap_or(0);
    for idx in 0..max_len {
        for rel in releases {
            if let Some(song) = rel.get(idx) {
                if let Some(n) = song.play_count.as_deref().and_then(parse_play_count) {
                    with_counts.push((n, song.clone()));
                } else {
                    interleaved.push(song.clone());
                }
            }
        }
    }

    with_counts.sort_by(|a, b| b.0.cmp(&a.0));
    with_counts.into_iter().map(|(_, s)| s).chain(interleaved).collect()
}

/// Parse YouTube's compact play-count string (`"42M plays"`, `"1.2B plays"`, `"850K"`, `"12,345"`).
fn parse_play_count(raw: &str) -> Option<u64> {
    let token =
        raw.split_whitespace().find(|w| w.chars().any(|c| c.is_ascii_digit()))?.replace(',', "");
    let (num_str, mult) = if let Some(n) = token.strip_suffix(['B', 'b']) {
        (n, 1_000_000_000.0)
    } else if let Some(n) = token.strip_suffix(['M', 'm']) {
        (n, 1_000_000.0)
    } else if let Some(n) = token.strip_suffix(['K', 'k']) {
        (n, 1_000.0)
    } else {
        (token.as_str(), 1.0)
    };
    let val: f64 = num_str.parse().ok()?;
    (val.is_finite() && val > 0.0).then_some((val * mult) as u64)
}

/// True when `song` is credited to the artist identified by `channel_id` / `artist_name`.
fn matches_artist(song: &SongItem, channel_id: &str, artist_name: Option<&str>) -> bool {
    if !channel_id.is_empty() {
        if song.artist_id.as_deref() == Some(channel_id) {
            return true;
        }
        if song.artist_runs.iter().any(|r| r.id.as_deref() == Some(channel_id)) {
            return true;
        }
    }
    let Some(want) = artist_name.map(text::norm).filter(|s| !s.is_empty()) else {
        return false;
    };
    if text::primary_artist(&song.artists) == want {
        return true;
    }
    if song.artist_runs.iter().any(|r| {
        let n = text::norm(&r.text);
        !n.is_empty() && (n == want || strsim::jaro_winkler(&n, &want) >= 0.88)
    }) {
        return true;
    }
    let whole = text::norm(&song.artists);
    !whole.is_empty() && (whole == want || strsim::jaro_winkler(&whole, &want) >= 0.88)
}

#[cfg(test)]
mod tests {
    use super::*;
    use innertube::models::metadata::ArtistRun;
    use innertube::{ArtistCarousel, BrowseItem};

    fn song(id: &str, title: &str, artists: &str, play_count: Option<&str>) -> SongItem {
        SongItem {
            video_id: id.into(),
            title: title.into(),
            artists: artists.into(),
            play_count: play_count.map(str::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn recognizes_curated_rd_playlists_only() {
        assert!(is_curated_playlist_id("RDCLAK5uy_l7wbVbkC-dG5fyEQQsBfjm_z3dLAhYyvo"));
        assert!(is_curated_playlist_id("VLRDCLAK5uy_l7wbVbkC-dG5fyEQQsBfjm_z3dLAhYyvo"));
        assert!(is_curated_playlist_id("VLRDEMabc123"));
        assert!(is_curated_playlist_id("RDAOabc123"));
        assert!(!is_curated_playlist_id("VLPL4fGSI1pDJn6jXS_Tv_N9B8Z0HTRVJE0m"));
        assert!(!is_curated_playlist_id("PL4fGSI1pDJn6jXS_Tv_N9B8Z0HTRVJE0m"));
        assert!(!is_curated_playlist_id("LM"));
    }

    #[test]
    fn parses_play_counts_and_ranks_release_tracks() {
        assert_eq!(parse_play_count("42M plays"), Some(42_000_000));
        assert_eq!(parse_play_count("1.5B plays"), Some(1_500_000_000));
        assert_eq!(parse_play_count("850K"), Some(850_000));
        assert_eq!(parse_play_count("12,345 plays"), Some(12_345));
        assert_eq!(parse_play_count("no plays"), None);

        let releases = vec![
            vec![
                song("a1", "Lead A", "aespa", None),
                song("a2", "Hit A", "aespa", Some("120M plays")),
            ],
            vec![
                song("b1", "Lead B", "aespa", None),
                song("b2", "Bigger B", "aespa", Some("250M plays")),
            ],
        ];
        let ranked: Vec<String> =
            rank_release_tracks(&releases).into_iter().map(|s| s.video_id).collect();
        assert_eq!(ranked, ["b2", "a2", "a1", "b1"]);
    }

    #[test]
    fn matches_artist_by_channel_id_or_name() {
        let mut s = song("v1", "Supernova", "aespa", None);
        s.artist_id = Some("UC123".into());
        assert!(matches_artist(&s, "UC123", Some("Other Name")));
        assert!(matches_artist(&s, "UC999", Some("aespa")));
        assert!(!matches_artist(&s, "UC999", Some("NewJeans")));

        let mut collab = song("v2", "Collab", "Artist A & aespa", None);
        collab.artist_runs = vec![
            ArtistRun { text: "Artist A".into(), id: Some("UC1".into()) },
            ArtistRun { text: "aespa".into(), id: Some("UC123".into()) },
        ];
        assert!(matches_artist(&collab, "UC123", Some("aespa")));
    }

    #[test]
    fn collects_primary_releases_before_other_shelves() {
        let card = |id: &str| BrowseItem {
            kind: "album",
            id: id.into(),
            title: id.into(),
            subtitle: None,
            thumbnail: None,
            duration: None,
            album_id: None,
            artist_runs: Vec::new(),
            play_count: None,
            is_video: false,
            is_upload: false,
            explicit: false,
            avatar: None,
        };
        let page = ArtistPage {
            name: Some("aespa".into()),
            thumbnail: None,
            avatar: None,
            description: None,
            subscribers: None,
            monthly_listeners: None,
            views: None,
            channel_id: "UC123".into(),
            subscribed: false,
            radio_playlist_id: None,
            top_songs: Vec::new(),
            top_songs_id: None,
            sections: vec![
                ArtistCarousel {
                    title: "Featured on".into(),
                    items: vec![card("MPRE_other")],
                    more_browse_id: None,
                    more_params: None,
                },
                ArtistCarousel {
                    title: "Albums".into(),
                    items: vec![card("MPRE_alb1"), card("MPRE_alb2")],
                    more_browse_id: None,
                    more_params: None,
                },
            ],
        };
        assert_eq!(collect_artist_releases(&page, 5), ["MPRE_alb1", "MPRE_alb2", "MPRE_other"]);
    }

    #[test]
    fn merge_playlist_fallback_preserves_existing_header_fields() {
        let ytm = PlaylistPage {
            title: Some("K-HITLIST".into()),
            subtitle: None,
            thumbnail: Some("https://ytm/cover.jpg".into()),
            description: Some("YTM blurb".into()),
            privacy: None,
            cover: None,
            items: Vec::new(),
            continuation: Some("stale_token".into()),
            owned: false,
            collaborative: false,
            contributor: false,
            sort_menu: None,
            suggestions: None,
            owner: None,
            owner_thumbnail: None,
        };
        let web = PlaylistPage {
            title: Some("Fallback Title".into()),
            subtitle: Some("YouTube Music".into()),
            thumbnail: Some("https://web/cover.jpg".into()),
            description: Some("Web blurb".into()),
            privacy: None,
            cover: None,
            items: vec![song("v1", "Supernova", "aespa", None)],
            continuation: None,
            owned: false,
            collaborative: false,
            contributor: false,
            sort_menu: None,
            suggestions: None,
            owner: None,
            owner_thumbnail: None,
        };
        let merged = merge_playlist_fallback(ytm, web, false);
        assert_eq!(merged.title.as_deref(), Some("K-HITLIST"));
        assert_eq!(merged.thumbnail.as_deref(), Some("https://ytm/cover.jpg"));
        assert_eq!(merged.description.as_deref(), Some("YTM blurb"));
        assert_eq!(merged.subtitle.as_deref(), Some("YouTube Music"));
        assert_eq!(merged.items.len(), 1);
        assert_eq!(merged.continuation, None);
    }
}
