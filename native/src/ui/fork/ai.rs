//! Fork: AI lyric translation (`ui/src/lib/fork/ai.ts`, `ai-state.svelte.ts`). The engine's
//! `limusic_core::ai` does the work; here are its Settings tab (`settings`, with the provider
//! sign-in in `login`), the lyrics footer's button (`button`), and the translations a model streams
//! laid into the lines on screen as they come (`LyricsView.svelte`'s fork part).
//!
//! [`Hub`] is the state the tab and the button share: the config, so switching AI off in Settings
//! hides the button at once, and the engine's `ai-translation` and `ai-login` events.

mod button;
pub(in crate::ui::fork) mod form;
mod login;
mod settings;

use std::sync::Arc;

use gpui::{App, AppContext as _, Entity, EventEmitter, Global};
use limusic_core::ai::config::AiConfig;
use limusic_core::ai::translate::{AiTranslationState, AiTranslationStreamEvent};
use limusic_core::lyrics::Lyrics;
use serde_json::Value;

pub(in crate::ui) use button::LyricsButton;
pub use settings::SettingsPage;

use crate::ui::{nav, toast};

/// What the AI views share.
pub(in crate::ui) struct Hub {
    pub config: AiConfig,
}

/// An engine event for the views that follow one song or one sign-in.
pub(in crate::ui) enum HubEvent {
    /// `ai-translation`: where a song's translation stands.
    Translation(AiTranslationState),
    /// `ai-login`: one step of a sign-in, as the sidecar reports it, and the final `done`.
    Login(Value),
}

impl EventEmitter<HubEvent> for Hub {}

struct HubGlobal(Entity<Hub>);

impl Global for HubGlobal {}

/// The shared state, made on first use with the saved config.
pub(in crate::ui) fn hub(cx: &mut App) -> Entity<Hub> {
    if let Some(h) = cx.try_global::<HubGlobal>() {
        return h.0.clone();
    }
    let config = AiConfig::load(&nav::state(cx).db);
    let hub = cx.new(|_| Hub { config });
    cx.set_global(HubGlobal(hub.clone()));
    hub
}

/// Applies `change` to the config and saves the whole of it (`saveAiConfig`); the engine refuses a
/// bad one, and the old one stays, with a toast saying why. Whether it was kept.
pub(in crate::ui::fork) fn save(change: impl FnOnce(&mut AiConfig), cx: &mut App) -> bool {
    let hub = hub(cx);
    let mut next = hub.read(cx).config.clone();
    change(&mut next);
    match limusic_core::ai::set_config(&nav::state(cx), next) {
        Ok(saved) => {
            hub.update(cx, |h, cx| {
                h.config = saved;
                cx.notify();
            });
            true
        }
        Err(e) => {
            toast::error(cx, e);
            false
        }
    }
}

/// The button shows on lyrics with words, while AI translation is on.
pub(in crate::ui) fn shows(lyrics: Option<&Lyrics>, cx: &mut App) -> bool {
    lyrics.is_some_and(has_text) && hub(cx).read(cx).config.enabled
}

/// Nothing to translate on an instrumental or a lyric with no words.
fn has_text(l: &Lyrics) -> bool {
    !l.instrumental && l.lines.iter().any(|l| !l.text.trim().is_empty())
}

pub(super) fn on_event(name: &str, v: &Value, cx: &mut App) {
    match name {
        "ai-translation" => {
            let Ok(st) = serde_json::from_value::<AiTranslationState>(v.clone()) else { return };
            hub(cx).update(cx, |_, cx| cx.emit(HubEvent::Translation(st)));
        }
        "ai-login" => hub(cx).update(cx, |_, cx| cx.emit(HubEvent::Login(v.clone()))),
        "ai-translation-stream" => {
            if let Ok(ev) = serde_json::from_value::<AiTranslationStreamEvent>(v.clone()) {
                stream(ev, cx);
            }
        }
        _ => {}
    }
}

/// Lays a model's lines into the playing song's lyrics as they arrive. `reset` (a retry from the
/// start, a chunk thrown away) fetches them again, which drops what had streamed in.
fn stream(ev: AiTranslationStreamEvent, cx: &mut App) {
    let Some(models) = cx.try_global::<crate::ui::Main>().map(|m| m.models.clone()) else {
        return;
    };
    let Some(song) = models.playback.read(cx).now.clone() else { return };
    if song.video_id != ev.video_id {
        return;
    }
    if ev.reset {
        let state = nav::state(cx);
        models.lyrics.update(cx, |l, cx| l.refresh(&state, &song, cx));
        return;
    }
    models.lyrics.update(cx, |l, cx| {
        if l.id != ev.video_id || l.loading {
            return;
        }
        let Some(now) = l.lyrics.as_ref() else { return };
        let mut next: Option<Lyrics> = None;
        for u in &ev.updates {
            let Some(line) = now.lines.get(u.index) else { continue };
            let want = match &u.text {
                Some(t) if ev.prefer || line.translation.is_none() => Some(Some(t.clone())),
                None if ev.prefer && line.translation.is_some() => Some(None),
                _ => None,
            };
            if let Some(t) = want.filter(|t| *t != line.translation) {
                next.get_or_insert_with(|| (**now).clone()).lines[u.index].translation = t;
            }
        }
        if let Some(next) = next {
            l.lyrics = Some(Arc::new(next));
            cx.notify();
        }
    });
}
