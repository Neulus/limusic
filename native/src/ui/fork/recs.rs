//! Fork: Settings ▸ Playback ▸ Region & recommendations (`RecsSettings.svelte`). Where radio,
//! autoplay, search and Home turn when YouTube Music has nothing to give, as it has for listeners
//! without Premium in Korea. A status line over the mode and the two fallbacks, then the sources
//! in the order they are asked: a row is dragged by mouse, or moved from its right-click menu (the
//! web's arrow keys on the grip), each on its own switch, saved as it changes through
//! `limusic_core::recs::set_config`. Home, search and artist pages reach the fallback through the
//! `limusic_core::recs` fetches their views call.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, AnyElement, App, Bounds, Context, CursorStyle, Div, DragMoveEvent, Entity,
    FontWeight, MouseButton, Pixels, SharedString, WeakEntity, Window,
};
use gpui_base::ElementExt as _;
use gpui_component::button::ButtonVariants as _;
use gpui_component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_component::switch::Switch;
use gpui_component::tab::{Tab, TabBar};
use gpui_component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _};
use limusic_core::recs::{Mode, RecsConfig, SOURCES};
use limusic_core::state::AppState;

use crate::i18n::{ft, ftf, t};
use crate::theme;
use crate::ui::tracks::Hi;
use crate::ui::widgets;

const MODES: [(Mode, &str, &str); 3] = [
    (Mode::Auto, "recs.mode_auto", "recs.mode_auto_hint"),
    (Mode::Prefer, "recs.mode_prefer", "recs.mode_prefer_hint"),
    (Mode::Off, "recs.mode_off", "recs.mode_off_hint"),
];

/// Service names are brands, not translated.
fn name(id: &str) -> &str {
    match id {
        "youtube" => "YouTube Music",
        "deezer" => "Deezer",
        "lastfm" => "Last.fm",
        "listenbrainz" => "ListenBrainz",
        other => other,
    }
}

/// The saved list as rows: `-id` is one switched off.
fn to_rows(sources: &[String]) -> Vec<(String, bool)> {
    sources
        .iter()
        .map(|s| match s.strip_prefix('-') {
            Some(id) => (id.to_owned(), false),
            None => (s.clone(), true),
        })
        .collect()
}

fn encode(rows: &[(String, bool)]) -> Vec<String> {
    rows.iter().map(|(id, on)| if *on { id.clone() } else { format!("-{id}") }).collect()
}

/// Each row's place among the ones that are on: the order they are actually asked in.
fn ranks(rows: &[(String, bool)]) -> Vec<Option<usize>> {
    let mut n = 0;
    rows.iter()
        .map(|(_, on)| {
            on.then(|| {
                n += 1;
                n
            })
        })
        .collect()
}

fn moved(rows: &[(String, bool)], from: usize, to: usize) -> Vec<(String, bool)> {
    let mut next = rows.to_vec();
    let row = next.remove(from);
    next.insert(to.min(next.len()), row);
    next
}

/// Where the held row goes with the pointer at `y`: into a neighbour's place once past its
/// middle (the web's `ondragover`), so it never flips back and forth under a still pointer.
fn slot(spans: &[(f32, f32)], held: usize, y: f32) -> usize {
    let Some(i) = spans.iter().position(|(_, bottom)| y < *bottom).or(spans.len().checked_sub(1))
    else {
        return held;
    };
    let (top, bottom) = spans[i];
    let past = y > (top + bottom) / 2.;
    if (i > held && past) || (i < held && !past) {
        i
    } else {
        held
    }
}

/// The section, kept across the Settings dialog's draws; built anew when Playback opens again,
/// as the web's mounts and loads.
pub fn section(state: &Arc<AppState>, window: &mut Window, cx: &mut App) -> Entity<SettingsPage> {
    let state = state.clone();
    window.use_keyed_state("fork-recs-settings", cx, move |w, cx| SettingsPage::new(state, w, cx))
}

/// A row being dragged: its id, and the order on screen while it moves.
struct Drag {
    id: String,
    rows: Vec<(String, bool)>,
}

#[derive(Clone)]
struct Held(String);

pub struct SettingsPage {
    state: Arc<AppState>,
    cfg: RecsConfig,
    drag: Option<Drag>,
    /// Where each row was laid out last, by id.
    drawn: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
}

impl SettingsPage {
    pub fn new(state: Arc<AppState>, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        let cfg = RecsConfig::load(&state.db);
        Self { state, cfg, drag: None, drawn: Rc::default() }
    }

    fn save(&mut self, patch: impl FnOnce(&mut RecsConfig), cx: &mut Context<Self>) {
        patch(&mut self.cfg);
        limusic_core::recs::set_config(&self.state, self.cfg.clone());
        cx.notify();
    }

    fn rows(&self) -> Vec<(String, bool)> {
        match &self.drag {
            Some(d) => d.rows.clone(),
            None => to_rows(&self.cfg.sources),
        }
    }

    fn set_rows(&mut self, rows: &[(String, bool)], cx: &mut Context<Self>) {
        let sources = encode(rows);
        self.save(|c| c.sources = sources, cx);
    }

    fn set_on(&mut self, id: &str, on: bool, cx: &mut Context<Self>) {
        let mut rows = to_rows(&self.cfg.sources);
        if let Some(r) = rows.iter_mut().find(|r| r.0 == id) {
            r.1 = on;
        }
        self.set_rows(&rows, cx);
    }

    fn move_row(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let rows = to_rows(&self.cfg.sources);
        if from != to && from < rows.len() {
            self.set_rows(&moved(&rows, from, to), cx);
        }
    }

    fn grab(&mut self, id: String, cx: &mut Context<Self>) {
        self.drag = Some(Drag { id, rows: to_rows(&self.cfg.sources) });
        cx.notify();
    }

    fn hold_at(&mut self, y: f32, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.as_ref() else { return };
        let Some(held) = drag.rows.iter().position(|r| r.0 == drag.id) else { return };
        let spans: Option<Vec<(f32, f32)>> = {
            let drawn = self.drawn.borrow();
            drag.rows
                .iter()
                .map(|(id, _)| drawn.get(id).map(|b| (f32::from(b.top()), f32::from(b.bottom()))))
                .collect()
        };
        let Some(spans) = spans else { return };
        let to = slot(&spans, held, y);
        if to != held {
            let next = moved(&drag.rows, held, to);
            if let Some(d) = self.drag.as_mut() {
                d.rows = next;
            }
            cx.notify();
        }
    }

    /// The held row is let go: the order on screen is saved (`ondragend`).
    fn let_go(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else { return };
        if drag.rows != to_rows(&self.cfg.sources) {
            self.set_rows(&drag.rows, cx);
        }
        cx.notify();
    }

    fn status_el(&self, cx: &App) -> Div {
        let status = limusic_core::recs::status();
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let active = status.restricted && self.cfg.mode != Mode::Off;
        let (icon, color) = match (status.restricted, active) {
            (true, true) => ("Alert02Icon", theme.primary),
            (true, false) => ("Alert02Icon", theme.danger),
            _ => ("Globe02Icon", muted),
        };
        let head = match (status.restricted, active) {
            (true, true) => ft("recs.status_restricted"),
            (true, false) => ft("recs.status_restricted_off"),
            _ => ft("recs.status_ok"),
        };
        let mut sub = ft(if status.lastfm { "recs.lastfm_on" } else { "recs.lastfm_off" });
        if let Some(last) = &status.last_source {
            sub.push_str(" · ");
            sub.push_str(&ftf("recs.last_source", &[("source", name(last))]));
        }
        div()
            .flex()
            .items_start()
            .gap(px(10.))
            .px_4()
            .py_3()
            .child(widgets::icon(icon).mt(px(1.)).size_4().flex_none().text_color(color))
            .child(
                div()
                    .min_w_0()
                    .text_xs()
                    .line_height(px(19.5))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .when(!status.restricted, |d| d.text_color(muted))
                            .child(head),
                    )
                    .child(div().text_color(muted).child(sub)),
            )
    }

    fn mode_picker(&self, cx: &Context<Self>) -> TabBar {
        let view = cx.entity().downgrade();
        let selected = MODES.iter().position(|(m, ..)| *m == self.cfg.mode).unwrap_or(0);
        TabBar::new("fork-recs-mode")
            .segmented()
            .small()
            .selected_index(selected)
            .on_click(move |ix, _, cx| {
                let mode = MODES[*ix].0;
                let _ = view.update(cx, |s, cx| s.save(|c| c.mode = mode, cx));
            })
            .children(MODES.iter().map(|(_, key, _)| Tab::new().cursor_pointer().label(ft(key))))
    }

    fn sources_card(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let (rule, muted, danger) =
            (theme.border.opacity(0.6), theme.muted_foreground, theme.danger);
        let rows = self.rows();
        let none_on = !rows.is_empty() && rows.iter().all(|(_, on)| !on);
        let default: Vec<String> = SOURCES.iter().map(|s| (*s).to_owned()).collect();
        let customized = encode(&rows) != default;
        let lastfm_off = !limusic_core::recs::status().lastfm;
        let view = cx.entity().downgrade();
        let reset = {
            let view = view.clone();
            widgets::button("fork-recs-reset")
                .custom(widgets::ghost(muted, cx))
                .icon(Icon::new(Hi("ArrowTurnBackwardIcon")))
                .label(ft("common.reset"))
                .px_3()
                .disabled(!customized)
                .on_click(move |_, _, cx| {
                    let _ = view.update(cx, |s, cx| s.set_rows(&to_rows(&default), cx));
                })
        };
        let head = div()
            .flex()
            .items_start()
            .justify_between()
            .gap_6()
            .px_4()
            .py(px(14.))
            .child(
                div()
                    .min_w_0()
                    .child(
                        div().text_sm().font_weight(FontWeight::MEDIUM).child(ft("recs.sources")),
                    )
                    .child(hint(ft("recs.sources_hint"), muted)),
            )
            .child(div().flex_none().child(reset));
        let held = self.drag.as_ref().map(|d| d.id.clone());
        let n = rows.len();
        let mut list = div().flex().flex_col().border_t_1().border_color(rule);
        for (i, ((id, on), rank)) in rows.iter().zip(ranks(&rows)).enumerate() {
            let drawn = self.drawn.clone();
            let face =
                Face { id: id.clone(), on: *on, rank, unavailable: id == "lastfm" && lastfm_off };
            let here = held.as_deref() == Some(id.as_str());
            list = list.child(
                div()
                    .when(i > 0, |d| d.border_t_1().border_color(rule))
                    .on_prepaint({
                        let id = id.clone();
                        move |b, _, _| {
                            drawn.borrow_mut().insert(id, b);
                        }
                    })
                    .child(live_row(face, i, n, here, view.clone(), cx)),
            );
        }
        let (over, dropped, out) = (view.clone(), view.clone(), view);
        let list = div()
            .id("fork-recs-sources")
            .on_drag_move(move |ev: &DragMoveEvent<Held>, _, cx| {
                let y = f32::from(ev.event.position.y);
                let _ = over.update(cx, |s, cx| s.hold_at(y, cx));
            })
            .on_drop(move |_: &Held, _, cx| {
                let _ = dropped.update(cx, |s, cx| s.let_go(cx));
            })
            .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
                let _ = out.update(cx, |s, cx| s.let_go(cx));
            })
            .child(list);
        card(cx).mt_3().child(head).child(list).when(none_on, |d| {
            d.child(
                div()
                    .border_t_1()
                    .border_color(rule)
                    .bg(danger.opacity(0.08))
                    .px_4()
                    .py(px(10.))
                    .text_xs()
                    .text_color(danger)
                    .child(ft("recs.sources_none")),
            )
        })
    }
}

impl Render for SettingsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (rule, muted) = (theme.border.opacity(0.6), theme.muted_foreground);
        let hint_key = MODES.iter().find(|(m, ..)| *m == self.cfg.mode).map_or(MODES[0].2, |m| m.2);
        let view = cx.entity().downgrade();
        let switch = |id: &'static str, on: bool, set: fn(&mut RecsConfig, bool)| {
            let view = view.clone();
            Switch::new(id).checked(on).on_change(move |v, _, cx| {
                let v = *v;
                let _ = view.update(cx, |s, cx| s.save(|c| set(c, v), cx));
            })
        };
        let rows: Vec<AnyElement> = vec![
            self.status_el(cx).into_any_element(),
            row(ft("recs.mode"), ft(hint_key), self.mode_picker(cx), muted),
            row(
                ft("recs.search_fallback"),
                ft("recs.search_fallback_hint"),
                switch("fork-recs-search", self.cfg.search_fallback, |c, v| c.search_fallback = v),
                muted,
            ),
            row(
                ft("recs.home_fallback"),
                ft("recs.home_fallback_hint"),
                switch("fork-recs-home", self.cfg.home_fallback, |c, v| c.home_fallback = v),
                muted,
            ),
        ];
        let n = rows.len();
        let first =
            card(cx).children(rows.into_iter().enumerate().map(|(i, r)| {
                div().when(i + 1 < n, |d| d.border_b_1().border_color(rule)).child(r)
            }));
        div()
            .child(
                // The section's label (`LABEL`).
                div()
                    .mb_2()
                    .px_1()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(ft("recs.section").to_uppercase()),
            )
            .child(first)
            .child(self.sources_card(cx))
    }
}

/// A bordered card (`CARD`).
fn card(cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(theme::radius_xl())
        .border_1()
        .border_color(theme.border)
        .bg(theme::extra(cx).card)
}

fn hint(text: String, muted: gpui::Hsla) -> Div {
    div().mt_1().max_w(px(560.)).text_xs().line_height(px(19.5)).text_color(muted).child(text)
}

/// A tall settings row: title and hint on the left, the control on the right.
fn row(title: String, desc: String, control: impl IntoElement, muted: gpui::Hsla) -> AnyElement {
    div()
        .px_4()
        .py(px(14.))
        .flex()
        .items_start()
        .justify_between()
        .gap_6()
        .child(
            div()
                .min_w_0()
                .flex_1()
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                .child(hint(desc, muted)),
        )
        .child(div().flex_none().child(control))
        .into_any_element()
}

/// What a source row shows.
#[derive(Clone)]
struct Face {
    id: String,
    on: bool,
    rank: Option<usize>,
    /// Last.fm without a key built in.
    unavailable: bool,
}

/// A source row: its face, dragged by mouse, moved from its right-click menu, its switch.
fn live_row(
    face: Face,
    at: usize,
    n: usize,
    held: bool,
    view: WeakEntity<SettingsPage>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let key = SharedString::from(format!("fork-recs-source-{}", face.id));
    let switch = {
        let (view, id) = (view.clone(), face.id.clone());
        Switch::new(SharedString::from(format!("{key}-on"))).checked(face.on).small().on_change(
            move |on, _, cx| {
                let (id, on) = (id.clone(), *on);
                let _ = view.update(cx, |s, cx| s.set_on(&id, on, cx));
            },
        )
    };
    let (grabbed, menu_view) = (view.clone(), view);
    let hover = theme.muted.opacity(0.4);
    face_el(&face, cx)
        .id(key)
        .when(held, |d| d.bg(theme.muted).opacity(0.6))
        .when(!held, |d| d.hover(move |s| s.bg(hover)))
        .cursor(CursorStyle::OpenHand)
        .child(div().flex_none().child(switch))
        .on_drag(Held(face.id.clone()), move |held, _, _, cx| {
            let id = held.0.clone();
            let _ = grabbed.update(cx, |s, cx| s.grab(id.clone(), cx));
            let w = grabbed
                .upgrade()
                .and_then(|v| v.read(cx).drawn.borrow().get(&id).map(|b| b.size.width));
            cx.new(|_| Ghost { face: face.clone(), w: w.unwrap_or(px(480.)) })
        })
        .context_menu(move |menu: PopupMenu, _, _| {
            let go = |label: &str, mark: &'static str, to: usize, ok: bool| {
                let view = menu_view.clone();
                PopupMenuItem::new(t(label)).icon(Icon::new(Hi(mark))).disabled(!ok).on_click(
                    move |_, _, cx| {
                        let _ = view.update(cx, |s, cx| s.move_row(at, to, cx));
                    },
                )
            };
            let last = n.saturating_sub(1);
            menu.item(go("home.move_to_top", "ArrowUpDoubleIcon", 0, at > 0))
                .item(go("home.move_up", "ArrowUp01Icon", at.saturating_sub(1), at > 0))
                .item(go("home.move_down", "ArrowDown01Icon", at + 1, at < last))
                .item(go("home.move_to_bottom", "ArrowDownDoubleIcon", last, at < last))
        })
        .into_any_element()
}

/// A row's look: the grip, its place among the sources that are on, its name and what it gives.
/// Switched off, all of it dims but the grip.
fn face_el(face: &Face, cx: &App) -> Div {
    let theme = cx.theme();
    let (fg, muted, primary) = (theme.foreground, theme.muted_foreground, theme.primary);
    let on = face.on;
    let rank = face.rank.map_or("–".to_owned(), |n| n.to_string());
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .py(px(10.))
        .pl(px(6.))
        .pr_4()
        .child(
            div().w_6().h_8().flex_none().flex().items_center().justify_center().child(
                widgets::icon("DragDropVerticalIcon").size_4().text_color(muted.opacity(0.5)),
            ),
        )
        .child(
            div()
                .size_6()
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(if on { primary.opacity(0.12) } else { theme.muted })
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if on { primary } else { muted.opacity(0.5) })
                .child(rank),
        )
        .child(
            div()
                .min_w_0()
                .flex_1()
                .pl_1()
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if on { fg } else { muted })
                                .child(name(&face.id).to_owned()),
                        )
                        .when(face.unavailable, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .rounded(theme::radius_4xl())
                                    .bg(theme.muted)
                                    .px(px(6.))
                                    .py(px(2.))
                                    .text_size(px(10.))
                                    .line_height(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(muted)
                                    .child(ft("recs.unavailable").to_uppercase()),
                            )
                        }),
                )
                .when(SOURCES.contains(&face.id.as_str()), |d| {
                    d.child(
                        div()
                            .mt(px(2.))
                            .text_xs()
                            .line_height(px(16.5))
                            .text_color(muted.opacity(if on { 1. } else { 0.6 }))
                            .child(ft(&format!("recs.source.{}", face.id))),
                    )
                }),
        )
}

/// The row under the pointer while it is dragged: the same face, lifted.
struct Ghost {
    face: Face,
    w: Pixels,
}

impl Render for Ghost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        face_el(&self.face, cx)
            .w(self.w)
            .rounded(theme::radius_lg())
            .border_1()
            .border_color(theme.primary.opacity(0.5))
            .bg(theme::extra(cx).card)
            .shadow_lg()
            .cursor(CursorStyle::ClosedHand)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_round_trip_and_rank_like_the_web() {
        let saved = vec!["deezer".to_owned(), "-youtube".to_owned(), "lastfm".to_owned()];
        let rows = to_rows(&saved);
        assert_eq!(rows[1], ("youtube".to_owned(), false));
        assert_eq!(encode(&rows), saved);
        assert_eq!(ranks(&rows), vec![Some(1), None, Some(2)]);
        assert_eq!(moved(&rows, 2, 0)[0].0, "lastfm");
    }
}
