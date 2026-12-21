//! The shapes the fork's Settings tabs are drawn from, as `AiSettings.svelte` and
//! `AlignSettings.svelte` copy them from `SettingsDialog.svelte` (`GROUP`, `LABEL`, `CARD`, the
//! `row` snippet): the same look as `settings::rows`, whose types stay private to Settings, with
//! the fork's strings and a dropdown whose choices are made at run time (models, languages).

use std::rc::Rc;

use gpui::{
    div, prelude::*, px, AnyElement, App, Div, ElementId, FontWeight, SharedString, Window,
};
use gpui_component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_component::popover::Popover;
use gpui_component::{ActiveTheme as _, Disableable as _};

use crate::theme;
use crate::ui::{motion, widgets};

/// One row of a card: a title and hint on the left, its control on the right, a block under both.
pub(in crate::ui::fork) struct Row {
    title: String,
    desc: Option<String>,
    control: Option<AnyElement>,
    below: Option<AnyElement>,
    tall: bool,
}

impl Row {
    pub fn new(title: String) -> Self {
        Row { title, desc: None, control: None, below: None, tall: false }
    }
    pub fn desc(mut self, desc: impl Into<String>) -> Self {
        self.desc = Some(desc.into());
        self
    }
    pub fn control(mut self, el: impl IntoElement) -> Self {
        self.control = Some(el.into_any_element());
        self
    }
    pub fn below(mut self, el: impl IntoElement) -> Self {
        self.below = Some(el.into_any_element());
        self
    }
    pub fn below_opt(mut self, el: Option<AnyElement>) -> Self {
        self.below = el;
        self
    }
    /// The control at the top of the text, for a hint long enough to wrap.
    pub fn tall(mut self) -> Self {
        self.tall = true;
        self
    }

    pub fn render(self, cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let desc = self.desc.map(|d| {
            div().mt_1().max_w(px(560.)).text_xs().line_height(px(19.5)).text_color(muted).child(d)
        });
        let text = div()
            .min_w_0()
            .flex_1()
            .child(div().min_w_0().text_sm().font_weight(FontWeight::MEDIUM).child(self.title))
            .children(desc);
        let top = div()
            .flex()
            .when(self.tall, |d| d.items_start())
            .when(!self.tall, |d| d.items_center())
            .justify_between()
            .gap_6()
            .child(text)
            .children(self.control.map(|c| div().flex_none().child(c)));
        div()
            .px_4()
            .py(px(14.))
            .child(top)
            .children(self.below.map(|b| div().mt_3().child(b)))
            .into_any_element()
    }
}

/// A labelled card of rows (`GROUP`, `LABEL`, `CARD`).
pub(in crate::ui::fork) fn group(label: String, rows: Vec<Row>, cx: &App) -> Div {
    let theme = cx.theme();
    let rule = theme.border.opacity(0.6);
    let n = rows.len();
    let card = div()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(theme::radius_xl())
        .border_1()
        .border_color(theme.border)
        .bg(theme::extra(cx).card)
        .children(rows.into_iter().enumerate().map(|(i, r)| {
            div().when(i + 1 < n, |d| d.border_b_1().border_color(rule)).child(r.render(cx))
        }));
    div()
        .child(
            div()
                .mb_2()
                .px_1()
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(label.to_uppercase()),
        )
        .child(card)
}

/// The tab's column of groups, `mb-7` apart.
pub(in crate::ui::fork) fn page() -> Div {
    div().w_full().flex().flex_col().gap_7()
}

/// A small outlined button (`variant="outline" size="sm"`), dead while `off`.
pub(in crate::ui::fork) fn outline(id: impl Into<ElementId>, label: String, off: bool) -> Button {
    widgets::button(id)
        .outline()
        .label(label)
        .px_3()
        .flex_none()
        .disabled(off)
        .when(off, |b| b.cursor_default())
}

/// A small filled button (`size="sm"`), dead while `off`.
pub(in crate::ui::fork) fn primary(id: impl Into<ElementId>, label: String, off: bool) -> Button {
    widgets::button(id)
        .primary()
        .label(label)
        .px_3()
        .flex_none()
        .disabled(off)
        .when(off, |b| b.cursor_default())
}

/// One choice of a [`select`].
pub(in crate::ui::fork) struct Choice {
    pub value: String,
    pub label: String,
    /// A quiet word at the row's end (a model that reasons).
    pub note: Option<String>,
}

impl Choice {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Choice { value: value.into(), label: label.into(), note: None }
    }
}

/// A dropdown (shadcn's Select, `w-56`): the choice on a pill, the list under it on a click,
/// scrolling when long. `open` and `on_open` keep which one is open in the page.
#[allow(clippy::too_many_arguments)]
pub(in crate::ui::fork) fn select(
    id: &'static str,
    choices: Vec<Choice>,
    current: &str,
    open: bool,
    on_open: impl Fn(bool, &mut App) + 'static,
    pick: impl Fn(String, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let label = choices.iter().find(|c| c.value == current).map(|c| c.label.clone());
    let label = label.unwrap_or_else(|| current.to_owned());
    let turn = motion::follow(
        motion::key(id, "turn"),
        open,
        motion::normal(cx),
        motion::moving(cx),
        true,
        window,
        cx,
    );
    let theme = cx.theme();
    let (fg, muted, input) = (theme.foreground, theme.muted_foreground, theme.input);
    let variant = ButtonCustomVariant::new(cx)
        .color(input.opacity(0.3))
        .foreground(fg)
        .hover(input.opacity(0.5))
        .active(input.opacity(0.5));
    let trigger = widgets::button(motion::key(id, "select"))
        .custom(variant)
        .h_9()
        .w(px(224.))
        .px_3()
        .border_1()
        .border_color(input)
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().truncate().text_sm().child(label))
                .child(
                    widgets::icon("ArrowDown01Icon")
                        .size_4()
                        .flex_none()
                        .text_color(muted)
                        .with_transformation(gpui::Transformation::rotate(gpui::Radians(
                            std::f32::consts::PI * turn,
                        ))),
                ),
        );
    let on_open = Rc::new(on_open);
    let pick = Rc::new(pick);
    let current = current.to_owned();
    let close = on_open.clone();
    Popover::new(motion::key(id, "list"))
        .anchor(gpui::Anchor::TopRight)
        .open(open)
        .on_open_change(move |open, _, cx| on_open(*open, cx))
        .trigger(trigger)
        .p_1()
        .rounded(theme::radius_xl())
        .content(move |_, _, _| {
            let rows = choices.iter().enumerate().map(|(n, c)| {
                let on = c.value == current;
                let (value, label, note) = (c.value.clone(), c.label.clone(), c.note.clone());
                let (pick, close) = (pick.clone(), close.clone());
                motion::hovered(motion::key((id, n), "item"), move |h, _, cx| {
                    let theme = cx.theme();
                    let el = div()
                        .id(motion::key((id, n), "row"))
                        .min_h_8()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .rounded(theme::radius_md())
                        .bg(theme.accent.opacity(h.t))
                        .cursor_pointer()
                        .text_sm()
                        .child(div().flex_1().min_w_0().truncate().child(label))
                        .children(note.map(|n| {
                            div()
                                .flex_none()
                                .text_size(px(10.))
                                .text_color(theme.muted_foreground)
                                .child(n)
                        }))
                        .when(on, |d| {
                            d.child(
                                widgets::icon("Tick02Icon")
                                    .size_4()
                                    .flex_none()
                                    .text_color(theme.foreground),
                            )
                        })
                        .on_click(move |_, window, cx| {
                            close(false, cx);
                            pick(value.clone(), window, cx);
                        });
                    h.track(el).into_any_element()
                })
            });
            div()
                .id(SharedString::from(format!("{id}-choices")))
                .w(px(256.))
                .max_h(px(320.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .children(rows)
        })
        .into_any_element()
}
