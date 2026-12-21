//! Fork: song downloads (`downloads-state.svelte.ts`, `downloads.ts`). The work is the engine's
//! (`limusic_core::downloads`); this follows its `downloads-changed` events in one model that every
//! piece reads: the Settings tab (`settings.rs`), Library's Downloads tab (`library.rs`), the track
//! menu's entries, the badge on a song row, the sidebar's pill, the selection bar's Download and
//! the album and playlist headers' buttons.
//!
//! Past the web: a row's badge, the pill's icon and a download without a known size do not pulse,
//! as nothing in a page may animate (rule 2); a queued song's mark is dimmed instead.

mod library;
mod settings;

pub use library::LibTab;
pub use settings::SettingsPage;

use std::collections::HashMap;
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, relative, AnyElement, App, ClickEvent, Context, Entity, FontWeight,
    Global, SharedString, Subscription, Window,
};
use gpui_component::button::ButtonVariants as _;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::{ActiveTheme as _, Disableable as _, Icon};
use innertube::{AlbumPage, SongItem};
use limusic_core::downloads::manager::{
    ActiveProgress, DownloadManager, DownloadRequest, DownloadsSnapshot,
};
use limusic_core::downloads::store::DownloadRecord;
use limusic_core::downloads::{self as engine, ConfigResponse};
use limusic_core::state::AppState;
use serde_json::Value;

use crate::i18n::{ft, ftf};
use crate::theme;
use crate::ui::nav::{self, Page};
use crate::ui::tracks::Hi;
use crate::ui::widgets::{button, ghost, icon};
use crate::ui::{motion, toast};

// --- the model ----------------------------------------------------------------------------------

/// What the window knows of the downloads: the engine's last snapshot, the settings, and the
/// manual batch whose end one toast reports.
#[derive(Default)]
pub struct Model {
    snapshot: DownloadsSnapshot,
    /// Each song's place in `snapshot.items`.
    by_id: HashMap<String, usize>,
    config: Option<ConfigResponse>,
    /// Counts the settings changes, so a view redraws only when they moved.
    config_gen: u64,
    seen_snapshot: bool,
    batch: Batch,
    /// What the rows' marks show: the songs' states, then their percentages.
    marks: (u64, u64),
    /// When the windows were last redrawn for a percentage alone.
    redrawn: Option<Instant>,
}

/// Several songs asked for at once report together, once the last of them is done
/// (`manualBatchMode`), rather than one toast each.
#[derive(Default)]
struct Batch {
    on: bool,
    done: Vec<DownloadRecord>,
    failed: Vec<DownloadRecord>,
}

struct Downloads(Entity<Model>);

impl Global for Downloads {}

/// The one model, made and filled on first use (`initDownloads`). The sidebar's pill asks for it
/// as the window opens, so the marks are there from the start.
pub fn model(cx: &mut App) -> Entity<Model> {
    if let Some(m) = cx.try_global::<Downloads>() {
        return m.0.clone();
    }
    let m = cx.new(|_| Model::default());
    cx.set_global(Downloads(m.clone()));
    reload_config(cx);
    run(cx, |_, dm| async move { Ok(dm.snapshot().await) }, |cx, snap| apply(snap, false, cx));
    m
}

/// The model, if anything made it yet: a row drawn with no `&mut App` reads it this way.
fn existing(cx: &App) -> Option<&Model> {
    cx.try_global::<Downloads>().map(|m| m.0.read(cx))
}

impl Model {
    pub fn snapshot(&self) -> &DownloadsSnapshot {
        &self.snapshot
    }

    pub fn config(&self) -> Option<&ConfigResponse> {
        self.config.as_ref()
    }

    pub fn record(&self, video_id: &str) -> Option<&DownloadRecord> {
        self.by_id.get(video_id).and_then(|&i| self.snapshot.items.get(i))
    }

    pub fn progress(&self, video_id: &str) -> Option<&ActiveProgress> {
        self.snapshot.active.get(video_id)
    }

    pub fn watched(&self, playlist_id: &str) -> bool {
        self.config.as_ref().is_some_and(|c| {
            c.config.auto_download.watched_playlists.iter().any(|p| p.id == playlist_id)
        })
    }

    fn set_config(&mut self, config: ConfigResponse) {
        self.config = Some(config);
        self.config_gen += 1;
    }
}

/// How far a song has come, 0 to 100, while its bytes arrive and their total is known.
fn percent(p: &ActiveProgress) -> Option<u64> {
    let total = p.total_bytes.filter(|&t| t > 0 && p.phase == "downloading")?;
    Some((p.bytes_downloaded.saturating_mul(100) / total).min(100))
}

fn active(r: &DownloadRecord) -> bool {
    matches!(r.status.as_str(), "queued" | "downloading")
}

/// A `downloads-changed` event.
pub fn on_event(name: &str, v: &Value, cx: &mut App) {
    if name != engine::CHANGED {
        return;
    }
    let Ok(snap) = serde_json::from_value::<DownloadsSnapshot>(v.clone()) else { return };
    apply(snap, true, cx);
}

/// A toast a snapshot calls for, said once the model is updated.
enum Say {
    One(DownloadRecord),
    Many(usize),
    Partial(usize, usize),
    FailedOne(DownloadRecord),
    FailedMany(usize),
}

/// Take a snapshot in (`applySnapshot`); with `notify`, say what the listener's own downloads did
/// (`notifyManualTransitions`). Song rows draw the marks, so the windows redraw when those change:
/// at once for a state, at most once a second for a percentage.
fn apply(snap: DownloadsSnapshot, notify: bool, cx: &mut App) {
    let m = model(cx);
    let (says, redraw) = m.update(cx, |m, cx| {
        let prev = std::mem::take(&mut m.by_id);
        let old = std::mem::take(&mut m.snapshot.items);
        let says = if notify && m.seen_snapshot {
            transitions(&mut m.batch, &prev, &old, &snap)
        } else {
            Vec::new()
        };
        m.by_id = snap.items.iter().enumerate().map(|(i, r)| (r.video_id.clone(), i)).collect();
        m.seen_snapshot = true;
        let marks = marks(&snap);
        m.snapshot = snap;
        let now = Instant::now();
        let redraw = if marks.0 != m.marks.0 {
            true
        } else {
            marks.1 != m.marks.1 && m.redrawn.is_none_or(|t| now - t >= Duration::from_secs(1))
        };
        if redraw {
            m.marks = marks;
            m.redrawn = Some(now);
        }
        cx.notify();
        (says, redraw)
    });
    if redraw {
        cx.refresh_windows();
    }
    for say in says {
        speak(say, cx);
    }
}

fn marks(snap: &DownloadsSnapshot) -> (u64, u64) {
    let (mut states, mut shares) = (DefaultHasher::new(), DefaultHasher::new());
    for r in &snap.items {
        (&r.video_id, &r.status).hash(&mut states);
        snap.active.get(&r.video_id).and_then(percent).hash(&mut shares);
    }
    (states.finish(), shares.finish())
}

/// What finished since the last snapshot, among the downloads the listener asked for.
fn transitions(
    batch: &mut Batch,
    prev: &HashMap<String, usize>,
    old: &[DownloadRecord],
    snap: &DownloadsSnapshot,
) -> Vec<Say> {
    let mut done = Vec::new();
    let mut failed = Vec::new();
    for item in snap.items.iter().filter(|i| !i.auto_downloaded) {
        let before = prev.get(&item.video_id).and_then(|&i| old.get(i)).map(|r| r.status.as_str());
        let was_active = matches!(before, Some("queued" | "downloading"));
        match item.status.as_str() {
            "completed" if was_active || before.is_none() => done.push(item.clone()),
            "failed" if was_active => failed.push(item.clone()),
            _ => {}
        }
    }
    let remaining = snap.items.iter().filter(|i| !i.auto_downloaded && active(i)).count();
    if done.is_empty() && failed.is_empty() {
        if remaining == 0 {
            *batch = Batch::default();
        }
        return Vec::new();
    }
    let mut says = Vec::new();
    if batch.on {
        batch.done.extend(done);
        batch.failed.extend(failed);
        if remaining > 0 {
            return says;
        }
        let Batch { done, failed, .. } = std::mem::take(batch);
        match (done.len(), failed.len()) {
            (1, 0) => says.extend(done.into_iter().map(Say::One)),
            (n, 0) if n > 0 => says.push(Say::Many(n)),
            (n, f) if n > 0 => says.push(Say::Partial(n, f)),
            (_, 1) => says.extend(failed.into_iter().map(Say::FailedOne)),
            (_, f) if f > 1 => says.push(Say::FailedMany(f)),
            _ => {}
        }
        return says;
    }
    match done.len() {
        1 => says.extend(done.into_iter().map(Say::One)),
        n if n > 1 => says.push(Say::Many(n)),
        _ => {}
    }
    match failed.len() {
        1 => says.extend(failed.into_iter().map(Say::FailedOne)),
        n if n > 1 => says.push(Say::FailedMany(n)),
        _ => {}
    }
    says
}

fn speak(say: Say, cx: &mut App) {
    match say {
        Say::One(rec) => {
            let path = rec.file_path.clone();
            toast::success_action(
                cx,
                ftf("downloads.toast_completed_one", &[("title", &rec.title)]),
                ft("downloads.action_reveal"),
                move |_, cx| reveal(&path, cx),
            );
        }
        Say::Many(n) => toast::success_action(
            cx,
            ftf("downloads.toast_completed_many", &[("count", &n.to_string())]),
            ft("downloads.folder_open"),
            |_, cx| open_folder(None, cx),
        ),
        Say::Partial(n, f) => toast::info_action(
            cx,
            ftf(
                "downloads.toast_completed_partial",
                &[("completed", &n.to_string()), ("failed", &f.to_string())],
            ),
            ft("downloads.open_library"),
            |_, cx| open_library(cx),
        ),
        Say::FailedOne(rec) => toast::error(
            cx,
            ftf(
                "downloads.toast_failed_one",
                &[
                    ("title", &rec.title),
                    ("error", rec.error.as_deref().unwrap_or("unknown error")),
                ],
            ),
        ),
        Say::FailedMany(n) => {
            toast::error(cx, ftf("downloads.toast_failed_many", &[("count", &n.to_string())]))
        }
    }
}

// --- the engine's calls -------------------------------------------------------------------------

fn manager() -> Result<&'static Arc<DownloadManager>, String> {
    engine::get().ok_or_else(|| "downloads are not running".to_owned())
}

/// Run `job` on the engine's runtime; its answer goes to `then` on this thread, an error to a
/// toast (the web's `catch (e) { toast.error(String(e)) }`).
fn run<T, F>(
    cx: &App,
    job: impl FnOnce(Arc<AppState>, &'static Arc<DownloadManager>) -> F + Send + 'static,
    then: impl FnOnce(&mut App, T) + 'static,
) where
    T: Send + 'static,
    F: Future<Output = Result<T, String>> + Send + 'static,
{
    let st = nav::state(cx);
    let job = limusic_core::rt::spawn(async move {
        let dm = manager()?;
        job(st, dm).await
    });
    cx.spawn(async move |cx| {
        let answer = job.await;
        cx.update(|cx| match answer {
            Ok(Ok(v)) => then(cx, v),
            Ok(Err(e)) => toast::error(cx, e),
            Err(_) => {}
        });
    })
    .detach();
}

/// The settings read again (`loadDownloadsConfig`). The headers' auto-download button follows
/// them, so the windows redraw.
fn reload_config(cx: &mut App) {
    let got = engine::config(&nav::state(cx));
    if let Some(m) = cx.try_global::<Downloads>().map(|m| m.0.clone()) {
        m.update(cx, |m, cx| {
            m.set_config(got);
            cx.notify();
        });
    }
    cx.refresh_windows();
}

/// Queue `requests`, saying how many went in, or that they were all here already.
fn enqueue(requests: Vec<DownloadRequest>, title: Option<String>, cx: &mut App) {
    if requests.len() > 1 {
        model(cx).update(cx, |m, _| m.batch.on = true);
    }
    run(
        cx,
        |_, dm| async move { Ok(dm.enqueue(requests).await) },
        move |cx, n| match (n, title) {
            (0, Some(title)) => {
                toast::info(cx, ftf("downloads.toast_already_downloaded", &[("title", &title)]))
            }
            (0, None) => toast::info(cx, ft("downloads.toast_all_already_downloaded")),
            (_, Some(title)) => {
                toast::success(cx, ftf("downloads.toast_queued_one", &[("title", &title)]))
            }
            (n, None) => {
                toast::success(cx, ftf("downloads.toast_queued_many", &[("count", &n.to_string())]))
            }
        },
    );
}

/// One song (`downloadSong`).
pub fn download_song(song: SongItem, cx: &mut App) {
    let title = song.title.clone();
    enqueue(vec![engine::request(song)], Some(title), cx);
}

/// Several songs, the selection's (`downloadSongs`).
pub fn download_songs(songs: Vec<SongItem>, cx: &mut App) {
    if songs.is_empty() {
        return;
    }
    enqueue(songs.into_iter().map(engine::request).collect(), None, cx);
}

/// An album, tagged as one (`downloadAlbum`).
pub fn download_album(album: &AlbumPage, cx: &mut App) {
    let requests = engine::album_requests(album);
    if !requests.is_empty() {
        enqueue(requests, None, cx);
    }
}

/// A whole playlist, its pages walked by the engine (`downloadPlaylist`).
pub fn download_playlist(id: String, title: Option<String>, cx: &mut App) {
    let m = model(cx);
    m.update(cx, |m, _| m.batch.on = true);
    let job =
        limusic_core::rt::spawn(async move { manager()?.sync_playlist(&id, title, false).await });
    cx.spawn(async move |cx| {
        let answer = job.await;
        cx.update(|cx| {
            let done = |cx: &mut App| m.update(cx, |m, _| m.batch.on = false);
            match answer {
                Ok(Ok(0)) => {
                    done(cx);
                    toast::info(cx, ft("downloads.toast_all_already_downloaded"));
                }
                Ok(Ok(n)) => toast::success(
                    cx,
                    ftf("downloads.toast_queued_many", &[("count", &n.to_string())]),
                ),
                Ok(Err(e)) => {
                    done(cx);
                    toast::error(cx, e);
                }
                Err(_) => done(cx),
            }
        });
    })
    .detach();
}

/// Download a playlist's new songs as they come, or stop (`toggleWatchPlaylist`).
pub fn toggle_watch(id: String, title: String, cx: &mut App) {
    let watched = model(cx).read(cx).watched(&id);
    if watched {
        let st = nav::state(cx);
        match engine::unwatch_playlist(&st, &id) {
            Ok(()) => {
                reload_config(cx);
                toast::info(cx, ftf("downloads.toast_unwatched", &[("title", &title)]));
            }
            Err(e) => toast::error(cx, e),
        }
        return;
    }
    let name = title.clone();
    run(
        cx,
        move |st, dm| async move { engine::watch_playlist(&st, dm, &id, &name, true).await },
        move |cx, n| {
            reload_config(cx);
            let msg = match n {
                0 => ftf("downloads.toast_watched", &[("title", &title)]),
                n => ftf(
                    "downloads.toast_watched_queued",
                    &[("title", &title), ("count", &n.to_string())],
                ),
            };
            toast::success(cx, msg);
        },
    );
}

pub fn cancel(video_id: String, cx: &mut App) {
    run(cx, move |_, dm| async move { Ok(dm.cancel(&video_id).await) }, |_, ()| {});
}

pub fn retry(video_id: String, cx: &mut App) {
    run(cx, move |_, dm| async move { Ok(dm.retry(&video_id).await) }, |_, _| {});
}

/// Take a download out of the list, and with `delete_file` its file too (`removeDownload`).
pub fn remove(video_id: String, delete_file: bool, cx: &mut App) {
    run(
        cx,
        move |_, dm| async move { dm.remove(&video_id, delete_file).await },
        move |cx, ()| {
            let key = if delete_file {
                "downloads.toast_deleted_file"
            } else {
                "downloads.toast_removed_record"
            };
            toast::success(cx, ft(key));
        },
    );
}

fn retry_all_failed(cx: &mut App) {
    run(cx, |_, dm| async move { Ok(dm.retry_all_failed().await) }, |_, _| {});
}

fn clear_failed(cx: &mut App) {
    run(cx, |_, dm| async move { Ok(dm.clear_failed().await) }, |_, _| {});
}

fn set_paused(paused: bool, cx: &mut App) {
    run(cx, move |_, dm| async move { Ok(dm.set_paused(paused).await) }, |_, ()| {});
}

/// Show a downloaded file in the file manager (`revealDownload`).
pub fn reveal(path: &str, cx: &mut App) {
    if let Err(e) = engine::reveal_file(path) {
        toast::error(cx, e);
    }
}

/// The downloads folder, or `path`, in the file manager (`openDownloadsFolder`).
pub fn open_folder(path: Option<&str>, cx: &mut App) {
    if let Err(e) = engine::open_folder(&nav::state(cx), path) {
        toast::error(cx, e);
    }
}

/// Library on its Downloads tab (`goto('/library?tab=downloads')`). Deferred: the click that asks
/// may be inside the shell's own update.
pub fn open_library(cx: &mut App) {
    cx.defer(|cx| {
        let shell = cx.global::<nav::Ui>().shell.as_ref().and_then(|s| s.upgrade());
        if let Some(shell) = shell {
            let library = shell.read(cx).library.clone();
            library.update(cx, |l, cx| l.open_downloads(cx));
        }
        nav::go(Page::Library, cx);
    });
}

/// Settings on the Downloads tab (`openForkSettings('downloads')`).
fn open_settings(window: &mut Window, cx: &mut App) {
    super::open_settings(crate::ui::settings::Tab::Downloads, window, cx);
}

/// `formatBytes`: 1024 a step, one decimal under 100.
pub fn bytes(n: u64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let (mut val, mut i) = (n as f64 / 1024., 0);
    while val >= 1024. && i < UNITS.len() - 1 {
        val /= 1024.;
        i += 1;
    }
    if val >= 100. {
        format!("{val:.0} {}", UNITS[i])
    } else {
        format!("{val:.1} {}", UNITS[i])
    }
}

// --- pieces other screens draw ------------------------------------------------------------------

/// The mark after a song's title (`DownloadBadge.svelte`): a tick once downloaded; the download
/// arrow and how far it got while it downloads, dimmed while it waits its turn.
pub fn badge(video_id: &str, cx: &App) -> Option<AnyElement> {
    let m = existing(cx)?;
    let rec = m.record(video_id)?;
    let primary = cx.theme().primary;
    match rec.status.as_str() {
        "completed" => Some(
            icon("CheckmarkCircle02Icon")
                .size(px(14.))
                .flex_none()
                .text_color(primary)
                .into_any_element(),
        ),
        status @ ("downloading" | "queued") => {
            let pct = m.progress(video_id).and_then(percent);
            let queued = status == "queued";
            Some(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .text_size(px(10.))
                    .text_color(primary)
                    .child(icon("Download01Icon").size(px(14.)).text_color(if queued {
                        primary.opacity(0.6)
                    } else {
                        primary
                    }))
                    .children(pct.map(|p| format!("{p}%")))
                    .into_any_element(),
            )
        }
        _ => None,
    }
}

/// The track menu's download entries (`DownloadTrackMenuItems.svelte`), by where the song is.
pub fn menu_items(menu: PopupMenu, song: &SongItem, cx: &App) -> PopupMenu {
    let id = song.video_id.clone();
    let rec = existing(cx).and_then(|m| m.record(&id)).cloned();
    let entry =
        |key: &str, name: &'static str| PopupMenuItem::new(ft(key)).icon(Icon::new(Hi(name)));
    match rec.as_ref().map(|r| r.status.as_str()) {
        Some("completed") => {
            let path = rec.as_ref().map(|r| r.file_path.clone()).unwrap_or_default();
            menu.item(
                entry("downloads.action_reveal", "FolderOpenIcon").on_click(
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| reveal(&path, cx),
                ),
            )
            .item(
                entry("downloads.action_delete", "Delete02Icon").danger(true).on_click(
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        remove(id.clone(), true, cx)
                    },
                ),
            )
        }
        Some("downloading" | "queued") => {
            menu.item(entry("downloads.action_cancel", "Cancel01Icon").on_click(
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| cancel(id.clone(), cx),
            ))
        }
        Some("failed" | "cancelled") => {
            menu.item(entry("downloads.action_retry", "RefreshIcon").on_click(
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| retry(id.clone(), cx),
            ))
        }
        _ => {
            let song = song.clone();
            menu.item(entry("downloads.action_download", "Download01Icon").on_click(
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| download_song(song.clone(), cx),
            ))
        }
    }
}

/// The album header's Download album, beside Select.
pub fn album_button(
    none: bool,
    page: gpui::WeakEntity<crate::ui::detail::DetailPage>,
) -> AnyElement {
    button("album-download")
        .outline()
        .icon(Icon::new(Hi("Download01Icon")))
        .label(ft("downloads.action_download_album"))
        .h(px(40.))
        .px_5()
        .font_weight(FontWeight::SEMIBOLD)
        .disabled(none)
        .when(none, |b| b.cursor_default())
        .on_click(move |_, _, cx| {
            let _ = page.update(cx, |p, cx| p.download_album(cx));
        })
        .into_any_element()
}

/// The playlist header's Download playlist and its auto-download switch, lit while it watches.
pub fn playlist_buttons(id: &str, title: Option<String>, none: bool, cx: &App) -> AnyElement {
    let watched = existing(cx).is_some_and(|m| m.watched(id));
    let theme = cx.theme();
    let (primary, muted) = (theme.primary, theme.muted_foreground);
    let (id_a, title_a) = (id.to_owned(), title.clone());
    let (id_b, title_b) = (id.to_owned(), title.unwrap_or_else(|| id.to_owned()));
    let download = button("playlist-download")
        .outline()
        .icon(Icon::new(Hi("Download01Icon")))
        .label(ft("downloads.action_download_playlist"))
        .px_3()
        .disabled(none)
        .when(none, |b| b.cursor_default())
        .on_click(move |_, _, cx| download_playlist(id_a.clone(), title_a.clone(), cx));
    let key = if watched {
        "downloads.action_auto_downloading"
    } else {
        "downloads.action_auto_download"
    };
    let watch = button("playlist-watch")
        // Lit while it watches (`variant="secondary"`, primary text).
        .custom(ghost(if watched { primary } else { muted }, cx))
        .when(watched, |b| b.bg(cx.theme().secondary))
        .icon(Icon::new(Hi("FolderSyncIcon")))
        .label(ft(key))
        .px_3()
        .on_click(move |_, _, cx| toggle_watch(id_b.clone(), title_b.clone(), cx));
    div().flex().flex_wrap().items_center().gap_2().child(download).child(watch).into_any_element()
}

/// The sidebar's pill while songs download or wait (`DownloadSidebarPill.svelte`): how many are
/// left, their average progress, a click to Library ▸ Downloads.
pub struct Pill {
    /// What it drew: left, paused, average percent.
    drawn: (usize, bool, Option<u32>),
    _sub: Subscription,
}

impl Pill {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let model = model(cx);
        let _sub = cx.observe(&model, |this: &mut Pill, m, cx| {
            let now = Pill::face(m.read(cx).snapshot());
            if now != this.drawn {
                this.drawn = now;
                cx.notify();
            }
        });
        let drawn = Pill::face(model.read(cx).snapshot());
        Pill { drawn, _sub }
    }

    fn face(snap: &DownloadsSnapshot) -> (usize, bool, Option<u32>) {
        let shares: Vec<f32> = snap
            .active
            .values()
            .filter(|a| a.phase == "downloading")
            .filter_map(|a| {
                let total = a.total_bytes.filter(|&t| t > 0)?;
                Some(a.bytes_downloaded as f32 / total as f32)
            })
            .collect();
        let avg = (!shares.is_empty())
            .then(|| (shares.iter().sum::<f32>() / shares.len() as f32).min(1.) * 100.)
            .map(|p| p.round() as u32);
        (snap.active_count + snap.queued_count, snap.paused, avg)
    }
}

impl Render for Pill {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (left, paused, avg) = self.drawn;
        if left == 0 {
            return div();
        }
        let count = left.to_string();
        let label = if paused {
            ftf("downloads.sidebar_paused", &[("count", &count)])
        } else {
            ftf("downloads.sidebar_downloading", &[("count", &count)])
        };
        let rail = crate::ui::sidebar::width(window) < 100.;
        let shown = motion::arrive(
            SharedString::from(format!("download-pill-{}", cx.entity_id())),
            true,
            motion::normal(cx),
            &motion::enter(cx),
            window,
            cx,
        );
        let theme = cx.theme();
        let primary = theme.primary;
        let pill = div()
            .id("download-pill")
            .mt_2()
            .px(px(10.))
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .rounded(theme::radius_lg())
            .border_1()
            .border_color(primary.opacity(0.25))
            .bg(primary.opacity(0.1))
            .hover(|d| d.bg(primary.opacity(0.15)))
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(primary)
            .cursor_pointer()
            .opacity(shown)
            .on_click(|_, _, cx| open_library(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .when(rail, |d| d.justify_center())
                    .child(icon("Download01Icon").size(px(16.)).flex_none().text_color(if paused {
                        primary.opacity(0.6)
                    } else {
                        primary
                    }))
                    .when(!rail, |d| d.child(div().min_w_0().truncate().child(label.clone()))),
            )
            .when(!rail, |d| {
                d.children(avg.map(|p| {
                    div().h_1().w_full().rounded_full().bg(primary.opacity(0.2)).child(
                        div().h_full().rounded_full().bg(primary).w(relative(p as f32 / 100.)),
                    )
                }))
            });
        let pill = pill.tooltip(move |window, cx| {
            gpui_component::tooltip::Tooltip::new(label.clone()).build(window, cx)
        });
        div().child(pill)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: &str, status: &str, auto: bool) -> DownloadRecord {
        DownloadRecord {
            video_id: id.into(),
            title: id.into(),
            artists: String::new(),
            album: None,
            album_id: None,
            album_artist: None,
            track_number: None,
            total_tracks: None,
            disc_number: None,
            year: None,
            duration: None,
            thumbnail: None,
            playlist_id: None,
            playlist_title: None,
            file_path: String::new(),
            file_size: 0,
            format: "m4a".into(),
            bitrate: None,
            status: status.into(),
            error: None,
            auto_downloaded: auto,
            created_at: 0,
            completed_at: None,
            song: SongItem::default(),
        }
    }

    fn snap(items: Vec<DownloadRecord>) -> DownloadsSnapshot {
        DownloadsSnapshot { items, ..Default::default() }
    }

    fn index(items: &[DownloadRecord]) -> HashMap<String, usize> {
        items.iter().enumerate().map(|(i, r)| (r.video_id.clone(), i)).collect()
    }

    #[test]
    fn a_batch_speaks_once_when_its_last_song_ends() {
        let mut batch = Batch { on: true, ..Default::default() };
        let old = vec![rec("a", "downloading", false), rec("b", "queued", false)];
        let mid = vec![rec("a", "completed", false), rec("b", "downloading", false)];
        assert!(transitions(&mut batch, &index(&old), &old, &snap(mid.clone())).is_empty());
        let end = vec![rec("a", "completed", false), rec("b", "failed", false)];
        let says = transitions(&mut batch, &index(&mid), &mid, &snap(end));
        assert!(matches!(says.as_slice(), [Say::Partial(1, 1)]));
        assert!(!batch.on);
    }

    #[test]
    fn a_single_download_and_auto_downloads() {
        let mut batch = Batch::default();
        let old = vec![rec("a", "downloading", false), rec("b", "downloading", true)];
        let now = vec![rec("a", "completed", false), rec("b", "completed", true)];
        let says = transitions(&mut batch, &index(&old), &old, &snap(now));
        assert!(matches!(says.as_slice(), [Say::One(r)] if r.video_id == "a"));
    }

    #[test]
    fn sizes_read_as_the_web_writes_them() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(bytes(150 * 1024 * 1024), "150 MB");
    }
}
