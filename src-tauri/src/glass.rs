//! Fork: the native half of the Liquid Glass theme (`ui/src/lib/fork/glass.svelte.ts`).
//!
//! The glass is `tauri-plugin-liquid-glass`: an `NSGlassEffectView` inserted under the webview,
//! which needs macOS 26. On older macOS the plugin would fall back to an `NSVisualEffectView`
//! blur, which is not Liquid Glass, so the theme is not offered there and `glass_set` refuses.
//! Elsewhere both commands answer "no" and the plugin is not compiled in.

use tauri::{AppHandle, WebviewWindow};

/// Liquid Glass can be shown on this machine: macOS 26 or later.
#[tauri::command]
pub fn glass_supported(app: AppHandle) -> bool {
    supported(&app)
}

/// Put the calling window on glass (`on`), or take it off. Answers whether it is on glass now,
/// so the UI can drop the theme on a machine that can't show it.
///
/// `appearance` is the light/dark mode the user forced in the app, `None` while it follows the
/// system. The glass takes its tint from the app's AppKit appearance, which follows the system,
/// so a dark page on light glass would put white text on near-white. Forced only while glass is
/// on: AppKit appearance is app-wide, and no other theme needs it.
#[tauri::command]
pub fn glass_set(
    app: AppHandle,
    window: WebviewWindow,
    on: bool,
    appearance: Option<String>,
) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        use std::sync::atomic::Ordering;
        use tauri::Theme;
        use tauri_plugin_liquid_glass::{LiquidGlassConfig, LiquidGlassExt};

        let on = on && supported(&app);
        // The mini player is created transparent and paints its own rounded card (`mini.rs`).
        // The main window is opaque unless glass is on, so the system frame and the resize
        // backdrop keep the window colour for every other theme.
        let main = window.label() != crate::mini::LABEL;
        if main {
            see_through(&window, on)?;
            MAIN_ON.store(on, Ordering::Relaxed);
            shape(&window.as_ref().window(), on);
        }
        app.liquid_glass()
            .set_effect(
                &window,
                LiquidGlassConfig {
                    enabled: on,
                    // The mini player's card is `rounded-2xl`. The main window's glass already
                    // follows the frame; `shape` cuts the webview to match.
                    corner_radius: if main { 0.0 } else { 16.0 },
                    ..Default::default()
                },
            )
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
        let _ = (app, window, on, appearance);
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

/// What `shape` last applied: 0 nothing, 1 rounded, 2 square. Resized fires on every frame of a
/// drag, and only a fullscreen flip changes the answer.
#[cfg(target_os = "macos")]
static SHAPE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(target_os = "macos")]
fn supported(app: &AppHandle) -> bool {
    use tauri_plugin_liquid_glass::LiquidGlassExt;
    app.liquid_glass().is_supported()
}

#[cfg(not(target_os = "macos"))]
fn supported(_: &AppHandle) -> bool {
    false
}

/// Let the glass under the webview show through the main window, or make it opaque again.
///
/// `tauri.macos.conf.json` creates the main window opaque, and Tauri can't change that later: its
/// `set_background_color` clears the colours but leaves `NSWindow.opaque` set, and an opaque window
/// is never composited with what is behind it, so the glass would have nothing to refract. Off is
/// the exact state the window was created in. `drawsBackground` is the private KVC key wry's own
/// `transparent` uses.
#[cfg(target_os = "macos")]
fn see_through(window: &WebviewWindow, on: bool) -> Result<(), String> {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    window
        .with_webview(move |wv| unsafe {
            let ns_window = wv.ns_window() as *mut AnyObject;
            let webview = wv.inner() as *mut AnyObject;
            if ns_window.is_null() || webview.is_null() {
                return;
            }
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
        })
        .map_err(|e| e.to_string())
}

/// Cut the content view to the frame's rounded corners. An opaque window gets that from AppKit;
/// a transparent one doesn't, so whatever the page paints into a corner (the page itself, a
/// panel) would stand square past the frame. Square in fullscreen, none at all when off.
///
/// The radius is the frame's own (`_cornerRadius`, private: 16 on macOS 26/27), read rather than
/// hardcoded because it differs between releases; 16 if it ever goes away. The curve is the
/// frame's continuous one, which a CSS `border-radius` can't draw.
#[cfg(target_os = "macos")]
fn shape(window: &tauri::Window, on: bool) {
    use std::sync::atomic::Ordering;

    let want = match (on, window.is_fullscreen().unwrap_or(false)) {
        (false, _) => 0,
        (true, false) => 1,
        (true, true) => 2,
    };
    if SHAPE.swap(want, Ordering::Relaxed) == want {
        return;
    }
    let Ok(ns_window) = window.ns_window() else {
        return;
    };
    // A raw pointer isn't Send; the window outlives the hop to the main thread.
    let ns_window = ns_window as usize;
    let _ = window.run_on_main_thread(move || unsafe {
        use objc2::runtime::{AnyObject, MessageReceiver};
        use objc2::{class, msg_send, sel};

        let ns_window = ns_window as *mut AnyObject;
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
    });
}
