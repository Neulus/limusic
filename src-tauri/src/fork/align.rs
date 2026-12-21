//! Fork: the lyrics aligner's commands for Settings and the lyrics source picker
//! (`limusic_core::align`).

use std::sync::Arc;

use tauri::State;

use limusic_core::align::config::AlignConfig;
use limusic_core::align::worker::{SongState, Status};
use limusic_core::align::Align;
use limusic_core::state::AppState;

type St<'a> = State<'a, Arc<AppState>>;

#[tauri::command]
pub fn align_get_config(state: St<'_>) -> AlignConfig {
    AlignConfig::load(&state.db)
}

#[tauri::command]
pub async fn align_set_config(state: St<'_>, config: AlignConfig) -> Result<AlignConfig, String> {
    limusic_core::align::set_config(&state, config).await
}

#[tauri::command]
pub fn align_status(align: State<'_, Arc<Align>>) -> Status {
    align.status()
}

/// Sync status for one song in the lyrics source picker.
#[tauri::command]
pub fn align_song_state(align: State<'_, Arc<Align>>, video_id: String) -> SongState {
    align.song_state(&video_id)
}

#[tauri::command]
pub fn align_retry(state: St<'_>, video_id: String) {
    limusic_core::align::retry(&state, &video_id);
}

#[tauri::command]
pub async fn align_prepare() -> Result<(), String> {
    limusic_core::align::prepare().await
}

#[tauri::command]
pub async fn align_clear_cache(state: St<'_>) -> Result<u64, String> {
    limusic_core::align::clear_cache(&state).await
}
