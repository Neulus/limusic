//! Fork: configurable song downloading, metadata tagging, offline playback, and auto-download.
//!
//! - `config`: persisted JSON settings (`downloads_config` row in `settings`).
//! - `template`: folder & filename path templating with cross-platform sanitization.
//! - `store`: SQLite `downloads` table.
//! - `ffmpeg`: optional ffmpeg detection + lossless remux / transcode for Opus, MP3, FLAC.
//! - `tagger`: `lofty` embedded tags, high-res cover art, lyrics embedding, and sidecars.
//! - `manager`: async download queue, bounded-range fast downloader, auto-download triggers.
//!
//! The front-ends' commands sit over [`get`] and the functions below, so the Tauri app
//! (`fork/downloads.rs`) and the native one (`ui/fork/downloads.rs`) do the same thing.

pub mod config;
pub mod ffmpeg;
pub mod manager;
pub mod store;
pub mod tagger;
pub mod template;

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use innertube::{AlbumPage, SongItem};
use serde::Serialize;

use crate::orchestrator::PlaybackData;
use crate::state::AppState;

use self::config::{default_download_dir, DownloadConfig, WatchedPlaylist};
use self::manager::{DownloadManager, DownloadRequest};
use self::template::TemplateContext;

/// The event every change to the queue or the list is pushed on, with a
/// [`manager::DownloadsSnapshot`].
pub const CHANGED: &str = "downloads-changed";

static MANAGER: OnceLock<Arc<DownloadManager>> = OnceLock::new();

/// The download manager, once [`init`] has run.
pub fn get() -> Option<&'static Arc<DownloadManager>> {
    MANAGER.get()
}

/// Initialize the downloads table + background worker manager.
pub fn init(state: Arc<AppState>) {
    let _ = MANAGER.set(DownloadManager::new(state));
}

/// Cancel in-flight downloads cleanly on app exit.
pub fn shutdown() {
    if let Some(dm) = get() {
        crate::rt::block_on(dm.shutdown());
    }
}

/// The settings as a front-end shows them: the folder downloads go to when none is picked, and
/// where they go now.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigResponse {
    pub config: DownloadConfig,
    pub default_dir: String,
    pub resolved_dir: String,
}

fn response(state: &AppState, config: DownloadConfig) -> ConfigResponse {
    let default_dir = default_download_dir(state.data_dir()).to_string_lossy().into_owned();
    let resolved_dir = config.resolved_dir(state.data_dir()).to_string_lossy().into_owned();
    ConfigResponse { config, default_dir, resolved_dir }
}

/// The stored settings.
pub fn config(state: &AppState) -> ConfigResponse {
    response(state, DownloadConfig::load(&state.db))
}

/// Check, store and apply new settings (a new concurrency takes effect at once).
pub async fn set_config(
    state: &AppState,
    dm: &DownloadManager,
    config: DownloadConfig,
) -> Result<ConfigResponse, String> {
    let cfg = config.validated()?;
    cfg.save(&state.db)?;
    dm.on_config_updated(&cfg).await;
    Ok(response(state, cfg))
}

/// Where a sample song would land under `config`: the settings' live preview of the template.
pub fn preview_path(state: &AppState, config: &DownloadConfig) -> String {
    let dir = config.resolved_dir(state.data_dir());
    let ext = config.format.extension_for_mime("audio/mp4");
    let rendered =
        template::render_path(&dir, config.effective_template(), &TemplateContext::sample(), ext);
    rendered.to_string_lossy().into_owned()
}

/// Open `path` in the file manager, or the downloads folder when none (or a blank one) is given.
pub fn open_folder(state: &AppState, path: Option<&str>) -> Result<(), String> {
    let dir = match path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => DownloadConfig::load(&state.db).resolved_dir(state.data_dir()),
    };
    manager::open_folder_in_os(&dir)
}

/// Show a downloaded file in the file manager (its folder, when the file is gone).
pub fn reveal_file(path: &str) -> Result<(), String> {
    manager::reveal_file_in_os(Path::new(path))
}

/// Download a playlist's songs as they are added from now on, and with `sync_now`, the ones it
/// holds already. How many were queued.
pub async fn watch_playlist(
    state: &AppState,
    dm: &DownloadManager,
    playlist_id: &str,
    title: &str,
    sync_now: bool,
) -> Result<usize, String> {
    let mut cfg = DownloadConfig::load(&state.db);
    if !cfg.auto_download.watched_playlists.iter().any(|p| p.id == playlist_id) {
        cfg.auto_download.watched_playlists.push(WatchedPlaylist {
            id: playlist_id.to_owned(),
            title: title.to_owned(),
            last_synced_at: None,
        });
        cfg.save(&state.db)?;
    }
    if sync_now {
        dm.sync_playlist(playlist_id, Some(title.to_owned()), true).await
    } else {
        Ok(0)
    }
}

/// Stop downloading a playlist's new songs. What it downloaded stays.
pub fn unwatch_playlist(state: &AppState, playlist_id: &str) -> Result<(), String> {
    let mut cfg = DownloadConfig::load(&state.db);
    cfg.auto_download.watched_playlists.retain(|p| p.id != playlist_id);
    cfg.save(&state.db)
}

/// A request for `song` with no album or playlist around it.
pub fn request(song: SongItem) -> DownloadRequest {
    DownloadRequest {
        song,
        album_artist: None,
        track_number: None,
        total_tracks: None,
        disc_number: None,
        year: None,
        playlist_id: None,
        playlist_title: None,
        auto_downloaded: false,
    }
}

/// An album's songs as requests that tag it as one: its title where a song lacks one, its
/// artist, each track's place, and the year its header names ("Album • 2021").
pub fn album_requests(album: &AlbumPage) -> Vec<DownloadRequest> {
    let subtitles = [album.subtitle.as_deref(), album.second_subtitle.as_deref()];
    let year = subtitles.into_iter().flatten().find_map(year_in).map(str::to_owned);
    let total = album.items.len() as u32;
    album
        .items
        .iter()
        .enumerate()
        .map(|(i, song)| {
            let mut song = song.clone();
            if song.album.is_none() {
                song.album = album.title.clone();
            }
            DownloadRequest {
                album_artist: album.artist.clone(),
                track_number: Some(i as u32 + 1),
                total_tracks: Some(total),
                disc_number: Some(1),
                year: year.clone(),
                ..request(song)
            }
        })
        .collect()
}

/// The first year from 1900 to 2099 standing as a word of its own in `s`.
fn year_in(s: &str) -> Option<&str> {
    s.split(|c: char| !c.is_alphanumeric()).find(|w| {
        w.len() == 4
            && w.bytes().all(|b| b.is_ascii_digit())
            && (w.starts_with("19") || w.starts_with("20"))
    })
}

/// Offline-first playback hook for `AppState::resolve`: if `prefer_downloaded_playback` is on and
/// a completed download exists on disk for `video_id`, serve it directly without touching YouTube.
pub fn offline_playback_data(state: &AppState, video_id: &str) -> Option<PlaybackData> {
    let cfg = DownloadConfig::load(&state.db);
    if !cfg.prefer_downloaded_playback {
        return None;
    }
    let path = state.db.with_raw_conn(|c| store::completed_path(c, video_id))?;
    if !Path::new(&path).is_file() {
        return None;
    }
    let mut data = crate::local::playback_data(video_id, &path).ok()?;
    data.stream_client = "downloaded".to_owned();
    tracing::debug!(video_id, path = %path, "playing downloaded file from disk");
    Some(data)
}

/// Hook for `AppState::emit_now_playing`: triggers auto-download-on-play when configured.
pub fn on_track_started(item: &SongItem) {
    if let Some(dm) = get() {
        dm.on_track_started(item.clone());
    }
}

/// Hook for `commands::rate`: triggers auto-download-on-like when configured.
pub fn on_track_liked(video_id: &str) {
    if let Some(dm) = get() {
        dm.on_track_liked(video_id.to_owned());
    }
}

/// Hook for `commands::add_to_playlist` and `add_to_local_playlist`.
pub fn on_playlist_added(playlist_id: &str, video_id: &str, song_hint: Option<SongItem>) {
    if let Some(dm) = get() {
        dm.on_playlist_added(playlist_id.to_owned(), video_id.to_owned(), song_hint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_album_tags_its_tracks_in_order_with_its_year() {
        let song = |id: &str, album: Option<&str>| SongItem {
            video_id: id.into(),
            album: album.map(Into::into),
            ..Default::default()
        };
        let album = AlbumPage {
            title: Some("Title".into()),
            artist: Some("Artist".into()),
            subtitle: Some("Album • 2021".into()),
            second_subtitle: Some("2 songs • 7 minutes".into()),
            items: vec![song("a", None), song("b", Some("Other"))],
            artist_id: None,
            artist_runs: Vec::new(),
            artist_thumbnail: None,
            description: None,
            thumbnail: None,
            continuation: None,
            explicit: false,
            playlist_id: None,
            in_library: false,
            sections: Vec::new(),
            moved_to: None,
        };
        let reqs = album_requests(&album);
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].song.album.as_deref(), Some("Title"));
        assert_eq!(reqs[1].song.album.as_deref(), Some("Other"));
        assert_eq!(reqs[1].track_number, Some(2));
        assert_eq!(reqs[0].total_tracks, Some(2));
        assert_eq!(reqs[0].year.as_deref(), Some("2021"));
        assert_eq!(reqs[0].album_artist.as_deref(), Some("Artist"));
        assert!(!reqs[0].auto_downloaded);
    }

    #[test]
    fn a_year_is_a_word_of_its_own() {
        assert_eq!(year_in("EP • 1999"), Some("1999"));
        assert_eq!(year_in("12020 plays • 2105"), None);
        assert_eq!(year_in("Single"), None);
    }
}
