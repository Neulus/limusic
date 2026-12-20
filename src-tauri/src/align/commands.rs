//! Fork: the lyrics aligner's commands for Settings and the lyrics source picker.

use std::sync::Arc;

use tauri::{Emitter, State};

use super::config::AlignConfig;
use super::worker::{SongState, Status};
use super::Align;
use crate::state::AppState;

type St<'a> = State<'a, Arc<AppState>>;

#[tauri::command]
pub fn align_get_config(state: St<'_>) -> AlignConfig {
    AlignConfig::load(&state.db)
}

/// Saves the settings and asks the lyrics views to fetch again, so the playing song is aligned
/// (or shown without alignment) under the new settings.
#[tauri::command]
pub async fn align_set_config(
    state: St<'_>,
    align: State<'_, Align>,
    config: AlignConfig,
) -> Result<AlignConfig, String> {
    let config = config.validated()?;
    config.save(&state.db)?;
    align.forget_failures();
    align.emit_status();
    if let Some(item) = state.current_item().await {
        let _ = state.app.emit("lyrics-updated", &item.video_id);
    }
    Ok(config)
}

#[tauri::command]
pub fn align_status(align: State<'_, Align>) -> Status {
    align.status()
}

/// Sync status for one song in the lyrics source picker.
#[tauri::command]
pub fn align_song_state(align: State<'_, Align>, video_id: String) -> SongState {
    align.song_state(&video_id)
}

/// Tries a song that failed again: its lyrics are fetched anew, which queues it.
#[tauri::command]
pub fn align_retry(state: St<'_>, align: State<'_, Align>, video_id: String) {
    align.forget_failure(&video_id);
    let _ = state.app.emit("lyrics-updated", &video_id);
}

/// Downloads ONNX Runtime and the model if needed and loads the model.
#[tauri::command]
pub async fn align_prepare(app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        use tauri::Manager;
        app.state::<Align>().prepare()
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn align_clear_cache(state: St<'_>, align: State<'_, Align>) -> Result<u64, String> {
    let n = align.clear_cache()?;
    if let Some(item) = state.current_item().await {
        let _ = state.app.emit("lyrics-updated", &item.video_id);
    }
    Ok(n)
}
