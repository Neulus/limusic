use gpui::Window;
use objc2::rc::Retained;
use objc2::runtime::AnyClass;
use objc2::{MainThreadMarker, MainThreadOnly as _};
use objc2_app_kit::{
    NSAnimatablePropertyContainer as _, NSAppearance, NSAppearanceCustomization as _,
    NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSAutoresizingMaskOptions, NSGlassEffectView,
    NSStatusItem, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState,
    NSVisualEffectView, NSWindow, NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

const RADIUS: f64 = 22.;
const GAP: f64 = 6.;

#[derive(Clone)]
pub struct Panel {
    window: Retained<NSWindow>,
    view: Retained<NSView>,
}

impl Panel {
    pub fn of(window: &Window) -> Option<Self> {
        let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        let view = unsafe { Retained::retain(handle.ns_view.as_ptr().cast::<NSView>()) }?;
        Some(Panel { window: view.window()?, view })
    }

    pub fn dress(&self, dark: Option<bool>) {
        self.window
            .setStyleMask(NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel);
        self.window.makeFirstResponder(Some(&self.view));
        self.window.setHidesOnDeactivate(false);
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

    pub fn hang_under(&self, item: &NSStatusItem) {
        let Some(icon) = item.button(self.window.mtm()).and_then(|button| button.window()) else {
            return;
        };
        let Some(screen) = icon.screen() else { return };
        let frame = frame_under(icon.frame(), screen.visibleFrame(), self.window.frame().size);
        self.window.setFrame_display(frame, true);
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

pub fn highlight(item: &NSStatusItem, lit: bool) {
    let button = MainThreadMarker::new().and_then(|mtm| item.button(mtm));
    if let Some(button) = button {
        button.highlight(lit);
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

fn frame_under(icon: NSRect, screen: NSRect, card: NSSize) -> NSRect {
    let left = screen.origin.x + GAP;
    let right = screen.origin.x + screen.size.width - GAP - card.width;
    let x = (icon.origin.x + (icon.size.width - card.width) / 2.).min(right).max(left);
    NSRect::new(NSPoint::new(x, icon.origin.y - GAP - card.height), card)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_stays_on_the_icons_screen() {
        let rect = |x, y, w, h| NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        let screen_left_of_primary = rect(-1920., 0., 1920., 1050.);
        let card = NSSize::new(340., 150.);
        let frame =
            |icon_x| frame_under(rect(icon_x, 1050., 30., 30.), screen_left_of_primary, card);
        assert_eq!(frame(-1000.).origin, NSPoint::new(-1000. + 15. - 170., 1050. - GAP - 150.));
        assert_eq!(frame(-30.).origin.x, -GAP - 340.);
        assert_eq!(frame(-1920.).origin.x, -1920. + GAP);
    }
}
