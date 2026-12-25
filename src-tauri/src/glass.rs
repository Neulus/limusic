//! Fork: the native half of the Liquid Glass theme (`ui/src/lib/fork/glass.svelte.ts`).
//!
//! Directly inserts an `NSGlassEffectView` under the webview via `objc2` on macOS 26+.
//! On macOS < 26 `NSGlassEffectView` does not exist, so `glass_supported` returns `false` and
//! `glass_set` returns `Ok(false)` without touching AppKit or the webview. Elsewhere both
//! commands are no-ops.

use tauri::WebviewWindow;

/// Liquid Glass can be shown on this machine: macOS 26 or later.
#[tauri::command]
pub fn glass_supported() -> bool {
    supported()
}

/// Put the calling window on glass (`on`), or take it off. Answers whether it is on glass now,
/// so the UI can drop the theme on a machine that can't show it.
///
/// `appearance` is the light/dark mode the user forced in the app, `None` while it follows the
/// system. The glass takes its tint from AppKit's appearance, which follows the system, so a
/// dark page on light glass would put white text on near-white. Forced only while glass is on.
#[tauri::command]
pub fn glass_set(
    window: WebviewWindow,
    on: bool,
    appearance: Option<String>,
) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        use std::sync::atomic::Ordering;
        use tauri::Theme;

        // Never touch AppKit, WKWebView, or window state on macOS < 26 (e.g. after restoring a
        // backup whose saved theme is `glass`).
        if !supported() {
            return Ok(false);
        }

        // The menu bar player is always on glass, its own (`menubar.rs`), and its page sits inside
        // that view: taking "the glass" off its window would take the page with it. Answered as
        // done, because a no makes the UI save the default theme.
        if window.label() == crate::menubar::LABEL {
            return Ok(on);
        }

        // The mini player is created transparent and paints its own rounded card (`mini.rs`).
        // The main window is opaque unless glass is on, so the system frame and the resize
        // backdrop keep the window colour for every other theme.
        let main = window.label() != crate::mini::LABEL;
        let fullscreen = main && window.is_fullscreen().unwrap_or(false);
        // The mini player's card is `rounded-2xl`. The main window's glass already follows the
        // frame; `apply_shape` cuts the content view to match.
        let corner_radius: f64 = if main { 0.0 } else { 16.0 };

        // Run opacity, corner clipping, and view attach/detach in one main-thread turn so they
        // never race or flash between states.
        window
            .with_webview(move |wv| unsafe {
                let ns_window = wv.ns_window() as *mut objc2::runtime::AnyObject;
                let webview = wv.inner() as *mut objc2::runtime::AnyObject;
                if ns_window.is_null() || webview.is_null() {
                    return;
                }
                if on {
                    if main {
                        set_see_through(ns_window, webview, true);
                        MAIN_ON.store(true, Ordering::Relaxed);
                        apply_shape(ns_window, if fullscreen { 2 } else { 1 });
                    }
                    attach_glass(ns_window, corner_radius);
                } else {
                    detach_glass(ns_window);
                    if main {
                        MAIN_ON.store(false, Ordering::Relaxed);
                        apply_shape(ns_window, 0);
                        set_see_through(ns_window, webview, false);
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        let theme = match (on, appearance.as_deref()) {
            (true, Some("dark")) => Some(Theme::Dark),
            (true, Some("light")) => Some(Theme::Light),
            _ => None,
        };
        window.set_theme(theme).map_err(|e| e.to_string())?;
        Ok(on)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, on, appearance);
        Ok(false)
    }
}

/// Re-cut the main window's corners when it enters or leaves fullscreen (theater mode), where the
/// frame is square. Hooked into `on_window_event` in lib.rs.
pub fn on_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    #[cfg(target_os = "macos")]
    if matches!(event, tauri::WindowEvent::Resized(_))
        && window.label() == "main"
        && MAIN_ON.load(std::sync::atomic::Ordering::Relaxed)
    {
        shape(window, true);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (window, event);
}

/// The main window is on glass. Read by `on_window_event`.
#[cfg(target_os = "macos")]
static MAIN_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What `apply_shape` last applied: 0 nothing, 1 rounded, 2 square. Resized fires on every frame
/// of a drag, and only a fullscreen flip changes the answer.
#[cfg(target_os = "macos")]
static SHAPE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(target_os = "macos")]
fn supported() -> bool {
    objc2::runtime::AnyClass::get(c"NSGlassEffectView").is_some()
}

#[cfg(not(target_os = "macos"))]
fn supported() -> bool {
    false
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ptr;
    use std::sync::atomic::Ordering;

    use objc2::runtime::{AnyClass, AnyObject, MessageReceiver};
    use objc2::{class, msg_send, sel, Encode, Encoding};

    use super::SHAPE;

    const NS_VIEW_WIDTH_SIZABLE: usize = 2;
    const NS_VIEW_HEIGHT_SIZABLE: usize = 16;
    const NS_WINDOW_BELOW: isize = -1;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    unsafe impl Encode for CGPoint {
        const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
    }

    unsafe impl Encode for CGSize {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }

    unsafe impl Encode for CGRect {
        const ENCODING: Encoding =
            Encoding::Struct("CGRect", &[CGPoint::ENCODING, CGSize::ENCODING]);
    }

    /// Find an existing `glass_cls` subview directly attached to `content`.
    ///
    /// Keeping view ownership in AppKit's subview list (rather than a side-table keyed by window
    /// label) means destroying and reopening the mini player never leaves a stale pointer behind.
    pub(super) unsafe fn find_subview_of_class(
        content: *mut AnyObject,
        cls: &AnyClass,
    ) -> Option<*mut AnyObject> {
        let subviews: *mut AnyObject = msg_send![content, subviews];
        if subviews.is_null() {
            return None;
        }
        let count: usize = msg_send![subviews, count];
        for i in 0..count {
            let view: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
            if !view.is_null() && msg_send![view, isKindOfClass: cls] {
                return Some(view);
            }
        }
        None
    }

    /// Insert (or update) a `cls` view beneath all existing subviews of `content`.
    pub(super) unsafe fn attach_view_of_class(
        content: *mut AnyObject,
        cls: &AnyClass,
        corner_radius: f64,
    ) {
        let glass = match find_subview_of_class(content, cls) {
            Some(existing) => existing,
            None => {
                let bounds: CGRect = msg_send![content, bounds];
                let alloc: *mut AnyObject = msg_send![cls, alloc];
                let view: *mut AnyObject = msg_send![alloc, initWithFrame: bounds];
                if view.is_null() {
                    return;
                }
                let _: () = msg_send![
                    view,
                    setAutoresizingMask: NS_VIEW_WIDTH_SIZABLE | NS_VIEW_HEIGHT_SIZABLE
                ];
                let _: () = msg_send![
                    content,
                    addSubview: view,
                    positioned: NS_WINDOW_BELOW,
                    relativeTo: ptr::null_mut::<AnyObject>()
                ];
                // `content` retained `view` in `addSubview:`; drop our +1 from `alloc`/`init`.
                let _: () = msg_send![view, release];
                view
            }
        };

        if corner_radius > 0.0 && msg_send![glass, respondsToSelector: sel!(setCornerRadius:)] {
            let _: () = msg_send![glass, setCornerRadius: corner_radius];
        }
        let _: () = msg_send![glass, setWantsLayer: true];
        let layer: *mut AnyObject = msg_send![glass, layer];
        if !layer.is_null() {
            let _: () = msg_send![layer, setCornerRadius: corner_radius];
            let _: () = msg_send![layer, setMasksToBounds: true];
        }
    }

    /// Remove any `cls` subviews from `content`.
    pub(super) unsafe fn detach_views_of_class(content: *mut AnyObject, cls: &AnyClass) {
        while let Some(view) = find_subview_of_class(content, cls) {
            let _: () = msg_send![view, removeFromSuperview];
        }
    }

    pub(super) unsafe fn attach_glass(ns_window: *mut AnyObject, corner_radius: f64) {
        let Some(glass_cls) = AnyClass::get(c"NSGlassEffectView") else {
            return;
        };
        let content: *mut AnyObject = msg_send![ns_window, contentView];
        if content.is_null() {
            return;
        }
        attach_view_of_class(content, glass_cls, corner_radius);
    }

    pub(super) unsafe fn detach_glass(ns_window: *mut AnyObject) {
        let Some(glass_cls) = AnyClass::get(c"NSGlassEffectView") else {
            return;
        };
        let content: *mut AnyObject = msg_send![ns_window, contentView];
        if content.is_null() {
            return;
        }
        detach_views_of_class(content, glass_cls);
    }

    /// Let the glass under the webview show through the main window, or make it opaque again.
    ///
    /// `tauri.macos.conf.json` creates the main window opaque, and Tauri can't change that later:
    /// its `set_background_color` clears the colours but leaves `NSWindow.opaque` set, and an
    /// opaque window is never composited with what is behind it, so the glass would have nothing
    /// to refract. Off is the exact state the window was created in. `drawsBackground` is the
    /// private KVC key wry's own `transparent` uses.
    pub(super) unsafe fn set_see_through(
        ns_window: *mut AnyObject,
        webview: *mut AnyObject,
        on: bool,
    ) {
        let color: *mut AnyObject = if on {
            msg_send![class!(NSColor), clearColor]
        } else {
            msg_send![class!(NSColor), windowBackgroundColor]
        };
        let _: () = msg_send![ns_window, setOpaque: !on];
        let _: () = msg_send![ns_window, setBackgroundColor: color];
        let draws: *mut AnyObject = msg_send![class!(NSNumber), numberWithBool: !on];
        let key: *mut AnyObject =
            msg_send![class!(NSString), stringWithUTF8String: c"drawsBackground".as_ptr()];
        let _: () = msg_send![webview, setValue: draws, forKey: key];
        let _: () = msg_send![ns_window, invalidateShadow];
    }

    /// Cut the content view to the frame's rounded corners. An opaque window gets that from
    /// AppKit; a transparent one doesn't, so whatever the page paints into a corner (the page
    /// itself, a panel) would stand square past the frame. Square in fullscreen, none at all when
    /// off.
    ///
    /// The radius is the frame's own (`_cornerRadius`, private: 16 on macOS 26/27), read rather
    /// than hardcoded because it differs between releases; 16 if it ever goes away. The curve is
    /// the frame's continuous one, which a CSS `border-radius` can't draw.
    pub(super) unsafe fn apply_shape(ns_window: *mut AnyObject, want: u8) {
        if SHAPE.load(Ordering::Relaxed) == want {
            return;
        }
        let content: *mut AnyObject = msg_send![ns_window, contentView];
        if content.is_null() {
            return;
        }
        let radius: f64 = if want != 1 {
            0.0
        } else if msg_send![ns_window, respondsToSelector: sel!(_cornerRadius)] {
            ns_window.send_message(sel!(_cornerRadius), ())
        } else {
            16.0
        };
        let _: () = msg_send![content, setWantsLayer: true];
        let layer: *mut AnyObject = msg_send![content, layer];
        if layer.is_null() {
            return;
        }
        let curve: *mut AnyObject =
            msg_send![class!(NSString), stringWithUTF8String: c"continuous".as_ptr()];
        let _: () = msg_send![layer, setCornerCurve: curve];
        let _: () = msg_send![layer, setCornerRadius: radius];
        let _: () = msg_send![layer, setMasksToBounds: radius > 0.0];
        SHAPE.store(want, Ordering::Relaxed);
    }

    pub(super) fn shape(window: &tauri::Window, on: bool) {
        let want = match (on, window.is_fullscreen().unwrap_or(false)) {
            (false, _) => 0,
            (true, false) => 1,
            (true, true) => 2,
        };
        if SHAPE.load(Ordering::Relaxed) == want {
            return;
        }
        let win = window.clone();
        let _ = window.run_on_main_thread(move || unsafe {
            if let Ok(ns_window) = win.ns_window() {
                apply_shape(ns_window as *mut AnyObject, want);
            }
        });
    }
}

#[cfg(target_os = "macos")]
use mac::{apply_shape, attach_glass, detach_glass, set_see_through, shape};

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{class, msg_send};

    use super::mac::{attach_view_of_class, detach_views_of_class, find_subview_of_class};

    /// Exercises every `objc2` `msg_send!` signature in attach/detach against live AppKit views
    /// (with debug-mode type-encoding checks), including idempotent re-attach and detach.
    #[test]
    fn attach_and_detach_subview_is_idempotent() {
        unsafe {
            let parent_alloc: *mut AnyObject = msg_send![class!(NSView), alloc];
            let parent: *mut AnyObject = msg_send![parent_alloc, init];
            assert!(!parent.is_null());

            // Use NSVisualEffectView as a stand-in distinct from the plain NSView parent so
            // `isKindOfClass:` works on macOS < 26 where NSGlassEffectView does not exist.
            let child_cls = AnyClass::get(c"NSVisualEffectView").expect("NSVisualEffectView");

            assert!(find_subview_of_class(parent, child_cls).is_none());

            attach_view_of_class(parent, child_cls, 16.0);
            let first = find_subview_of_class(parent, child_cls).expect("attached");

            // Second attach reuses the existing subview instead of stacking duplicates.
            attach_view_of_class(parent, child_cls, 0.0);
            let second = find_subview_of_class(parent, child_cls).expect("reused");
            assert_eq!(first, second);

            let subviews: *mut AnyObject = msg_send![parent, subviews];
            let count: usize = msg_send![subviews, count];
            assert_eq!(count, 1);

            detach_views_of_class(parent, child_cls);
            assert!(find_subview_of_class(parent, child_cls).is_none());

            let _: () = msg_send![parent, release];
        }
    }
}
