//! Fork (Neulus/limusic): the fork's own screens and pieces, the native counterpart of
//! `ui/src/lib/fork`. Kept in this folder so upstream merges into `native/` rarely touch them;
//! upstream files only call in here, each call marked `// Fork`.
//!
//! - `ai`: AI lyric translation (Settings tab, the lyrics footer's button, streamed lines).
//! - `align`: lyrics timing on this device (Settings tab, the source picker's sync state).
//! - `downloads`: song downloads (Settings tab, Library's Downloads, menus, badges, the pill).
//! - `recs`: region fallback and recommendations (a Settings section).
//! - `glass`: the Liquid Glass theme on macOS 26 and later.

pub mod ai;
pub mod align;
pub mod downloads;
pub mod glass;
#[cfg(target_os = "macos")]
pub mod menubar;
#[cfg(not(target_os = "macos"))]
pub mod menubar {
    use gpui::{App, Window};

    pub fn is(_: &Window, _: &App) -> bool {
        false
    }

    pub fn retitle(_: &App) {}
}
pub mod recs;

use gpui::{App, Window};
use serde_json::Value;

pub const MENUBAR_TITLE_KEY: &str = "menubar_title";

/// The engine's events the fork's views follow, from the event pump in `ui::open`. One call per
/// module.
pub(super) fn on_event(name: &str, v: &Value, cx: &mut App) {
    ai::on_event(name, v, cx);
    align::on_event(name, v, cx);
    downloads::on_event(name, v, cx);
    if name == "now-playing" {
        menubar::retitle(cx);
    }
}

/// Settings on one of the fork's tabs (`openForkSettings` in `ui/src/lib/fork/nav.ts`). Deferred:
/// the click that asks is still inside the window's own update.
pub(super) fn open_settings(tab: super::settings::Tab, window: &mut Window, cx: &mut App) {
    let handle = window.window_handle();
    cx.defer(move |cx| {
        let _ = handle.update(cx, |_, window, cx| super::open_settings_at(tab, window, cx));
    });
}
