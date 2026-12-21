//! Discover home fallback (`commands::get_home`) for regions where `FEmusic_home` answers with
//! `MUSIC_UNAVAILABLE` ("Premium members only"):
//! - **Listen again** (`listen_again`): top/recent songs from local play history
//! - **Quick picks** (`quick_picks`): songs from artists similar to your top artists (or charts)
//! - **Recommended artists & albums** (`albums_for_you`): related artists/albums on YouTube Music
//! - **Charts & regional playlists**: `PL…` playlists and hydrated video shelves from YouTube's
//!   Music channel (`web_music_channel`) for the visitor's country (`KR`)

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use innertube::{blocklist, BrowseItem, HomePage, Section, SongItem, WebLockup, WebShelf};
use tokio::sync::Mutex;

use super::{resolve, set_last_source, sources, text, youtube, Ctx, Mode, RecsConfig, SHARED};
use crate::db::{now_secs, Db};
use crate::state::AppState;

const HOME_TTL: Duration = Duration::from_secs(5 * 60);

struct CachedHome {
    at: Instant,
    korean: bool,
    history_bucket: usize,
    page: HomePage,
}

static HOME_CACHE: LazyLock<Mutex<Option<CachedHome>>> = LazyLock::new(|| Mutex::new(None));

fn fallback_enabled(db: &Db) -> bool {
    let cfg = RecsConfig::load(db);
    cfg.mode != Mode::Off && cfg.home_fallback
}

pub async fn home(state: &AppState, params: Option<&str>) -> Result<HomePage, String> {
    let remix = state.clients.get(innertube::METADATA_CLIENT).ok_or("metadata client missing")?;
    let page = state.it.home(remix, params).await.map_err(|e| e.to_string())?;
    if !page.sections.is_empty() || params.is_some() || !fallback_enabled(&state.db) {
        return Ok(page);
    }

    SHARED.probed.store(true, Ordering::Relaxed);
    SHARED.restricted.store(true, Ordering::Relaxed);

    let ctx = Ctx::of(state);
    let ko = ctx.korean();
    let now = now_secs();
    let listened = ctx.db.listened_songs(0, now);
    let bucket = listened.len() / 3;

    {
        let guard = HOME_CACHE.lock().await;
        if let Some(c) = guard.as_ref() {
            if c.at.elapsed() < HOME_TTL && c.korean == ko && c.history_bucket == bucket {
                return Ok(c.page.clone());
            }
        }
    }

    let top_artists = crate::stats::top_artists(listened, 4);
    let seed_names: Vec<String> = top_artists.into_iter().map(|a| a.name).collect();

    let (listen_again, (quick_picks, related), channel_sections) = tokio::join!(
        build_listen_again(ctx, now, ko),
        build_discovery(ctx, &seed_names, ko),
        build_music_channel(ctx, ko),
    );

    let mut sections = Vec::new();
    if let Some(s) = quick_picks {
        sections.push(s);
    }
    if let Some(s) = listen_again {
        sections.push(s);
    }
    sections.extend(related);
    sections.extend(channel_sections);

    let blocked = crate::blocked::block_list(ctx.db);
    let hide_videos = youtube::hide_videos(ctx.db);
    for sec in &mut sections {
        blocklist::retain_cards(&mut sec.items, &blocked);
        if hide_videos {
            sec.items.retain(|c| !c.is_video);
        }
    }
    sections.retain(|s| !s.items.is_empty());

    let built = HomePage { chips: Vec::new(), sections, continuation: None };
    if !built.sections.is_empty() {
        *HOME_CACHE.lock().await = Some(CachedHome {
            at: Instant::now(),
            korean: ko,
            history_bucket: bucket,
            page: built.clone(),
        });
    }
    Ok(built)
}

async fn build_listen_again(ctx: Ctx<'_>, now: i64, ko: bool) -> Option<Section> {
    let rows = ctx.db.top_plays(now - 60 * 24 * 3600, 14);
    let items: Vec<BrowseItem> = rows
        .into_iter()
        .filter_map(|(json, _)| serde_json::from_str::<SongItem>(&json).ok())
        .map(|s| youtube::song_to_card(&clean_history_song(s)))
        .collect();
    (!items.is_empty()).then(|| Section {
        title: if ko { "다시 듣기".into() } else { "Listen again".into() },
        kind: Some("listen_again"),
        items,
        more_browse_id: None,
        more_params: None,
        strapline: None,
        seed: None,
        seed_round: false,
    })
}

async fn build_discovery(
    ctx: Ctx<'_>,
    seed_artists: &[String],
    ko: bool,
) -> (Option<Section>, Vec<Section>) {
    let mut track_cands = Vec::new();
    let mut rel_names = Vec::new();
    let mut seen_rel = HashSet::new();
    for s in seed_artists {
        seen_rel.insert(text::norm(s));
    }

    if !seed_artists.is_empty() {
        let tasks = seed_artists.iter().take(3).map(|artist| async move {
            let (radio, rel) = tokio::join!(
                sources::deezer::artist_radio(ctx.db, artist, 8),
                sources::deezer::related_artists(ctx.db, artist, 4),
            );
            (radio, rel)
        });
        for (radio, rel) in join_all(tasks).await {
            track_cands.extend(radio);
            for (name, _) in rel {
                if seen_rel.insert(text::norm(&name)) {
                    rel_names.push(name);
                }
            }
        }
        if rel_names.is_empty() && sources::lastfm::available() {
            for artist in seed_artists.iter().take(2) {
                for name in sources::lastfm::similar_artists(artist, 4).await {
                    if seen_rel.insert(text::norm(&name)) {
                        rel_names.push(name);
                    }
                }
            }
        }
    }

    if track_cands.is_empty() {
        track_cands = sources::deezer::chart_tracks(16).await;
    }

    let (resolved, (artists, albums)) = tokio::join!(
        resolve::resolve_many(ctx, &track_cands, 16),
        lookup_related_cards(ctx, &rel_names),
    );

    if !resolved.is_empty() {
        set_last_source("deezer");
    }
    let spread = text::spread_artists(resolved, &[], 1);
    let quick_picks = (!spread.is_empty()).then(|| Section {
        title: if ko { "빠른 선곡".into() } else { "Quick picks".into() },
        kind: Some("quick_picks"),
        items: spread.iter().map(youtube::song_to_card).collect(),
        more_browse_id: None,
        more_params: None,
        strapline: None,
        seed: None,
        seed_round: false,
    });

    let mut extras = Vec::new();
    if !albums.is_empty() {
        extras.push(Section {
            title: if ko { "맞춤 앨범".into() } else { "Albums for you".into() },
            kind: Some("albums_for_you"),
            items: albums,
            more_browse_id: None,
            more_params: None,
            strapline: None,
            seed: None,
            seed_round: false,
        });
    }
    if !artists.is_empty() {
        extras.push(Section {
            title: if ko { "추천 아티스트".into() } else { "Recommended artists".into() },
            kind: None,
            items: artists,
            more_browse_id: None,
            more_params: None,
            strapline: None,
            seed: None,
            seed_round: false,
        });
    }
    (quick_picks, extras)
}

async fn lookup_related_cards(
    ctx: Ctx<'_>,
    names: &[String],
) -> (Vec<BrowseItem>, Vec<BrowseItem>) {
    let Some(remix) = ctx.remix() else { return (Vec::new(), Vec::new()) };
    let lookups = names.iter().take(6).map(|name| async move {
        youtube::limited(ctx.it.search_all(remix, name, false)).await.ok().map(|r| (name, r))
    });
    let mut artists = Vec::new();
    let mut albums = Vec::new();
    let mut seen_artists = HashSet::new();
    let mut seen_albums = HashSet::new();

    for (want, res) in join_all(lookups).await.into_iter().flatten() {
        let want_norm = text::norm(want);
        let artist_card = res.top.into_iter().chain(res.artists).find(|c| {
            c.kind == "artist" && strsim::jaro_winkler(&text::norm(&c.title), &want_norm) >= 0.85
        });
        if let Some(a) = artist_card {
            if seen_artists.insert(a.id.clone()) {
                artists.push(a);
            }
        }
        for alb in res.albums.into_iter().take(2) {
            if alb.kind == "album"
                && alb.id.starts_with("MPRE")
                && seen_albums.insert(alb.id.clone())
            {
                albums.push(alb);
            }
        }
    }
    (artists, albums)
}

async fn build_music_channel(ctx: Ctx<'_>, ko: bool) -> Vec<Section> {
    let Some(web) = ctx.web() else { return Vec::new() };
    let gl = youtube::country(ctx);
    let Ok(shelves) = youtube::limited(ctx.it.web_music_channel(web, &gl)).await else {
        return Vec::new();
    };
    convert_channel_shelves(ctx, shelves, ko).await
}

async fn convert_channel_shelves(ctx: Ctx<'_>, shelves: Vec<WebShelf>, ko: bool) -> Vec<Section> {
    let mut out = Vec::new();
    for shelf in shelves {
        let mut playlists = Vec::new();
        let mut videos = Vec::new();
        for item in shelf.items {
            match item.kind {
                "playlist" | "station" if is_playable_playlist(&item.id) => {
                    playlists.push(playlist_lockup_to_card(item));
                }
                "video" => videos.push(item),
                _ => {}
            }
        }
        if !playlists.is_empty() {
            let title = if shelf.title.eq_ignore_ascii_case("Top Charts") && ko {
                "인기 차트".into()
            } else {
                shelf.title.clone()
            };
            out.push(Section {
                title,
                kind: None,
                items: playlists,
                more_browse_id: None,
                more_params: None,
                strapline: None,
                seed: None,
                seed_round: false,
            });
        } else if !videos.is_empty() {
            let hydrated = join_all(videos.into_iter().take(10).map(|v| async move {
                youtube::hydrate_id(ctx, &v.id)
                    .await
                    .map(|s| youtube::song_to_card(&s))
                    .or_else(|| Some(video_lockup_to_card(v)))
            }))
            .await;
            let items: Vec<BrowseItem> = hydrated.into_iter().flatten().collect();
            if !items.is_empty() {
                out.push(Section {
                    title: shelf.title,
                    kind: None,
                    items,
                    more_browse_id: None,
                    more_params: None,
                    strapline: None,
                    seed: None,
                    seed_round: false,
                });
            }
        }
    }
    out
}

pub(crate) fn is_playable_playlist(id: &str) -> bool {
    let raw = id.strip_prefix("VL").unwrap_or(id);
    raw.starts_with("PL") || raw.starts_with("OLAK5uy_") || raw.starts_with("RDCLAK")
}

pub(crate) fn playlist_lockup_to_card(l: WebLockup) -> BrowseItem {
    let id = if l.id.starts_with("VL") { l.id } else { format!("VL{}", l.id) };
    BrowseItem {
        kind: "playlist",
        id,
        title: l.title,
        subtitle: l.subtitle,
        thumbnail: l.thumbnail,
        duration: None,
        album_id: None,
        artist_runs: Vec::new(),
        play_count: None,
        is_video: false,
        is_upload: false,
        explicit: false,
        avatar: None,
    }
}

fn video_lockup_to_card(l: WebLockup) -> BrowseItem {
    BrowseItem {
        kind: "song",
        id: l.id,
        title: l.title,
        subtitle: l.subtitle,
        thumbnail: l.thumbnail,
        duration: None,
        album_id: None,
        artist_runs: Vec::new(),
        play_count: None,
        is_video: true,
        is_upload: false,
        explicit: false,
        avatar: None,
    }
}

fn clean_history_song(s: SongItem) -> SongItem {
    SongItem {
        queued: false,
        queued_end: false,
        queued_from: None,
        queued_by: None,
        autoplay: false,
        set_video_id: None,
        added_by: None,
        added_by_avatars: Vec::new(),
        added_at: None,
        ..s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_pl_and_curated_rdclak_and_prefixes_vl_on_playlists() {
        assert!(is_playable_playlist("PL4fGSI1pDJn6jXS_Tv_N9B8Z0HTRVJE0m"));
        assert!(is_playable_playlist("VLPL4fGSI1pDJn6jXS_Tv_N9B8Z0HTRVJE0m"));
        assert!(is_playable_playlist("RDCLAK5uy_kmPRjHDECIcuVwnKsx2Ng7fyNgFKWNJFs"));
        assert!(!is_playable_playlist("RDAMVMphuiiNCxRMg"));

        let card = playlist_lockup_to_card(WebLockup {
            id: "PL4fGSI1pDJn6jXS_Tv_N9B8Z0HTRVJE0m".into(),
            kind: "playlist",
            title: "Top 100 Songs South Korea".into(),
            subtitle: Some("YouTube Music".into()),
            thumbnail: Some("https://img/kr.jpg".into()),
        });
        assert_eq!(card.kind, "playlist");
        assert_eq!(card.id, "VLPL4fGSI1pDJn6jXS_Tv_N9B8Z0HTRVJE0m");
    }
}
