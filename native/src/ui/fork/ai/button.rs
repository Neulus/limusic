//! The lyrics footer's AI translation control (`AiLyricsButton.svelte`). Shows where this song's
//! AI translation is (queued, translating, done, failed) from `ai_translation_state` and the
//! `ai-translation` events, translates on demand when `auto` is off or the last attempt failed, and
//! lets the listener force a fresh machine translation (past the caches, the same-language check
//! and the lyrics provider's own translation). The translation itself shows through the footer's
//! Translation switch: the engine merges it into the lines and says `lyrics-updated`.
//!
//! Styled like the footer's other pills: the state is the colour, nothing moves or resizes.

use std::sync::Arc;
use std::time::Instant;

use gpui::{
    div, prelude::*, px, AnyElement, App, Context, Entity, FontWeight, Hsla, Render, Window,
};
use gpui_component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_component::popover::Popover;
use gpui_component::ActiveTheme as _;
use limusic_core::ai::translate::{AiTranslationState, Origin, Phase};
use limusic_core::state::AppState;

use super::{hub, Hub, HubEvent};
use crate::i18n::{ft, ftf};
use crate::model::{NowLyrics, Playback};
use crate::theme;
use crate::ui::settings::Tab;
use crate::ui::{motion, toast, widgets};

pub(in crate::ui) struct LyricsButton {
    state: Arc<AppState>,
    playback: Entity<Playback>,
    lyrics: Entity<NowLyrics>,
    hub: Entity<Hub>,
    /// Where the song stands, as last heard; `None` while a translation asked for here has not
    /// been heard of yet.
    st: Option<AiTranslationState>,
    /// A translation asked for here, until the engine has taken it, and since when (the loader).
    starting: Option<Instant>,
    menu_open: bool,
    /// Whether the last attempt here forced, so a retry after a failure does the same.
    last_force: bool,
    /// The song `st` is for.
    shown_for: String,
    /// Whether AI was on when `st` was read: switched on, the song's state is read again.
    enabled: bool,
    /// Since when the loader has turned.
    busy_since: Option<Instant>,
    _subs: Vec<gpui::Subscription>,
}

impl LyricsButton {
    pub(in crate::ui) fn new(
        state: Arc<AppState>,
        playback: Entity<Playback>,
        lyrics: Entity<NowLyrics>,
        cx: &mut Context<Self>,
    ) -> Self {
        let hub = hub(cx);
        let subs = vec![
            cx.observe(&playback, |this, _, cx| this.follow(cx)),
            cx.observe(&lyrics, |_, _, cx| cx.notify()),
            cx.observe(&hub, |this, _, cx| this.follow(cx)),
            cx.subscribe(&hub, |this, _, ev: &HubEvent, cx| {
                if let HubEvent::Translation(st) = ev {
                    if st.video_id == this.shown_for {
                        this.st = Some(st.clone());
                        if st.state != Phase::Idle {
                            this.starting = None;
                        }
                        // A translation that starts running closes the menu.
                        if matches!(st.state, Phase::Queued | Phase::Translating) {
                            this.menu_open = false;
                        }
                        cx.notify();
                    }
                }
            }),
        ];
        let mut this = LyricsButton {
            state,
            playback,
            lyrics,
            hub,
            st: None,
            starting: None,
            menu_open: false,
            last_force: false,
            shown_for: String::new(),
            enabled: false,
            busy_since: None,
            _subs: subs,
        };
        this.follow(cx);
        this
    }

    /// A new song, or AI switched on: where this one stands.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let id =
            self.playback.read(cx).now.as_ref().map(|n| n.video_id.clone()).unwrap_or_default();
        let enabled = self.hub.read(cx).config.enabled;
        if id == self.shown_for && enabled == self.enabled {
            return;
        }
        if id != self.shown_for {
            self.menu_open = false;
            self.last_force = false;
            self.starting = None;
        }
        self.st = (enabled && !id.is_empty()).then(|| limusic_core::ai::translation_state(&id));
        self.shown_for = id;
        self.enabled = enabled;
        cx.notify();
    }

    fn phase(&self) -> Phase {
        match &self.st {
            Some(st) if st.state != Phase::Idle => st.state,
            _ if self.starting.is_some() => Phase::Queued,
            _ => Phase::Idle,
        }
    }

    fn translate(&mut self, force: bool, cx: &mut Context<Self>) {
        if matches!(self.phase(), Phase::Queued | Phase::Translating) {
            return;
        }
        let Some(song) = self.playback.read(cx).now.clone() else { return };
        let req = NowLyrics::request(&song);
        let vid = song.video_id.clone();
        self.menu_open = false;
        self.last_force = force;
        self.st = None;
        self.starting = Some(Instant::now());
        cx.notify();
        let st = self.state.clone();
        let job = limusic_core::rt::spawn(async move {
            limusic_core::ai::translate_now(&st, req, force).await
        });
        cx.spawn(async move |this, cx| {
            let done = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |this, cx| {
                if this.shown_for == vid {
                    this.starting = None;
                }
                if let Err(e) = done {
                    let msg = ftf("lyrics.error", &[("error", &e)]);
                    toast::info_action(cx, msg, ft("lyrics.open_settings"), |window, cx| {
                        crate::ui::fork::open_settings(Tab::Ai, window, cx)
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The language translations go into, by its own name.
    fn target(&self, cx: &App) -> String {
        let cfg = &self.hub.read(cx).config;
        let locale = self.state.db.get_setting("locale");
        let id = if cfg.target_lang.is_empty() {
            crate::i18n::current(locale.as_deref()).to_owned()
        } else {
            cfg.target_lang.clone()
        };
        crate::i18n::locales()
            .into_iter()
            .find(|(l, ..)| *l == id)
            .map_or(id, |(_, native, _)| native.to_owned())
    }

    fn status_text(&self, phase: Phase, cx: &App) -> String {
        match phase {
            Phase::Done | Phase::Cached => {
                let st = self.st.as_ref();
                let model = st.and_then(|s| s.model.clone()).unwrap_or_else(|| "?".into());
                let key = if st.and_then(|s| s.origin) == Some(Origin::Shared) {
                    "lyrics.done_shared"
                } else {
                    "lyrics.done"
                };
                ftf(key, &[("model", &model)])
            }
            Phase::SameLanguage => ftf("lyrics.same_language", &[("language", &self.target(cx))]),
            _ => String::new(),
        }
    }

    /// The menu of a song already translated: where it came from, Force, AI settings.
    fn menu(&self, status: String, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (fg, muted, border) = (theme.foreground, theme.muted_foreground, theme.border);
        let item = |id: &'static str, name: &'static str, label: String, strong: bool| {
            motion::hovered(id, move |h, _, cx| {
                let theme = cx.theme();
                let ink = if strong { theme.foreground } else { theme.muted_foreground };
                let ink = motion::mix(ink, theme.accent_foreground, h.t);
                let el = div()
                    .id(id)
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(theme::radius_md())
                    .px(px(10.))
                    .py_1p5()
                    .bg(theme.accent.opacity(h.t))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(ink)
                    .when(strong, |d| d.font_weight(FontWeight::MEDIUM))
                    .child(widgets::icon(name).size(px(14.)).flex_none().text_color(ink))
                    .child(div().min_w_0().child(label.clone()));
                h.track(el).into_any_element()
            })
        };
        let force = cx.entity().downgrade();
        let settings = cx.entity().downgrade();
        div()
            .w(px(256.))
            .flex()
            .flex_col()
            .text_color(fg)
            .child(
                div()
                    .px(px(10.))
                    .py_1p5()
                    .text_xs()
                    .line_height(px(16.5))
                    .text_color(muted)
                    .child(status),
            )
            .child(div().my_1().h_px().bg(border.opacity(0.6)))
            .child(
                div()
                    .id("ai-force")
                    .tooltip(|window, cx| {
                        gpui_component::tooltip::Tooltip::new(ft("lyrics.force_translate_hint"))
                            .build(window, cx)
                    })
                    .on_click(move |_, _, cx| {
                        let _ = force.update(cx, |b, cx| b.translate(true, cx));
                    })
                    .child(item("ai-force-row", "RefreshIcon", ft("lyrics.force_translate"), true)),
            )
            .child(
                div()
                    .id("ai-settings")
                    .on_click(move |_, window, cx| {
                        let _ = settings.update(cx, |b, cx| {
                            b.menu_open = false;
                            cx.notify();
                        });
                        crate::ui::fork::open_settings(Tab::Ai, window, cx);
                    })
                    .child(item(
                        "ai-settings-row",
                        "Settings02Icon",
                        ft("lyrics.open_settings"),
                        false,
                    )),
            )
            .into_any_element()
    }
}

/// A footer pill (`rounded-full px-2 py-0.5`) in `fg`, lit on hover and while its menu is open.
fn pill(fg: Hsla, open: bool, cx: &App) -> Button {
    let wash = cx.theme().foreground.opacity(0.1);
    let variant = ButtonCustomVariant::new(cx)
        .color(cx.theme().transparent)
        .foreground(fg)
        .hover(wash)
        .active(wash);
    widgets::button("lyrics-ai")
        .custom(variant)
        .when(open, |b| b.bg(wash))
        .h(px(20.))
        .px_2()
        .flex_none()
        .text_xs()
}

impl Render for LyricsButton {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (fg, muted, primary, danger) =
            (theme.foreground, theme.muted_foreground, theme.primary, theme.danger);
        let phase = self.phase();
        let busy = matches!(phase, Phase::Queued | Phase::Translating);
        let has_menu = matches!(phase, Phase::Done | Phase::Cached | Phase::SameLanguage);
        if !busy {
            self.busy_since = None;
        }
        let has_translation = {
            let l = self.lyrics.read(cx);
            l.id == self.shown_for
                && l.lyrics
                    .as_ref()
                    .is_some_and(|l| l.lines.iter().any(|l| l.translation.is_some()))
        };
        let tone = match phase {
            Phase::Error => danger,
            Phase::Done | Phase::Cached | Phase::Queued | Phase::Translating => primary,
            Phase::SameLanguage => muted.opacity(0.5),
            Phase::Idle => muted,
        };
        let status = self.status_text(phase, cx);
        let label = match phase {
            Phase::Queued => ft("lyrics.queued"),
            Phase::Translating => ft("lyrics.translating"),
            Phase::Done | Phase::Cached | Phase::SameLanguage => {
                format!("{status} {}", ft("lyrics.settings_hint"))
            }
            Phase::Error => {
                let error = self
                    .st
                    .as_ref()
                    .and_then(|s| s.error.clone())
                    .unwrap_or_else(|| ft("login.unknown"));
                format!("{} {}", ftf("lyrics.error", &[("error", &error)]), ft("lyrics.retry"))
            }
            Phase::Idle if has_translation => ft("lyrics.force_replace_hint"),
            Phase::Idle => ft("lyrics.translate"),
        };

        if has_menu {
            let open = self.menu_open;
            let weak = cx.entity().downgrade();
            let content = weak.clone();
            let trigger = pill(tone, open, cx)
                .when(phase == Phase::SameLanguage, |b| b.text_color(tone))
                .tooltip(label)
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(widgets::icon("AiMagicIcon").size(px(14.)).text_color(if open {
                    fg
                } else {
                    tone
                }));
            return Popover::new("lyrics-ai-menu")
                .anchor(gpui::Anchor::BottomRight)
                .offset(px(8.))
                .open(open)
                .on_open_change(move |open, _, cx| {
                    let _ = weak.update(cx, |b, cx| {
                        b.menu_open = *open;
                        cx.notify();
                    });
                })
                .trigger(trigger)
                .p_1p5()
                .rounded(theme::radius_xl())
                .content(move |_, _, cx| {
                    let status = status.clone();
                    content
                        .update(cx, |b, cx| b.menu(status, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .into_any_element();
        }

        let glyph = if busy {
            window.request_animation_frame();
            let since = *self.busy_since.get_or_insert_with(Instant::now);
            motion::loader(since, 14., tone, motion::still(cx)).into_any_element()
        } else {
            widgets::icon("AiMagicIcon").size(px(14.)).text_color(tone).into_any_element()
        };
        let last_force = self.last_force;
        pill(tone, false, cx)
            .tooltip(label)
            .when(busy, |b| b.cursor_default())
            .on_click(cx.listener(move |this, _, _, cx| match this.phase() {
                Phase::Idle => this.translate(has_translation, cx),
                Phase::Error => this.translate(last_force, cx),
                _ => {}
            }))
            .child(div().size(px(14.)).flex_none().child(glyph))
            .into_any_element()
    }
}
