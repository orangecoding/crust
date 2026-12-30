//! The line that searches in what the selected tab has printed. It opens below the terminal with
//! Command-F, in the place of the other lines.

use std::cell::{Cell, OnceCell, RefCell};

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::Point;
use alacritty_terminal::term::{Term, viewport_to_point};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::app::{app, on_main, try_app};
use crate::askpage::{Colors, HINTS, draw_hints};
use crate::search::{Count, Found, Needle, Step};
use crate::ui::{self, bar_color, mods, rect};

/// Around everything, sideways and up.
const PADDING: (f64, f64) = (16.0, 12.0);
/// Width of the magnifying glass with the gap behind it.
const ICON: f64 = 24.0;
/// Room for the number of matches, and for the keys if there is enough of it.
const COUNT: f64 = 104.0;
const KEYS: f64 = 236.0;
/// While a program prints, the matches are counted no more often than that, in nanoseconds.
const PAUSE: i64 = 500_000_000;

/// What the keys in the line do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Up,
    Down,
    Close,
}

#[derive(Default)]
pub struct Ivars {
    is_open: Cell<bool>,
    /// In a box, because views cannot align it.
    needle: RefCell<Option<Box<Needle>>>,
    count: Cell<Count>,
    /// The last cell that was visible when the search began.
    from: Cell<Point>,
    field: OnceCell<Retained<NSTextField>>,
    /// What can be clicked.
    areas: RefCell<Vec<(NSRect, Act)>>,
    count_due: Cell<bool>,
}

define_class!(
    // SAFETY: NSView has no special requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "CrustSearchLine"]
    pub struct SearchLine;

    unsafe impl NSObjectProtocol for SearchLine {}

    impl SearchLine {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool {
            false
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            self.draw();
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let before = self.frame().size.width;
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            if before != size.width && !self.isHidden() {
                on_main(|app| app.layout());
            }
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            for (area, _) in &*self.ivars().areas.borrow() {
                self.addCursorRect_cursor(*area, &NSCursor::pointingHandCursor());
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let at = self.convertPoint_fromView(event.locationInWindow(), None);
            let areas = self.ivars().areas.borrow().clone();
            match areas.iter().find(|(area, _)| NSPointInRect(at, *area)) {
                Some((_, act)) => self.act(*act),
                None => self.focus(),
            }
        }

        /// With Command, keys come here first, also while somebody types in the field.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            self.handle_equivalent(event)
        }
    }

    unsafe impl NSControlTextEditingDelegate for SearchLine {
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn does_command(&self, _: &NSControl, _: &NSTextView, command: Sel) -> bool {
            self.command_in_field(command)
        }

        #[unsafe(method(controlTextDidChange:))]
        fn did_change(&self, _: &NSNotification) {
            self.look_for(&self.text());
        }

        /// The keys look different while nobody types here.
        #[unsafe(method(controlTextDidEndEditing:))]
        fn did_end(&self, _: &NSNotification) {
            self.setNeedsDisplay(true);
        }
    }

    unsafe impl NSTextFieldDelegate for SearchLine {}
);

impl SearchLine {
    pub fn new(mtm: MainThreadMarker) -> Retained<SearchLine> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.setHidden(true);
        this
    }

    /// Made when it is needed for the first time.
    fn field(&self) -> &NSTextField {
        self.ivars().field.get_or_init(|| {
            let field = NSTextField::textFieldWithString(ns_string!(""), self.mtm());
            field.setBezeled(false);
            field.setDrawsBackground(false);
            field.setFocusRingType(NSFocusRingType::None);
            field.setFont(Some(&ui::font(13.0, unsafe { NSFontWeightRegular })));
            field.setAccessibilityLabel(Some(ns_string!("Find in the output")));
            if let Some(cell) = field.cell() {
                cell.setScrollable(true);
                cell.setUsesSingleLineMode(true);
            }
            unsafe { field.setDelegate(Some(ProtocolObject::from_ref(self))) };
            self.addSubview(&field);
            field
        })
    }

    fn text(&self) -> String {
        self.field().stringValue().to_string()
    }

    pub fn is_open(&self) -> bool {
        self.ivars().is_open.get()
    }

    pub fn count(&self) -> Count {
        self.ivars().count.get()
    }

    pub fn has_focus(&self) -> bool {
        let first = self.window().and_then(|w| w.firstResponder());
        let view = first.and_then(|f| f.downcast::<NSView>().ok());
        view.is_some_and(|v| v.isDescendantOf(self))
    }

    /// Takes the keyboard, with everything selected.
    fn focus(&self) {
        if let Some(window) = self.window().filter(|_| !app().tour().is_open()) {
            window.makeFirstResponder(Some(self.field()));
            self.setNeedsDisplay(true);
        }
    }

    // What the user does

    /// Command-F: opens the line with what was looked for last, or goes back to it.
    pub fn open(&self) {
        let Some(session) = app().active() else {
            return;
        };
        if !self.is_open() {
            app().close_lines();
            app().pods().close();
            let iv = self.ivars();
            iv.is_open.set(true);
            iv.from.set(last_visible(&session.term.lock()));
            iv.needle.replace(Needle::new(&self.text()).map(Box::new));
            self.go(Step::Nowhere);
        }
        self.focus();
    }

    /// Leaves the match selected and in view.
    pub fn close(&self) {
        if !self.is_open() {
            return;
        }
        let had_focus = self.has_focus();
        self.ivars().is_open.set(false);
        self.ivars().needle.take();
        self.ivars().count.take();
        app().layout();
        app().view().request_frame();
        if had_focus {
            app().focus_terminal();
        }
    }

    /// Command-G and Return go up, because the newest output is at the bottom.
    pub fn walk(&self, act: Act) {
        if !self.is_open() {
            self.open();
        }
        let Some(session) = app().active() else {
            return;
        };
        let is_first = session.term.lock().selection.is_none();
        self.go(match act {
            Act::Up if is_first => Step::From(self.ivars().from.get()),
            Act::Up => Step::Up,
            _ => Step::Down,
        });
    }

    fn act(&self, act: Act) {
        match act {
            Act::Close => self.close(),
            _ => self.walk(act),
        }
    }

    /// Returns whether it was one for the search and not for the text.
    fn command_in_field(&self, command: Sel) -> bool {
        let is_return = command == sel!(insertNewline:)
            || command == sel!(insertLineBreak:)
            || command == sel!(insertNewlineIgnoringFieldEditor:);
        if is_return {
            let event = NSApplication::sharedApplication(self.mtm()).currentEvent();
            let has_shift = event.is_some_and(|e| mods(&e).shift);
            self.walk(if has_shift { Act::Down } else { Act::Up });
        } else if command == sel!(moveUp:) {
            self.walk(Act::Up);
        } else if command == sel!(moveDown:) {
            self.walk(Act::Down);
        } else if command == sel!(cancelOperation:) {
            self.close();
        } else if command == sel!(selectNextKeyView:) {
            // Control-Tab, like in the terminal.
            app().cycle_tab(1);
        } else if command == sel!(selectPreviousKeyView:) {
            app().cycle_tab(-1);
        } else {
            // There is no other field to go to.
            return command == sel!(insertTab:) || command == sel!(insertBacktab:);
        }
        true
    }

    fn handle_equivalent(&self, event: &NSEvent) -> bool {
        if !mods(event).cmd || !self.has_focus() {
            return false;
        }
        // With something selected in the field, the menu copies that. Otherwise it is the match.
        let char = event.charactersIgnoringModifiers();
        let editor = self.field().currentEditor();
        let is_copy = char.is_some_and(|c| c.to_string() == "c")
            && editor.is_some_and(|e| e.selectedRange().length == 0);
        if is_copy {
            app().view().copy_selection();
        }
        is_copy
    }

    // Searching

    fn look_for(&self, text: &str) {
        let needle = Needle::new(text).map(Box::new);
        let is_nothing = needle.is_none();
        self.ivars().needle.replace(needle);
        if is_nothing && let Some(session) = app().active() {
            session.term.lock().selection = None;
        }
        self.go(Step::From(self.ivars().from.get()));
    }

    fn go(&self, step: Step) {
        let count = match (&mut *self.ivars().needle.borrow_mut(), app().active()) {
            (Some(needle), Some(session)) => session.find(needle, step),
            _ => Count::default(),
        };
        self.ivars().count.set(count);
        app().layout();
        app().view().request_frame();
        self.setNeedsDisplay(true);
    }

    /// There can be more matches now, or fewer.
    pub fn output(&self) {
        let iv = self.ivars();
        if iv.needle.borrow().is_none() || iv.count_due.replace(true) {
            return;
        }
        let _ = DispatchQueue::main().after(DispatchTime::NOW.time(PAUSE), || {
            let Some(app) = try_app() else { return };
            let line = app.search_line();
            line.ivars().count_due.set(false);
            if line.is_open() {
                line.go(Step::Nowhere);
            }
        });
    }

    /// The matches on the screen.
    pub fn visible<T>(&self, term: &Term<T>) -> Vec<Found> {
        let mut needle = self.ivars().needle.borrow_mut();
        needle.as_mut().map(|n| n.visible(term)).unwrap_or_default()
    }

    // Layout and drawing

    /// Returns the height it needs.
    pub fn arrange(&self, width: f64) -> f64 {
        self.setHidden(!self.is_open());
        if !self.is_open() {
            self.ivars().areas.borrow_mut().clear();
            return 0.0;
        }
        let field = self.field();
        let colors = Colors::new(&app().settings().theme);
        field.setTextColor(Some(&colors.text));
        let height = field.intrinsicContentSize().height;
        let row = rect(0.0, PADDING.1, width, HINTS);
        let (x, y) = (PADDING.0 + ICON, row.origin.y + (HINTS - height) / 2.0);
        // It keeps two points free on both sides.
        let end = right_part(width).origin.x;
        field.setFrame(rect(x - 2.0, y, (end - x).max(1.0), height));
        self.setNeedsDisplay(true);
        HINTS + 2.0 * PADDING.1
    }

    fn draw(&self) {
        let bounds = self.bounds();
        let width = bounds.size.width;
        let (colors, bar) = {
            let settings = app().settings();
            let bar = bar_color(&settings.theme, settings.opacity);
            (Colors::new(&settings.theme), bar)
        };
        bar.setFill();
        NSBezierPath::fillRect(bounds);
        colors.line.setFill();
        NSBezierPath::fillRect(rect(0.0, bounds.size.height - 1.0, width, 1.0));
        if let Some(icon) = ui::symbol("magnifyingglass", 13.0, &colors.light) {
            let size = icon.size();
            let y = PADDING.1 + (HINTS - size.height) / 2.0;
            icon.drawInRect(rect(PADDING.0, y, size.width, size.height));
        }

        let right = right_part(width);
        let mut areas = Vec::new();
        let place = rect(
            right.origin.x + COUNT,
            right.origin.y,
            right.size.width - COUNT,
            HINTS,
        );
        let end = draw_hints(
            &hints(self.count()),
            place,
            self.has_focus(),
            &colors,
            &mut areas,
        );
        let has_text = self.ivars().needle.borrow().is_some();
        let label = label(has_text, self.count());
        let tint = match self.count().all {
            0 => &colors.red,
            _ => &colors.light,
        };
        let font = ui::font(12.0, unsafe { NSFontWeightRegular });
        let label = ui::text(&label, &font, tint, NSTextAlignment::Left);
        let size = label.size();
        let x = (end - 18.0 - size.width).max(right.origin.x + 8.0);
        label.drawAtPoint(NSPoint::new(x, PADDING.1 + (HINTS - size.height) / 2.0));

        let before = self.ivars().areas.replace(areas);
        if *self.ivars().areas.borrow() != before
            && let Some(window) = self.window()
        {
            window.invalidateCursorRectsForView(self);
        }
    }
}

/// Where the number of matches and the keys are. The field gets at least a third.
fn right_part(width: f64) -> NSRect {
    let inner = width - 2.0 * PADDING.0;
    let wide = (COUNT + KEYS).min((inner - ICON) * 2.0 / 3.0);
    rect(width - PADDING.0 - wide, PADDING.1, wide, HINTS)
}

fn last_visible<T>(term: &Term<T>) -> Point {
    let last = Point::new(term.screen_lines() - 1, term.last_column());
    viewport_to_point(term.grid().display_offset(), last)
}

/// What it says about the matches.
fn label(has_text: bool, count: Count) -> String {
    match count {
        _ if !has_text => String::new(),
        Count { all: 0, .. } => "nothing found".into(),
        Count { at: None, all } => format!("{all} found"),
        Count { at: Some(at), all } => format!("{at} of {all}"),
    }
}

fn hints(count: Count) -> Vec<(&'static str, &'static str, Act)> {
    let mut hints = Vec::new();
    if count.all > 0 {
        hints.push(("⏎", "up", Act::Up));
    }
    if count.all > 1 {
        hints.push(("⇧⏎", "down", Act::Down));
    }
    hints.push(("esc", "close", Act::Close));
    hints
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_which_match_it_is() {
        let label = |at, all| label(true, Count { at, all });
        assert_eq!(label(Some(3), 120), "3 of 120");
        assert_eq!(label(None, 120), "120 found");
        assert_eq!(label(None, 0), "nothing found");
        assert_eq!(super::label(false, Count::default()), "");
    }

    #[test]
    fn offers_only_keys_that_do_something() {
        let acts = |all| {
            let all = hints(Count { at: None, all });
            all.iter().map(|h| h.2).collect::<Vec<_>>()
        };
        assert_eq!(acts(0), [Act::Close]);
        assert_eq!(acts(1), [Act::Up, Act::Close]);
        assert_eq!(acts(2), [Act::Up, Act::Down, Act::Close]);
    }

    #[test]
    fn leaves_room_for_the_text() {
        let field = |width| right_part(width).origin.x - PADDING.0 - ICON;
        assert_eq!(right_part(1000.0).size.width, COUNT + KEYS);
        assert!(field(crate::app::SMALLEST.width) > 90.0);
    }
}
