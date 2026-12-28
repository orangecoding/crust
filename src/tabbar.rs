//! Tabs in the title bar. With a single tab it is just a title.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::app::app;
use crate::ui::{bar_color, color, draw_text, font, rect};

/// Room for the close, minimize and zoom buttons.
const BUTTONS: f64 = 80.0;
const PLUS: f64 = 32.0;
const CLOSE: f64 = 24.0;

#[derive(Default)]
pub struct Ivars {
    labels: RefCell<Vec<String>>,
    /// Tabs with something the user has not seen yet.
    marks: RefCell<Vec<bool>>,
    active: Cell<usize>,
    hover: Cell<Option<usize>>,
}

define_class!(
    // SAFETY: NSView has no special requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "CrustTabBar"]
    pub struct TabBar;

    unsafe impl NSObjectProtocol for TabBar {}

    impl TabBar {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool {
            false
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            for area in self.trackingAreas() {
                self.removeTrackingArea(&area);
            }
            let options = NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::MouseMoved
                | NSTrackingAreaOptions::ActiveAlways
                | NSTrackingAreaOptions::InVisibleRect;
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    <NSTrackingArea as objc2::AnyThread>::alloc(),
                    self.bounds(),
                    options,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.set_hover(self.tab_at(self.position(event).x));
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.set_hover(None);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let x = self.position(event).x;
            if x >= self.bounds().size.width - PLUS {
                return app().new_tab();
            }
            if let Some(i) = self.tab_at(x) {
                if x < self.tab_rect(i).origin.x + CLOSE {
                    return app().close_tab_at(i);
                }
                app().select_tab(i);
            } else if event.clickCount() == 2 {
                if let Some(window) = self.window() {
                    window.performZoom(None);
                }
                return;
            }
            if let Some(window) = self.window() {
                window.performWindowDragWithEvent(event);
            }
        }
    }
);

impl TabBar {
    pub fn new(mtm: MainThreadMarker) -> Retained<TabBar> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        unsafe { msg_send![super(this), init] }
    }

    pub fn update(&self, labels: Vec<String>, marks: Vec<bool>, active: usize) {
        let iv = self.ivars();
        if *iv.labels.borrow() != labels || *iv.marks.borrow() != marks || iv.active.get() != active
        {
            iv.labels.replace(labels);
            iv.marks.replace(marks);
            iv.active.set(active);
            iv.hover.set(None);
            self.setNeedsDisplay(true);
        }
    }

    fn position(&self, event: &NSEvent) -> NSPoint {
        self.convertPoint_fromView(event.locationInWindow(), None)
    }

    fn set_hover(&self, tab: Option<usize>) {
        if self.ivars().hover.replace(tab) != tab {
            self.setNeedsDisplay(true);
        }
    }

    /// Left edge of the tabs. In full screen the window buttons are gone.
    fn left(&self) -> f64 {
        let full = self
            .window()
            .is_some_and(|w| w.styleMask().contains(NSWindowStyleMask::FullScreen));
        if full { 8.0 } else { BUTTONS }
    }

    fn tab_rect(&self, i: usize) -> NSRect {
        let n = self.ivars().labels.borrow().len().max(1) as f64;
        let size = self.bounds().size;
        let w = ((size.width - self.left() - PLUS) / n).max(1.0);
        rect(self.left() + i as f64 * w, 0.0, w, size.height)
    }

    /// The tab at a position. A lone title does not count as one.
    fn tab_at(&self, x: f64) -> Option<usize> {
        let n = self.ivars().labels.borrow().len();
        let first = self.tab_rect(0);
        if n < 2 || x < first.origin.x || x >= self.bounds().size.width - PLUS {
            return None;
        }
        Some((((x - first.origin.x) / first.size.width) as usize).min(n - 1))
    }

    fn draw(&self) {
        let iv = self.ivars();
        let settings = app().settings();
        let fg = |alpha: f64| color(settings.theme.fg, alpha);
        let bounds = self.bounds();
        bar_color(&settings.theme, settings.opacity).setFill();
        NSBezierPath::fillRect(bounds);

        let (regular, medium, semibold) = unsafe {
            (
                NSFontWeightRegular,
                NSFontWeightMedium,
                NSFontWeightSemibold,
            )
        };
        let center = NSTextAlignment::Center;
        let plus = rect(bounds.size.width - PLUS, 0.0, PLUS, bounds.size.height);
        draw_text("+", &font(16.0, regular), &fg(0.55), center, plus);

        let labels = iv.labels.borrow();
        if labels.len() < 2 {
            let title = labels.first().map_or("", |l| l);
            // Centered in the window, not in the space next to the buttons.
            let area = rect(
                BUTTONS,
                0.0,
                bounds.size.width - 2.0 * BUTTONS,
                bounds.size.height,
            );
            if area.size.width > 0.0 {
                draw_text(title, &font(13.0, semibold), &fg(0.75), center, area);
            }
            return;
        }

        for (i, label) in labels.iter().enumerate() {
            let tab = self.tab_rect(i);
            let (active, hover) = (i == iv.active.get(), iv.hover.get() == Some(i));
            if active || hover {
                fg(if active { 0.14 } else { 0.06 }).setFill();
                let shape = rect(
                    tab.origin.x + 2.0,
                    4.0,
                    tab.size.width - 4.0,
                    tab.size.height - 8.0,
                );
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(shape, 6.0, 6.0).fill();
            }
            let strength = if active { 0.95 } else { 0.55 };
            let middle = rect(
                tab.origin.x + CLOSE,
                0.0,
                (tab.size.width - 2.0 * CLOSE - 8.0).max(0.0),
                tab.size.height,
            );
            draw_text(label, &font(12.0, medium), &fg(strength), center, middle);
            if hover {
                let close = rect(tab.origin.x + 4.0, 0.0, CLOSE - 4.0, tab.size.height);
                draw_text("×", &font(15.0, regular), &fg(0.8), center, close);
            } else if iv.marks.borrow().get(i) == Some(&true) {
                let middle = tab.size.height / 2.0;
                let dot = rect(tab.origin.x + CLOSE / 2.0 - 1.0, middle - 3.0, 6.0, 6.0);
                NSColor::systemOrangeColor().setFill();
                NSBezierPath::bezierPathWithOvalInRect(dot).fill();
            }
            if i < 9 && tab.size.width > 110.0 {
                let end = tab.origin.x + tab.size.width;
                let hint = rect(end - CLOSE - 8.0, 0.0, CLOSE, tab.size.height);
                draw_text(
                    &format!("⌘{}", i + 1),
                    &font(11.0, regular),
                    &fg(0.4),
                    center,
                    hint,
                );
            }
        }
    }
}
