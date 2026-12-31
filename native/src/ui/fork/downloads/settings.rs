//! Settings ▸ Downloads (`DownloadSettings.svelte`): where songs go and how they are named, the
//! audio format and quality, the tags and the files written beside a song, what downloads by
//! itself, the playlists kept downloaded, and the downloads' upkeep. Every change is saved at once
//! through the engine (`limusic_core::downloads::set_config`), as on the web.
//!
//! Past the web: the template field saves on leaving it only when it changed (the web switched to
//! Custom on any blur), and the folder row names the default folder under a picked one, so Reset
//! says where it goes back to.

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    div, prelude::*, px, Anchor, AnyElement, App, Context, Div, ElementId, Entity, FontWeight,
    PathPromptOptions, Subscription, Window,
};
use gpui_component::button::{ButtonCustomVariant, ButtonVariants as _};
use gpui_component::checkbox::Checkbox;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::popover::Popover;
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme as _, Disableable as _, Icon, WindowExt as _};
use limusic_core::downloads::config::{
    AudioFormat, ConflictPolicy, CoverSidecarMode, DownloadConfig, DownloadQuality,
    LyricsSidecarFormat, MetadataConfig, PathPreset,
};
use limusic_core::downloads::ffmpeg::{self, FfmpegInfo};
use limusic_core::downloads::{self as engine, ConfigResponse};
use limusic_core::state::AppState;

use super::{bytes, manager, model, Model};
use crate::i18n::{ft, ftf};
use crate::theme;
use crate::ui::nav::fetch;
use crate::ui::tracks::Hi;
use crate::ui::widgets::{button, danger, icon};
use crate::ui::{motion, toast};

const TOKENS: [&str; 10] = [
    "{artist}",
    "{album_artist}",
    "{album}",
    "{track_num}",
    "{title}",
    "{year}",
    "{disc_num}",
    "{playlist}",
    "{artists}",
    "{video_id}",
];

const PRESETS: [(PathPreset, &str); 6] = [
    (PathPreset::ArtistAlbum, "downloads.preset_artist_album"),
    (PathPreset::Flat, "downloads.preset_flat"),
    (PathPreset::ArtistTitle, "downloads.preset_artist_title"),
    (PathPreset::AlbumArtistAlbum, "downloads.preset_album_artist_album"),
    (PathPreset::Playlist, "downloads.preset_playlist"),
    (PathPreset::Custom, "downloads.preset_custom"),
];

const FORMATS: [(AudioFormat, &str); 5] = [
    (AudioFormat::M4a, "downloads.format_m4a"),
    (AudioFormat::BestOriginal, "downloads.format_best_original"),
    (AudioFormat::Opus, "downloads.format_opus"),
    (AudioFormat::Mp3, "downloads.format_mp3"),
    (AudioFormat::Flac, "downloads.format_flac"),
];

const QUALITIES: [(DownloadQuality, &str); 3] = [
    (DownloadQuality::Best, "downloads.quality_best"),
    (DownloadQuality::Medium, "downloads.quality_medium"),
    (DownloadQuality::Low, "downloads.quality_low"),
];

const CONFLICTS: [(ConflictPolicy, &str); 3] = [
    (ConflictPolicy::Skip, "downloads.conflict_skip"),
    (ConflictPolicy::Overwrite, "downloads.conflict_overwrite"),
    (ConflictPolicy::Rename, "downloads.conflict_rename"),
];

const COVER_SIZES: [(u32, &str); 3] =
    [(600, "downloads.cover_600"), (1000, "downloads.cover_1000"), (0, "downloads.cover_max")];

const LYRICS_FORMATS: [(LyricsSidecarFormat, &str); 3] = [
    (LyricsSidecarFormat::LrcOrTxt, "downloads.lyrics_lrc_or_txt"),
    (LyricsSidecarFormat::LrcOnly, "downloads.lyrics_lrc_only"),
    (LyricsSidecarFormat::TxtPlain, "downloads.lyrics_txt_plain"),
];

const COVER_MODES: [(CoverSidecarMode, &str); 2] = [
    (CoverSidecarMode::PerFolder, "downloads.cover_per_folder"),
    (CoverSidecarMode::PerTrack, "downloads.cover_per_track"),
];

/// Which tags a download writes, each a box in the grid.
type Field = fn(&mut MetadataConfig) -> &mut bool;
const TAGS: [(&str, Field); 12] = [
    ("downloads.field_title", |m| &mut m.save_title),
    ("downloads.field_artist", |m| &mut m.save_artist),
    ("downloads.field_album", |m| &mut m.save_album),
    ("downloads.field_album_artist", |m| &mut m.save_album_artist),
    ("downloads.field_track_number", |m| &mut m.save_track_number),
    ("downloads.field_disc_number", |m| &mut m.save_disc_number),
    ("downloads.field_year", |m| &mut m.save_year),
    ("downloads.field_genre", |m| &mut m.save_genre),
    ("downloads.field_comment", |m| &mut m.save_comment),
    ("downloads.field_source_url", |m| &mut m.save_source_url),
    ("downloads.field_cover_art", |m| &mut m.embed_cover_art),
    ("downloads.field_lyrics", |m| &mut m.embed_lyrics),
];

/// How long Delete all waits for its second click.
const CONFIRM: Duration = Duration::from_secs(4);

pub struct SettingsPage {
    state: Arc<AppState>,
    model: Entity<Model>,
    template: Entity<InputState>,
    ffmpeg_path: Entity<InputState>,
    comment: Entity<InputState>,
    ffmpeg: Option<FfmpegInfo>,
    checking: bool,
    syncing: bool,
    verifying: bool,
    /// Delete all is armed, and which arming, so an old timer leaves a newer one alone.
    confirm: (bool, u64),
    open_select: Option<&'static str>,
    /// A save landed: the template field shows what was stored, at the next draw.
    template_stale: bool,
    /// What the page drew from the model: the settings' count and the library's totals.
    seen: (u64, usize, u64, usize, usize),
    _subs: Vec<Subscription>,
}

impl SettingsPage {
    pub fn new(state: Arc<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let model = model(cx);
        let cfg = model.read(cx).config().map(|c| c.config.clone()).unwrap_or_default();
        let field = |value: String,
                     placeholder: Option<String>,
                     window: &mut Window,
                     cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut s = InputState::new(window, cx);
                if let Some(p) = placeholder {
                    s = s.placeholder(p);
                }
                s.set_value(value, window, cx);
                s
            })
        };
        let template = field(cfg.path_template.clone(), None, window, cx);
        let ffmpeg_path =
            field(cfg.ffmpeg_path.clone(), Some(ft("downloads.ffmpeg_placeholder")), window, cx);
        let comment = field(
            cfg.metadata.comment_template.clone(),
            Some(ft("downloads.comment_placeholder")),
            window,
            cx,
        );
        let subs = vec![
            cx.observe(&model, |this: &mut Self, m, cx| {
                let seen = seen(m.read(cx));
                if seen != this.seen {
                    this.seen = seen;
                    cx.notify();
                }
            }),
            cx.subscribe_in(&template, window, |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    this.commit_template(window, cx)
                }
                _ => {}
            }),
            cx.subscribe_in(&ffmpeg_path, window, |this, _, ev: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.check_ffmpeg(cx)
                }
            }),
            cx.subscribe_in(&comment, window, |this, _, ev: &InputEvent, _, cx| match ev {
                InputEvent::PressEnter { .. } | InputEvent::Blur => this.save_comment(cx),
                _ => {}
            }),
        ];
        let probe = cfg.ffmpeg_path.clone();
        fetch(cx, async move { ffmpeg::probe(&probe).await }, |this, info, cx| {
            this.ffmpeg = Some(info);
            cx.notify();
        });
        let seen = seen(model.read(cx));
        SettingsPage {
            state,
            model,
            template,
            ffmpeg_path,
            comment,
            ffmpeg: None,
            checking: false,
            syncing: false,
            verifying: false,
            confirm: (false, 0),
            open_select: None,
            template_stale: false,
            seen,
            _subs: subs,
        }
    }

    fn config(&self, cx: &App) -> Option<DownloadConfig> {
        self.model.read(cx).config().map(|c| c.config.clone())
    }

    /// Change the settings with `change` and store them (`saveDownloadsConfig`): shown at once,
    /// put back if the engine refuses them.
    fn save(&mut self, change: impl FnOnce(&mut DownloadConfig), cx: &mut Context<Self>) {
        let Some(prev) = self.model.read(cx).config().cloned() else { return };
        let mut next = prev.config.clone();
        change(&mut next);
        let shown = ConfigResponse { config: next.clone(), ..prev.clone() };
        self.model.update(cx, |m, cx| {
            m.set_config(shown);
            cx.notify();
        });
        let st = self.state.clone();
        fetch(
            cx,
            async move { engine::set_config(&st, manager()?, next).await },
            move |this, got, cx| {
                let back = match got {
                    Ok(stored) => stored,
                    Err(e) => {
                        toast::error(cx, e);
                        prev
                    }
                };
                this.model.update(cx, |m, cx| {
                    m.set_config(back);
                    cx.notify();
                });
                this.template_stale = true;
                cx.notify();
            },
        );
    }

    fn save_meta(&mut self, change: impl FnOnce(&mut MetadataConfig), cx: &mut Context<Self>) {
        self.save(|c| change(&mut c.metadata), cx);
    }

    /// The template typed, as a custom one; a blank field takes the stored one back.
    fn commit_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cfg) = self.config(cx) else { return };
        let typed = self.template.read(cx).value().trim().to_owned();
        if typed.is_empty() {
            self.template.update(cx, |s, cx| s.set_value(cfg.path_template.clone(), window, cx));
            return;
        }
        if typed == cfg.path_template {
            return;
        }
        self.save(
            |c| {
                c.path_preset = PathPreset::Custom;
                c.path_template = typed;
            },
            cx,
        );
    }

    fn insert_token(&mut self, token: &str, window: &mut Window, cx: &mut Context<Self>) {
        let typed = format!("{}{token}", self.template.read(cx).value());
        self.template.update(cx, |s, cx| s.set_value(typed.clone(), window, cx));
        self.save(
            |c| {
                c.path_preset = PathPreset::Custom;
                c.path_template = typed;
            },
            cx,
        );
    }

    fn save_comment(&mut self, cx: &mut Context<Self>) {
        let typed = self.comment.read(cx).value().to_string();
        if self.config(cx).is_some_and(|c| c.metadata.comment_template == typed.trim()) {
            return;
        }
        self.save_meta(|m| m.comment_template = typed, cx);
    }

    /// Store the ffmpeg path if it changed, then look for ffmpeg there (or on the system).
    fn check_ffmpeg(&mut self, cx: &mut Context<Self>) {
        let path = self.ffmpeg_path.read(cx).value().trim().to_owned();
        if self.config(cx).is_some_and(|c| c.ffmpeg_path != path) {
            let p = path.clone();
            self.save(|c| c.ffmpeg_path = p, cx);
        }
        self.checking = true;
        cx.notify();
        fetch(cx, async move { ffmpeg::probe(&path).await }, |this, info, cx| {
            this.ffmpeg = Some(info);
            this.checking = false;
            cx.notify();
        });
    }

    fn pick_folder(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(ft("downloads.folder_pick_dialog").into()),
        });
        cx.spawn(async move |this, cx| {
            let path = match picked.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Err(e)) => {
                    let msg = e.to_string();
                    cx.update(|cx| toast::error(cx, msg));
                    None
                }
                _ => None,
            };
            let Some(path) = path else { return };
            let dir = path.to_string_lossy().into_owned();
            let _ = this.update(cx, |this, cx| this.save(|c| c.download_dir = dir, cx));
        })
        .detach();
    }

    fn sync_watched(&mut self, cx: &mut Context<Self>) {
        self.syncing = true;
        cx.notify();
        fetch(cx, async move { manager()?.sync_all_watched().await }, |this, got, cx| {
            this.syncing = false;
            cx.notify();
            super::reload_config(cx);
            match got {
                Ok(0) => toast::success(cx, ft("downloads.synced_up_to_date")),
                Ok(n) => {
                    toast::success(cx, ftf("downloads.synced_count", &[("count", &n.to_string())]))
                }
                Err(e) => toast::error(cx, e),
            }
        });
    }

    fn unwatch(&mut self, id: &str, cx: &mut Context<Self>) {
        match engine::unwatch_playlist(&self.state, id) {
            Ok(()) => super::reload_config(cx),
            Err(e) => toast::error(cx, e),
        }
    }

    fn verify(&mut self, cx: &mut Context<Self>) {
        self.verifying = true;
        cx.notify();
        fetch(
            cx,
            async move { Ok::<_, String>(manager()?.verify_files().await) },
            |this, got, cx| {
                this.verifying = false;
                cx.notify();
                match got {
                    Ok(0) => toast::success(cx, ft("downloads.verified_ok")),
                    Ok(n) => toast::success(
                        cx,
                        ftf("downloads.verified_pruned", &[("count", &n.to_string())]),
                    ),
                    Err(e) => toast::error(cx, e),
                }
            },
        );
    }

    /// The first click arms it for a few seconds; the second deletes every download and its file.
    fn delete_all(&mut self, cx: &mut Context<Self>) {
        if !self.confirm.0 {
            self.confirm = (true, self.confirm.1 + 1);
            let armed = self.confirm.1;
            cx.notify();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(CONFIRM).await;
                let _ = this.update(cx, |this, cx| {
                    if this.confirm == (true, armed) {
                        this.confirm.0 = false;
                        cx.notify();
                    }
                });
            })
            .detach();
            return;
        }
        self.confirm.0 = false;
        cx.notify();
        fetch(cx, async move { manager()?.delete_all(true).await }, |_, got, cx| match got {
            Ok(n) => toast::success(cx, ftf("downloads.deleted_all", &[("count", &n.to_string())])),
            Err(e) => toast::error(cx, e),
        });
    }

    /// A dropdown (shadcn's Select) of `items`, `current` ticked, `width` wide; one open at a time.
    #[allow(clippy::too_many_arguments)]
    fn select<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        width: f32,
        items: Vec<(T, String)>,
        current: T,
        fallback: String,
        pick: fn(&mut Self, T, &mut Context<Self>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.open_select == Some(id);
        let label = items.iter().find(|(v, _)| *v == current).map(|(_, l)| l.clone());
        let label = label.unwrap_or(fallback);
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
        let trigger = button(motion::key(id, "select"))
            .custom(variant)
            .h_9()
            .w(px(width))
            .px_3()
            .border_1()
            .border_color(input)
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().text_xs().child(label))
                    .child(
                        icon("ArrowDown01Icon")
                            .size_4()
                            .flex_none()
                            .text_color(muted)
                            .with_transformation(gpui::Transformation::rotate(gpui::Radians(
                                std::f32::consts::PI * turn,
                            ))),
                    ),
            );
        let (view, list_view) = (cx.entity().downgrade(), cx.entity().downgrade());
        Popover::new(motion::key(id, "list"))
            .anchor(Anchor::TopRight)
            .open(open)
            .on_open_change(move |open, _, cx| {
                let open = *open;
                let _ = view.update(cx, |this, cx| {
                    this.open_select = open.then_some(id);
                    cx.notify();
                });
            })
            .trigger(trigger)
            .p_1()
            .rounded(theme::radius_xl())
            .content(move |_, _, _| {
                let list = items.iter().enumerate().map(|(n, (value, label))| {
                    let (value, label, on) = (*value, label.clone(), *value == current);
                    let view = list_view.clone();
                    motion::hovered(motion::key((id, n), "item"), move |h, _, cx| {
                        let theme = cx.theme();
                        let (fg, wash) = (theme.foreground, theme.accent);
                        let el = div()
                            .id(motion::key((id, n), "row"))
                            .h_8()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .rounded(theme::radius_md())
                            .bg(wash.opacity(h.t))
                            .cursor_pointer()
                            .text_sm()
                            .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                            .when(on, |d| {
                                d.child(icon("Tick02Icon").size_4().flex_none().text_color(fg))
                            })
                            .on_click(move |_, _, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.open_select = None;
                                    pick(this, value, cx);
                                });
                            });
                        h.track(el).into_any_element()
                    })
                });
                div().w(px(width)).flex().flex_col().children(list)
            })
            .into_any_element()
    }

    fn switch(
        &self,
        id: &'static str,
        on: bool,
        set: fn(&mut DownloadConfig, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let page = cx.entity().downgrade();
        Switch::new(id)
            .checked(on)
            .on_change(move |v, _, cx| {
                let v = *v;
                let _ = page.update(cx, |this, cx| this.save(|c| set(c, v), cx));
            })
            .into_any_element()
    }
}

/// What the page shows from the model, to redraw only when it moves.
fn seen(m: &Model) -> (u64, usize, u64, usize, usize) {
    let s = m.snapshot();
    (m.config_gen, s.completed_count, s.total_bytes, s.failed_count, s.items.len())
}

/// One row (`row` in the Svelte): title and hint at the left, the control at the right, dropping
/// under the text when the row is narrow (rule 18), and a block under both.
fn row(
    key: &str,
    hint: Option<&str>,
    control: Option<AnyElement>,
    below: Option<AnyElement>,
    tall: bool,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let text = div()
        .min_w_0()
        .flex_1()
        .flex_basis(px(180.))
        .child(div().min_w_0().text_sm().font_weight(FontWeight::MEDIUM).child(ft(key)))
        .children(hint.map(|h| {
            div()
                .mt_1()
                .max_w(px(560.))
                .text_xs()
                .line_height(px(19.5))
                .text_color(muted)
                .child(ft(h))
        }));
    div()
        .px_4()
        .py(px(14.))
        .child(
            div()
                .flex()
                .flex_wrap()
                .when(tall, |d| d.items_start())
                .when(!tall, |d| d.items_center())
                .justify_between()
                .gap_6()
                .gap_y_3()
                .child(text)
                .children(control.map(|c| div().flex_none().ml_auto().child(c))),
        )
        .children(below.map(|b| div().mt_3().child(b)))
        .into_any_element()
}

/// A bordered card of rows with a hairline between each (`CARD`).
fn card(rows: Vec<AnyElement>, cx: &App) -> Div {
    let theme = cx.theme();
    let rule = theme.border.opacity(0.6);
    let n = rows.len();
    div()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(theme::radius_xl())
        .border_1()
        .border_color(theme.border)
        .bg(theme::extra(cx).card)
        .children(rows.into_iter().enumerate().map(move |(i, r)| {
            div().when(i + 1 < n, |d| d.border_b_1().border_color(rule)).child(r)
        }))
}

/// The uppercase label over a card (`LABEL`).
fn label(key: &str, cx: &App) -> Div {
    div()
        .min_w_0()
        .px_1()
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(ft(key).to_uppercase())
}

fn section(key: &str, rows: Vec<AnyElement>, cx: &App) -> Div {
    div().child(label(key, cx).mb_2()).child(card(rows, cx))
}

/// A small button (`size="xs"`), outlined or ghost.
fn small(id: impl Into<ElementId>, outline: bool, cx: &App) -> gpui_component::button::Button {
    let b = button(id).px_3();
    if outline {
        b.outline()
    } else {
        b.custom(crate::ui::widgets::ghost(cx.theme().foreground, cx))
    }
}

/// A muted box of monospaced text (the folder, the preview).
fn mono_box(text: String, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .rounded(theme::radius_lg())
        .bg(theme.muted.opacity(0.4))
        .px_3()
        .py(px(6.))
        .font_family(theme.mono_font_family.clone())
        .text_size(px(11.))
        .text_color(theme.muted_foreground)
        .child(text)
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(resp) = self.model.read(cx).config().cloned() else {
            return div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(ft("common.loading"));
        };
        let cfg = resp.config.clone();
        if std::mem::take(&mut self.template_stale) {
            let v = cfg.path_template.clone();
            self.template.update(cx, |s, cx| s.set_value(v, window, cx));
        }
        let page = cx.entity().downgrade();
        let on = move |f: fn(&mut SettingsPage, &mut Window, &mut Context<SettingsPage>)| {
            let page = page.clone();
            move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                let _ = page.update(cx, |this, cx| f(this, window, cx));
            }
        };
        let theme = cx.theme();
        let (fg, muted, border) = (theme.foreground, theme.muted_foreground, theme.border);
        let (success, warning) = (theme.success, theme.warning);
        let mono = theme.mono_font_family.clone();
        let meta = cfg.metadata.clone();
        let auto = cfg.auto_download.clone();

        // 1. Location and naming.
        let folder_buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                small("dl-pick", true, cx)
                    .icon(Icon::new(Hi("Folder01Icon")))
                    .label(ft("downloads.folder_pick"))
                    .on_click(on(|this, _, cx| this.pick_folder(cx))),
            )
            .child(
                small("dl-open", false, cx)
                    .icon(Icon::new(Hi("FolderOpenIcon")))
                    .label(ft("downloads.folder_open"))
                    .on_click(|_, _, cx| super::open_folder(None, cx)),
            )
            .when(!cfg.download_dir.is_empty(), |d| {
                d.child(
                    small("dl-reset", false, cx)
                        .label(ft("common.reset"))
                        .on_click(on(|this, _, cx| this.save(|c| c.download_dir.clear(), cx))),
                )
            });
        let folder_path = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(mono_box(resp.resolved_dir.clone(), cx).border_1().border_color(border))
            .when(!cfg.download_dir.is_empty(), |d| {
                d.child(
                    div()
                        .px_1()
                        .text_xs()
                        .text_color(muted)
                        .child(ftf("downloads.folder_default", &[("path", &resp.default_dir)])),
                )
            });
        let preset = self.select(
            "dl-preset",
            240.,
            PRESETS.iter().map(|(v, k)| (*v, ft(k))).collect(),
            cfg.path_preset,
            ft("downloads.preset_custom"),
            |this, v, cx| this.save(|c| c.path_preset = v, cx),
            window,
            cx,
        );
        let preview = engine::preview_path(&self.state, &cfg);
        let tokens = div().flex().flex_wrap().gap(px(6.)).children(TOKENS.iter().enumerate().map(
            |(i, &tok)| {
                let page = cx.entity().downgrade();
                motion::hovered(motion::key(("dl-token", i), "hover"), move |h, _, cx| {
                    let theme = cx.theme();
                    let el = div()
                        .id(("dl-token", i))
                        .cursor_pointer()
                        .rounded(theme::radius_md())
                        .border_1()
                        .border_color(theme.border.blend(theme.primary.opacity(0.4 * h.t)))
                        .bg(theme.muted.opacity(0.5))
                        .px_2()
                        .py(px(2.))
                        .font_family(theme.mono_font_family.clone())
                        .text_size(px(11.))
                        .text_color(theme.muted_foreground.blend(theme.foreground.opacity(h.t)))
                        .child(tok)
                        .on_click({
                            let page = page.clone();
                            move |_, window, cx| {
                                let _ =
                                    page.update(cx, |this, cx| this.insert_token(tok, window, cx));
                            }
                        });
                    h.track(el).into_any_element()
                })
            },
        ));
        let template = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.template)
                                .font_family(mono.clone())
                                .text_xs()
                                .rounded(theme::radius_4xl()),
                        ),
                    )
                    .child(
                        small("dl-template-save", true, cx)
                            .flex_none()
                            .label(ft("common.save"))
                            .on_click(on(|this, window, cx| this.commit_template(window, cx))),
                    ),
            )
            .child(tokens)
            .when(!preview.is_empty(), |d| {
                d.child(
                    mono_box(String::new(), cx).child(
                        div()
                            .child(
                                div()
                                    .font_family(theme::heading())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(fg)
                                    .child(format!("{}:", ft("downloads.preview"))),
                            )
                            .child(preview),
                    ),
                )
            });
        let conflict = self.select(
            "dl-conflict",
            208.,
            CONFLICTS.iter().map(|(v, k)| (*v, ft(k))).collect(),
            cfg.conflict_policy,
            ft("downloads.conflict_skip"),
            |this, v, cx| this.save(|c| c.conflict_policy = v, cx),
            window,
            cx,
        );
        let location = section(
            "downloads.sections.location",
            vec![
                row(
                    "downloads.folder",
                    Some("downloads.folder_hint"),
                    Some(folder_buttons.into_any_element()),
                    Some(folder_path.into_any_element()),
                    true,
                    cx,
                ),
                row(
                    "downloads.preset",
                    Some("downloads.preset_hint"),
                    Some(preset),
                    None,
                    false,
                    cx,
                ),
                row(
                    "downloads.template",
                    Some("downloads.template_hint"),
                    None,
                    Some(template.into_any_element()),
                    false,
                    cx,
                ),
                row(
                    "downloads.conflict",
                    Some("downloads.conflict_hint"),
                    Some(conflict),
                    None,
                    false,
                    cx,
                ),
                row(
                    "downloads.prefer_offline",
                    Some("downloads.prefer_offline_hint"),
                    Some(self.switch(
                        "dl-prefer",
                        cfg.prefer_downloaded_playback,
                        |c, v| c.prefer_downloaded_playback = v,
                        cx,
                    )),
                    None,
                    false,
                    cx,
                ),
                row(
                    "downloads.add_to_local",
                    Some("downloads.add_to_local_hint"),
                    Some(self.switch(
                        "dl-local",
                        cfg.add_to_local_folders,
                        |c, v| c.add_to_local_folders = v,
                        cx,
                    )),
                    None,
                    false,
                    cx,
                ),
            ],
            cx,
        );

        // 2. Format and quality.
        let format = self.select(
            "dl-format",
            256.,
            FORMATS.iter().map(|(v, k)| (*v, ft(k))).collect(),
            cfg.format,
            ft("downloads.format_m4a"),
            |this, v, cx| this.save(|c| c.format = v, cx),
            window,
            cx,
        );
        let quality = self.select(
            "dl-quality",
            208.,
            QUALITIES.iter().map(|(v, k)| (*v, ft(k))).collect(),
            cfg.quality,
            ft("downloads.quality_best"),
            |this, v, cx| this.save(|c| c.quality = v, cx),
            window,
            cx,
        );
        let mut format_rows = vec![
            row("downloads.format", Some("downloads.format_hint"), Some(format), None, false, cx),
            row(
                "downloads.quality",
                Some("downloads.quality_hint"),
                Some(quality),
                None,
                false,
                cx,
            ),
        ];
        if cfg.format == AudioFormat::Mp3 {
            let rate = self.select(
                "dl-mp3",
                144.,
                [320, 256, 192, 128].into_iter().map(|k| (k, format!("{k} kbps"))).collect(),
                cfg.mp3_bitrate_kbps,
                format!("{} kbps", cfg.mp3_bitrate_kbps),
                |this, v, cx| this.save(|c| c.mp3_bitrate_kbps = v, cx),
                window,
                cx,
            );
            format_rows.push(row(
                "downloads.mp3_bitrate",
                Some("downloads.mp3_bitrate_hint"),
                Some(rate),
                None,
                false,
                cx,
            ));
        }
        let concurrency = self.select(
            "dl-concurrency",
            96.,
            (1..=5).map(|n: usize| (n, n.to_string())).collect(),
            cfg.max_concurrent,
            cfg.max_concurrent.to_string(),
            |this, v, cx| this.save(|c| c.max_concurrent = v, cx),
            window,
            cx,
        );
        format_rows.push(row(
            "downloads.concurrency",
            Some("downloads.concurrency_hint"),
            Some(concurrency),
            None,
            false,
            cx,
        ));
        let found = self.ffmpeg.as_ref().filter(|f| f.available);
        let (ink, glyph, text) = match found {
            Some(f) => (
                success,
                "CheckmarkCircle02Icon",
                ftf("downloads.ffmpeg_found", &[("version", f.version.as_deref().unwrap_or("ok"))]),
            ),
            None => (warning, "Alert02Icon", ft("downloads.ffmpeg_missing")),
        };
        let ffmpeg_badge = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(theme::radius_4xl())
            .bg(ink.opacity(0.15))
            .px(px(10.))
            .py_1()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(ink)
            .child(icon(glyph).size(px(13.)).flex_none().text_color(ink))
            .child(text);
        let ffmpeg_editor = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.ffmpeg_path)
                        .font_family(mono.clone())
                        .text_xs()
                        .rounded(theme::radius_4xl()),
                ),
            )
            .child(
                small("dl-ffmpeg-check", true, cx)
                    .flex_none()
                    .label(ft("downloads.ffmpeg_check"))
                    .disabled(self.checking)
                    .on_click(on(|this, _, cx| this.check_ffmpeg(cx))),
            );
        format_rows.push(row(
            "downloads.ffmpeg",
            Some("downloads.ffmpeg_hint"),
            Some(ffmpeg_badge.into_any_element()),
            Some(ffmpeg_editor.into_any_element()),
            true,
            cx,
        ));
        let format_section = section("downloads.sections.format", format_rows, cx);

        // 3. Metadata and tags.
        let mut meta_rows = vec![row(
            "downloads.embed_metadata",
            Some("downloads.embed_metadata_hint"),
            Some(self.switch(
                "dl-embed",
                meta.embed_metadata,
                |c, v| c.metadata.embed_metadata = v,
                cx,
            )),
            None,
            false,
            cx,
        )];
        if meta.embed_metadata {
            let room = f32::from(crate::ui::page_size(window).width);
            let grid = div()
                .grid()
                .grid_cols(if room >= 900. { 3 } else { 2 })
                .gap_x_4()
                .gap_y(px(10.))
                .children(TAGS.iter().enumerate().map(|(i, &(key, field))| {
                    let mut copy = meta.clone();
                    let checked = *field(&mut copy);
                    let page = cx.entity().downgrade();
                    Checkbox::new(("dl-tag", i)).checked(checked).label(ft(key)).text_xs().on_click(
                        move |v: &bool, _, cx| {
                            let v = *v;
                            let _ =
                                page.update(cx, |this, cx| this.save_meta(|m| *field(m) = v, cx));
                        },
                    )
                }));
            meta_rows.push(row(
                "downloads.fields",
                Some("downloads.fields_hint"),
                None,
                Some(grid.into_any_element()),
                false,
                cx,
            ));
            if meta.save_comment {
                let editor =
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(
                            Input::new(&self.comment).text_xs().rounded(theme::radius_4xl()),
                        ))
                        .child(
                            small("dl-comment-save", true, cx)
                                .flex_none()
                                .label(ft("common.save"))
                                .on_click(on(|this, _, cx| this.save_comment(cx))),
                        );
                meta_rows.push(row(
                    "downloads.comment_template",
                    Some("downloads.comment_template_hint"),
                    None,
                    Some(editor.into_any_element()),
                    false,
                    cx,
                ));
            }
        }
        let cover_size = self.select(
            "dl-cover-size",
            208.,
            COVER_SIZES.iter().map(|(v, k)| (*v, ft(k))).collect(),
            meta.cover_size,
            ft("downloads.cover_1000"),
            |this, v, cx| this.save_meta(|m| m.cover_size = v, cx),
            window,
            cx,
        );
        meta_rows.push(row(
            "downloads.cover_size",
            Some("downloads.cover_size_hint"),
            Some(cover_size),
            None,
            false,
            cx,
        ));
        meta_rows.push(row(
            "downloads.enrich_album",
            Some("downloads.enrich_album_hint"),
            Some(self.switch(
                "dl-enrich",
                meta.enrich_from_album,
                |c, v| c.metadata.enrich_from_album = v,
                cx,
            )),
            None,
            false,
            cx,
        ));
        let meta_section = section("downloads.sections.metadata", meta_rows, cx);

        // 4. Files beside the song.
        let mut side_rows = vec![row(
            "downloads.lyrics_sidecar",
            Some("downloads.lyrics_sidecar_hint"),
            Some(self.switch(
                "dl-lyrics-side",
                meta.save_lyrics_sidecar,
                |c, v| c.metadata.save_lyrics_sidecar = v,
                cx,
            )),
            None,
            false,
            cx,
        )];
        if meta.save_lyrics_sidecar {
            let pick = self.select(
                "dl-lyrics-format",
                224.,
                LYRICS_FORMATS.iter().map(|(v, k)| (*v, ft(k))).collect(),
                meta.lyrics_sidecar_format,
                ft("downloads.lyrics_lrc_or_txt"),
                |this, v, cx| this.save_meta(|m| m.lyrics_sidecar_format = v, cx),
                window,
                cx,
            );
            side_rows.push(row("downloads.lyrics_format", None, Some(pick), None, false, cx));
        }
        side_rows.push(row(
            "downloads.cover_sidecar",
            Some("downloads.cover_sidecar_hint"),
            Some(self.switch(
                "dl-cover-side",
                meta.save_cover_sidecar,
                |c, v| c.metadata.save_cover_sidecar = v,
                cx,
            )),
            None,
            false,
            cx,
        ));
        if meta.save_cover_sidecar {
            let pick = self.select(
                "dl-cover-mode",
                224.,
                COVER_MODES.iter().map(|(v, k)| (*v, ft(k))).collect(),
                meta.cover_sidecar_mode,
                ft("downloads.cover_per_folder"),
                |this, v, cx| this.save_meta(|m| m.cover_sidecar_mode = v, cx),
                window,
                cx,
            );
            side_rows.push(row("downloads.cover_mode", None, Some(pick), None, false, cx));
        }
        side_rows.push(row(
            "downloads.metadata_json",
            Some("downloads.metadata_json_hint"),
            Some(self.switch(
                "dl-json",
                meta.save_metadata_json,
                |c, v| c.metadata.save_metadata_json = v,
                cx,
            )),
            None,
            false,
            cx,
        ));
        let side_section = section("downloads.sections.sidecars", side_rows, cx);

        // 5. Auto-download.
        let mut auto_rows = vec![row(
            "downloads.auto_on_play",
            Some("downloads.auto_on_play_hint"),
            Some(self.switch("dl-auto-play", auto.on_play, |c, v| c.auto_download.on_play = v, cx)),
            None,
            false,
            cx,
        )];
        if auto.on_play {
            let secs = |s: u32| match s {
                0 => ft("downloads.auto_immediate"),
                s => ftf("downloads.auto_secs", &[("secs", &s.to_string())]),
            };
            let pick = self.select(
                "dl-auto-secs",
                160.,
                [0, 5, 15, 30, 60].into_iter().map(|s| (s, secs(s))).collect(),
                auto.on_play_min_seconds,
                secs(auto.on_play_min_seconds),
                |this, v, cx| this.save(|c| c.auto_download.on_play_min_seconds = v, cx),
                window,
                cx,
            );
            auto_rows.push(row(
                "downloads.auto_min_secs",
                Some("downloads.auto_min_secs_hint"),
                Some(pick),
                None,
                false,
                cx,
            ));
            auto_rows.push(row(
                "downloads.auto_skip_autoplay",
                Some("downloads.auto_skip_autoplay_hint"),
                Some(self.switch(
                    "dl-auto-skip",
                    auto.skip_autoplay_tracks,
                    |c, v| c.auto_download.skip_autoplay_tracks = v,
                    cx,
                )),
                None,
                false,
                cx,
            ));
        }
        auto_rows.push(row(
            "downloads.auto_on_like",
            Some("downloads.auto_on_like_hint"),
            Some(self.switch("dl-auto-like", auto.on_like, |c, v| c.auto_download.on_like = v, cx)),
            None,
            false,
            cx,
        ));
        auto_rows.push(row(
            "downloads.auto_on_save",
            Some("downloads.auto_on_save_hint"),
            Some(self.switch(
                "dl-auto-save",
                auto.on_save_to_library,
                |c, v| c.auto_download.on_save_to_library = v,
                cx,
            )),
            None,
            false,
            cx,
        ));
        auto_rows.push(row(
            "downloads.auto_on_playlist",
            Some("downloads.auto_on_playlist_hint"),
            Some(self.switch(
                "dl-auto-playlist",
                auto.on_add_to_playlist,
                |c, v| c.auto_download.on_add_to_playlist = v,
                cx,
            )),
            None,
            false,
            cx,
        ));
        auto_rows.push(row(
            "downloads.sync_startup",
            Some("downloads.sync_startup_hint"),
            Some(self.switch(
                "dl-sync-startup",
                auto.sync_watched_on_startup,
                |c, v| c.auto_download.sync_watched_on_startup = v,
                cx,
            )),
            None,
            false,
            cx,
        ));
        let caps: Vec<(u64, String)> = [0, 1024, 2048, 5120, 10240, 25600, 51200]
            .into_iter()
            .map(|mb| match mb {
                0 => (0, ft("downloads.max_storage_unlimited")),
                mb => (mb, format!("{} GB", mb / 1024)),
            })
            .collect();
        let cap = self.select(
            "dl-max-storage",
            160.,
            caps,
            auto.max_storage_mb,
            format!("{} MB", auto.max_storage_mb),
            |this, v, cx| this.save(|c| c.auto_download.max_storage_mb = v, cx),
            window,
            cx,
        );
        auto_rows.push(row(
            "downloads.max_storage",
            Some("downloads.max_storage_hint"),
            Some(cap),
            None,
            false,
            cx,
        ));
        let auto_section = section("downloads.sections.auto", auto_rows, cx);

        // 6. Watched playlists.
        let watched = &auto.watched_playlists;
        let sync = (!watched.is_empty()).then(|| {
            small("dl-sync", true, cx)
                .icon(Icon::new(Hi("RefreshIcon")))
                .label(ft(if self.syncing { "downloads.syncing" } else { "downloads.sync_now" }))
                .disabled(self.syncing)
                .on_click(on(|this, _, cx| this.sync_watched(cx)))
        });
        let watched_rows: Vec<AnyElement> = if watched.is_empty() {
            vec![div()
                .px_4()
                .py(px(14.))
                .text_xs()
                .text_color(muted)
                .child(ft("downloads.watched_empty"))
                .into_any_element()]
        } else {
            watched
                .iter()
                .enumerate()
                .map(|(i, wp)| {
                    let page = cx.entity().downgrade();
                    let id = wp.id.clone();
                    let name = if wp.title.is_empty() { wp.id.clone() } else { wp.title.clone() };
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_4()
                        .py_3()
                        .child(
                            div()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .font_family(mono.clone())
                                        .text_size(px(11.))
                                        .text_color(muted)
                                        .child(wp.id.clone()),
                                ),
                        )
                        .child(
                            button(("dl-unwatch", i))
                                .custom(danger(cx))
                                .flex_none()
                                .px_3()
                                .icon(Icon::new(Hi("Delete02Icon")))
                                .label(ft("downloads.unwatch"))
                                .on_click(move |_, _, cx| {
                                    let _ = page.update(cx, |this, cx| this.unwatch(&id, cx));
                                }),
                        )
                        .into_any_element()
                })
                .collect()
        };
        let watched_section = div()
            .child(
                div()
                    .mb_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(label("downloads.sections.watched", cx))
                    .children(sync),
            )
            .child(card(watched_rows, cx));

        // 7. Storage and upkeep.
        let snap = self.model.read(cx).snapshot();
        let (armed, verifying) = (self.confirm.0, self.verifying);
        let storage = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .px_4()
            .py(px(14.))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex_basis(px(180.))
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(ftf(
                        "downloads.storage_summary",
                        &[
                            ("count", &snap.completed_count.to_string()),
                            ("size", &bytes(snap.total_bytes)),
                        ],
                    )))
                    .child(
                        div()
                            .mt(px(2.))
                            .truncate()
                            .font_family(mono)
                            .text_size(px(11.))
                            .text_color(muted)
                            .child(resp.resolved_dir.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(small("dl-view", true, cx).label(ft("downloads.open_library")).on_click(
                        |_, window, cx| {
                            window.close_dialog(cx);
                            super::open_library(cx);
                        },
                    ))
                    .child(
                        small("dl-verify", true, cx)
                            .label(ft("downloads.verify"))
                            .disabled(verifying)
                            .on_click(on(|this, _, cx| this.verify(cx))),
                    )
                    .when(snap.failed_count > 0, |d| {
                        d.child(
                            small("dl-clear", true, cx)
                                .danger()
                                .label(ft("downloads.clear_failed"))
                                .on_click(|_, _, cx| super::clear_failed(cx)),
                        )
                    })
                    .when(!snap.items.is_empty(), |d| {
                        let b = button("dl-delete-all").px_3();
                        let b = if armed {
                            b.danger().label(ft("downloads.delete_all_confirm"))
                        } else {
                            b.danger().outline().label(ft("downloads.delete_all"))
                        };
                        d.child(b.on_click(on(|this, _, cx| this.delete_all(cx))))
                    }),
            );
        let storage_section =
            section("downloads.sections.storage", vec![storage.into_any_element()], cx);

        div()
            .flex()
            .flex_col()
            .gap_7()
            .child(location)
            .child(format_section)
            .child(meta_section)
            .child(side_section)
            .child(auto_section)
            .child(watched_section)
            .child(storage_section)
    }
}
