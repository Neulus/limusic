//! Fork (Neulus/limusic): the engine features this fork adds, started and stopped in one place so
//! every front-end (the Tauri app, the native one) runs them the same way.
//!
//! - [`crate::ai`]: AI lyric translation through the `limusic-ai` sidecar.
//! - [`crate::recs`]: region fallback and multi-source recommendations.
//! - [`crate::downloads`]: song downloads, tagging and auto-download.
//! - [`crate::align`]: on-device lyrics alignment and lyric picking by listening.

use std::path::Path;
use std::sync::Arc;

use crate::karaoke_model::ModelManager;
use crate::state::AppState;

/// From [`crate::boot::build`], once the state exists. Nothing here touches the network or spawns
/// a process before it is first used, beyond the recs probe its settings ask for.
pub fn init(state: &Arc<AppState>, data_dir: &Path, karaoke_models: &Arc<ModelManager>) {
    crate::ai::init(&state.app, data_dir, state);
    crate::recs::init(state);
    crate::downloads::init(state.clone());
    crate::align::init(data_dir, state.clone(), karaoke_models.clone());
}

/// On app exit: stop the sidecar, cancel downloads cleanly, and let the aligner save its state.
pub fn shutdown() {
    crate::ai::shutdown();
    crate::downloads::shutdown();
    crate::align::shutdown();
}
