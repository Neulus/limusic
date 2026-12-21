//! Fork: AI lyrics translation through the `limusic-ai` sidecar (pi-ai). See `local://contracts.md`.
//!
//! - `sidecar`: the child process and its line-JSON protocol (§1).
//! - `hash`: the lyric's cache identity (§2).
//! - `shared`: the shared translation cache client (§3).
//! - `translate`: `merge` (the lyrics hook) and the background translation jobs.
//!
//! The front-ends' commands sit over [`get`] (the Tauri app's `fork/ai.rs`, the native settings).

pub mod config;
mod hash;
mod lang;
mod shared;
mod sidecar;
pub mod store;
pub mod translate;

use std::path::Path;
use std::sync::{Arc, OnceLock};

use serde_json::Value;

use crate::host::App;
use crate::lyrics::{Lyrics, LyricsRequest};
use crate::state::AppState;

pub use translate::{merge, Ai};

static AI: OnceLock<Arc<Ai>> = OnceLock::new();

/// The module's state, once [`init`] has run.
pub fn get() -> Option<&'static Arc<Ai>> {
    AI.get()
}

/// Creates the `ai_translations` table and sets up the module's state (sidecar handle, jobs). The
/// sidecar starts on first use, with `--data-dir <data_dir>/ai`.
pub fn init(app: &App, data_dir: &Path, state: &AppState) {
    if let Err(e) = state.db.with_raw_conn(store::create) {
        tracing::warn!(error = %e, "ai: creating ai_translations failed");
    }
    let handle = app.clone();
    let events: sidecar::EventSink = Arc::new(move |name: &str, data: Value| {
        if name == "translate_progress" {
            if let Some(ai) = get() {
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
    let _ = AI.set(Arc::new(Ai::new(sidecar)));
}

/// Stops the sidecar on app exit, so a pending login's callback port (1455) and a running
/// translation don't outlive the app. Bounded: `stop` kills after 3 s without an answer.
pub fn shutdown() {
    if let Some(ai) = get() {
        crate::rt::block_on(ai.sidecar.stop());
    }
}

/// Refreshes the open lyric when the app's UI language changes (`locale` setting).
pub fn on_locale_changed(app: &App) {
    if let Some(ai) = get() {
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
