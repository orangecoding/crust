//! Tabs in the title bar. With a single tab it is just a title.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::app::{app, on_main};
use crate::links::{self, Target};
use crate::ui::{bar_color, color, draw_text, font, rect, symbol, text};

/// Room for the close, minimize and zoom buttons.
const BUTTONS: f64 = 80.0;
const PLUS: f64 = 32.0;
/// For the arrow that says there is a new version.
const NEWS: f64 = 26.0;
const CLOSE: f64 = 24.0;
/// Below this width a click for a tab would often hit what closes it.
const NARROW: f64 = 3.0 * CLOSE;
/// Below this width a tab has no room for more than its name.
const ROOMY: f64 = 110.0;
/// How far the pointer has to move until a click becomes a drag.
const SLACK: f64 = 4.0;
/// The same up or down, which takes the window along instead of the tab.
const PULL: f64 = 12.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tab {
    pub id: u64,
    pub label: String,
    /// There is something the user has not seen yet.
    pub mark: bool,
    /// Where its programs wait for connections.
    pub ports: Vec<u16>,
}

/// A tab in the hand of the user.
struct Drag {
    id: u64,
    /// The click it began with.
    click: Retained<NSEvent>,
    start: NSPoint,
    /// Left edge of the tab, as soon as it moves.
    x: Option<f64>,
}

/// Where the user types a name for a tab.
#[derive(Clone)]
struct Editor {
    tab: u64,
    field: Retained<NSTextField>,
    /// What was there before.
    before: String,
}

#[derive(Default)]
pub struct Ivars {
    tabs: RefCell<Vec<Tab>>,
    active: Cell<usize>,
    hover: Cell<Option<usize>>,
    drag: RefCell<Option<Drag>>,
    /// The tab the last click was for, unless that has closed it.
    clicked: Cell<Option<u64>>,
    /// There is a new version the user has not heard of.
    news: Cell<bool>,
    editor: RefCell<Option<Editor>>,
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

        /// The answer above does not count in the title bar. There the system moves the window by
        /// itself, together with the tab in the user's hand, unless a view keeps its place out of
        /// it. Apple does not document this. Should it go away, everything is as it was before.
        #[unsafe(method(_opaqueRectForWindowMoveWhenInTitlebar))]
        fn keeps_the_window_still(&self) -> NSRect {
            let (left, size) = (self.left(), self.bounds().size);
            rect(left, 0.0, (size.width - left).max(0.0), size.height)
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
            if !app().tour().is_open() {
                self.set_hover(self.tab_at(self.position(event).x));
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.set_hover(None);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let start = self.position(event);
            let x = start.x;
            if x >= self.bounds().size.width - PLUS {
                return app().new_tab();
            }
            if x >= self.right() {
                return app().show_news();
            }
            if let Some(i) = self.port_at(x) {
                return self.open_port(i, event);
            }
            if let Some(i) = self.tab_at(x) {
                let id = self.ivars().tabs.borrow()[i].id;
                let before = self.ivars().clicked.take();
                // The second half of a double click is for the name, even if the first one has made
                // the × appear below the pointer.
                let is_double = event.clickCount() > 1 && before == Some(id);
                if x < self.tab_rect(i).origin.x + self.close_width(i) && !is_double {
                    return app().close_tab_at(i);
                }
                self.ivars().clicked.set(Some(id));
                app().select_tab(i);
                if event.clickCount() == 2 {
                    return self.edit(i);
                }
                let click = event.copy();
                self.ivars().drag.replace(Some(Drag { id, click, start, x: None }));
                return;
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

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.drag_to(self.position(event));
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            if self.ivars().drag.take().is_some() {
                self.setNeedsDisplay(true);
                let at = self.position(event);
                let inside = self.mouse_inRect(at, self.bounds());
                self.set_hover(self.tab_at(at.x).filter(|_| inside));
            }
        }

        #[unsafe(method(openPort:))]
        fn open_port_from_menu(&self, item: &NSMenuItem) {
            open_in_browser(item.tag() as u16);
        }
    }

    unsafe impl NSControlTextEditingDelegate for TabBar {
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn does_command(&self, _: &NSControl, _: &NSTextView, command: Sel) -> bool {
            let keep = command == sel!(insertNewline:);
            let done = keep || command == sel!(cancelOperation:);
            if done {
                self.finish_editing(keep);
            }
            done
        }

        #[unsafe(method(controlTextDidEndEditing:))]
        fn did_end_editing(&self, _: &NSNotification) {
            self.finish_editing(true);
        }
    }

    unsafe impl NSTextFieldDelegate for TabBar {}
);

fn open_in_browser(port: u16) {
    links::open(&Target::Web(format!("http://localhost:{port}")));
}

/// How the ports of a tab are shown, or nothing.
fn port_text(ports: &[u16]) -> Option<String> {
    let (first, others) = ports.split_first()?;
    Some(match others.len() {
        0 => format!(":{first}"),
        more => format!(":{first} +{more}"),
    })
}

/// How much of a tab closes it, counted from its left edge. A narrow one has to be selected first.
/// Otherwise there would be nothing left of it to select it with.
fn close_width(tab: f64, is_selected: bool) -> f64 {
    match (tab >= NARROW, is_selected) {
        (true, _) => CLOSE,
        (false, true) => CLOSE.min(tab / 2.0),
        (false, false) => 0.0,
    }
}

impl TabBar {
    pub fn new(mtm: MainThreadMarker) -> Retained<TabBar> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        unsafe { msg_send![super(this), init] }
    }

    pub fn update(&self, tabs: Vec<Tab>, active: usize) {
        let iv = self.ivars();
        if *iv.tabs.borrow() != tabs || iv.active.get() != active {
            let same = iv.tabs.borrow().len() == tabs.len();
            iv.tabs.replace(tabs);
            iv.active.set(active);
            if !same {
                iv.hover.set(None);
                // The tabs have another width now, and the pointer is somewhere else in them.
                iv.drag.take();
            }
            self.place_editor();
            self.setNeedsDisplay(true);
        }
    }

    /// Moves the tab in the user's hand, or the window if that is what the user pulls.
    fn drag_to(&self, pointer: NSPoint) {
        let iv = self.ivars();
        let mut drag = iv.drag.borrow_mut();
        let Some(d) = &mut *drag else { return };
        let position = iv.tabs.borrow().iter().position(|t| t.id == d.id);
        let Some(from) = position else { return };
        let (right, down) = (pointer.x - d.start.x, pointer.y - d.start.y);
        if d.x.is_none() {
            // No hand is steady when it begins to pull. Only a clear way up or down means the window.
            let sideways = 2.0 * right.abs() >= down.abs();
            let far = if sideways {
                right.abs() >= SLACK
            } else {
                down.abs() >= PULL
            };
            if !far {
                return;
            }
            if !sideways {
                // Tabs only move sideways. With several of them there is hardly any other place left
                // to take hold of the window.
                let click = d.click.clone();
                drag.take();
                // This runs until the button is let go, and meanwhile the labels change.
                drop(drag);
                if let Some(window) = self.window() {
                    window.performWindowDragWithEvent(&click);
                }
                return;
            }
            // From here on it counts from the edge of the tab.
            d.start.x -= self.tab_rect(from).origin.x;
        }
        let (first, n) = (self.tab_rect(0), iv.tabs.borrow().len());
        let (left, width) = (first.origin.x, first.size.width);
        let x = (pointer.x - d.start.x).clamp(left, left + (n - 1) as f64 * width);
        d.x = Some(x);
        drop(drag);
        let to = ((x - left) / width).round() as usize;
        if to != from {
            app().move_tab(from, to);
        }
        // The pointer does not tell while the button is down.
        iv.hover.set(Some(to));
        self.setNeedsDisplay(true);
    }

    /// Lets the user type a name for a tab. An empty one gives the tab its own back.
    pub fn edit(&self, i: usize) {
        let Some(tab) = self.ivars().tabs.borrow().get(i).cloned() else {
            return;
        };
        let edited = self.ivars().editor.borrow().as_ref().map(|e| e.tab);
        if edited == Some(tab.id) {
            return;
        }
        self.finish_editing(true);
        let field = NSTextField::textFieldWithString(&NSString::from_str(&tab.label), self.mtm());
        field.setBezeled(false);
        field.setDrawsBackground(false);
        field.setFocusRingType(NSFocusRingType::None);
        field.setAlignment(NSTextAlignment::Center);
        field.setFont(Some(&font(12.0, unsafe { NSFontWeightMedium })));
        field.setTextColor(Some(&color(app().settings().theme.fg, 0.95)));
        if let Some(cell) = field.cell() {
            cell.setScrollable(true);
            cell.setUsesSingleLineMode(true);
        }
        unsafe { field.setDelegate(Some(ProtocolObject::from_ref(self))) };
        self.addSubview(&field);
        self.ivars().editor.replace(Some(Editor {
            tab: tab.id,
            field: field.clone(),
            before: tab.label,
        }));
        self.place_editor();
        self.setNeedsDisplay(true);
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(&field));
        }
    }

    pub fn is_editing(&self) -> bool {
        self.ivars().editor.borrow().is_some()
    }

    /// Keeps the field on its tab.
    fn place_editor(&self) {
        let iv = self.ivars();
        let Some(editor) = iv.editor.borrow().clone() else {
            return;
        };
        let position = iv.tabs.borrow().iter().position(|t| t.id == editor.tab);
        let Some(i) = position else {
            return self.finish_editing(false);
        };
        let area = self.label_rect(i);
        let height = 16.0;
        let y = (area.size.height - height) / 2.0;
        let place = rect(area.origin.x, y, area.size.width, height);
        editor.field.setFrame(place);
    }

    fn finish_editing(&self, keep: bool) {
        // Taken out first, since removing the field ends the editing once more.
        let Some(editor) = self.ivars().editor.take() else {
            return;
        };
        let name = editor.field.stringValue().to_string();
        editor.field.removeFromSuperview();
        // Otherwise a look at the field would be enough to keep a tab from changing its name.
        let (id, keep) = (editor.tab, keep && name != editor.before);
        self.setNeedsDisplay(true);
        // AppKit is still busy with the field at this point.
        on_main(move |app| {
            if keep {
                app.rename_tab(id, &name);
            }
            // The editing also ends when something else takes the keyboard.
            if app.is_keyboard_free() {
                app.focus_terminal();
            }
        });
    }

    /// Where the port of a tab is shown, if it has one and there is room.
    fn port_rect(&self, i: usize) -> Option<NSRect> {
        let tabs = self.ivars().tabs.borrow();
        let shown = port_text(&tabs.get(i)?.ports)?;
        let black = NSColor::blackColor();
        let line = text(&shown, &port_font(), &black, NSTextAlignment::Left);
        let width = line.size().width.ceil() + 12.0;
        let (end, room) = if tabs.len() < 2 {
            (self.right(), self.right() - BUTTONS)
        } else {
            let tab = self.tab_rect(i);
            let hint = if i < 9 { CLOSE + 8.0 } else { 6.0 };
            (tab.origin.x + tab.size.width - hint, tab.size.width - hint)
        };
        let fits = room >= width + ROOMY - CLOSE;
        fits.then(|| rect(end - width, 0.0, width, self.bounds().size.height))
    }

    fn port_at(&self, x: f64) -> Option<usize> {
        let n = self.ivars().tabs.borrow().len();
        (0..n).find(|i| {
            let area = self.port_rect(*i);
            area.is_some_and(|a| (a.origin.x..a.origin.x + a.size.width).contains(&x))
        })
    }

    /// Opens a server in the browser. With several of them, the user has the choice.
    fn open_port(&self, i: usize, event: &NSEvent) {
        let ports = self.ivars().tabs.borrow()[i].ports.clone();
        if let [port] = ports[..] {
            return open_in_browser(port);
        }
        let menu = NSMenu::new(self.mtm());
        for port in ports {
            let title = NSString::from_str(&format!("Open localhost:{port}"));
            let (action, none) = (Some(sel!(openPort:)), ns_string!(""));
            let item = unsafe { menu.addItemWithTitle_action_keyEquivalent(&title, action, none) };
            item.setTag(port as isize);
            unsafe { item.setTarget(Some(self)) };
        }
        NSMenu::popUpContextMenu_withEvent_forView(&menu, event, self);
    }

    pub fn set_news(&self, on: bool) {
        if self.ivars().news.replace(on) != on {
            self.place_editor();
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

    /// Right edge of the tabs.
    fn right(&self) -> f64 {
        let news = if self.ivars().news.get() { NEWS } else { 0.0 };
        self.bounds().size.width - PLUS - news
    }

    fn tab_rect(&self, i: usize) -> NSRect {
        let n = self.ivars().tabs.borrow().len().max(1) as f64;
        let size = self.bounds().size;
        let w = ((self.right() - self.left()) / n).max(1.0);
        rect(self.left() + i as f64 * w, 0.0, w, size.height)
    }

    /// The part of a tab with the ×, or nothing.
    fn close_width(&self, i: usize) -> f64 {
        close_width(self.tab_rect(i).size.width, i == self.ivars().active.get())
    }

    /// The tab at a position. A lone title does not count as one.
    fn tab_at(&self, x: f64) -> Option<usize> {
        let n = self.ivars().tabs.borrow().len();
        let first = self.tab_rect(0);
        if n < 2 || x < first.origin.x || x >= self.right() {
            return None;
        }
        Some((((x - first.origin.x) / first.size.width) as usize).min(n - 1))
    }

    /// Room for the name of a tab.
    fn label_rect(&self, i: usize) -> NSRect {
        let height = self.bounds().size.height;
        let port = self.port_rect(i).map(|p| p.origin.x);
        if self.ivars().tabs.borrow().len() < 2 {
            // Centered in the window, not in the space next to the buttons.
            let end = self.bounds().size.width - BUTTONS;
            let side = end - port.map_or(end, |p| p.min(end));
            return rect(
                BUTTONS + side,
                0.0,
                (end - BUTTONS - 2.0 * side).max(0.0),
                height,
            );
        }
        let tab = self.tab_rect(i);
        let start = tab.origin.x + CLOSE;
        let end = port.unwrap_or(tab.origin.x + tab.size.width - CLOSE - 8.0);
        rect(start, 0.0, (end - start).max(0.0), height)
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

        let link = color(settings.theme.ansi[12], 0.95);
        if iv.news.get()
            && let Some(arrow) = symbol("arrow.down.circle", 14.0, &link)
        {
            let size = arrow.size();
            let x = self.right() + (NEWS - size.width) / 2.0;
            let y = (bounds.size.height - size.height) / 2.0;
            arrow.drawInRect(rect(x, y, size.width, size.height));
        }
        let draw_port = |i: usize, tab: &Tab, moved: f64| {
            if let Some((mut area, shown)) = self.port_rect(i).zip(port_text(&tab.ports)) {
                area.origin.x += moved;
                draw_text(&shown, &port_font(), &link, center, area);
            }
        };
        let tabs = iv.tabs.borrow();
        let edited = iv.editor.borrow().as_ref().map(|e| e.tab);
        if tabs.len() < 2 {
            if let Some(tab) = tabs.first() {
                let area = self.label_rect(0);
                if area.size.width > 0.0 && edited.is_none() {
                    draw_text(&tab.label, &font(13.0, semibold), &fg(0.75), center, area);
                }
                draw_port(0, tab, 0.0);
            }
            return;
        }

        let drag = iv.drag.borrow();
        let held = drag.as_ref().and_then(|d| Some((d.id, d.x?)));
        // The one in the user's hand comes last, so that it is above the others.
        let mut order: Vec<usize> = (0..tabs.len()).collect();
        order.sort_by_key(|i| held.is_some_and(|h| h.0 == tabs[*i].id));
        for i in order {
            let tab = &tabs[i];
            let mut area = self.tab_rect(i);
            let moved = match held {
                Some((id, x)) if id == tab.id => x - area.origin.x,
                _ => 0.0,
            };
            area.origin.x += moved;
            let (active, hover) = (i == iv.active.get(), iv.hover.get() == Some(i));
            let shape = rect(
                area.origin.x + 2.0,
                4.0,
                area.size.width - 4.0,
                area.size.height - 8.0,
            );
            let shape = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(shape, 6.0, 6.0);
            if moved != 0.0 {
                // Hides the name of the one below.
                color(settings.theme.bg.mix(settings.theme.fg, 0.09), 1.0).setFill();
                shape.fill();
            }
            if active || hover {
                fg(if active { 0.14 } else { 0.06 }).setFill();
                shape.fill();
            }
            if edited != Some(tab.id) {
                let strength = if active { 0.95 } else { 0.55 };
                let mut middle = self.label_rect(i);
                middle.origin.x += moved;
                draw_text(
                    &tab.label,
                    &font(12.0, medium),
                    &fg(strength),
                    center,
                    middle,
                );
            }
            draw_port(i, tab, moved);
            let close = self.close_width(i);
            if hover && close > 0.0 {
                // A little to the right of the middle, as long as there is room for that.
                let edge = close / 6.0;
                let close = rect(area.origin.x + edge, 0.0, close - edge, area.size.height);
                draw_text("×", &font(15.0, regular), &fg(0.8), center, close);
            } else if tab.mark {
                let middle = area.size.height / 2.0;
                let dot = rect(area.origin.x + CLOSE / 2.0 - 1.0, middle - 3.0, 6.0, 6.0);
                NSColor::systemOrangeColor().setFill();
                NSBezierPath::bezierPathWithOvalInRect(dot).fill();
            }
            if i < 9 && area.size.width > ROOMY {
                let end = area.origin.x + area.size.width;
                let hint = rect(end - CLOSE - 8.0, 0.0, CLOSE, area.size.height);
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

fn port_font() -> Retained<NSFont> {
    font(11.0, unsafe { NSFontWeightRegular })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_ports_take_little_room() {
        assert_eq!(port_text(&[]), None);
        assert_eq!(port_text(&[3000]).unwrap(), ":3000");
        assert_eq!(port_text(&[3000, 5173, 8080]).unwrap(), ":3000 +2");
    }

    #[test]
    fn a_narrow_tab_closes_only_when_it_is_selected() {
        for width in [CLOSE, 40.0, NARROW - 1.0] {
            assert_eq!(close_width(width, false), 0.0);
            let selected = close_width(width, true);
            assert!(selected > 0.0 && selected <= width / 2.0, "{width}");
        }
        for is_selected in [false, true] {
            assert_eq!(close_width(NARROW, is_selected), CLOSE);
            assert_eq!(close_width(300.0, is_selected), CLOSE);
        }
    }
}
