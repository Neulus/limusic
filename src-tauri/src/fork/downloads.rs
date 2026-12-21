//! Fork: Tauri IPC commands for song downloading, configuration, and watched playlists. The
//! logic is the engine's (`limusic_core::downloads`), shared with the native app.

use std::sync::Arc;

use innertube::SongItem;

use limusic_core::state::AppState;

use limusic_core::downloads::config::DownloadConfig;
use limusic_core::downloads::ffmpeg::{self, FfmpegInfo};
use limusic_core::downloads::manager::{DownloadManager, DownloadRequest, DownloadsSnapshot};
use limusic_core::downloads::{self, ConfigResponse};

type St<'a> = tauri::State<'a, Arc<AppState>>;
type Dm<'a> = tauri::State<'a, Arc<DownloadManager>>;

#[tauri::command]
pub fn downloads_get_config(state: St<'_>) -> ConfigResponse {
    downloads::config(&state)
}

#[tauri::command]
pub async fn downloads_set_config(
    state: St<'_>,
    dm: Dm<'_>,
    config: DownloadConfig,
) -> Result<ConfigResponse, String> {
    downloads::set_config(&state, &dm, config).await
}

#[tauri::command]
pub fn downloads_preview_path(state: St<'_>, config: DownloadConfig) -> String {
    downloads::preview_path(&state, &config)
}

#[tauri::command]
pub async fn downloads_ffmpeg_status(custom_path: Option<String>) -> FfmpegInfo {
    ffmpeg::probe(custom_path.as_deref().unwrap_or("")).await
}

#[tauri::command]
pub async fn downloads_list(dm: Dm<'_>) -> Result<DownloadsSnapshot, String> {
    Ok(dm.snapshot().await)
}

#[tauri::command]
pub async fn downloads_enqueue(
    dm: Dm<'_>,
    requests: Vec<DownloadRequest>,
) -> Result<usize, String> {
    Ok(dm.enqueue(requests).await)
}

#[tauri::command]
pub async fn downloads_enqueue_playlist(
    dm: Dm<'_>,
    playlist_id: String,
    playlist_title: Option<String>,
) -> Result<usize, String> {
    dm.sync_playlist(&playlist_id, playlist_title, false).await
}

#[tauri::command]
pub async fn downloads_cancel(dm: Dm<'_>, video_id: String) -> Result<(), String> {
    dm.cancel(&video_id).await;
    Ok(())
}

#[tauri::command]
pub async fn downloads_retry(dm: Dm<'_>, video_id: String) -> Result<bool, String> {
    Ok(dm.retry(&video_id).await)
}

#[tauri::command]
pub async fn downloads_retry_all_failed(dm: Dm<'_>) -> Result<usize, String> {
    Ok(dm.retry_all_failed().await)
}

#[tauri::command]
pub async fn downloads_remove(
    dm: Dm<'_>,
    video_id: String,
    delete_file: bool,
) -> Result<(), String> {
    dm.remove(&video_id, delete_file).await
}

#[tauri::command]
pub async fn downloads_clear_failed(dm: Dm<'_>) -> Result<usize, String> {
    Ok(dm.clear_failed().await)
}

#[tauri::command]
pub async fn downloads_delete_all(dm: Dm<'_>, delete_files: bool) -> Result<usize, String> {
    dm.delete_all(delete_files).await
}

#[tauri::command]
pub async fn downloads_set_paused(dm: Dm<'_>, paused: bool) -> Result<(), String> {
    dm.set_paused(paused).await;
    Ok(())
}

#[tauri::command]
pub async fn downloads_verify(dm: Dm<'_>) -> Result<usize, String> {
    Ok(dm.verify_files().await)
}

#[tauri::command]
pub fn downloads_open_folder(state: St<'_>, path: Option<String>) -> Result<(), String> {
    downloads::open_folder(&state, path.as_deref())
}

#[tauri::command]
pub fn downloads_reveal_file(path: String) -> Result<(), String> {
    downloads::reveal_file(&path)
}

#[tauri::command]
pub async fn downloads_watch_playlist(
    state: St<'_>,
    dm: Dm<'_>,
    playlist_id: String,
    title: String,
    sync_now: bool,
) -> Result<usize, String> {
    downloads::watch_playlist(&state, &dm, &playlist_id, &title, sync_now).await
}

#[tauri::command]
pub fn downloads_unwatch_playlist(state: St<'_>, playlist_id: String) -> Result<(), String> {
    downloads::unwatch_playlist(&state, &playlist_id)
}

#[tauri::command]
pub async fn downloads_sync_watched(dm: Dm<'_>) -> Result<usize, String> {
    dm.sync_all_watched().await
}

#[tauri::command]
pub async fn downloads_on_song_saved(dm: Dm<'_>, song: SongItem) -> Result<(), String> {
    dm.on_song_saved(song).await;
    Ok(())
}
