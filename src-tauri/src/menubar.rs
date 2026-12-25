//! Fork: the macOS menu bar player. A left-click on the status item opens a small Liquid Glass card
//! under it; the song's title can sit next to the icon.
//!
//! The card is the app's own SPA in a third window, like the mini player (mini.rs): the root layout
//! branches on the window label. Tauri can only host it in an `NSWindow`, and showing one of those
//! activates the app, which pulls the main window forward and leaves a fullscreen app's Space. So
//! the webview is moved into a non-activating `NSPanel` of our own, the kind menu bar extras use,
//! and the Tauri window stays behind as its hidden owner: events, IPC and `emit` still go to it.
//!
//! Everything AppKit lives on the main thread, hence the `thread_local`.

use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, NSObjectProtocol};
use objc2::{define_class, msg_send, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua,
    NSAppearanceNameDarkAqua, NSAutoresizingMaskOptions, NSBackingStoreType, NSColor,
    NSGlassEffectView, NSPanel, NSPopUpMenuWindowLevel, NSStatusBarButton, NSStatusItem, NSView,
    NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use tauri::tray::{MouseButtonState, TrayIcon};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

pub const LABEL: &str = "menubar";

const WIDTH: f64 = 340.0;
/// Until the page reports its own height ([`menubar_resize`]).
const INITIAL_HEIGHT: f64 = 156.0;
const RADIUS: f64 = 22.0;
/// Between the menu bar and the card, and between the card and the screen's sides.
const GAP: f64 = 6.0;

/// `"true"` while the song's title shows next to the icon. Off by default.
pub const TITLE_KEY: &str = "menubar_title";
/// A long title makes macOS drop status items behind the notch, ours included.
const TITLE_CHARS: usize = 32;

/// The current track as the menu bar shows it, kept so the setting can apply without a track change.
static TRACK: Mutex<String> = Mutex::new(String::new());

struct Popover {
    panel: Retained<PopoverPanel>,
    view: Retained<NSView>,
    /// Lit while the card is open, like any menu bar item with its menu down.
    button: RefCell<Option<Retained<NSStatusBarButton>>>,
    open: Cell<bool>,
    closed_at: Cell<Option<Instant>>,
}

thread_local! {
    static POPOVER: RefCell<Option<Popover>> = const { RefCell::new(None) };
}

define_class!(
    // SAFETY: NSPanel has no subclassing requirements, and this adds no ivars and no Drop.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "LimusicMenuBarPanel"]
    struct PopoverPanel;

    unsafe impl NSObjectProtocol for PopoverPanel {}

    impl PopoverPanel {
        /// A borderless panel refuses by default, and then gets neither keys nor `resignKeyWindow`.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        /// A click anywhere else, or another app coming forward.
        #[unsafe(method(resignKeyWindow))]
        fn resign_key(&self) {
            let _: () = unsafe { msg_send![super(self), resignKeyWindow] };
            hide();
        }
    }
);

/// The monochrome icon, and the title if it is on.
pub fn init(tray: &TrayIcon) {
    set_icon(tray);
    apply_title(tray.app_handle());
}

/// A template image, which macOS tints for the menu bar it is on. An icon the user picked (#173) is
/// shown as it is: it can be any picture, and tinting one keeps nothing but its outline.
pub fn set_icon(tray: &TrayIcon) {
    let app = tray.app_handle();
    let custom = crate::appicon::custom_path(app).and_then(|_| crate::appicon::current(app));
    let template = custom.is_none();
    let icon = custom.unwrap_or_else(|| tauri::include_image!("icons/menubar.png"));
    let _ = tray.set_icon_with_as_template(Some(icon), template);
}

/// `None` when nothing is current.
pub fn set_track(app: &AppHandle, title: Option<&str>) {
    *TRACK.lock().unwrap() = title.map(|t| shorten(t, TITLE_CHARS)).unwrap_or_default();
    apply_title(app);
}

/// Put the title next to the icon, or take it away, as the setting says.
pub fn apply_title(app: &AppHandle) {
    let on = app
        .try_state::<std::sync::Arc<crate::state::AppState>>()
        .is_some_and(|s| s.db.get_setting(TITLE_KEY).as_deref() == Some("true"));
    let handle = app.clone();
    // Posted, not awaited: tracks change on the player's tasks, which must not block on the UI.
    let _ = app.run_on_main_thread(move || {
        let title = if on { TRACK.lock().unwrap().clone() } else { String::new() };
        if let Some(tray) = handle.tray_by_id("main") {
            // Always `Some`: `tray-icon` ignores `None` here instead of clearing the title.
            let _ = tray.set_title(Some(title));
        }
    });
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let cut: String = s.chars().take(max - 1).collect();
    format!("{}…", cut.trim_end())
}

/// A left-click on the status item. Opens on the press, like every other menu bar item.
pub fn on_click(tray: &TrayIcon, state: MouseButtonState) {
    let app = tray.app_handle().clone();
    let _ = tray.with_inner_tray_icon(move |t| {
        let Some(item) = t.ns_status_item() else { return };
        match state {
            MouseButtonState::Down => toggle(&app, &item),
            // `tray-icon` turns the highlight off on release.
            MouseButtonState::Up => with(|p| p.highlight(p.open.get())),
        }
    });
}

fn toggle(app: &AppHandle, item: &NSStatusItem) {
    let mtm = MainThreadMarker::new().expect("tray events arrive on the main thread");
    if POPOVER.with_borrow(Option::is_none) {
        if let Err(e) = build(app) {
            tracing::warn!("couldn't open the menu bar player: {e}");
            return;
        }
    }
    with(|p| {
        // The press that closes it may have taken key focus, and so closed it, just before it
        // arrived here. Without this the same click would open it again.
        let just_closed =
            p.closed_at.get().is_some_and(|at| at.elapsed() < Duration::from_millis(150));
        if p.open.get() {
            hide();
        } else if !just_closed {
            p.show(item, mtm);
        }
    });
}

fn with(f: impl FnOnce(&Popover)) {
    POPOVER.with_borrow(|p| {
        if let Some(p) = p {
            f(p);
        }
    });
}

fn hide() {
    with(|p| {
        // First, because `orderOut` resigns key and lands here again.
        if !p.open.replace(false) {
            return;
        }
        p.closed_at.set(Some(Instant::now()));
        p.panel.orderOut(None);
        p.highlight(false);
    });
}

impl Popover {
    fn show(&self, item: &NSStatusItem, mtm: MainThreadMarker) {
        let Some(button) = item.button(mtm) else { return };
        let Some(bar) = button.window() else { return };
        let Some(screen) = bar.screen() else { return };
        let height = self.panel.frame().size.height;
        self.panel.setFrame_display(frame_under(bar.frame(), screen.visibleFrame(), height), true);
        self.panel.makeKeyAndOrderFront(None);
        self.panel.makeFirstResponder(Some(&self.view));
        *self.button.borrow_mut() = Some(button);
        self.open.set(true);
        self.highlight(true);
    }

    fn highlight(&self, on: bool) {
        if let Some(b) = &*self.button.borrow() {
            b.highlight(on);
        }
    }
}

/// Centred under the icon and kept on its screen. AppKit coordinates: y grows upwards.
fn frame_under(icon: NSRect, screen: NSRect, height: f64) -> NSRect {
    let left = screen.origin.x + GAP;
    let right = screen.origin.x + screen.size.width - GAP - WIDTH;
    let x = (icon.origin.x + (icon.size.width - WIDTH) / 2.0).min(right).max(left);
    NSRect::new(NSPoint::new(x, icon.origin.y - GAP - height), NSSize::new(WIDTH, height))
}

fn build(app: &AppHandle) -> tauri::Result<()> {
    let win = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("index.html".into()))
        .title("Limusic Menu Bar Player")
        .inner_size(WIDTH, INITIAL_HEIGHT)
        .decorations(false)
        .transparent(true)
        .accept_first_mouse(true)
        .focused(false)
        .visible(false);
    let win = crate::webview::proxied(win).build()?;
    // Runs right here, not later: this is the main thread already.
    win.with_webview(|wv| {
        let mtm = MainThreadMarker::new().expect("with_webview runs on the main thread");
        // SAFETY: `inner` is the live WKWebView, an NSView, and retaining it keeps it that way.
        let Some(view) = (unsafe { Retained::retain(wv.inner().cast::<NSView>()) }) else { return };
        let panel = panel(&view, mtm);
        POPOVER.set(Some(Popover {
            panel,
            view,
            button: RefCell::new(None),
            open: Cell::new(false),
            closed_at: Cell::new(None),
        }));
    })
}

fn panel(view: &NSView, mtm: MainThreadMarker) -> Retained<PopoverPanel> {
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(WIDTH, INITIAL_HEIGHT));
    // `NonactivatingPanel` has to be there from the start: set later, AppKit keeps activating.
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    // SAFETY: NSWindow's designated initializer, with its documented argument types.
    let panel: Retained<PopoverPanel> = unsafe {
        msg_send![
            PopoverPanel::alloc(mtm),
            initWithContentRect: rect,
            styleMask: style,
            backing: NSBackingStoreType::Buffered,
            defer: false,
        ]
    };
    // SAFETY: we own it through `Retained`; a second release on close would be one too many.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(true);
    panel.setLevel(NSPopUpMenuWindowLevel);
    // Panels hide while their app is inactive, and here it nearly always is.
    panel.setHidesOnDeactivate(false);
    panel.setAnimationBehavior(NSWindowAnimationBehavior::UtilityWindow);
    // On whichever Space the click was, another app's fullscreen one included.
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::MoveToActiveSpace
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    panel.setContentView(Some(&backing(view, rect, mtm)));
    panel
}

/// Liquid Glass with the page inside it. Before macOS 26 there is none, and the card gets the
/// blurred material system popovers have there.
///
/// Either way in a view that clips it round. For the glass too, which rounds itself: it also draws a
/// faint shadow into the corners it leaves, and the window's own outline then follows that square.
fn backing(view: &NSView, rect: NSRect, mtm: MainThreadMarker) -> Retained<NSView> {
    let fill = |parent: &NSView, child: &NSView| {
        child.setFrame(rect);
        child.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        parent.addSubview(child);
    };
    let round = NSView::initWithFrame(NSView::alloc(mtm), rect);
    round.setWantsLayer(true);
    if let Some(layer) = round.layer() {
        layer.setCornerRadius(RADIUS);
        layer.setMasksToBounds(true);
    }
    if AnyClass::get(c"NSGlassEffectView").is_some() {
        let glass = NSGlassEffectView::initWithFrame(NSGlassEffectView::alloc(mtm), rect);
        glass.setCornerRadius(RADIUS);
        glass.setContentView(Some(view));
        fill(&round, &glass);
    } else {
        let blur = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), rect);
        blur.setMaterial(NSVisualEffectMaterial::Popover);
        blur.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        blur.setState(NSVisualEffectState::Active);
        fill(&blur, view);
        fill(&round, &blur);
    }
    round
}

/// The page's height changed (the Up next list opened or closed). The card hangs from the menu bar,
/// so it grows downwards.
#[tauri::command]
pub fn menubar_resize(app: AppHandle, height: f64, animate: bool) -> Result<(), String> {
    app.run_on_main_thread(move || {
        with(|p| {
            let mut frame = p.panel.frame();
            frame.origin.y += frame.size.height - height;
            frame.size.height = height;
            if animate && p.open.get() {
                p.panel.animator().setFrame_display(frame, true);
            } else {
                p.panel.setFrame_display(frame, true);
            }
        });
    })
    .map_err(|e| e.to_string())
}

/// Esc.
#[tauri::command]
pub fn menubar_hide(app: AppHandle) -> Result<(), String> {
    app.run_on_main_thread(hide).map_err(|e| e.to_string())
}

/// Glass takes its tint from the window's appearance, not from the page, so a Limusic set to dark on
/// a light desktop has to say so. `None` follows the system.
#[tauri::command]
pub fn menubar_appearance(app: AppHandle, dark: Option<bool>) -> Result<(), String> {
    app.run_on_main_thread(move || {
        // SAFETY: AppKit's own constants, set before main and never changed.
        let name = dark.map(|d| unsafe {
            if d {
                NSAppearanceNameDarkAqua
            } else {
                NSAppearanceNameAqua
            }
        });
        let appearance = name.and_then(NSAppearance::appearanceNamed);
        with(|p| p.panel.setAppearance(appearance.as_deref()));
    })
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_stays_on_the_icons_screen() {
        let rect = |x, y, w, h| NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        // A display left of the primary, so its x is negative.
        let screen = rect(-1920.0, 0.0, 1920.0, 1050.0);
        let x = |icon_x| frame_under(rect(icon_x, 1050.0, 30.0, 30.0), screen, 150.0).origin.x;
        assert_eq!(x(-1000.0), -1000.0 + 15.0 - WIDTH / 2.0);
        assert_eq!(x(-30.0), -GAP - WIDTH, "right edge");
        assert_eq!(x(-1920.0), -1920.0 + GAP, "left edge");
    }
}
