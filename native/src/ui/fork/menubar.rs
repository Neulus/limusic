use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, AnyElement, AnyView, App, Bounds, ClickEvent, Context, Div, Entity,
    FocusHandle, FontWeight, Global, Hsla, Pixels, ScrollEvent, Stateful, StyleRefinement,
    Subscription, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind,
    WindowOptions,
};
use gpui_base::ElementExt as _;
use gpui_component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_component::slider::{SliderEvent, SliderState};
use gpui_component::tooltip::Tooltip;
use gpui_component::ActiveTheme as _;
use innertube::{Rating, SongItem};
use limusic_core::rt;
use limusic_core::state::AppState;
use tray_icon::MouseButtonState;

use super::{glass, MENUBAR_TITLE_KEY};
use crate::i18n::{ft, t};
use crate::model::Tick;
use crate::theme;
use crate::tray;
use crate::ui::nav::Ui;
use crate::ui::wave::{self, Wave};
use crate::ui::widgets::{self, Scroll};
use crate::ui::{bar, engine, episode, keys, mini, motion, nav, rating, show_main, Main, Models};

mod card_window;

use card_window::{Anchor, CardWindow};

const TITLE_CHARS: usize = 32;
const WIDTH: f32 = 340.;
const COLLAPSED_HEIGHT: f32 = 156.;
const UPCOMING_ROWS: usize = 25;
const REOPEN_GUARD: Duration = Duration::from_millis(150);

#[derive(Clone, Copy)]
enum Popover {
    Open(WindowHandle<MenuBarPlayer>),
    Closed { since: Option<Instant> },
}

impl Default for Popover {
    fn default() -> Self {
        Popover::Closed { since: None }
    }
}

impl Global for Popover {}

pub fn is(window: &Window, cx: &App) -> bool {
    match cx.try_global::<Popover>() {
        Some(Popover::Open(player)) => player.window_id() == window.window_handle().window_id(),
        Some(Popover::Closed { .. }) | None => false,
    }
}

pub fn on_status_item(state: MouseButtonState, cx: &mut App) {
    let popover = *cx.default_global::<Popover>();
    match (state, popover) {
        (MouseButtonState::Down, Popover::Open(player)) => {
            let _ = player.update(cx, |_, window, cx| dismiss(window, cx));
        }
        (MouseButtonState::Down, Popover::Closed { since }) => {
            if since.is_none_or(|since| since.elapsed() >= REOPEN_GUARD) {
                open(cx);
            }
        }
        (MouseButtonState::Up, Popover::Open(_)) => highlight(true),
        (MouseButtonState::Up, Popover::Closed { .. }) => highlight(false),
    }
}

pub fn retitle(cx: &App) {
    let shown = nav::state(cx).db.get_setting(MENUBAR_TITLE_KEY).as_deref() == Some("true");
    let playback = cx.global::<Ui>().playback.read(cx);
    let title = playback.now.as_ref().filter(|_| shown).map(menu_bar_title).unwrap_or_default();
    tray::set_title(&title);
}

fn menu_bar_title(song: &SongItem) -> String {
    let artists = song.artists.trim();
    let line = if artists.is_empty() {
        song.title.clone()
    } else {
        format!("{} — {artists}", song.title)
    };
    if line.chars().count() <= TITLE_CHARS {
        return line;
    }
    let kept: String = line.chars().take(TITLE_CHARS - 1).collect();
    format!("{}…", kept.trim_end())
}

fn highlight(lit: bool) {
    if let Some(button) = tray::status_button() {
        button.highlight(lit);
    }
}

fn open(cx: &mut App) {
    let Some(anchor) = tray::status_button().and_then(|button| Anchor::of(&button)) else { return };
    let models = cx.global::<Main>().models.clone();
    let opened = cx.open_window(window_options(), |window, cx| {
        cx.new(|cx| MenuBarPlayer::new(models, window, cx))
    });
    let player = match opened {
        Ok(player) => player,
        Err(e) => return tracing::error!("menu bar player: the window would not open: {e:#}"),
    };
    cx.set_global(Popover::Open(player));
    let dark = forced_dark(cx);
    cx.spawn(async move |cx| {
        let Ok(card) = player.update(cx, |this, _, _| this.card.clone()) else { return };
        card.style(dark);
        card.hang_under(anchor);
        highlight(true);
        let _ = player.update(cx, |_, window, _| window.activate_window());
    })
    .detach();
}

fn dismiss(window: &mut Window, cx: &mut App) {
    if is(window, cx) {
        cx.set_global(Popover::Closed { since: Some(Instant::now()) });
        highlight(false);
        window.remove_window();
    }
}

fn forced_dark(cx: &App) -> Option<bool> {
    let db = &nav::state(cx).db;
    if db.get_setting(theme::THEME_KEY).as_deref() == Some("amoled") {
        return Some(true);
    }
    glass::forced(db.get_setting(theme::MODE_KEY).as_deref())
}

fn window_options() -> WindowOptions {
    let size = gpui::size(px(WIDTH), px(COLLAPSED_HEIGHT));
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin: Default::default(), size })),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        inactive_frame_interval: None,
        ..Default::default()
    }
}

#[derive(Clone, Copy)]
struct GlassInk {
    text: Hsla,
    muted: Hsla,
    wash: Hsla,
}

impl GlassInk {
    fn new(cx: &App) -> Self {
        let text = cx.theme().foreground;
        GlassInk { text, muted: text.opacity(0.68), wash: text.opacity(glass::INK_WASH) }
    }
}

#[derive(Clone, Copy)]
enum Emphasis {
    Muted,
    Plain,
    Selected,
}

impl Emphasis {
    fn toggled(on: bool) -> Self {
        if on {
            Emphasis::Selected
        } else {
            Emphasis::Muted
        }
    }
}

fn glass_button(
    id: &'static str,
    icon: &'static str,
    label: String,
    emphasis: Emphasis,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let ink = GlassInk::new(cx);
    let (color, resting) = match emphasis {
        Emphasis::Muted => (ink.muted, None),
        Emphasis::Plain => (ink.text, None),
        Emphasis::Selected => (ink.text, Some(ink.wash)),
    };
    let variant = ButtonCustomVariant::new(cx)
        .color(cx.theme().transparent)
        .foreground(color)
        .hover(ink.wash)
        .active(ink.wash);
    let button = widgets::icon_button(id, icon, 16., label.clone(), color, cx, on_click)
        .custom(variant)
        .when_some(resting, |button, wash| button.bg(wash));
    labelled(id, label, button)
}

fn labelled(id: &'static str, label: String, button: Button) -> Stateful<Div> {
    div()
        .id(motion::key(id, "label"))
        .flex_none()
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        .child(button)
}

fn marquee(
    scroll: &Scroll,
    text: String,
    track: u64,
    size: f32,
    weight: FontWeight,
    window: &mut Window,
    cx: &App,
) -> Div {
    let (still, moving) = (text.clone(), text.clone());
    scroll
        .line(
            &text,
            track,
            size,
            weight,
            window,
            cx,
            move || div().min_w_0().truncate().child(still).into_any_element(),
            move |_| div().whitespace_nowrap().child(moving.clone()).into_any_element(),
        )
        .text_size(px(size))
        .font_weight(weight)
}

pub struct MenuBarPlayer {
    state: Arc<AppState>,
    models: Models,
    card: CardWindow,
    focus: FocusHandle,
    _keys: Subscription,
    seek: Entity<SliderState>,
    seek_drag: Option<f32>,
    seek_wave: Entity<Wave>,
    volume: Entity<SliderState>,
    volume_held: bool,
    volume_wheel: Pixels,
    title: Scroll,
    artists: Scroll,
    content_height: Pixels,
    queue_open: bool,
}

impl MenuBarPlayer {
    fn new(models: Models, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let playback = models.playback.read(cx);
        let (played, volume) = (mini::fraction(playback), playback.volume as f32);
        let seek = cx.new(|_| SliderState::new().min(0.).max(1.).step(0.001).default_value(played));
        let volume =
            cx.new(|_| SliderState::new().min(0.).max(100.).step(1.).default_value(volume));

        let seek_wave = cx.new(|cx| {
            Wave::new(models.playback.clone(), seek.clone(), wave::BAR, false, cx).on_glass()
        });

        cx.observe_window_activation(window, |_, window, cx| {
            if !window.is_window_active() {
                dismiss(window, cx);
            }
        })
        .detach();
        cx.observe_in(&models.playback, window, |this, _, window, cx| {
            this.follow_playback(window, cx)
        })
        .detach();
        cx.subscribe_in(&models.playback, window, |this, _, _: &Tick, window, cx| {
            this.follow_playback(window, cx)
        })
        .detach();
        cx.observe(&models.queue, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&seek, Self::on_seek).detach();
        cx.subscribe(&volume, Self::on_volume).detach();

        let (st, playback) = (nav::state(cx), models.playback.clone());
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if !is(window, cx) {
                return;
            }
            if event.keystroke.key == "escape" {
                dismiss(window, cx);
                cx.stop_propagation();
            } else if keys::press_transport(&event.keystroke, &st, &playback, cx) {
                cx.stop_propagation();
            }
        });

        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        MenuBarPlayer {
            state: nav::state(cx),
            models,
            card: CardWindow::of(window).expect("a GPUI window on macOS is an NSWindow"),
            focus,
            _keys: keys,
            seek,
            seek_drag: None,
            seek_wave,
            volume,
            volume_held: false,
            volume_wheel: px(0.),
            title: Scroll::default(),
            artists: Scroll::default(),
            content_height: px(COLLAPSED_HEIGHT),
            queue_open: false,
        }
    }

    fn follow_playback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let playback = self.models.playback.read(cx);
        let (played, volume) = (mini::fraction(playback), playback.volume as f32);
        if self.seek_drag.is_none() {
            self.seek.update(cx, |slider, cx| slider.set_value(played, window, cx));
        }
        if !self.volume_held {
            self.volume.update(cx, |slider, cx| slider.set_value(volume, window, cx));
        }
        cx.notify();
    }

    fn on_seek(&mut self, _: Entity<SliderState>, event: &SliderEvent, cx: &mut Context<Self>) {
        match event {
            SliderEvent::Change(value) => self.seek_drag = Some(value.start()),
            SliderEvent::Release(value) => {
                self.seek_drag = None;
                let to = self.models.playback.update(cx, |playback, _| {
                    playback.position = f64::from(value.start()) * playback.duration;
                    playback.position_at = Instant::now();
                    playback.position
                });
                engine(&self.state, move |st| {
                    Box::pin(async move {
                        let _ = st.user_seek(to).await;
                    })
                });
            }
        }
        cx.notify();
    }

    fn on_volume(&mut self, _: Entity<SliderState>, event: &SliderEvent, cx: &mut Context<Self>) {
        match event {
            SliderEvent::Change(value) => {
                self.volume_held = true;
                let _ = self.state.player.set_volume(value.start() as i64);
            }
            SliderEvent::Release(value) => {
                self.volume_held = false;
                let volume = value.start() as i64;
                self.models.playback.update(cx, |playback, _| playback.volume = volume);
                let st = self.state.clone();
                rt::spawn_blocking(move || st.change_volume(|_| volume));
            }
        }
        cx.notify();
    }

    fn fit_window(&mut self, content_height: Pixels, cx: &mut Context<Self>) {
        if self.content_height == content_height {
            return;
        }
        self.content_height = content_height;
        let (card, animated) = (self.card.clone(), !motion::still(cx));
        cx.spawn(async move |_, _| card.set_height(content_height.into(), animated)).detach();
    }

    fn song_row(&self, now: Option<&SongItem>, window: &mut Window, cx: &App) -> Div {
        let ink = GlassInk::new(cx);
        let key = motion::hash(now.map(|song| song.video_id.as_str()));
        let title = now.map_or_else(|| t("player.not_playing"), |song| song.title.clone());
        let artists = now.map(|song| song.artists.clone()).unwrap_or_default();
        let likeable = now.filter(|song| !limusic_core::local::is_local_song(&song.video_id));
        let like = likeable.cloned().map(|song| {
            let liked = rating::rating_of(&song, cx) == Rating::Like;
            let (icon, label) = if liked {
                ("ThumbsUpIconFill", "player.remove_from_liked")
            } else {
                ("ThumbsUpIcon", "player.save_to_liked")
            };
            glass_button(
                "menubar-like",
                icon,
                t(label),
                Emphasis::toggled(liked),
                cx,
                move |_, _, cx| rating::toggle_like(&song, cx),
            )
            .mt(px(-4.))
            .mr(px(-4.))
        });
        let lines = div()
            .flex_1()
            .min_w_0()
            .child(
                marquee(&self.title, title, key, 14., FontWeight::SEMIBOLD, window, cx)
                    .line_height(px(18.)),
            )
            .child(
                marquee(&self.artists, artists, key, 12., FontWeight::NORMAL, window, cx)
                    .line_height(px(17.))
                    .text_color(ink.muted),
            );
        div().flex().items_start().gap_1().child(lines).children(like)
    }

    fn seek_row(&self, cx: &App) -> Div {
        let ink = GlassInk::new(cx);
        let playback = self.models.playback.read(cx);
        if playback.live {
            return div().h(px(16.)).flex().items_center().child(widgets::live_badge(cx, false));
        }
        let duration = playback.duration / playback.speed;
        let position = match self.seek_drag {
            Some(fraction) => f64::from(fraction) * duration,
            None => playback.position / playback.speed,
        };
        let seek = if theme::extra(cx).material {
            AnyView::from(self.seek_wave.clone())
                .cached(StyleRefinement::default().flex_1().min_w_0().h(px(16.)))
                .into_any_element()
        } else {
            widgets::plain_range(
                "menubar-seek",
                &self.seek,
                playback.duration <= 0.,
                self.seek_drag.is_some(),
                true,
                ink.text,
                ink.wash,
                &[],
                cx,
            )
        };
        let clock = |secs: f64| div().min_w(px(24.)).child(widgets::clock(secs));
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(px(10.))
            .text_color(ink.muted)
            .child(clock(position))
            .child(seek)
            .child(clock(duration).flex().justify_end())
    }

    fn skip_button(&self, back: bool, cx: &App) -> Stateful<Div> {
        let (by, icon, label) = episode::skip_now(back, cx);
        let playback = self.models.playback.clone();
        let id = if back { "menubar-skip-back" } else { "menubar-skip-forward" };
        glass_button(id, icon, label, Emphasis::Plain, cx, move |_, _, cx| {
            episode::skip(&playback, by, cx)
        })
    }

    fn shuffle_button(&self, cx: &App) -> Stateful<Div> {
        let queue = self.models.queue.read(cx);
        let (icon, label) = if queue.shuffle && queue.dynamic {
            ("DynamicShuffleIcon", "player.dynamic_shuffle")
        } else {
            ("ShuffleIcon", "player.shuffle")
        };
        let st = self.state.clone();
        glass_button(
            "menubar-shuffle",
            icon,
            t(label),
            Emphasis::toggled(queue.shuffle),
            cx,
            move |_, _, _| engine(&st, |st| Box::pin(async move { st.toggle_shuffle().await })),
        )
    }

    fn repeat_button(&self, cx: &App) -> Stateful<Div> {
        let repeat = self.models.queue.read(cx).repeat.as_str();
        let (icon, next, label) = bar::repeat_step(repeat);
        let on = matches!(repeat, "all" | "one");
        let st = self.state.clone();
        glass_button("menubar-repeat", icon, label, Emphasis::toggled(on), cx, move |_, _, _| {
            engine(&st, move |st| Box::pin(async move { st.set_repeat(next).await }))
        })
    }

    fn transport(&self, cx: &App) -> Div {
        let playback = self.models.playback.read(cx);
        let (first, last) = if episode::playing(playback) {
            (self.skip_button(true, cx), self.skip_button(false, cx))
        } else {
            (self.shuffle_button(cx), self.repeat_button(cx))
        };
        let (previous, toggle, next) = (self.state.clone(), self.state.clone(), self.state.clone());
        let (icon, label) = if playback.playing {
            ("PauseIcon", "player.pause")
        } else {
            ("PlayIcon", "player.play")
        };
        div()
            .mx(px(-4.))
            .flex()
            .items_center()
            .justify_between()
            .child(first)
            .child(glass_button(
                "menubar-previous",
                "PreviousIcon",
                t("player.previous"),
                Emphasis::Plain,
                cx,
                move |_, _, _| {
                    engine(&previous, |st| Box::pin(async move { st.prev_in_queue().await }))
                },
            ))
            .child(labelled(
                "menubar-play",
                t(label),
                widgets::button("menubar-play")
                    .primary()
                    .size(px(36.))
                    .p_0()
                    .on_click(move |_, _, _| {
                        engine(&toggle, |st| Box::pin(async move { st.resume_or_toggle().await }))
                    })
                    .child(
                        widgets::icon(icon).size(px(16.)).text_color(cx.theme().primary_foreground),
                    ),
            ))
            .child(glass_button(
                "menubar-next",
                "NextIcon",
                t("player.next"),
                Emphasis::Plain,
                cx,
                move |_, _, _| {
                    engine(&next, |st| Box::pin(async move { st.next_in_queue().await }))
                },
            ))
            .child(last)
    }

    fn volume_row(&self, cx: &mut Context<Self>) -> Div {
        let ink = GlassInk::new(cx);
        let muted = self.models.playback.read(cx).volume == 0;
        let (icon, label) = if muted {
            ("VolumeMute02Icon", "player.unmute")
        } else {
            ("VolumeHighIcon", "player.mute")
        };
        let st = self.state.clone();
        let toggle_queue = cx.listener(|this, _: &ClickEvent, _, cx| {
            this.queue_open = !this.queue_open;
            cx.notify();
        });
        div()
            .mx(px(-4.))
            .flex()
            .items_center()
            .gap_1()
            .child(glass_button(
                "menubar-mute",
                icon,
                t(label),
                Emphasis::Muted,
                cx,
                move |_, _, _| bar::toggle_mute(&st),
            ))
            .child(
                div()
                    .id("menubar-volume-wheel")
                    .flex_1()
                    .min_w_0()
                    .mr_2()
                    .flex()
                    .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                        cx.stop_propagation();
                        bar::wheel_volume(&mut this.volume_wheel, event, &this.state, window);
                    }))
                    .child(widgets::plain_range(
                        "menubar-volume",
                        &self.volume,
                        false,
                        self.volume_held,
                        true,
                        ink.text,
                        ink.wash,
                        &[],
                        cx,
                    )),
            )
            .child(glass_button(
                "menubar-queue",
                "Queue01Icon",
                t("player.up_next"),
                Emphasis::toggled(self.queue_open),
                cx,
                toggle_queue,
            ))
            .child(glass_button(
                "menubar-open-app",
                "MaximizeScreenIcon",
                ft("menubar.open_app"),
                Emphasis::Muted,
                cx,
                |_, _, cx| {
                    cx.defer(|cx| {
                        cx.activate(true);
                        show_main(cx);
                    })
                },
            ))
    }

    fn up_next(&self, cx: &App) -> Div {
        let ink = GlassInk::new(cx);
        let queue = self.models.queue.read(cx);
        let rows: Vec<AnyElement> = queue
            .items
            .iter()
            .enumerate()
            .skip(queue.current + 1)
            .take(UPCOMING_ROWS)
            .map(|(index, song)| self.up_next_row(index, song.clone(), ink))
            .collect();
        let empty = rows.is_empty().then(|| {
            div().px_2().py(px(6.)).text_xs().text_color(ink.muted).child(t("player.empty_queue"))
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .border_t_1()
            .border_color(ink.wash)
            .pt_2()
            .child(
                div()
                    .px(px(6.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ink.muted)
                    .child(t("player.up_next")),
            )
            .child(
                div()
                    .id("menubar-up-next")
                    .mx(px(-4.))
                    .max_h(px(220.))
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .children(rows)
                    .children(empty),
            )
    }

    fn up_next_row(&self, index: usize, song: SongItem, ink: GlassInk) -> AnyElement {
        let st = self.state.clone();
        motion::hovered(("menubar-up-next", index), move |hover, _, cx| {
            let row = div()
                .id(("menubar-up-next-row", index))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(10.))
                .px_2()
                .py(px(6.))
                .rounded(theme::radius_lg())
                .cursor_pointer()
                .bg(ink.wash.opacity(hover.t))
                .on_click(move |_, _, _| {
                    engine(&st, move |st| Box::pin(async move { st.play_index(index).await }))
                })
                .child(widgets::cover(&song, 32., theme::radius_md(), 64, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(song.title),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.))
                                .text_color(ink.muted)
                                .child(song.artists),
                        ),
                );
            hover.track(row).into_any_element()
        })
        .into_any_element()
    }
}

impl Render for MenuBarPlayer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.set_rem_size(cx.theme().font_size);
        let ink = GlassInk::new(cx);
        let now = self.models.playback.read(cx).now.clone();
        let cover = match now.as_ref().filter(|song| song.thumbnail.is_some()) {
            Some(song) => widgets::cover(song, 96., px(10.), 240, cx),
            None => widgets::placeholder(px(96.), px(10.), cx).bg(ink.wash).into_any_element(),
        };
        let controls = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .justify_between()
            .child(self.song_row(now.as_ref(), window, cx))
            .child(self.seek_row(cx))
            .child(self.transport(cx));
        let player = cx.entity().downgrade();
        let content = div()
            .flex_none()
            .relative()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .child(div().flex().gap_3().child(cover).child(controls))
            .child(self.volume_row(cx))
            .when(self.queue_open, |content| content.child(self.up_next(cx)))
            .on_prepaint(move |bounds, _, cx| {
                let _ = player.update(cx, |this, cx| this.fit_window(bounds.size.height, cx));
            });
        div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .font_family(cx.theme().font_family.clone())
            .text_color(ink.text)
            .child(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(title: &str, artists: &str) -> SongItem {
        SongItem { title: title.into(), artists: artists.into(), ..Default::default() }
    }

    #[test]
    fn the_menu_bar_names_the_track_and_its_artists() {
        assert_eq!(menu_bar_title(&song("Blue Monday", "New Order")), "Blue Monday — New Order");
        assert_eq!(menu_bar_title(&song("Blue Monday", "  ")), "Blue Monday");
    }

    #[test]
    fn a_long_menu_bar_title_is_cut_by_characters() {
        let title = menu_bar_title(&song(&"가".repeat(40), "아이유"));
        assert_eq!(title.chars().count(), TITLE_CHARS);
        assert!(title.ends_with("가…"));
    }
}
