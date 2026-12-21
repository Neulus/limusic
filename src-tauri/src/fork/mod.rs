//! Fork (Neulus/limusic): the Tauri commands over the engine's fork modules
//! (`limusic_core::{ai, align, recs, downloads}`, started by `limusic_core::fork`).

pub mod ai;
pub mod align;
pub mod downloads;
pub mod recs;

use tauri::Manager;

/// Hands the fork modules' state to Tauri, for the commands' `State` parameters. After
/// `boot::build`, which set them up.
pub fn manage(app: &tauri::AppHandle) {
    if let Some(ai) = limusic_core::ai::get() {
        app.manage(ai.clone());
    }
    if let Some(align) = limusic_core::align::get() {
        app.manage(align.clone());
    }
    if let Some(dm) = limusic_core::downloads::get() {
        app.manage(dm.clone());
    }
}
