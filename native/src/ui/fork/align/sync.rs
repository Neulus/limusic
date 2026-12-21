//! The lyrics source picker's Auto-sync row (`LyricsAutoSync.svelte`): whether the aligner is
//! timing this song, how far it got, what "pick lyrics by listening" decided, a retry after a
//! failure, and the way to its Settings tab.

use std::time::Instant;

use gpui::{div, prelude::*, px, AnyElement, App, FontWeight, SharedString, Window};
use gpui_component::ActiveTheme as _;

use super::{hub, settings::job_line};
use crate::i18n::{ft, ftf};
use crate::ui::settings::Tab;
use crate::ui::{motion, widgets};

/// The song's sync state as the engine has it now: the picker opened, or its lyrics changed (a
/// source change can change how many lines carry the aligner's timing). Events keep it after.
pub(in crate::ui) fn want_song(video_id: &str, cx: &mut App) {
    let hub = hub(cx);
    if !hub.read(cx).active() {
        return;
    }
    let Some(a) = limusic_core::align::get() else { return };
    let v = serde_json::to_value(a.song_state(video_id)).unwrap_or_default();
    let Some(s) = super::SongState::of(&v) else { return };
    hub.update(cx, |h, cx| {
        h.songs.insert(video_id.to_owned(), s);
        cx.notify();
    });
}

/// The row, drawn in the picker above the timing nudge; `close` shuts the picker. `since` turns
/// the loader.
pub(in crate::ui) fn sync_row(
    video_id: &str,
    since: Instant,
    close: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let hub = hub(cx);
    let h = hub.read(cx);
    let theme = cx.theme();
    let (muted, primary, danger, border) =
        (theme.muted_foreground, theme.primary, theme.danger, theme.border);
    let cfg = &h.config;
    let active = h.active();
    let song = h.songs.get(video_id).filter(|_| active).cloned();
    let job =
        h.status.as_ref().and_then(|s| s.job.clone()).filter(|j| active && j.video_id == video_id);
    let busy = job.is_some() || song.as_ref().is_some_and(|s| s.busy);
    let error = song.as_ref().and_then(|s| s.error.clone()).filter(|_| !busy);
    let status = if !active {
        Some(ft("align.mode_off"))
    } else if let Some(job) = &job {
        Some(if job.stage == "encode" {
            job_line(job)
        } else {
            ft(&format!("align.stage_{}", job.stage))
        })
    } else if busy {
        Some(ft("align.sync.queued"))
    } else if let Some(e) = &error {
        Some(ftf("align.sync.error", &[("error", e)]))
    } else if let Some(s) = song.as_ref().filter(|s| s.timed_lines > 0) {
        Some(ftf(
            "align.sync.timed",
            &[("timed", &s.timed_lines.to_string()), ("lines", &s.lines.to_string())],
        ))
    } else {
        (song.is_some() && cfg.mode != limusic_core::align::config::Mode::Off)
            .then(|| ft("align.sync.untimed"))
    };
    let pick = song.as_ref().and_then(|s| s.pick.clone()).filter(|_| !busy && error.is_none());
    let pick = pick.map(|p| {
        ftf(
            &format!("align.sync.pick_{}", p.verdict),
            &[("shown", &p.shown), ("chosen", p.chosen.as_deref().unwrap_or(""))],
        )
    });
    let timed = song.as_ref().is_some_and(|s| s.timed_lines > 0);

    let mark = if busy {
        window.request_animation_frame();
        div().size_4().flex_none().child(motion::loader(since, 16., primary, motion::still(cx)))
    } else {
        div().size_4().flex_none().child(
            widgets::icon("AudioWave01Icon").size_4().text_color(if timed {
                primary
            } else {
                muted
            }),
        )
    };
    let line = |text: String, color| div().truncate().text_color(color).child(text);
    let retry = error.is_some().then(|| {
        let id = video_id.to_owned();
        let hub = hub.clone();
        widgets::button("align-sync-retry")
            .outline()
            .label(ft("align.sync.retry"))
            .px_3()
            .flex_none()
            .on_click(move |_, _, cx| {
                // Shown as queued at once; the engine's event says how it went.
                hub.update(cx, |h, cx| {
                    if let Some(s) = h.songs.get_mut(&id) {
                        s.error = None;
                        s.busy = true;
                    }
                    cx.notify();
                });
                limusic_core::align::retry(&crate::ui::nav::state(cx), &id);
            })
    });
    let settings = widgets::icon_button(
        "align-sync-settings",
        "Settings02Icon",
        16.,
        ft("align.sync.settings"),
        muted,
        cx,
        move |_, window, cx| {
            close(window, cx);
            crate::ui::fork::open_settings(Tab::Align, window, cx);
        },
    )
    .mr(px(-6.))
    .flex_none();
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_3()
        .border_t_1()
        .border_color(border)
        .px_4()
        .py(px(10.))
        .child(mark)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div().text_sm().font_weight(FontWeight::MEDIUM).child(ft("align.sync.label")),
                )
                .child(
                    div()
                        .id(SharedString::from("align-sync-status"))
                        .text_xs()
                        .line_height(px(16.5))
                        .children(
                            status.map(|s| line(s, if error.is_some() { danger } else { muted })),
                        )
                        .children(pick.map(|p| line(p, muted))),
                ),
        )
        .children(retry)
        .child(settings)
        .into_any_element()
}
