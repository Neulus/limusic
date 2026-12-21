//! Fork: AppKit's half of Liquid Glass, the Tauri app's `src-tauri/src/glass.rs` over a GPUI
//! window. An `NSGlassEffectView` goes under GPUI's view in the window's content view, where GPUI
//! puts its own blur view; GPUI's `set_background_appearance` makes the window see-through over
//! it. `NSGlassEffectView` exists on macOS 26 and later only: everything here is reached through
//! `super::supported`, so an older macOS never gets a message from it.

use std::ptr;

use gpui::Window;
use objc2::runtime::{AnyClass, AnyObject, MessageReceiver};
use objc2::{class, msg_send, sel, Encode, Encoding};

use super::{Applied, Corner};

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

// SAFETY: the layouts above are CoreGraphics' own (two doubles, two doubles, a point and a size).
unsafe impl Encode for CGPoint {
    const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
}

unsafe impl Encode for CGSize {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
}

unsafe impl Encode for CGRect {
    const ENCODING: Encoding = Encoding::Struct("CGRect", &[CGPoint::ENCODING, CGSize::ENCODING]);
}

/// The glass view's class, which AppKit has from macOS 26 on.
fn glass_class() -> Option<&'static AnyClass> {
    AnyClass::get(c"NSGlassEffectView")
}

pub(super) fn supported() -> bool {
    glass_class().is_some()
}

/// The `NSWindow` under a GPUI window: the raw handle is GPUI's `NSView`.
fn ns_window(window: &Window) -> Option<*mut AnyObject> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    // The trait's, not `Window::window_handle`, which is GPUI's own handle and shadows it.
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(h) = handle.as_raw() else { return None };
    let view = h.ns_view.as_ptr().cast::<AnyObject>();
    // SAFETY: GPUI's live view of this window, messaged on the main thread it lives on.
    let ns_window: *mut AnyObject = unsafe { msg_send![view, window] };
    (!ns_window.is_null()).then_some(ns_window)
}

/// Take `window` from `was` to `now`: glass in or out, its corners, its appearance. One turn on
/// the main thread, so nothing is ever drawn halfway between the two.
pub(super) fn apply(window: &Window, was: Applied, now: Applied) {
    let Some(glass_cls) = glass_class() else { return };
    let Some(ns_window) = ns_window(window) else { return };
    // SAFETY: AppKit's documented selectors on the window's own objects, on the main thread. The
    // glass class exists (checked above), so this is macOS 26 or later.
    unsafe {
        let content: *mut AnyObject = msg_send![ns_window, contentView];
        if content.is_null() {
            return;
        }
        let card = |c: Corner| if let Corner::Card(r) = c { f64::from(r) } else { 0. };
        if now.on {
            if !was.on || was.corner != now.corner {
                attach_view_of_class(content, glass_cls, card(now.corner));
            }
        } else if was.on {
            detach_views_of_class(content, glass_cls);
        }
        // The main window's cut; the mini player's card is cut by its glass view alone.
        let cut = |c: Corner| matches!(c, Corner::Rounded | Corner::Square);
        if was.corner != now.corner && (cut(was.corner) || cut(now.corner)) {
            apply_shape(ns_window, content, now.corner);
        }
        if was.dark != now.dark {
            set_appearance(ns_window, now.dark);
        }
    }
}

/// The `cls` view directly under `content`, if there is one.
///
/// AppKit's subview list keeps it rather than a side table, so a window closed and made again
/// (the mini player, the main window after it) never leaves a stale pointer behind.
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

/// A `cls` view under every other subview of `content`, filling it, its corners cut to
/// `corner_radius`; the one already there is reused.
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
    // `NSGlassEffectView.cornerRadius` (macOS 26) shapes the glass itself; the layer clips it.
    if corner_radius > 0. && msg_send![glass, respondsToSelector: sel!(setCornerRadius:)] {
        let _: () = msg_send![glass, setCornerRadius: corner_radius];
    }
    let _: () = msg_send![glass, setWantsLayer: true];
    let layer: *mut AnyObject = msg_send![glass, layer];
    if !layer.is_null() {
        let _: () = msg_send![layer, setCornerRadius: corner_radius];
        let _: () = msg_send![layer, setMasksToBounds: true];
    }
}

/// Every `cls` view gone from `content`.
pub(super) unsafe fn detach_views_of_class(content: *mut AnyObject, cls: &AnyClass) {
    while let Some(view) = find_subview_of_class(content, cls) {
        let _: () = msg_send![view, removeFromSuperview];
    }
}

/// Cut the content view to the frame's rounded corners. An opaque window gets that from AppKit;
/// a see-through one doesn't, so whatever GPUI paints into a corner would stand square past the
/// frame. Square in fullscreen, left to AppKit with glass off.
///
/// The radius is the frame's own (`_cornerRadius`, private: 16 on macOS 26), read rather than
/// hardcoded because it differs between releases; 16 if it ever goes away. The curve is the
/// frame's continuous one.
unsafe fn apply_shape(ns_window: *mut AnyObject, content: *mut AnyObject, corner: Corner) {
    let radius: f64 = match corner {
        Corner::Rounded if msg_send![ns_window, respondsToSelector: sel!(_cornerRadius)] => {
            ns_window.send_message(sel!(_cornerRadius), ())
        }
        Corner::Rounded => 16.,
        _ => 0.,
    };
    let _: () = msg_send![content, setWantsLayer: true];
    let layer: *mut AnyObject = msg_send![content, layer];
    if layer.is_null() {
        return;
    }
    let _: () = msg_send![layer, setCornerCurve: ns_string(c"continuous")];
    let _: () = msg_send![layer, setCornerRadius: radius];
    let _: () = msg_send![layer, setMasksToBounds: radius > 0.];
}

/// Hold the window to dark or light Aqua, or let it follow the system again (`None`). The glass
/// takes its tint from the window's appearance, so a dark app on light glass would put white text
/// on near-white. GPUI's own appearance follows the application's, which this leaves alone.
unsafe fn set_appearance(ns_window: *mut AnyObject, dark: Option<bool>) {
    let appearance: *mut AnyObject = match dark {
        Some(dark) => {
            let name =
                ns_string(if dark { c"NSAppearanceNameDarkAqua" } else { c"NSAppearanceNameAqua" });
            msg_send![class!(NSAppearance), appearanceNamed: name]
        }
        None => ptr::null_mut(),
    };
    let _: () = msg_send![ns_window, setAppearance: appearance];
}

/// An autoreleased `NSString`.
unsafe fn ns_string(s: &std::ffi::CStr) -> *mut AnyObject {
    msg_send![class!(NSString), stringWithUTF8String: s.as_ptr()]
}

#[cfg(test)]
mod tests {
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{class, msg_send};

    use super::{attach_view_of_class, detach_views_of_class, find_subview_of_class};

    /// Every `msg_send!` in attach and detach against live AppKit views (debug builds check the
    /// type encodings), re-attach and detach included.
    #[test]
    fn attach_and_detach_subview_is_idempotent() {
        // SAFETY: plain NSView calls on views this test owns.
        unsafe {
            let parent_alloc: *mut AnyObject = msg_send![class!(NSView), alloc];
            let parent: *mut AnyObject = msg_send![parent_alloc, init];
            assert!(!parent.is_null());

            // NSVisualEffectView stands in for NSGlassEffectView, which macOS 15 does not have:
            // distinct from the plain NSView parent, so `isKindOfClass:` tells them apart.
            let child_cls = AnyClass::get(c"NSVisualEffectView").expect("NSVisualEffectView");
            assert!(find_subview_of_class(parent, child_cls).is_none());

            attach_view_of_class(parent, child_cls, 16.);
            let first = find_subview_of_class(parent, child_cls).expect("attached");

            // A second attach reuses the view rather than stacking another.
            attach_view_of_class(parent, child_cls, 0.);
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
