//! Fork: the AI translation commands (contract §4), for `ui/src/lib/fork/ai.ts`. The logic is
//! `limusic_core::ai`'s, shared with the native app.

use std::sync::Arc;

use tauri::State;

use limusic_core::ai::config::AiConfig;
use limusic_core::ai::translate::{AiModel, AiProvider, AiTranslationState};
use limusic_core::ai::AiRuntime;
use limusic_core::lyrics::LyricsRequest;
use limusic_core::state::AppState;

type St<'a> = State<'a, Arc<AppState>>;

#[tauri::command]
pub fn ai_get_config(state: St<'_>) -> AiConfig {
    AiConfig::load(&state.db)
}

#[tauri::command]
pub fn ai_set_config(state: St<'_>, config: AiConfig) -> Result<(), String> {
    limusic_core::ai::set_config(&state, config).map(|_| ())
}

#[tauri::command]
pub async fn ai_runtime() -> Result<AiRuntime, String> {
    Ok(limusic_core::ai::runtime().await)
}

#[tauri::command]
pub async fn ai_providers() -> Result<Vec<AiProvider>, String> {
    limusic_core::ai::providers().await
}

#[tauri::command]
pub async fn ai_models(provider: String) -> Result<Vec<AiModel>, String> {
    limusic_core::ai::models(&provider).await
}

#[tauri::command]
pub fn ai_login(state: St<'_>, provider: String, method: String) -> Result<String, String> {
    limusic_core::ai::login(&state.app, &provider, &method)
}

#[tauri::command]
pub async fn ai_login_respond(prompt_id: String, value: String) -> Result<(), String> {
    limusic_core::ai::login_respond(&prompt_id, &value).await
}

#[tauri::command]
pub async fn ai_login_cancel(login_id: String) -> Result<(), String> {
    limusic_core::ai::login_cancel(&login_id).await
}

#[tauri::command]
pub async fn ai_set_api_key(provider: String, key: String) -> Result<(), String> {
    limusic_core::ai::set_api_key(&provider, &key).await
}

#[tauri::command]
pub async fn ai_logout(provider: String) -> Result<(), String> {
    limusic_core::ai::logout(&provider).await
}

#[tauri::command]
pub async fn ai_translate_now(
    state: St<'_>,
    video_id: String,
    title: String,
    artists: String,
    album: Option<String>,
    duration: Option<f64>,
    force: Option<bool>,
) -> Result<(), String> {
    let req = LyricsRequest { video_id, title, artists, album, duration, searched: false };
    limusic_core::ai::translate_now(&state, req, force.unwrap_or(false)).await
}

#[tauri::command]
pub fn ai_translation_state(video_id: String) -> AiTranslationState {
    limusic_core::ai::translation_state(&video_id)
}

/// Deletes every locally cached translation; how many there were.
#[tauri::command]
pub fn ai_clear_cache(state: St<'_>) -> Result<u64, String> {
    limusic_core::ai::clear_cache(&state)
}
