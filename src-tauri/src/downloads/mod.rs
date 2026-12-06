//! Fork: configurable song downloading, metadata tagging, offline playback, and auto-download.
//!
//! - `config`: persisted JSON settings (`downloads_config` row in `settings`).
//! - `template`: folder & filename path templating with cross-platform sanitization.
//! - `store`: SQLite `downloads` table.
//! - `ffmpeg`: optional ffmpeg detection + lossless remux / transcode for Opus, MP3, FLAC.
//! - `tagger`: `lofty` embedded tags, high-res cover art, lyrics embedding, and sidecars.
//! - `manager`: async download queue, bounded-range fast downloader, auto-download triggers.
//! - `commands`: Tauri IPC command surface.

pub mod commands;
pub mod config;
pub mod ffmpeg;
pub mod manager;
pub mod store;
pub mod tagger;
pub mod template;

use std::path::Path;
use std::sync::Arc;

use innertube::SongItem;
use tauri::Manager;

use crate::orchestrator::PlaybackData;
use crate::state::AppState;

use self::config::DownloadConfig;
use self::manager::DownloadManager;

/// Initialize the downloads table + background worker manager and register it in Tauri state.
pub fn init(app: &tauri::AppHandle, state: Arc<AppState>) {
    let mgr = DownloadManager::new(app.clone(), state);
    app.manage(mgr);
}

/// Cancel in-flight downloads cleanly on app exit.
pub fn shutdown(app: &tauri::AppHandle) {
    if let Some(dm) = app.try_state::<Arc<DownloadManager>>() {
        tauri::async_runtime::block_on(dm.shutdown());
    }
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
pub fn on_track_started(app: &tauri::AppHandle, item: &SongItem) {
    if let Some(dm) = app.try_state::<Arc<DownloadManager>>() {
        dm.on_track_started(item.clone());
    }
}

/// Hook for `commands::rate`: triggers auto-download-on-like when configured.
pub fn on_track_liked(app: &tauri::AppHandle, video_id: &str) {
    if let Some(dm) = app.try_state::<Arc<DownloadManager>>() {
        dm.on_track_liked(video_id.to_owned());
    }
}

/// Hook for `commands::add_to_playlist` and `add_to_local_playlist`.
pub fn on_playlist_added(
    app: &tauri::AppHandle,
    playlist_id: &str,
    video_id: &str,
    song_hint: Option<SongItem>,
) {
    if let Some(dm) = app.try_state::<Arc<DownloadManager>>() {
        dm.on_playlist_added(playlist_id.to_owned(), video_id.to_owned(), song_hint);
    }
}
