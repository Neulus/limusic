//! Fork: Tauri IPC commands for song downloading, configuration, and watched playlists.

use std::path::PathBuf;
use std::sync::Arc;

use innertube::SongItem;
use serde::Serialize;

use limusic_core::state::AppState;

use limusic_core::downloads::config::{default_download_dir, DownloadConfig, WatchedPlaylist};
use limusic_core::downloads::ffmpeg::{self, FfmpegInfo};
use limusic_core::downloads::manager::{
    open_folder_in_os, reveal_file_in_os, DownloadManager, DownloadRequest, DownloadsSnapshot,
};
use limusic_core::downloads::template::{self, TemplateContext};

type St<'a> = tauri::State<'a, Arc<AppState>>;
type Dm<'a> = tauri::State<'a, Arc<DownloadManager>>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadConfigResponse {
    pub config: DownloadConfig,
    pub default_dir: String,
    pub resolved_dir: String,
}

#[tauri::command]
pub fn downloads_get_config(state: St<'_>) -> DownloadConfigResponse {
    let config = DownloadConfig::load(&state.db);
    let default_dir = default_download_dir(state.data_dir()).to_string_lossy().into_owned();
    let resolved_dir = config.resolved_dir(state.data_dir()).to_string_lossy().into_owned();
    DownloadConfigResponse { config, default_dir, resolved_dir }
}

#[tauri::command]
pub async fn downloads_set_config(
    state: St<'_>,
    dm: Dm<'_>,
    config: DownloadConfig,
) -> Result<DownloadConfigResponse, String> {
    let cfg = config.validated()?;
    cfg.save(&state.db)?;
    dm.on_config_updated(&cfg).await;
    let default_dir = default_download_dir(state.data_dir()).to_string_lossy().into_owned();
    let resolved_dir = cfg.resolved_dir(state.data_dir()).to_string_lossy().into_owned();
    Ok(DownloadConfigResponse { config: cfg, default_dir, resolved_dir })
}

#[tauri::command]
pub fn downloads_preview_path(state: St<'_>, config: DownloadConfig) -> String {
    let dir = config.resolved_dir(state.data_dir());
    let ext = config.format.extension_for_mime("audio/mp4");
    let rendered =
        template::render_path(&dir, config.effective_template(), &TemplateContext::sample(), ext);
    rendered.to_string_lossy().into_owned()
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
    let dir = match path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => DownloadConfig::load(&state.db).resolved_dir(state.data_dir()),
    };
    open_folder_in_os(&dir)
}

#[tauri::command]
pub fn downloads_reveal_file(path: String) -> Result<(), String> {
    reveal_file_in_os(&PathBuf::from(path))
}

#[tauri::command]
pub async fn downloads_watch_playlist(
    state: St<'_>,
    dm: Dm<'_>,
    playlist_id: String,
    title: String,
    sync_now: bool,
) -> Result<usize, String> {
    let mut cfg = DownloadConfig::load(&state.db);
    if !cfg.auto_download.watched_playlists.iter().any(|p| p.id == playlist_id) {
        cfg.auto_download.watched_playlists.push(WatchedPlaylist {
            id: playlist_id.clone(),
            title: title.clone(),
            last_synced_at: None,
        });
        cfg.save(&state.db)?;
    }
    if sync_now {
        dm.sync_playlist(&playlist_id, Some(title), true).await
    } else {
        Ok(0)
    }
}

#[tauri::command]
pub fn downloads_unwatch_playlist(state: St<'_>, playlist_id: String) -> Result<(), String> {
    let mut cfg = DownloadConfig::load(&state.db);
    cfg.auto_download.watched_playlists.retain(|p| p.id != playlist_id);
    cfg.save(&state.db)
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
