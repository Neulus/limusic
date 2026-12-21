//! Fork: the AI translation commands (contract §4), for `ui/src/lib/fork/ai.ts`.

use std::sync::Arc;

use serde::Serialize;
use serde_json::json;
use tauri::{AppHandle, Emitter, State};

use limusic_core::ai::config::AiConfig;
use limusic_core::ai::translate::{self, Ai, AiModel, AiProvider, AiTranslationState, Job, Mode};
use limusic_core::state::AppState;

type St<'a> = State<'a, Arc<AppState>>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiRuntime {
    pub available: bool,
    pub version: Option<String>,
    pub pi_ai: Option<String>,
    pub error: Option<String>,
}

#[tauri::command]
pub fn ai_get_config(state: St<'_>) -> AiConfig {
    AiConfig::load(&state.db)
}

/// Saves the config. `merge` reads it on every call, so a new provider, model or language
/// applies from the next lyrics answer; past failures get another go under it, and the currently
/// open lyric refreshes in place.
#[tauri::command]
pub fn ai_set_config(
    state: St<'_>,
    ai: State<'_, Arc<Ai>>,
    config: AiConfig,
) -> Result<(), String> {
    config.validated()?.save(&state.db)?;
    ai.refresh_current(&state.app);
    Ok(())
}

/// Starts the sidecar (if it isn't running) and says hello.
#[tauri::command]
pub async fn ai_runtime(ai: State<'_, Arc<Ai>>) -> Result<AiRuntime, String> {
    Ok(match ai.sidecar.hello().await {
        Ok(h) => AiRuntime {
            available: true,
            version: Some(h.version),
            pi_ai: Some(h.pi_ai),
            error: None,
        },
        Err(e) => AiRuntime { available: false, version: None, pi_ai: None, error: Some(e.into()) },
    })
}

#[tauri::command]
pub async fn ai_providers(ai: State<'_, Arc<Ai>>) -> Result<Vec<AiProvider>, String> {
    ai.providers().await
}

#[tauri::command]
pub async fn ai_models(ai: State<'_, Arc<Ai>>, provider: String) -> Result<Vec<AiModel>, String> {
    let v = ai.sidecar.call("models", json!({ "provider": provider })).await?;
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// Starts a login and returns its id at once. The flow reports on `ai-login` (sidecar events,
/// then `{loginId, type: "done", ok, error?}`); an `auth_url` also opens in the browser.
#[tauri::command]
pub async fn ai_login(
    app: AppHandle,
    ai: State<'_, Arc<Ai>>,
    provider: String,
    method: String,
) -> Result<String, String> {
    if !matches!(method.as_str(), "oauth" | "api_key") {
        return Err(format!("bad_request: unknown login method {method:?}"));
    }
    let login_id = format!("{:016x}", rand::random::<u64>());
    let (ai, id) = (ai.inner().clone(), login_id.clone());
    tauri::async_runtime::spawn(async move {
        let params = json!({ "provider": provider, "method": method, "loginId": id });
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

#[tauri::command]
pub async fn ai_login_respond(
    ai: State<'_, Arc<Ai>>,
    prompt_id: String,
    value: String,
) -> Result<(), String> {
    ai.sidecar.call("login_respond", json!({ "promptId": prompt_id, "value": value })).await?;
    Ok(())
}

#[tauri::command]
pub async fn ai_login_cancel(ai: State<'_, Arc<Ai>>, login_id: String) -> Result<(), String> {
    ai.sidecar.call("login_cancel", json!({ "loginId": login_id })).await?;
    Ok(())
}

#[tauri::command]
pub async fn ai_set_api_key(
    ai: State<'_, Arc<Ai>>,
    provider: String,
    key: String,
) -> Result<(), String> {
    ai.sidecar.call("set_api_key", json!({ "provider": provider, "key": key })).await?;
    ai.forget_failures();
    Ok(())
}

#[tauri::command]
pub async fn ai_logout(ai: State<'_, Arc<Ai>>, provider: String) -> Result<(), String> {
    ai.sidecar.call("logout", json!({ "provider": provider })).await?;
    Ok(())
}

/// Translates the song's lyrics now, whatever `auto` says and whatever failed before. When `force`
/// is true, bypasses local/shared caches and same-language detection, calls the configured AI model
/// freshly, and overrides any built-in provider translation for this lyric. Progress arrives on
/// `ai-translation`, the result as `lyrics-updated`.
#[tauri::command]
pub async fn ai_translate_now(
    state: St<'_>,
    ai: State<'_, Arc<Ai>>,
    video_id: String,
    title: String,
    artists: String,
    album: Option<String>,
    duration: Option<f64>,
    force: Option<bool>,
) -> Result<(), String> {
    let cfg = AiConfig::load(&state.db);
    if !cfg.enabled {
        return Err("disabled: AI translation is off".into());
    }
    let req = || limusic_core::lyrics::LyricsRequest {
        video_id: video_id.clone(),
        title: title.clone(),
        artists: artists.clone(),
        album: album.clone(),
        duration,
        searched: false,
    };
    let lyrics = limusic_core::lyrics::get_raw_lyrics(state.inner(), req())
        .await
        .ok_or("no_lyrics: no lyrics for this song")?;
    let lang = cfg.resolve_lang(&state.db);
    let job = Job::of(&req(), &lyrics, cfg, lang).ok_or("no_lyrics: nothing to translate")?;
    let mode = if force.unwrap_or(false) { Mode::Force } else { Mode::Manual };
    translate::start(ai.inner(), &state.app, &state.db, job, mode);
    Ok(())
}

#[tauri::command]
pub fn ai_translation_state(ai: State<'_, Arc<Ai>>, video_id: String) -> AiTranslationState {
    ai.state_of(&video_id)
}

/// Deletes every locally cached translation; how many there were.
#[tauri::command]
pub fn ai_clear_cache(state: St<'_>, ai: State<'_, Arc<Ai>>) -> Result<u64, String> {
    let n = state.db.with_raw_conn(limusic_core::ai::store::clear).map_err(|e| e.to_string())?;
    ai.forget_all();
    Ok(n)
}
