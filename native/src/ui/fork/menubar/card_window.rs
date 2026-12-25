use gpui::Window;
use objc2::rc::Retained;
use objc2::runtime::AnyClass;
use objc2::{MainThreadMarker, MainThreadOnly as _};
use objc2_app_kit::{
    NSAnimatablePropertyContainer as _, NSAppearance, NSAppearanceCustomization as _,
    NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSAutoresizingMaskOptions, NSGlassEffectView,
    NSStatusBarButton, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindow, NSWindowCollectionBehavior,
    NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

const RADIUS: f64 = 22.;
const GAP: f64 = 6.;

#[derive(Clone, Copy)]
pub struct Anchor {
    icon: NSRect,
    screen: NSRect,
}

impl Anchor {
    pub fn of(button: &NSStatusBarButton) -> Option<Self> {
        let window = button.window()?;
        Some(Anchor { icon: window.frame(), screen: window.screen()?.visibleFrame() })
    }

    fn frame(self, card: NSSize) -> NSRect {
        let Anchor { icon, screen } = self;
        let left = screen.origin.x + GAP;
        let right = screen.origin.x + screen.size.width - GAP - card.width;
        let x = (icon.origin.x + (icon.size.width - card.width) / 2.).min(right).max(left);
        NSRect::new(NSPoint::new(x, icon.origin.y - GAP - card.height), card)
    }
}

#[derive(Clone)]
pub struct CardWindow {
    window: Retained<NSWindow>,
    view: Retained<NSView>,
}

impl CardWindow {
    pub fn of(window: &Window) -> Option<Self> {
        let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        let view = unsafe { Retained::retain(handle.ns_view.as_ptr().cast::<NSView>()) }?;
        Some(CardWindow { window: view.window()?, view })
    }

    pub fn style(&self, dark: Option<bool>) {
        self.window
            .setStyleMask(NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel);
        self.window.makeFirstResponder(Some(&self.view));
        self.window.setHidesOnDeactivate(false);
        self.window.setCollectionBehavior(
            NSWindowCollectionBehavior::MoveToActiveSpace
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        let appearance = dark
            .map(|dark| unsafe {
                if dark {
                    NSAppearanceNameDarkAqua
                } else {
                    NSAppearanceNameAqua
                }
            })
            .and_then(NSAppearance::appearanceNamed);
        self.window.setAppearance(appearance.as_deref());
        let Some(content) = self.window.contentView() else { return };
        content.setWantsLayer(true);
        if let Some(layer) = content.layer() {
            layer.setCornerRadius(RADIUS);
            layer.setMasksToBounds(true);
        }
        content.addSubview_positioned_relativeTo(
            &backdrop(content.bounds(), self.window.mtm()),
            NSWindowOrderingMode::Below,
            None,
        );
    }

    pub fn hang_under(&self, anchor: Anchor) {
        self.window.setFrame_display(anchor.frame(self.window.frame().size), true);
    }

    pub fn set_height(&self, height: f64, animated: bool) {
        let mut frame = self.window.frame();
        frame.origin.y += frame.size.height - height;
        frame.size.height = height;
        if animated && self.window.isVisible() {
            self.window.animator().setFrame_display(frame, true);
        } else {
            self.window.setFrame_display(frame, true);
        }
    }
}

fn backdrop(bounds: NSRect, mtm: MainThreadMarker) -> Retained<NSView> {
    let view = if AnyClass::get(c"NSGlassEffectView").is_some() {
        let glass = NSGlassEffectView::initWithFrame(NSGlassEffectView::alloc(mtm), bounds);
        glass.setCornerRadius(RADIUS);
        glass.into_super()
    } else {
        let blur = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), bounds);
        blur.setMaterial(NSVisualEffectMaterial::Popover);
        blur.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        blur.setState(NSVisualEffectState::Active);
        blur.into_super()
    };
    view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_stays_on_the_icons_screen() {
        let rect = |x, y, w, h| NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        let screen = rect(-1920., 0., 1920., 1050.);
        let frame = |icon_x| {
            Anchor { icon: rect(icon_x, 1050., 30., 30.), screen }.frame(NSSize::new(340., 150.))
        };
        assert_eq!(frame(-1000.).origin, NSPoint::new(-1000. + 15. - 170., 1050. - GAP - 150.));
        assert_eq!(frame(-30.).origin.x, -GAP - 340.);
        assert_eq!(frame(-1920.).origin.x, -1920. + GAP);
    }
}
