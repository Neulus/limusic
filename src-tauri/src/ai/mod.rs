//! Fork: AI lyrics translation through the `limusic-ai` sidecar (pi-ai). See `local://contracts.md`.
//!
//! - `sidecar`: the child process and its line-JSON protocol (§1).
//! - `hash`: the lyric's cache identity (§2).
//! - `shared`: the shared translation cache client (§3).
//! - `translate`: `merge` (the lyrics hook) and the background translation jobs.
//! - `commands`: the UI's commands (§4).

pub mod commands;
mod config;
mod hash;
mod lang;
mod shared;
mod sidecar;
mod store;
mod translate;

use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use tauri::{Emitter, Manager};

use crate::lyrics::{Lyrics, LyricsRequest};
use crate::state::AppState;

pub use translate::merge;

/// Creates the `ai_translations` table and puts the module's state (sidecar handle, jobs) in
/// Tauri's state. The sidecar starts on first use, with `--data-dir <data_dir>/ai`.
pub fn init(app: &tauri::AppHandle, data_dir: &Path, state: Arc<AppState>) {
    if let Err(e) = state.db.with_raw_conn(store::create) {
        tracing::warn!(error = %e, "ai: creating ai_translations failed");
    }
    let handle = app.clone();
    let events: sidecar::EventSink = Arc::new(move |name: &str, data: Value| {
        if name == "translate_progress" {
            if let Some(ai) = handle.try_state::<translate::Ai>() {
                ai.on_stream_progress(&handle, data);
            }
            return;
        }
        if name != "login" {
            tracing::debug!(event = name, "ai sidecar: unhandled event");
            return;
        }
        if data.get("type").and_then(Value::as_str) == Some("auth_url") {
            if let Some(url) = data.get("url").and_then(Value::as_str) {
                if let Err(e) = crate::lastfm::open_browser(url) {
                    tracing::warn!(error = %e, "ai: opening the login page failed");
                }
            }
        }
        let _ = handle.emit("ai-login", data);
    });
    let sidecar = sidecar::Sidecar::new(data_dir.join("ai"), None, events);
    app.manage(translate::Ai::new(sidecar));
}

/// Stops the sidecar on app exit, so a pending login's callback port (1455) and a running
/// translation don't outlive the app. Bounded: `stop` kills after 3 s without an answer.
pub fn shutdown(app: &tauri::AppHandle) {
    if let Some(ai) = app.try_state::<translate::Ai>() {
        tauri::async_runtime::block_on(ai.sidecar.stop());
    }
}

/// Refreshes the open lyric when the app's UI language changes (`locale` setting).
pub fn on_locale_changed(app: &tauri::AppHandle) {
    if let Some(ai) = app.try_state::<translate::Ai>() {
        ai.refresh_current(app);
    }
}

/// What `lyrics.rs` keeps of a lyrics request for [`merge`]: the request itself moves into the
/// fetch before the lyrics come back.
pub struct Hook {
    req: LyricsRequest,
    /// The source picker's preview: show a cached translation, start none.
    preview: bool,
}

impl Hook {
    pub fn new(req: &LyricsRequest, preview: bool) -> Self {
        let req = LyricsRequest {
            video_id: req.video_id.clone(),
            title: req.title.clone(),
            artists: req.artists.clone(),
            album: req.album.clone(),
            duration: req.duration,
            searched: req.searched,
        };
        Self { req, preview }
    }

    pub fn merge(&self, state: &AppState, lyrics: &mut Lyrics) {
        if self.preview {
            translate::merge_with(state, &self.req, lyrics, false);
        } else {
            merge(state, &self.req, lyrics);
        }
    }
}
