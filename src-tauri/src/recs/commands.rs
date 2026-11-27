//! Fork: Tauri commands for region fallback and recommendations (`ui/src/lib/fork/recs.ts`).

use std::sync::Arc;

use tauri::State;

use super::{probe_restricted, status, Ctx, Mode, RecsConfig, RecsStatus};
use crate::state::AppState;

type St<'a> = State<'a, Arc<AppState>>;

#[tauri::command]
pub fn recs_get_config(state: St<'_>) -> RecsConfig {
    RecsConfig::load(&state.db)
}

#[tauri::command]
pub fn recs_set_config(state: St<'_>, config: RecsConfig) -> Result<(), String> {
    let probe = config.mode != Mode::Off;
    config.save(&state.db);
    if probe {
        let state = state.inner().clone();
        tauri::async_runtime::spawn(async move {
            probe_restricted(Ctx::of(&state)).await;
        });
    }
    Ok(())
}

#[tauri::command]
pub fn recs_status() -> RecsStatus {
    status()
}
