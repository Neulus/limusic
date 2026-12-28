//! Fork: AI lyrics translation through the `limusic-ai` sidecar (pi-ai). See `local://contracts.md`.
//!
//! - `sidecar`: the child process and its line-JSON protocol (§1).
//! - `hash`: the lyric's cache identity (§2).
//! - `shared`: the shared translation cache client (§3).
//! - `translate`: `merge` (the lyrics hook) and the background translation jobs.
//! - `word_match`: a classifier model pairs a translation's words with the original's.
//!
//! The front-ends' commands sit over [`get`] (the Tauri app's `fork/ai.rs`, the native settings).

pub mod config;
mod hash;
mod lang;
mod pairs;
mod shared;
mod sidecar;
pub mod store;
pub mod translate;
mod word_match;

use std::path::Path;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::host::App;
use crate::lyrics::{Lyrics, LyricsRequest};
use crate::state::AppState;
use config::AiConfig;
use translate::{AiClassifierProvider, AiModel, AiProvider, AiTranslationState, Job, Mode};

pub use translate::{lay_arrived, merge, Ai};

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

fn module() -> Result<&'static Arc<Ai>, String> {
    get().ok_or_else(|| "unavailable: AI translation is not set up".to_owned())
}

/// Whether the sidecar answers, and its versions (Settings' runtime row).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiRuntime {
    pub available: bool,
    pub version: Option<String>,
    pub pi_ai: Option<String>,
    pub error: Option<String>,
}

/// Saves the config. `merge` reads it on every call, so a new provider, model or language
/// applies from the next lyrics answer; past failures get another go under it, and the currently
/// open lyric refreshes in place. Returns the config as stored.
pub fn set_config(state: &AppState, config: AiConfig) -> Result<AiConfig, String> {
    let config = config.validated()?;
    config.save(&state.db)?;
    if let Some(ai) = get() {
        ai.refresh_current(&state.app);
    }
    Ok(config)
}

/// Starts the sidecar (if it isn't running) and says hello.
pub async fn runtime() -> AiRuntime {
    let hello = match module() {
        Ok(ai) => ai.sidecar.hello().await.map_err(String::from),
        Err(e) => Err(e),
    };
    match hello {
        Ok(h) => AiRuntime {
            available: true,
            version: Some(h.version),
            pi_ai: Some(h.pi_ai),
            error: None,
        },
        Err(e) => AiRuntime { available: false, version: None, pi_ai: None, error: Some(e) },
    }
}

pub async fn providers() -> Result<Vec<AiProvider>, String> {
    module()?.providers().await
}

pub async fn classifier_providers() -> Result<Vec<AiClassifierProvider>, String> {
    let v = module()?.sidecar.call("classifier_providers", json!({})).await?;
    serde_json::from_value(v).map_err(|e| e.to_string())
}

pub async fn models(provider: &str) -> Result<Vec<AiModel>, String> {
    let v = module()?.sidecar.call("models", json!({ "provider": provider })).await?;
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// Starts a login and returns its id at once. The flow reports on `ai-login` (sidecar events,
/// then `{loginId, type: "done", ok, error?}`); an `auth_url` also opens in the browser.
pub fn login(app: &App, provider: &str, method: &str) -> Result<String, String> {
    if !matches!(method, "oauth" | "api_key") {
        return Err(format!("bad_request: unknown login method {method:?}"));
    }
    let ai = module()?.clone();
    let login_id = format!("{:016x}", rand::random::<u64>());
    let (app, id) = (app.clone(), login_id.clone());
    let params = json!({ "provider": provider, "method": method, "loginId": id });
    crate::rt::spawn(async move {
        let done = match ai.sidecar.call("login", params).await {
            Ok(_) => {
                ai.forget_failures();
                json!({ "loginId": id, "type": "done", "ok": true })
            }
            Err(e) => json!({ "loginId": id, "type": "done", "ok": false, "error": e.to_string() }),
        };
        let _ = app.emit("ai-login", done);
    });
    Ok(login_id)
}

/// Answers a login's `prompt`.
pub async fn login_respond(prompt_id: &str, value: &str) -> Result<(), String> {
    let params = json!({ "promptId": prompt_id, "value": value });
    module()?.sidecar.call("login_respond", params).await?;
    Ok(())
}

pub async fn login_cancel(login_id: &str) -> Result<(), String> {
    module()?.sidecar.call("login_cancel", json!({ "loginId": login_id })).await?;
    Ok(())
}

pub async fn set_api_key(provider: &str, key: &str) -> Result<(), String> {
    let ai = module()?;
    ai.sidecar.call("set_api_key", json!({ "provider": provider, "key": key })).await?;
    ai.forget_failures();
    Ok(())
}

pub async fn logout(provider: &str) -> Result<(), String> {
    module()?.sidecar.call("logout", json!({ "provider": provider })).await?;
    Ok(())
}

/// Translates the song's lyrics now, whatever `auto` says and whatever failed before. With
/// `force`, bypasses local/shared caches and same-language detection, calls the configured AI
/// model freshly, and overrides any built-in provider translation for this lyric. Progress
/// arrives on `ai-translation`, the result as `lyrics-updated`.
pub async fn translate_now(
    state: &AppState,
    req: LyricsRequest,
    force: bool,
) -> Result<(), String> {
    let ai = module()?;
    let cfg = AiConfig::load(&state.db);
    if !cfg.enabled {
        return Err("disabled: AI translation is off".into());
    }
    let lyrics = crate::lyrics::get_raw_lyrics(state, crate::align::copy_request(&req))
        .await
        .ok_or("no_lyrics: no lyrics for this song")?;
    let lang = cfg.resolve_lang(&state.db);
    let job = Job::of(&req, &lyrics, cfg, lang).ok_or("no_lyrics: nothing to translate")?;
    let mode = if force { Mode::Force } else { Mode::Manual };
    translate::start(ai, &state.app, &state.db, job, mode);
    Ok(())
}

/// Where a song's translation stands; idle when the module never heard of it.
pub fn translation_state(video_id: &str) -> AiTranslationState {
    get().map_or_else(|| AiTranslationState::idle(video_id), |ai| ai.state_of(video_id))
}

/// Deletes every locally cached translation; how many there were.
pub fn clear_cache(state: &AppState) -> Result<u64, String> {
    let n = state.db.with_raw_conn(store::clear).map_err(|e| e.to_string())?;
    if let Some(ai) = get() {
        ai.forget_all();
    }
    Ok(n)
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
