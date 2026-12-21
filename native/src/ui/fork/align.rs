//! Fork: lyrics timing on this device (`ui/src/lib/fork/align.ts`, `align-state.svelte.ts`). The
//! engine's `limusic_core::align` listens to the song and times its lyrics word by word; here are
//! its Settings tab (`settings`) and the lyrics source picker's Auto-sync row (`sync`,
//! `LyricsAutoSync.svelte`).
//!
//! [`Hub`] is what both follow: the config, the status the engine sends on `align-status`, the
//! download progress of `align-progress`, and each song's sync state from `align-song`.

mod settings;
mod sync;

use std::collections::HashMap;

use gpui::{App, AppContext as _, Entity, Global};
use limusic_core::align::config::AlignConfig;
use serde_json::Value;

pub use settings::SettingsPage;
pub(in crate::ui) use sync::{sync_row, want_song};

use crate::ui::nav;

/// The aligner's state (`AlignStatus`), as the engine sends it.
#[derive(Clone, Default, PartialEq)]
pub(in crate::ui) struct Status {
    /// ONNX Runtime: `ready`, `missing`, `downloading` or `unavailable`.
    pub runtime: String,
    pub runtime_error: Option<String>,
    /// `ready`, `missing`, `downloading`, `invalid` or `unset`.
    pub model: String,
    pub model_error: Option<String>,
    pub job: Option<Job>,
    pub gpu_supported: bool,
    pub auto_supported: bool,
    pub cached_songs: u64,
    /// Precisions the configured model offers (never `auto`).
    pub quants: Vec<String>,
}

/// The song being worked on: `audio`, `encode`, `pick` or `align`, `progress` 0..1.
#[derive(Clone, PartialEq)]
pub(in crate::ui) struct Job {
    pub video_id: String,
    pub stage: String,
    pub progress: f32,
}

/// One song's sync state, for the source picker (`AlignSongState`).
#[derive(Clone, PartialEq)]
pub(in crate::ui) struct SongState {
    pub video_id: String,
    pub busy: bool,
    pub timed_lines: usize,
    pub lines: usize,
    pub pick: Option<Pick>,
    pub error: Option<String>,
}

/// What "pick lyrics by listening" decided, providers by name.
#[derive(Clone, PartialEq)]
pub(in crate::ui) struct Pick {
    pub shown: String,
    pub chosen: Option<String>,
    /// `best`, `same_lyric`, `close_enough`, `wrong_song` or `better`.
    pub verdict: String,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn opt(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}

impl Status {
    /// From the engine's JSON (`align-status`, `Align::status`).
    fn of(v: &Value) -> Option<Self> {
        v.is_object().then(|| Status {
            runtime: text(&v["runtime"]),
            runtime_error: opt(&v["runtimeError"]),
            model: text(&v["model"]),
            model_error: opt(&v["modelError"]),
            job: v["job"].is_object().then(|| Job {
                video_id: text(&v["job"]["videoId"]),
                stage: text(&v["job"]["stage"]),
                progress: v["job"]["progress"].as_f64().unwrap_or(0.) as f32,
            }),
            gpu_supported: v["gpuSupported"].as_bool().unwrap_or(false),
            auto_supported: v["autoSupported"].as_bool().unwrap_or(false),
            cached_songs: v["cachedSongs"].as_u64().unwrap_or(0),
            quants: v["quants"]
                .as_array()
                .map(|a| a.iter().filter_map(opt).collect())
                .unwrap_or_default(),
        })
    }
}

impl SongState {
    /// From the engine's JSON (`align-song`, `Align::song_state`).
    fn of(v: &Value) -> Option<Self> {
        let video_id = opt(&v["videoId"])?;
        let n = |k: &str| v[k].as_u64().unwrap_or(0) as usize;
        Some(SongState {
            video_id,
            busy: v["busy"].as_bool().unwrap_or(false),
            timed_lines: n("timedLines"),
            lines: n("lines"),
            pick: v["pick"].is_object().then(|| Pick {
                shown: text(&v["pick"]["shown"]),
                chosen: opt(&v["pick"]["chosen"]),
                verdict: text(&v["pick"]["verdict"]),
            }),
            error: opt(&v["error"]),
        })
    }
}

/// Songs whose sync state is kept from the events.
const SONGS_KEPT: usize = 64;

pub(in crate::ui) struct Hub {
    pub config: AlignConfig,
    pub status: Option<Status>,
    /// Bytes of the runtime's and the model's downloads, while each downloads.
    pub progress: [Option<(u64, u64)>; 2],
    /// Why the last save was refused; cleared by the next one kept.
    pub save_error: Option<String>,
    pub songs: HashMap<String, SongState>,
}

impl Hub {
    fn set_status(&mut self, s: Status) {
        if s.runtime != "downloading" {
            self.progress[0] = None;
        }
        if s.model != "downloading" {
            self.progress[1] = None;
        }
        self.status = Some(s);
    }

    /// The aligner does anything at all (`AlignConfig::active`).
    pub fn active(&self) -> bool {
        self.config.active()
    }
}

struct HubGlobal(Entity<Hub>);

impl Global for HubGlobal {}

/// The shared state, made on first use with the saved config; its status follows.
pub(in crate::ui) fn hub(cx: &mut App) -> Entity<Hub> {
    if let Some(h) = cx.try_global::<HubGlobal>() {
        return h.0.clone();
    }
    let config = AlignConfig::load(&nav::state(cx).db);
    let hub = cx.new(|_| Hub {
        config,
        status: None,
        progress: [None, None],
        save_error: None,
        songs: HashMap::new(),
    });
    cx.set_global(HubGlobal(hub.clone()));
    load_status(&hub, cx);
    hub
}

/// Reads the status again, off the window's thread: it looks at the model's files.
fn load_status(hub: &Entity<Hub>, cx: &mut App) {
    let job = limusic_core::rt::spawn_blocking(|| {
        limusic_core::align::get()
            .and_then(|a| Status::of(&serde_json::to_value(a.status()).unwrap_or_default()))
    });
    let hub = hub.downgrade();
    cx.spawn(async move |cx| {
        let Ok(Some(s)) = job.await else { return };
        let _ = hub.update(cx, |h, cx| {
            h.set_status(s);
            cx.notify();
        });
    })
    .detach();
}

/// Writes the whole config with `change` applied, shown at once; the engine's validated copy
/// replaces it, or the old one comes back with the reason in `save_error`. `done` learns which.
pub(in crate::ui::fork) fn save(
    change: impl FnOnce(&mut AlignConfig),
    done: impl FnOnce(Result<(), String>, &mut App) + 'static,
    cx: &mut App,
) {
    let hub = hub(cx);
    let prev = hub.read(cx).config.clone();
    let mut next = prev.clone();
    change(&mut next);
    hub.update(cx, |h, cx| {
        h.config = next.clone();
        cx.notify();
    });
    let state = nav::state(cx);
    let job =
        limusic_core::rt::spawn(async move { limusic_core::align::set_config(&state, next).await });
    cx.spawn(async move |cx| {
        let got = job.await.unwrap_or_else(|e| Err(e.to_string()));
        let _ = cx.update(|cx| {
            let result = hub.update(cx, |h, cx| {
                cx.notify();
                match got {
                    Ok(c) => {
                        h.config = c;
                        h.save_error = None;
                        Ok(())
                    }
                    Err(e) => {
                        h.config = prev;
                        h.save_error = Some(e.clone());
                        Err(e)
                    }
                }
            });
            done(result, cx);
        });
    })
    .detach();
}

pub(super) fn on_event(name: &str, v: &Value, cx: &mut App) {
    match name {
        "align-status" => {
            let Some(s) = Status::of(v) else { return };
            hub(cx).update(cx, |h, cx| {
                if h.status.as_ref() != Some(&s) {
                    h.set_status(s);
                    cx.notify();
                }
            });
        }
        "align-progress" => {
            let at = match v["what"].as_str() {
                Some("runtime") => 0,
                Some("model") => 1,
                _ => return,
            };
            let bytes = (v["done"].as_u64().unwrap_or(0), v["total"].as_u64().unwrap_or(0));
            hub(cx).update(cx, |h, cx| {
                h.progress[at] = Some(bytes);
                cx.notify();
            });
        }
        "align-song" => {
            let Some(s) = SongState::of(v) else { return };
            hub(cx).update(cx, |h, cx| {
                if h.songs.len() >= SONGS_KEPT && !h.songs.contains_key(&s.video_id) {
                    h.songs.clear();
                }
                h.songs.insert(s.video_id.clone(), s);
                cx.notify();
            });
        }
        _ => {}
    }
}
