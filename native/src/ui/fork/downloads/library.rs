//! Library ▸ Downloads (`DownloadsLibrary.svelte`): what is downloading and waiting, with its
//! progress and a cancel; what failed, to retry or let go; and the downloaded songs, played from
//! here, filtered, shown in the file manager or deleted. Its rows are rows of Library's own list,
//! which asks this tab for them (`layout`) and draws each through `row`.

use std::hash::{DefaultHasher, Hash, Hasher};

use gpui::{
    div, prelude::*, px, relative, AnyElement, App, Context, Div, Entity, FontWeight, SharedString,
    Subscription, Window,
};
use gpui_component::button::ButtonVariants as _;
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Disableable as _, Icon};
use innertube::SongItem;
use limusic_core::downloads::store::DownloadRecord;

use super::{bytes, model, percent, Model};
use crate::i18n::{ft, ftf, t};
use crate::theme;
use crate::ui::detail::play_source;
use crate::ui::library::{filter_input, query};
use crate::ui::tracks::{self, Hi, RowOpts};
use crate::ui::widgets::{button, cover, danger, danger_icon, icon, icon_button};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Row {
    /// How much is downloaded and where, with the queue's and the folder's buttons.
    Summary,
    ActiveHead,
    /// The n-th song downloading or waiting, by its place in the snapshot.
    Active(usize),
    FailedHead,
    Failed(usize),
    /// Play all, Shuffle, the count and the filter.
    Bar,
    /// The n-th downloaded song the filter lets through.
    Song(usize),
    /// Nothing downloaded and nothing under way.
    Empty,
}

/// The tab's part of Library: the filter and the rows as last laid out.
pub struct LibTab {
    model: Entity<Model>,
    filter: Entity<InputState>,
    rows: Vec<Row>,
    /// The snapshot's places of the downloaded songs the filter lets through, in its order.
    shown: Vec<usize>,
    _subs: Vec<Subscription>,
}

impl LibTab {
    /// `changed` runs on the page whenever the downloads or the filter move: the page lays out
    /// again if this tab is the one on screen.
    pub fn new<V: 'static>(
        window: &mut Window,
        cx: &mut Context<V>,
        changed: fn(&mut V, &mut Context<V>),
    ) -> Self {
        let model = model(cx);
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("common.search_your_music")));
        let subs = vec![
            cx.observe(&model, move |this, _, cx| changed(this, cx)),
            cx.subscribe(&filter, move |this, _, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    changed(this, cx)
                }
            }),
        ];
        LibTab { model, filter, rows: Vec::new(), shown: Vec::new(), _subs: subs }
    }

    /// The rows, each by a key that changes when its kind or song does, so the list measures
    /// again only what moved.
    pub fn layout(&mut self, cx: &App) -> Vec<u64> {
        let snap = self.model.read(cx).snapshot();
        let q = query(&self.filter, cx);
        let of = |f: fn(&DownloadRecord) -> bool| -> Vec<usize> {
            snap.items.iter().enumerate().filter(|(_, r)| f(r)).map(|(i, _)| i).collect()
        };
        let active = of(|r| matches!(r.status.as_str(), "downloading" | "queued"));
        let failed = of(|r| matches!(r.status.as_str(), "failed" | "cancelled"));
        let done = of(|r| r.status == "completed");
        let holds = |r: &DownloadRecord| {
            q.is_empty()
                || r.title.to_lowercase().contains(&q)
                || r.artists.to_lowercase().contains(&q)
                || r.album.as_deref().unwrap_or("").to_lowercase().contains(&q)
        };
        self.shown = done.iter().copied().filter(|&i| holds(&snap.items[i])).collect();
        let mut rows = vec![Row::Summary];
        if !active.is_empty() {
            rows.push(Row::ActiveHead);
            rows.extend(active.iter().map(|&i| Row::Active(i)));
        }
        if !failed.is_empty() {
            rows.push(Row::FailedHead);
            rows.extend(failed.iter().map(|&i| Row::Failed(i)));
        }
        if !done.is_empty() {
            rows.push(Row::Bar);
            rows.extend((0..self.shown.len()).map(Row::Song));
        } else if active.is_empty() && failed.is_empty() {
            rows.push(Row::Empty);
        }
        let keys = rows
            .iter()
            .map(|row| {
                let mut h = DefaultHasher::new();
                let id = match *row {
                    Row::Active(i) | Row::Failed(i) => snap.items.get(i),
                    Row::Song(k) => self.shown.get(k).and_then(|&i| snap.items.get(i)),
                    _ => None,
                };
                (std::mem::discriminant(row), id.map(|r| &r.video_id)).hash(&mut h);
                h.finish()
            })
            .collect();
        self.rows = rows;
        keys
    }

    /// Row `ix` of the tab; `now` is the song playing, lit in the list.
    pub fn row(&self, ix: usize, now: Option<&str>, window: &Window, cx: &App) -> AnyElement {
        let Some(&row) = self.rows.get(ix) else { return div().into_any_element() };
        let m = self.model.read(cx);
        let snap = m.snapshot();
        // The rows' sections are cards, a row each: the first and last close it.
        let first =
            ix > 0 && !matches!(self.rows.get(ix - 1), Some(Row::Active(_) | Row::Failed(_)));
        let last = !matches!(self.rows.get(ix + 1), Some(Row::Active(_) | Row::Failed(_)));
        let el = match row {
            Row::Summary => self.summary(m, cx),
            Row::ActiveHead => {
                let n = self.rows.iter().filter(|r| matches!(r, Row::Active(_))).count();
                heading(ftf("downloads.active_heading", &[("count", &n.to_string())]), None, cx)
            }
            Row::FailedHead => {
                let n = self.rows.iter().filter(|r| matches!(r, Row::Failed(_))).count();
                let clear = button("dl-clear-failed")
                    .custom(danger(cx))
                    .label(ft("downloads.clear_failed"))
                    .px_3()
                    .on_click(|_, _, cx| super::clear_failed(cx));
                heading(
                    ftf("downloads.failed_heading", &[("count", &n.to_string())]),
                    Some(clear.into_any_element()),
                    cx,
                )
            }
            Row::Active(i) => match snap.items.get(i) {
                Some(rec) => piece(first, last, active_row(rec, m, cx), cx),
                None => div(),
            },
            Row::Failed(i) => match snap.items.get(i) {
                Some(rec) => piece(first, last, failed_row(rec, cx), cx),
                None => div(),
            },
            Row::Bar => self.bar(cx),
            Row::Song(k) => return self.song(k, now, window, cx),
            Row::Empty => empty(cx),
        };
        div().w_full().px_6().child(el).into_any_element()
    }

    /// The downloaded songs the filter shows, as one list to play.
    fn songs(&self, cx: &App) -> Vec<SongItem> {
        let snap = self.model.read(cx).snapshot();
        self.shown.iter().filter_map(|&i| snap.items.get(i)).map(|r| r.song.clone()).collect()
    }

    fn summary(&self, m: &Model, cx: &App) -> Div {
        let theme = cx.theme();
        let (muted, primary, border) = (theme.muted_foreground, theme.primary, theme.border);
        let snap = m.snapshot();
        let active = snap.items.iter().any(super::active);
        let failed = snap
            .items
            .iter()
            .filter(|r| matches!(r.status.as_str(), "failed" | "cancelled"))
            .count();
        let paused = snap.paused;
        let dir = m.config().map(|c| c.resolved_dir.clone()).filter(|d| !d.is_empty());
        let outline = |id: &'static str, name: &'static str, label: String| {
            button(id).outline().icon(Icon::new(Hi(name))).label(label).px_3()
        };
        let mut buttons = div().flex().flex_wrap().items_center().gap_2();
        if active || paused {
            let (name, key) = if paused {
                ("PlayIcon", "downloads.resume_queue")
            } else {
                ("PauseIcon", "downloads.pause_queue")
            };
            buttons = buttons.child(
                outline("dl-pause", name, ft(key))
                    .on_click(move |_, _, cx| super::set_paused(!paused, cx)),
            );
        }
        if failed > 0 {
            buttons = buttons.child(
                outline(
                    "dl-retry-all",
                    "RefreshIcon",
                    ftf("downloads.retry_all_failed", &[("count", &failed.to_string())]),
                )
                .on_click(|_, _, cx| super::retry_all_failed(cx)),
            );
        }
        buttons = buttons
            .child(
                outline("dl-folder", "FolderOpenIcon", ft("downloads.folder_open"))
                    .on_click(|_, _, cx| super::open_folder(None, cx)),
            )
            .child(
                outline("dl-settings", "Settings01Icon", ft("downloads.open_settings"))
                    .on_click(|_, window, cx| super::open_settings(window, cx)),
            );
        let total = ftf(
            "downloads.storage_summary",
            &[("count", &snap.completed_count.to_string()), ("size", &bytes(snap.total_bytes))],
        );
        div().pb_5().child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_3()
                .rounded(theme::radius_xl())
                .border_1()
                .border_color(border)
                .bg(theme::extra(cx).card.opacity(0.4))
                .p_4()
                .child(
                    div()
                        .min_w_0()
                        .flex_basis(px(180.))
                        .flex_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .font_weight(FontWeight::MEDIUM)
                                .child(
                                    icon("Download01Icon").size_4().flex_none().text_color(primary),
                                )
                                .child(div().min_w_0().child(total)),
                        )
                        .children(dir.map(|d| {
                            div()
                                .id("dl-dir")
                                .mt(px(2.))
                                .truncate()
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .text_color(muted)
                                .tooltip({
                                    let d = d.clone();
                                    move |window, cx| {
                                        gpui_component::tooltip::Tooltip::new(d.clone())
                                            .build(window, cx)
                                    }
                                })
                                .child(d)
                        })),
                )
                .child(buttons),
        )
    }

    fn bar(&self, cx: &App) -> Div {
        let muted = cx.theme().muted_foreground;
        let none = self.shown.is_empty();
        let model = self.model.clone();
        let shown = self.shown.clone();
        let play = move |shuffle: bool| {
            let (model, shown) = (model.clone(), shown.clone());
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                let snap = model.read(cx).snapshot();
                let songs = shown.iter().filter_map(|&i| snap.items.get(i)).map(|r| r.song.clone());
                let src = (songs.collect(), None, ft("downloads.library_tab"), None);
                play_source(src, None, shuffle, None, cx);
            }
        };
        div()
            .pt_1()
            .pb_3()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        button("dl-play-all")
                            .primary()
                            .icon(Icon::new(Hi("PlayIcon")))
                            .label(t("common.play_all"))
                            .px_3()
                            .disabled(none)
                            .on_click(play(false)),
                    )
                    .child(
                        button("dl-shuffle")
                            .outline()
                            .icon(Icon::new(Hi("ShuffleIcon")))
                            .label(t("common.shuffle"))
                            .px_3()
                            .disabled(none)
                            .on_click(play(true)),
                    )
                    .child(div().ml_1().text_xs().text_color(muted).child(ftf(
                        "downloads.completed_heading",
                        &[("count", &self.shown.len().to_string())],
                    ))),
            )
            .child(filter_input(&self.filter, cx))
    }

    fn song(&self, k: usize, now: Option<&str>, window: &Window, cx: &App) -> AnyElement {
        let snap = self.model.read(cx).snapshot();
        let Some(rec) = self.shown.get(k).and_then(|&i| snap.items.get(i)) else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        // `sm:inline`: the format chip goes first when the page is narrow.
        let room = f32::from(window.viewport_size().width) - crate::ui::sidebar::width(window);
        let chip = (room >= 640.).then(|| {
            let path = rec.file_path.clone();
            div()
                .id(SharedString::from(format!("dl-fmt-{k}")))
                .flex_none()
                .rounded(theme::radius_sm())
                .bg(theme.muted)
                .px(px(6.))
                .py(px(2.))
                .font_family(theme.mono_font_family.clone())
                .text_size(px(10.))
                .text_color(muted)
                .child(format!("{} · {}", rec.format, bytes(rec.file_size)).to_uppercase())
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(path.clone()).build(window, cx)
                })
        });
        let path = rec.file_path.clone();
        let reveal = icon_button(
            SharedString::from(format!("dl-reveal-{k}")),
            "FolderOpenIcon",
            16.,
            ft("downloads.action_reveal"),
            muted,
            cx,
            move |_, _, cx| super::reveal(&path, cx),
        );
        let id = rec.video_id.clone();
        let delete = icon_button(
            SharedString::from(format!("dl-delete-{k}")),
            "Delete02Icon",
            16.,
            ft("downloads.action_delete"),
            muted,
            cx,
            move |_, _, cx| super::remove(id.clone(), true, cx),
        )
        .custom(danger_icon(muted, cx));
        let songs = self.songs(cx);
        let row = tracks::track_row(
            SharedString::from(format!("dl-song-{k}")),
            &rec.song,
            RowOpts {
                index: Some(k),
                active: now == Some(rec.video_id.as_str()),
                ..Default::default()
            },
            tracks::From::List,
            cx,
            move |_, cx| {
                let src = (songs.clone(), None, ft("downloads.library_tab"), None);
                play_source(src, Some(k), false, None, cx);
            },
        );
        div()
            .w_full()
            .px_6()
            .flex()
            .items_center()
            .gap_1()
            .child(div().flex_1().min_w_0().child(row))
            .children(chip)
            .child(reveal)
            .child(delete)
            .into_any_element()
    }
}

/// A section's uppercase heading, with its action at the right.
fn heading(label: String, action: Option<AnyElement>, cx: &App) -> Div {
    div()
        .pb_2()
        .px_1()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().muted_foreground)
                .child(label.to_uppercase()),
        )
        .children(action.map(|a| div().flex_none().child(a)))
}

/// One row of a bordered card (`divide-y rounded-xl border bg-card`): `first` and `last` round
/// and close it, a hairline between rows, the card's room under the last.
fn piece(first: bool, last: bool, content: Div, cx: &App) -> Div {
    let theme = cx.theme();
    let r = theme::radius_xl();
    div().when(last, |d| d.pb_5()).child(
        div()
            .bg(theme::extra(cx).card)
            .border_x_1()
            .border_color(theme.border)
            .when(first, |d| d.border_t_1().rounded_t(r))
            .when(last, |d| d.border_b_1().rounded_b(r))
            .child(content)
            .when(!last, |d| d.child(div().mx_4().h(px(1.)).bg(theme.border.opacity(0.6)))),
    )
}

/// A song downloading or waiting: its cover, title, what it is doing and a bar of how far.
fn active_row(rec: &DownloadRecord, m: &Model, cx: &App) -> Div {
    let theme = cx.theme();
    let (muted, primary) = (theme.muted_foreground, theme.primary);
    let progress = m.progress(&rec.video_id);
    let pct = progress.and_then(percent);
    let phase = match (rec.status.as_str(), progress) {
        ("queued", _) => ft("downloads.phase_queued"),
        (_, None) => ft("downloads.phase_resolving"),
        (_, Some(p)) => match p.phase.as_str() {
            "resolving" => ft("downloads.phase_resolving"),
            "converting" => ft("downloads.phase_converting"),
            "tagging" => ft("downloads.phase_tagging"),
            _ => {
                let speed = if p.speed_bps > 0 {
                    format!(" · {}/s", bytes(p.speed_bps))
                } else {
                    String::new()
                };
                match (pct, p.total_bytes) {
                    (Some(pct), Some(total)) => {
                        format!("{pct}% · {} / {}{speed}", bytes(p.bytes_downloaded), bytes(total))
                    }
                    _ => format!(
                        "{} · {}{speed}",
                        ft("downloads.phase_downloading"),
                        bytes(p.bytes_downloaded)
                    ),
                }
            }
        },
    };
    let track =
        div().mt(px(6.)).h(px(6.)).w_full().overflow_hidden().rounded_full().bg(theme.muted);
    let track = match pct {
        Some(p) => {
            track.child(div().h_full().rounded_full().bg(primary).w(relative(p as f32 / 100.)))
        }
        // No size known yet: a third of the bar, still (rule 2; the web pulses it).
        None if rec.status == "downloading" => {
            track.child(div().h_full().rounded_full().bg(primary.opacity(0.7)).w(relative(1. / 3.)))
        }
        None => track,
    };
    let id = rec.video_id.clone();
    div()
        .flex()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        .when(rec.thumbnail.is_some(), |d| {
            d.child(cover(&rec.song, 40., theme::radius_md(), 96, cx))
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child(rec.title.clone()),
                        )
                        .when(rec.auto_downloaded, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .rounded(theme::radius_4xl())
                                    .bg(primary.opacity(0.1))
                                    .px(px(6.))
                                    .py(px(2.))
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(primary)
                                    .child(ft("downloads.badge_auto")),
                            )
                        }),
                )
                .child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("{} · {phase}", rec.artists)),
                )
                .child(track),
        )
        .child(
            icon_button(
                SharedString::from(format!("dl-cancel-{}", rec.video_id)),
                "Cancel01Icon",
                16.,
                ft("downloads.action_cancel"),
                muted,
                cx,
                move |_, _, cx| super::cancel(id.clone(), cx),
            )
            .flex_none(),
        )
}

/// A song that failed or was cancelled: why, a retry, and a cross to let it go.
fn failed_row(rec: &DownloadRecord, cx: &App) -> Div {
    let theme = cx.theme();
    let (muted, danger_ink) = (theme.muted_foreground, theme.danger);
    let why = match rec.error.as_deref() {
        Some(e) => format!("{} · {e}", rec.artists),
        None => rec.artists.clone(),
    };
    let (retry_id, remove_id) = (rec.video_id.clone(), rec.video_id.clone());
    div()
        .flex()
        .items_center()
        .gap_3()
        .px_4()
        .py(px(10.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(rec.title.clone()),
                )
                .child(div().truncate().text_xs().text_color(danger_ink).child(why)),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    button(SharedString::from(format!("dl-retry-{}", rec.video_id)))
                        .outline()
                        .icon(Icon::new(Hi("RefreshIcon")))
                        .label(ft("downloads.action_retry"))
                        .px_3()
                        .on_click(move |_, _, cx| super::retry(retry_id.clone(), cx)),
                )
                .child(
                    icon_button(
                        SharedString::from(format!("dl-forget-{}", rec.video_id)),
                        "Cancel01Icon",
                        16.,
                        ft("downloads.action_remove_record"),
                        muted,
                        cx,
                        move |_, _, cx| super::remove(remove_id.clone(), false, cx),
                    )
                    .custom(danger_icon(muted, cx)),
                ),
        )
}

/// Nothing yet: what downloads are, and the way to their settings.
fn empty(cx: &App) -> Div {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    div().pb_6().child(
        div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .rounded(theme::radius_xl())
            .border_1()
            .border_dashed()
            .border_color(theme.border)
            .px_6()
            .py_12()
            .child(icon("Download01Icon").size_8().mb_3().text_color(muted.opacity(0.5)))
            .child(
                div()
                    .w_full()
                    .text_center()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(ft("downloads.empty_title")),
            )
            .child(
                div()
                    .mt_1()
                    .w_full()
                    .max_w(px(448.))
                    .text_center()
                    .text_xs()
                    .text_color(muted)
                    .child(ft("downloads.empty_hint")),
            )
            .child(
                button("dl-empty-settings")
                    .outline()
                    .mt_4()
                    .icon(Icon::new(Hi("Settings01Icon")))
                    .label(ft("downloads.open_settings"))
                    .px_3()
                    .on_click(|_, window, cx| super::open_settings(window, cx)),
            ),
    )
}
