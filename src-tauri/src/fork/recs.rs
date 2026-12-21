//! Fork: Tauri commands for region fallback and recommendations (`ui/src/lib/fork/recs.ts`).

use std::sync::Arc;

use tauri::State;

use limusic_core::recs::{status, RecsConfig, RecsStatus};
use limusic_core::state::AppState;

type St<'a> = State<'a, Arc<AppState>>;

#[tauri::command]
pub fn recs_get_config(state: St<'_>) -> RecsConfig {
    RecsConfig::load(&state.db)
}

#[tauri::command]
pub fn recs_set_config(state: St<'_>, config: RecsConfig) -> Result<(), String> {
    limusic_core::recs::set_config(&state, config);
    Ok(())
}

#[tauri::command]
pub fn recs_status() -> RecsStatus {
    status()
}
