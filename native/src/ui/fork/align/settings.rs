//! Settings ▸ Lyrics timing (`AlignSettings.svelte`): the on-device aligner that times lyrics word
//! by word by listening to the song. Every change writes the whole config at once and keeps the
//! copy the engine validated; the status comes live from `align-status`.

use std::sync::Arc;

use gpui::{div, prelude::*, px, AnyElement, App, Context, Entity, Window};
use gpui_component::button::ButtonVariants as _;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::switch::Switch;
use gpui_component::ActiveTheme as _;
use limusic_core::align::config::{AlignConfig, Mode};
use limusic_core::state::AppState;

use super::{hub, load_status, save, Hub, Job};
use crate::i18n::{ft, ftf};
use crate::theme;
use crate::ui::fork::ai::form::{self, Choice, Row};
use crate::ui::{toast, widgets};

const MODES: [(Mode, &str); 4] =
    [(Mode::Off, "off"), (Mode::Unsynced, "unsynced"), (Mode::Line, "line"), (Mode::All, "all")];

pub struct SettingsPage {
    state: Arc<AppState>,
    hub: Entity<Hub>,
    model: Entity<InputState>,
    preparing: bool,
    clearing: bool,
    open_select: Option<&'static str>,
    _subs: Vec<gpui::Subscription>,
}

/// The status of a step of a job, in words.
pub(super) fn job_line(job: &Job) -> String {
    ftf(
        "align.job_line",
        &[
            ("stage", &ft(&format!("align.stage_{}", job.stage))),
            ("percent", &((job.progress * 100.).round() as i64).to_string()),
        ],
    )
}

impl SettingsPage {
    pub fn new(state: Arc<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hub = hub(cx);
        // Read again on every open (`loadAlign`).
        let config = AlignConfig::load(&state.db);
        let spec = config.model.clone();
        hub.update(cx, |h, cx| {
            h.config = config;
            cx.notify();
        });
        load_status(&hub, cx);
        let model = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(ft("align.model_placeholder"))
                .default_value(spec)
        });
        let subs = vec![
            cx.observe(&hub, |_, _, cx| cx.notify()),
            cx.subscribe_in(&model, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
                match ev {
                    InputEvent::PressEnter { .. } | InputEvent::Blur => this.save_model(window, cx),
                    _ => {}
                }
            }),
        ];
        SettingsPage {
            state,
            hub,
            model,
            preparing: false,
            clearing: false,
            open_select: None,
            _subs: subs,
        }
    }

    /// A refused spec stays in the box so it can be fixed; the reason shows under it.
    fn save_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let spec = self.model.read(cx).value().trim().to_owned();
        if spec == self.hub.read(cx).config.model {
            return;
        }
        let (field, hub) = (self.model.clone(), self.hub.clone());
        let handle = window.window_handle();
        save(
            |c| c.model = spec,
            move |done, cx| {
                if done.is_ok() {
                    let saved = hub.read(cx).config.model.clone();
                    let _ = handle.update(cx, |_, window, cx| {
                        field.update(cx, |s, cx| s.set_value(saved, window, cx))
                    });
                }
            },
            cx,
        );
    }

    fn prepare(&mut self, cx: &mut Context<Self>) {
        self.preparing = true;
        cx.notify();
        let job = limusic_core::rt::spawn(limusic_core::align::prepare());
        cx.spawn(async move |this, cx| {
            let done = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |this, cx| {
                this.preparing = false;
                if let Err(e) = done {
                    toast::error(cx, e);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_cache(&mut self, cx: &mut Context<Self>) {
        self.clearing = true;
        cx.notify();
        let st = self.state.clone();
        let job =
            limusic_core::rt::spawn(async move { limusic_core::align::clear_cache(&st).await });
        cx.spawn(async move |this, cx| {
            let done = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |this, cx| {
                this.clearing = false;
                match done {
                    Ok(n) => toast::success(cx, ftf("align.cleared", &[("count", &n.to_string())])),
                    Err(e) => toast::error(cx, e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select(
        &self,
        id: &'static str,
        choices: Vec<Choice>,
        current: &str,
        pick: impl Fn(String, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.entity().downgrade();
        form::select(
            id,
            choices,
            current,
            self.open_select == Some(id),
            move |open, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.open_select = open.then_some(id);
                    cx.notify();
                });
            },
            move |value, _, cx| pick(value, cx),
            window,
            cx,
        )
    }

    /// The downloads under way, in MB.
    fn progress_text(h: &Hub) -> String {
        let mb = |b: u64| format!("{:.1}", b as f64 / 1_000_000.);
        let mut parts = Vec::new();
        for (at, what) in [(0, "align.progress_runtime"), (1, "align.progress_model")] {
            let Some((done, total)) = h.progress[at] else { continue };
            let what = ft(what);
            parts.push(if total > 0 {
                ftf(
                    "align.progress_of",
                    &[("what", &what), ("done", &mb(done)), ("total", &mb(total))],
                )
            } else {
                ftf("align.progress_bytes", &[("what", &what), ("done", &mb(done))])
            });
        }
        parts.join(" · ")
    }
}

/// A refusal on save shows as a toast, as `save` in AlignSettings.svelte does.
fn toast_refusal(done: Result<(), String>, cx: &mut App) {
    if let Err(e) = done {
        toast::error(cx, e);
    }
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let h = self.hub.read(cx);
        let Some(status) = h.status.clone() else {
            return form::page()
                .child(div().text_sm().text_color(muted).child(ft("common.loading")))
                .into_any_element();
        };
        let cfg = h.config.clone();
        let save_error = h.save_error.clone();
        let progress = Self::progress_text(h);

        let downloading =
            self.preparing || status.runtime == "downloading" || status.model == "downloading";
        let needs_prepare = self.preparing || status.runtime != "ready" || status.model != "ready";

        // Timing.
        let mode_key = MODES.iter().find(|(m, _)| *m == cfg.mode).map_or("off", |(_, k)| k);
        let modes =
            MODES.iter().map(|(_, k)| Choice::new(*k, ft(&format!("align.mode_{k}")))).collect();
        let mode = self.select(
            "align-mode",
            modes,
            mode_key,
            |v, cx| {
                let Some(&(m, _)) = MODES.iter().find(|(_, k)| *k == v) else { return };
                save(|c| c.mode = m, toast_refusal, cx)
            },
            window,
            cx,
        );
        let pick = Switch::new("align-pick").checked(cfg.pick_source).on_change(|v, _, cx| {
            let v = *v;
            save(|c| c.pick_source = v, toast_refusal, cx)
        });
        let zones =
            Switch::new("align-line-zones").checked(cfg.line_zones).on_change(|v, _, cx| {
                let v = *v;
                save(|c| c.line_zones = v, toast_refusal, cx)
            });
        let timing = form::group(
            ft("align.sections.timing"),
            vec![
                Row::new(ft("align.mode")).control(mode),
                Row::new(ft("align.pick")).desc(ft("align.pick_hint")).tall().control(pick),
                Row::new(ft("align.line_zones"))
                    .desc(ft("align.line_zones_hint"))
                    .tall()
                    .control(zones),
            ],
            cx,
        );

        // Model.
        let error_line = |e: String| {
            div()
                .font_family(theme.mono_font_family.clone())
                .text_size(px(11.))
                .text_color(danger)
                .child(e)
        };
        let model_field = div()
            .child(
                Input::new(&self.model)
                    .rounded(theme::radius_4xl())
                    .min_h(px(32.))
                    .text_xs()
                    .font_family(theme.mono_font_family.clone()),
            )
            .children(save_error.map(|e| div().mt_2().text_xs().text_color(danger).child(e)));
        let mut model_rows = vec![
            Row::new(ft("align.model")).desc(ft("align.model_hint")).below(model_field),
            Row::new(ft("align.model_status"))
                .desc(ft(&format!("align.model_{}", status.model)))
                .below_opt(status.model_error.clone().map(|e| error_line(e).into_any_element())),
            Row::new(ft("align.runtime"))
                .desc(ft(&format!("align.runtime_{}", status.runtime)))
                .below_opt(status.runtime_error.clone().map(|e| error_line(e).into_any_element())),
        ];
        if needs_prepare {
            let off = downloading || status.model == "unset";
            let button = form::outline(
                "align-prepare",
                ft(if downloading { "align.prepare_running" } else { "align.prepare_button" }),
                off,
            )
            .on_click(cx.listener(|this, _, _, cx| this.prepare(cx)));
            let desc = if downloading && !progress.is_empty() {
                progress
            } else {
                ft("align.prepare_hint")
            };
            model_rows.push(Row::new(ft("align.prepare")).desc(desc).tall().control(button));
        }
        let model = form::group(ft("align.sections.model"), model_rows, cx);

        // Performance: the precisions the model offers, and the processors this machine has.
        let mut quants: Vec<String> =
            std::iter::once("auto".to_owned()).chain(status.quants.iter().cloned()).collect();
        if !quants.contains(&cfg.quant) {
            quants.push(cfg.quant.clone());
        }
        let quants = quants
            .into_iter()
            .map(|q| Choice::new(q.clone(), ft(&format!("align.quant_{q}"))))
            .collect();
        let quant = self.select(
            "align-quant",
            quants,
            &cfg.quant,
            |v, cx| save(|c| c.quant = v, toast_refusal, cx),
            window,
            cx,
        );
        let mut devices = Vec::new();
        if status.auto_supported || cfg.device == "auto" {
            devices.push("auto");
        }
        devices.push("cpu");
        if status.gpu_supported || cfg.device == "gpu" {
            devices.push("gpu");
        }
        let devices =
            devices.into_iter().map(|d| Choice::new(d, ft(&format!("align.device_{d}")))).collect();
        let device = self.select(
            "align-device",
            devices,
            &cfg.device,
            |v, cx| save(|c| c.device = v, toast_refusal, cx),
            window,
            cx,
        );
        let performance = form::group(
            ft("align.sections.performance"),
            vec![
                Row::new(ft("align.quant")).desc(ft("align.quant_hint")).tall().control(quant),
                Row::new(ft("align.device")).control(device),
            ],
            cx,
        );

        // Status and data.
        let mut rows = Vec::new();
        if let Some(job) = &status.job {
            rows.push(Row::new(ft("align.job")).desc(job_line(job)));
        }
        let clear = form::outline(
            "align-clear",
            ft(if self.clearing { "common.loading" } else { "align.clear_button" }),
            self.clearing || status.cached_songs == 0,
        )
        .custom(widgets::danger(cx))
        .on_click(cx.listener(|this, _, _, cx| this.clear_cache(cx)));
        rows.push(
            Row::new(ft("align.clear"))
                .desc(ftf("align.clear_hint", &[("count", &status.cached_songs.to_string())]))
                .tall()
                .control(clear),
        );
        let data = form::group(ft("align.sections.status"), rows, cx);

        form::page().child(timing).child(model).child(performance).child(data).into_any_element()
    }
}
