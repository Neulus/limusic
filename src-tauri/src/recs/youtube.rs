//! YouTube helpers for the fallback engine: concurrency cap, bare-`next` track hydration,
//! `WebVideo` conversion, card projection, and visitor country lookup.

use std::collections::HashSet;
use std::future::Future;
use std::sync::LazyLock;

use futures_util::StreamExt;
use innertube::models::metadata::ArtistRun;
use innertube::{BrowseItem, SongItem, WebVideo};
use tokio::sync::Semaphore;

use super::{cache, text, Ctx};

/// Max in-flight fallback requests against InnerTube at once, so hydrating a mix or resolving a
/// batch of third-party tracks never bursts 25 calls simultaneously.
const CONCURRENCY: usize = 6;

/// Longest `WebVideo` treated as an ordinary song when hydrating mixes or video fallbacks.
const MAX_VIDEO_SONG_SECS: u64 = 15 * 60;

static SEM: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(CONCURRENCY));

pub async fn limited<F: Future>(fut: F) -> F::Output {
    let _permit = SEM.acquire().await.ok();
    fut.await
}

pub fn hide_videos(db: &crate::db::Db) -> bool {
    db.get_setting("hide_videos").as_deref() == Some("true")
}

/// Session country (`KR`, `US`, …) read off `visitorData`, falling back to UI locale.
pub fn country(ctx: Ctx<'_>) -> String {
    ctx.it.visitor_data().and_then(|vd| innertube::visitor_country(&vd)).unwrap_or_else(|| {
        if ctx.korean() {
            "KR".into()
        } else {
            "US".into()
        }
    })
}

/// Clean `SongItem` for `video_id` via a bare WEB_REMIX `next(videoId)`, cached in `recs_song`.
pub async fn hydrate_id(ctx: Ctx<'_>, video_id: &str) -> Option<SongItem> {
    if video_id.is_empty() {
        return None;
    }
    if let Some(mut cached) = cache::song(ctx.db, video_id) {
        crate::state::prefer_version(&mut cached, crate::state::wants_video(ctx.db));
        return Some(cached);
    }
    let remix = ctx.remix()?;
    let next = limited(ctx.it.next(remix, Some(video_id), None)).await.ok()?;
    let mut song = next
        .items
        .into_iter()
        .find(|i| i.video_id == video_id || i.counterpart.as_deref() == Some(video_id))?;
    // Store the canonical row, then apply the user's current song/video preference on read.
    cache::store_song(ctx.db, &song);
    crate::state::prefer_version(&mut song, crate::state::wants_video(ctx.db));
    Some(song)
}

/// Fallback `SongItem` built straight from a `WEB` row when bare `next` cannot read it.
pub fn fallback_song(v: &WebVideo) -> SongItem {
    let artist = if v.topic {
        v.channel.trim_end_matches(" - Topic").trim().to_owned()
    } else {
        v.channel.trim().to_owned()
    };
    let artist_runs = if artist.is_empty() {
        Vec::new()
    } else {
        vec![ArtistRun { text: artist.clone(), id: v.channel_id.clone() }]
    };
    SongItem {
        video_id: v.video_id.clone(),
        title: v.title.clone(),
        artists: artist,
        artist_id: v.channel_id.clone(),
        artist_runs,
        duration: v.duration.clone(),
        thumbnail: v.thumbnail.clone(),
        is_video: !v.topic,
        ..Default::default()
    }
}

/// Hydrate one `WebVideo` into a clean `SongItem`, skipping live broadcasts and long mixes.
pub async fn hydrate_video(ctx: Ctx<'_>, v: &WebVideo) -> Option<SongItem> {
    let secs = v.duration_secs()?;
    if secs == 0 || secs > MAX_VIDEO_SONG_SECS {
        return None;
    }
    hydrate_id(ctx, &v.video_id).await.or_else(|| Some(fallback_song(v)))
}

/// Hydrate up to `limit` `WebVideo` rows in order, dropping duplicates, hidden videos, and
/// blocked artists (except `keep_id` when set).
pub async fn hydrate_many(
    ctx: Ctx<'_>,
    videos: &[WebVideo],
    keep_id: Option<&str>,
    limit: usize,
) -> Vec<SongItem> {
    let keep = keep_id.map(str::to_owned);
    let candidates: Vec<WebVideo> = videos
        .iter()
        .filter(|v| {
            Some(v.video_id.as_str()) == keep_id
                || v.duration_secs().is_some_and(|s| s > 0 && s <= MAX_VIDEO_SONG_SECS)
        })
        .take(limit.saturating_add(8))
        .cloned()
        .collect();
    let hydrated: Vec<Option<SongItem>> = futures_util::stream::iter(candidates)
        .map(|v| {
            let is_keep = keep.as_deref() == Some(v.video_id.as_str());
            async move {
                if is_keep {
                    hydrate_id(ctx, &v.video_id).await.or_else(|| Some(fallback_song(&v)))
                } else {
                    hydrate_video(ctx, &v).await
                }
            }
        })
        .buffered(CONCURRENCY)
        .collect()
        .await;

    let hide = hide_videos(ctx.db);
    let blocked = crate::blocked::block_list(ctx.db);
    let mut seen_ids = HashSet::new();
    let mut seen_keys = HashSet::new();
    let mut out = Vec::with_capacity(limit);

    for song in hydrated.into_iter().flatten() {
        let is_keep = Some(song.video_id.as_str()) == keep_id;
        if !is_keep {
            if hide && song.is_video {
                continue;
            }
            if blocked.blocks_song(&song) {
                continue;
            }
        }
        if !seen_ids.insert(song.video_id.clone()) {
            continue;
        }
        let key = text::song_key(&song.title, &song.artists);
        if !is_keep && !seen_keys.insert(key) {
            continue;
        }
        if is_keep {
            seen_keys.insert(text::song_key(&song.title, &song.artists));
        }
        out.push(song);
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// Project a `SongItem` onto the `BrowseItem` card shape used by `search_all` and `HomePage`.
pub fn song_to_card(s: &SongItem) -> BrowseItem {
    let artist_runs = if !s.artist_runs.is_empty() {
        s.artist_runs.clone()
    } else if let Some(id) = &s.artist_id {
        vec![ArtistRun { text: s.artists.clone(), id: Some(id.clone()) }]
    } else {
        Vec::new()
    };
    BrowseItem {
        kind: "song",
        id: s.video_id.clone(),
        title: s.title.clone(),
        subtitle: (!s.artists.is_empty()).then(|| s.artists.clone()),
        thumbnail: s.thumbnail.clone(),
        duration: s.duration.clone(),
        album_id: s.album_id.clone(),
        artist_runs,
        play_count: s.play_count.clone(),
        is_video: s.is_video,
        is_upload: s.is_upload,
        explicit: s.explicit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_song_strips_topic_suffix() {
        let topic = WebVideo {
            video_id: "v1".into(),
            title: "Supernova".into(),
            channel: "aespa - Topic".into(),
            channel_id: Some("UC1".into()),
            duration: Some("2:59".into()),
            thumbnail: Some("https://img/1.jpg".into()),
            artist_channel: false,
            topic: true,
        };
        let s = fallback_song(&topic);
        assert_eq!(s.artists, "aespa");
        assert!(!s.is_video);
        assert_eq!(s.artist_id.as_deref(), Some("UC1"));

        let mv = WebVideo { topic: false, channel: "SMTOWN".into(), ..topic };
        let s_mv = fallback_song(&mv);
        assert_eq!(s_mv.artists, "SMTOWN");
        assert!(s_mv.is_video);
    }

    #[test]
    fn song_to_card_preserves_artist_link() {
        let s = SongItem {
            video_id: "vid".into(),
            title: "Track".into(),
            artists: "IU".into(),
            artist_id: Some("UCiu".into()),
            album_id: Some("MPRE1".into()),
            duration: Some("4:13".into()),
            explicit: true,
            ..Default::default()
        };
        let c = song_to_card(&s);
        assert_eq!(c.kind, "song");
        assert_eq!(c.id, "vid");
        assert_eq!(c.subtitle.as_deref(), Some("IU"));
        assert_eq!(c.album_id.as_deref(), Some("MPRE1"));
        assert_eq!(c.artist_runs.len(), 1);
        assert_eq!(c.artist_runs[0].id.as_deref(), Some("UCiu"));
        assert!(c.explicit);
    }
}
