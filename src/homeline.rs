//! The line that talks to Home Assistant. It opens in the place of the one that asks the assistant,
//! with Command-H, and looks like a prompt.
//!
//! Nothing from the terminal goes out, only what the user types here.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::ptr::NonNull;
use std::time::Duration;

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::app::{app, on_main, try_app};
use crate::askpage::{Colors, HINTS, draw_hints};
use crate::home::{Asking, Event, Request};
use crate::homechat::{Act, HomeChat};
use crate::input::key;
use crate::settings::Page;
use crate::tour::Shown;
use crate::ui::{self, bar_color, mods, rect};

/// Around everything, sideways and up.
const PADDING: (f64, f64) = (16.0, 14.0);
const GAP: f64 = 10.0;
/// Room above a prompt, and between the lines of an answer.
const ABOVE: f64 = 7.0;
const SPACING: f64 = 2.0;
/// How often the sign moves.
const STEP: f64 = 0.25;
/// While an answer comes in, the line grows no more often than that.
const PAUSE: Duration = Duration::from_millis(120);

#[derive(Default)]
pub struct Ivars {
    /// By the number of the tab.
    chats: RefCell<HashMap<u64, HomeChat>>,
    /// The tour shows an example instead.
    display: RefCell<Shown<HomeChat>>,
    parts: OnceCell<Parts>,
    /// Upper edges of the row to type in, if there is one, and of the hints.
    rows: Cell<(Option<f64>, f64)>,
    /// What can be clicked.
    areas: RefCell<Vec<(NSRect, Act)>>,
    /// What the page shows, without the colors that move, and where these are.
    shown: RefCell<Option<Retained<NSAttributedString>>>,
    signs: Cell<Option<usize>>,
    step: Cell<usize>,
    timer: RefCell<Option<Retained<NSTimer>>>,
    sentences: Cell<u64>,
    update_due: Cell<bool>,
}

struct Parts {
    field: Retained<NSTextField>,
    scroll: Retained<NSScrollView>,
    page: Retained<HomePage>,
}

define_class!(
    /// What was said. Text can be selected, and whoever types there types into the field.
    // SAFETY: NSTextView has no special requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSTextView))]
    #[thread_kind = MainThreadOnly]
    #[name = "CrustHomePage"]
    pub struct HomePage;

    impl HomePage {
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            app().home_line().handle_key(event);
        }
    }
);

define_class!(
    // SAFETY: NSView has no special requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "CrustHomeLine"]
    pub struct HomeLine;

    unsafe impl NSObjectProtocol for HomeLine {}

    impl HomeLine {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            self.setNeedsDisplay(true);
            true
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            self.setNeedsDisplay(true);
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

        /// The text has other lines now.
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

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            self.handle_key(event);
        }

        /// With Command, keys come here first, also while somebody types in the field.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            self.handle_equivalent(event)
        }
    }

    unsafe impl NSControlTextEditingDelegate for HomeLine {
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn does_command(&self, _: &NSControl, _: &NSTextView, command: Sel) -> bool {
            self.command_in_field(command)
        }

        #[unsafe(method(controlTextDidChange:))]
        fn did_change(&self, _: &NSNotification) {
            let text = self.parts().field.stringValue().to_string();
            self.with(|chat| chat.draft = text);
        }
    }

    unsafe impl NSTextFieldDelegate for HomeLine {}
);

impl HomeLine {
    pub fn new(mtm: MainThreadMarker) -> Retained<HomeLine> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.setHidden(true);
        this
    }

    /// Everything in it is made when it is needed for the first time.
    fn parts(&self) -> &Parts {
        self.ivars().parts.get_or_init(|| {
            let mtm = self.mtm();
            let field = NSTextField::textFieldWithString(ns_string!(""), mtm);
            field.setBezeled(false);
            field.setDrawsBackground(false);
            field.setFocusRingType(NSFocusRingType::None);
            field.setAccessibilityLabel(Some(ns_string!("Home Assistant")));
            if let Some(cell) = field.cell() {
                cell.setScrollable(true);
                cell.setUsesSingleLineMode(true);
            }
            unsafe { field.setDelegate(Some(ProtocolObject::from_ref(self))) };
            let page = HomePage::alloc(mtm).set_ivars(());
            let page: Retained<HomePage> =
                unsafe { msg_send![super(page), initWithFrame: rect(0.0, 0.0, 100.0, 100.0)] };
            page.setEditable(false);
            page.setDrawsBackground(false);
            page.setVerticallyResizable(false);
            page.setTextContainerInset(NSSize::ZERO);
            // SAFETY: Both belong to the view.
            if let Some(container) = unsafe { page.textContainer() } {
                container.setLineFragmentPadding(0.0);
            }
            let scroll = NSScrollView::new(mtm);
            scroll.setDrawsBackground(false);
            scroll.setHasVerticalScroller(true);
            scroll.setAutohidesScrollers(true);
            scroll.setScrollerStyle(NSScrollerStyle::Overlay);
            scroll.setDocumentView(Some(&page));
            self.addSubview(&field);
            self.addSubview(&scroll);
            Parts {
                field,
                scroll,
                page,
            }
        })
    }

    /// Does something with the conversation on display, if there is one.
    fn with<T>(&self, f: impl FnOnce(&mut HomeChat) -> T) -> Option<T> {
        match &mut *self.ivars().display.borrow_mut() {
            Shown::Own => self.with_own(f),
            Shown::Nothing => None,
            Shown::Example(example) => Some(f(example)),
        }
    }

    /// The same with that of the selected tab, whatever is on display.
    fn with_own<T>(&self, f: impl FnOnce(&mut HomeChat) -> T) -> Option<T> {
        let id = app().active()?.id;
        self.ivars().chats.borrow_mut().get_mut(&id).map(f)
    }

    /// Looks at the conversation on display, if there is one.
    pub fn chat<T>(&self, f: impl FnOnce(&HomeChat) -> T) -> Option<T> {
        self.with(|chat| f(chat))
    }

    pub fn is_open(&self) -> bool {
        self.chat(|chat| chat.is_open) == Some(true)
    }

    pub fn show(&self, what: Shown<HomeChat>) {
        let is_same = what.is_own() && self.ivars().display.borrow().is_own();
        self.ivars().display.replace(what);
        if !is_same {
            self.update();
        }
    }

    pub fn has_focus(&self) -> bool {
        let first = self.window().and_then(|w| w.firstResponder());
        let view = first.and_then(|f| f.downcast::<NSView>().ok());
        view.is_some_and(|v| v.isDescendantOf(self))
    }

    /// Takes the keyboard, or gives it to the field.
    pub fn focus(&self) {
        let Some(window) = self.window().filter(|_| !app().tour().is_open()) else {
            return;
        };
        if self.chat(|chat| chat.waiting.is_none()) == Some(true) {
            let field = &self.parts().field;
            // Taking it once more would select everything.
            if field.currentEditor().is_none() {
                window.makeFirstResponder(Some(field));
                self.go_to_end();
            }
        } else {
            window.makeFirstResponder(Some(self));
        }
    }

    fn go_to_end(&self) {
        let field = &self.parts().field;
        if let Some(editor) = field.currentEditor() {
            editor.setSelectedRange(NSRange::new(field.stringValue().length(), 0));
        }
    }

    // What the user does

    /// Command-H: opens the line, takes the keyboard, or closes an empty one.
    pub fn toggle(&self) {
        let Some(session) = app().active() else {
            return;
        };
        if !self.is_open() {
            let mut chats = self.ivars().chats.borrow_mut();
            chats.entry(session.id).or_default().is_open = true;
            drop(chats);
            self.update();
            self.focus();
        } else if !self.has_focus() {
            self.focus();
        } else if self.chat(|chat| chat.draft.trim().is_empty()) == Some(true) {
            self.close();
        }
    }

    /// Returns whether it was one for the line and not for the text.
    fn command_in_field(&self, command: Sel) -> bool {
        if command == sel!(insertNewline:) {
            self.act(Act::Send);
        } else if command == sel!(cancelOperation:) {
            self.escape_pressed();
        } else if command == sel!(moveUp:) {
            self.walk(HomeChat::older);
        } else if command == sel!(moveDown:) {
            self.walk(HomeChat::newer);
        } else if command == sel!(scrollPageUp:) {
            self.scroll_page(-1.0);
        } else if command == sel!(scrollPageDown:) {
            self.scroll_page(1.0);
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

    fn walk(&self, step: impl FnOnce(&mut HomeChat)) {
        self.with(step);
        self.update();
        self.go_to_end();
    }

    fn escape_pressed(&self) {
        let is_waiting = self.chat(|chat| chat.waiting.is_some()) == Some(true);
        self.act(if is_waiting { Act::Cancel } else { Act::Close });
    }

    fn act(&self, act: Act) {
        match act {
            Act::Send => self.send(),
            Act::New => {
                self.with(HomeChat::renew);
            }
            Act::Cancel => {
                self.with(HomeChat::call_off);
            }
            Act::Close => return self.close(),
            Act::ShowSettings => return app().open_settings(Some(Page::Home)),
        }
        self.update();
        self.focus();
    }

    fn handle_equivalent(&self, event: &NSEvent) -> bool {
        if !mods(event).cmd || !self.has_focus() {
            return false;
        }
        let char = event.charactersIgnoringModifiers();
        let is_new = char.is_some_and(|c| c.to_string() == "n")
            && self.chat(|chat| chat.hints().iter().any(|h| h.2 == Act::New)) == Some(true);
        if is_new {
            self.act(Act::New);
        }
        is_new
    }

    /// While the field does not have the keyboard.
    fn handle_key(&self, event: &NSEvent) {
        let (code, m) = (event.keyCode(), mods(event));
        match code {
            key::TAB if m.ctrl => app().cycle_tab(if m.shift { -1 } else { 1 }),
            key::ESCAPE => self.escape_pressed(),
            key::PAGE_UP => self.scroll_page(-1.0),
            key::PAGE_DOWN => self.scroll_page(1.0),
            _ => {
                self.focus();
                if let Some(editor) = self.parts().field.currentEditor() {
                    editor.keyDown(event);
                }
            }
        }
    }

    fn scroll_page(&self, direction: f64) {
        let scroll = &self.parts().scroll;
        let page = scroll.contentSize().height - 20.0;
        self.scroll_to(scroll.contentView().bounds().origin.y + direction * page.max(20.0));
    }

    fn scroll_to(&self, y: f64) {
        let Parts { scroll, page, .. } = self.parts();
        let clip = scroll.contentView();
        let last = page.frame().size.height - clip.bounds().size.height;
        clip.scrollToPoint(NSPoint::new(0.0, y.clamp(0.0, last.max(0.0))));
        scroll.reflectScrolledClipView(&clip);
    }

    /// Takes the line away. Command-H goes on with the conversation, and an answer that is still on
    /// its way will be there then.
    pub fn close(&self) {
        if self.with_own(|chat| chat.is_open) != Some(true) {
            return;
        }
        let had_focus = self.has_focus();
        self.with_own(|chat| chat.is_open = false);
        self.update();
        if had_focus {
            app().focus_terminal();
        }
    }

    /// Nobody is there to talk to any more.
    pub fn close_all(&self) {
        self.close();
        self.ivars().chats.borrow_mut().clear();
    }

    /// The tab is gone.
    pub fn forget(&self, id: u64) {
        self.ivars().chats.borrow_mut().remove(&id);
    }

    // Sentences and answers

    fn send(&self) {
        let (Some(session), Some(home)) = (app().active(), app().settings().home()) else {
            return;
        };
        let (id, number) = (session.id, self.ivars().sentences.get() + 1);
        self.with(|chat| {
            let Some(sentence) = chat.submit(number) else {
                return;
            };
            self.ivars().sentences.set(number);
            let request = Request {
                ways: home.ways(app().is_at_home()),
                conversation: chat.conversation.clone(),
                sentence,
            };
            let vault = app().vault().clone();
            chat.asking = Some(Asking::new(
                request,
                move || vault.read(),
                move |event| on_main(move |app| app.home_line().heard(id, number, event)),
            ));
        });
    }

    fn heard(&self, id: u64, number: u64, event: Event) {
        let is_piece = matches!(event, Event::Text(_));
        let mut chats = self.ivars().chats.borrow_mut();
        let is_new = chats
            .get_mut(&id)
            .is_some_and(|chat| chat.hear(number, event) && chat.is_open);
        drop(chats);
        if !is_new || app().active().is_none_or(|s| s.id != id) {
            return;
        }
        match is_piece {
            true => self.update_soon(),
            false => self.update(),
        }
    }

    // What it looks like

    /// Another tab is selected, or something has changed.
    pub fn update(&self) {
        // What had the keyboard may be about to disappear.
        let had_focus = self.has_focus();
        app().layout();
        self.watch();
        if had_focus && self.is_open() {
            self.focus();
        }
    }

    fn update_soon(&self) {
        if !self.ivars().update_due.replace(true) {
            let soon = dispatch2::DispatchTime::NOW.time(PAUSE.as_nanos() as i64);
            let _ = DispatchQueue::main().after(soon, || {
                if let Some(app) = try_app() {
                    app.home_line().ivars().update_due.set(false);
                    app.home_line().update();
                }
            });
        }
    }

    /// The tab is about to change.
    pub fn leave(&self) {
        let has_focus = self.has_focus();
        self.with_own(|chat| chat.has_keyboard = has_focus);
    }

    /// Takes the keyboard after a change of the tab, if the user was typing here before. Otherwise
    /// a command meant for the shell would end up at Home Assistant.
    pub fn selected(&self) {
        if self.chat(|chat| chat.is_open && chat.has_keyboard) == Some(true) {
            self.focus();
        }
    }

    /// The sign moves as long as somebody waits, unless nothing is to move.
    fn watch(&self) {
        let calm = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        let waits = self.chat(|chat| chat.is_open && chat.waiting.is_some());
        let wanted = waits == Some(true) && !calm;
        let mut timer = self.ivars().timer.borrow_mut();
        if wanted && timer.is_none() {
            self.ivars().step.set(0);
            let tick = RcBlock::new(|_: NonNull<NSTimer>| {
                let line = app().home_line();
                line.ivars().step.set(line.ivars().step.get() + 1);
                line.watch();
            });
            let new =
                unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(STEP, true, &tick) };
            timer.replace(new);
        } else if !wanted && let Some(timer) = timer.take() {
            timer.invalidate();
        }
        drop(timer);
        self.color_signs();
    }

    /// Colors the signs of the sentence on its way.
    fn color_signs(&self) {
        let iv = self.ivars();
        let step = iv.timer.borrow().is_some().then(|| iv.step.get());
        let Some(begin) = iv.signs.get() else { return };
        // SAFETY: It belongs to the view.
        let Some(storage) = (unsafe { self.parts().page.textStorage() }) else {
            return;
        };
        let signs = Colors::new(&app().settings().theme).sign(step, false);
        for (i, color) in signs.iter().enumerate() {
            let place = NSRange::new(begin + i, 1);
            // SAFETY: The attribute gets a value of the type it is documented with.
            unsafe {
                storage.addAttribute_value_range(NSForegroundColorAttributeName, color, place);
            }
        }
    }

    /// Puts everything in its place and returns the height it needs, which is not more than `most`.
    pub fn arrange(&self, width: f64, most: f64) -> f64 {
        let height = match self.is_open() {
            true => self.place(width, most),
            false => 0.0,
        };
        self.setHidden(height == 0.0);
        if height > 0.0 {
            self.setNeedsDisplay(true);
        } else {
            self.ivars().areas.borrow_mut().clear();
        }
        height
    }

    fn place(&self, width: f64, most: f64) -> f64 {
        let Parts {
            field,
            scroll,
            page,
        } = self.parts();
        let inner = (width - 2.0 * PADDING.0).max(1.0);
        let (colors, font) = {
            let settings = app().settings();
            let font = fitting_font(&settings.font, settings.font_size, inner);
            (Colors::new(&settings.theme), font)
        };
        let Some(((text, signs), draft)) = self.chat(|chat| {
            let draft = chat.waiting.is_none().then(|| chat.draft.clone());
            (self::page(chat, &colors, &font), draft)
        }) else {
            return 0.0;
        };
        let prompt = prompt(&colors, &font, None).size();
        // As high as a line of the page, so that nothing jumps when the sentence is sent.
        let row = prompt.height.ceil();
        let rest = match draft {
            Some(_) => row + GAP,
            None => GAP,
        } + HINTS
            + PADDING.1;
        let mut y = PADDING.1;

        let is_empty = text.length() == 0;
        scroll.setHidden(is_empty);
        if !is_empty {
            let clip = scroll.contentView().bounds();
            let end = clip.origin.y + clip.size.height;
            let was_at_end = end >= page.frame().size.height - 1.0;
            page.setFrameSize(NSSize::new(inner, page.frame().size.height));
            let is_new = self.ivars().shown.borrow().as_deref() != Some(&text);
            // SAFETY: Both belong to the view.
            let (storage, manager) = unsafe { (page.textStorage(), page.layoutManager()) };
            if is_new && let Some(storage) = storage {
                storage.setAttributedString(&text);
            }
            let used = manager.zip(unsafe { page.textContainer() });
            let whole = used.map_or(row, |(manager, container)| {
                container.setContainerSize(NSSize::new(inner, 1.0e6));
                manager.ensureLayoutForTextContainer(&container);
                manager.usedRectForTextContainer(&container).size.height
            });
            let above = if draft.is_some() { ABOVE } else { 0.0 };
            let height = whole.ceil().min((most - y - above - rest).max(row));
            page.setFrameSize(NSSize::new(inner, whole.ceil()));
            scroll.setFrame(rect(PADDING.0, y, inner, height));
            if is_new {
                self.ivars().signs.set(signs);
                self.ivars().shown.replace(Some(text));
            }
            // The row to type in takes some of the room again after an answer.
            if is_new || was_at_end {
                self.scroll_to(f64::MAX);
            }
            y += height + above;
        }

        let mut rows = (None, 0.0);
        if let Some(draft) = &draft {
            rows.0 = Some(y);
            if field.font().as_deref() != Some(&*font) {
                field.setFont(Some(&font));
            }
            field.setTextColor(Some(&colors.text));
            let height = field.intrinsicContentSize().height;
            // It keeps two points free on both sides.
            let x = PADDING.0 + prompt.width - 2.0;
            let end = PADDING.0 + inner + 2.0;
            field.setFrame(rect(x, y + (row - height) / 2.0, end - x, height));
            if field.stringValue().to_string() != *draft {
                field.setStringValue(&NSString::from_str(draft));
            }
            y += row;
        }
        // Without the keyboard, its text would sit a little lower than the prompt.
        field.setHidden(draft.is_none() || self.ivars().display.borrow().is_example());
        rows.1 = y + GAP;
        self.ivars().rows.set(rows);
        y + GAP + HINTS + PADDING.1
    }

    fn draw(&self) {
        let bounds = self.bounds();
        let (width, inner) = (bounds.size.width, bounds.size.width - 2.0 * PADDING.0);
        let (colors, bar, font) = {
            let settings = app().settings();
            let bar = bar_color(&settings.theme, settings.opacity);
            let font = fitting_font(&settings.font, settings.font_size, inner);
            (Colors::new(&settings.theme), bar, font)
        };
        bar.setFill();
        NSBezierPath::fillRect(bounds);
        colors.line.setFill();
        NSBezierPath::fillRect(rect(0.0, bounds.size.height - 1.0, width, 1.0));

        let (field, hints) = self.ivars().rows.get();
        if let Some(y) = field {
            let prompt = prompt(&colors, &font, None);
            prompt.drawAtPoint(NSPoint::new(PADDING.0, y));
            if let Shown::Example(example) = &*self.ivars().display.borrow() {
                let at = NSPoint::new(PADDING.0 + prompt.size().width, y);
                ui::text(&example.draft, &font, &colors.text, NSTextAlignment::Left)
                    .drawAtPoint(at);
            }
        }
        let mut areas = Vec::new();
        let place = rect(PADDING.0, hints, inner, HINTS);
        let keys = self.chat(HomeChat::hints).unwrap_or_default();
        let is_active = self.has_focus() || app().tour().is_open();
        draw_hints(&keys, place, is_active, &colors, &mut areas);
        let before = self.ivars().areas.replace(areas);
        if *self.ivars().areas.borrow() != before
            && let Some(window) = self.window()
        {
            window.invalidateCursorRectsForView(self);
        }
    }
}

/// The font of the terminal, but so small that at least half of the line stays for the sentence.
fn fitting_font(name: &str, size: f64, width: f64) -> Retained<NSFont> {
    let font = |size| {
        let regular = unsafe { NSFontWeightRegular };
        NSFont::fontWithName_size(&NSString::from_str(name), size)
            .unwrap_or_else(|| NSFont::monospacedSystemFontOfSize_weight(size, regular))
    };
    let whole = font(size);
    // SAFETY: The attribute gets a value of the type it is documented with.
    let taken = unsafe {
        let attributes =
            NSDictionary::from_slices(&[NSFontAttributeName], &[&*whole as &AnyObject]);
        ns_string!(">>> HomeAssistant > ").sizeWithAttributes(Some(&attributes))
    };
    match width / 2.0 / taken.width.max(1.0) {
        part if part < 1.0 => font((size * part).floor().max(1.0)),
        _ => whole,
    }
}

/// `step` counts up while Home Assistant thinks, see `Colors::sign`.
pub fn prompt(colors: &Colors, font: &NSFont, step: Option<usize>) -> Retained<NSAttributedString> {
    let whole = NSMutableAttributedString::new();
    for sign in &colors.sign(step, false) {
        append(&whole, ">", font, sign);
    }
    append(&whole, " HomeAssistant", font, &colors.blue);
    append(&whole, " > ", font, &colors.grey);
    Retained::into_super(whole)
}

fn append(whole: &NSMutableAttributedString, text: &str, font: &NSFont, color: &NSColor) {
    // SAFETY: The attributes get values of the types they are documented with.
    let piece = unsafe {
        let attributes = NSDictionary::<NSAttributedStringKey, AnyObject>::from_slices(
            &[NSFontAttributeName, NSForegroundColorAttributeName],
            &[font.as_ref(), color.as_ref()],
        );
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(text),
            Some(&attributes),
        )
    };
    whole.appendAttributedString(&piece);
}

/// Everything that was said, and where the sentence on its way begins.
fn page(
    chat: &HomeChat,
    colors: &Colors,
    font: &NSFont,
) -> (Retained<NSAttributedString>, Option<usize>) {
    let whole = NSMutableAttributedString::new();
    let space = |above: f64, from: usize| {
        let style = NSMutableParagraphStyle::new();
        style.setParagraphSpacingBefore(above);
        style.setLineSpacing(SPACING);
        let range = NSRange::new(from, whole.length() - from);
        // SAFETY: The attribute gets a value of the type it is documented with.
        unsafe { whole.addAttribute_value_range(NSParagraphStyleAttributeName, &style, range) };
    };
    let say = |sentence: &str| {
        let is_first = whole.length() == 0;
        if !is_first {
            append(&whole, "\n", font, &colors.text);
        }
        let begin = whole.length();
        whole.appendAttributedString(&prompt(colors, font, None));
        append(&whole, sentence, font, &colors.text);
        space(if is_first { 0.0 } else { ABOVE }, begin);
        begin
    };
    let answer = |answer: &str, color: &NSColor| {
        append(&whole, "\n", font, color);
        let begin = whole.length();
        append(&whole, answer, font, color);
        space(0.0, begin);
    };
    for turn in &chat.turns {
        say(&turn.sentence);
        let color = if turn.has_failed {
            &colors.red
        } else {
            &colors.light
        };
        answer(&turn.answer, color);
    }
    let begin = chat.waiting.as_ref().map(|sentence| say(sentence));
    if !chat.partial.is_empty() {
        answer(&chat.partial, &colors.light);
    }
    (Retained::into_super(whole), begin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::{Event, Failure};
    use crate::theme::Theme;

    fn color_at(text: &NSAttributedString, at: usize) -> Retained<NSColor> {
        // SAFETY: Nobody wants to know how far it goes.
        let value = unsafe {
            text.attribute_atIndex_effectiveRange(
                NSForegroundColorAttributeName,
                at,
                std::ptr::null_mut(),
            )
        };
        value.unwrap().downcast().unwrap()
    }

    fn font() -> Retained<NSFont> {
        NSFont::monospacedSystemFontOfSize_weight(13.0, unsafe { NSFontWeightRegular })
    }

    #[test]
    fn the_prompt_is_colorful() {
        let colors = Colors::new(&Theme::GLAS);
        let text = prompt(&colors, &font(), None);
        assert_eq!(text.string().to_string(), ">>> HomeAssistant > ");
        let wanted = [
            (0, &colors.red),
            (1, &colors.yellow),
            (2, &colors.green),
            (4, &colors.blue),
            (16, &colors.blue),
            (18, &colors.grey),
        ];
        for (at, color) in wanted {
            assert_eq!(&color_at(&text, at), color, "at {at}");
        }
        let text = prompt(&colors, &font(), Some(0));
        let alpha = |at| color_at(&text, at).alphaComponent();
        assert_eq!([alpha(0), alpha(1), alpha(2)], [1.0, 0.35, 0.35]);
    }

    #[test]
    fn shows_the_conversation() {
        let colors = Colors::new(&Theme::GLAS);
        let mut chat = HomeChat::default();
        assert_eq!(page(&chat, &colors, &font()).0.length(), 0);

        chat.draft = "Licht an".into();
        chat.submit(1);
        chat.hear(1, Event::Done("Das Licht ist an.".into()));
        chat.draft = "und im Flur?".into();
        chat.submit(2);
        chat.hear(2, Event::Failed(Failure::Refused));
        let (text, signs) = page(&chat, &colors, &font());
        let whole = text.string().to_string();
        assert_eq!(
            whole,
            ">>> HomeAssistant > Licht an\nDas Licht ist an.\n\
             >>> HomeAssistant > und im Flur?\nHome Assistant does not accept the token."
        );
        assert_eq!(signs, None);
        let at = |part: &str| whole.find(part).unwrap();
        assert_eq!(color_at(&text, at("Licht an")), colors.text);
        assert_eq!(color_at(&text, at("Das Licht")), colors.light);
        assert_eq!(color_at(&text, at("Home Assistant does")), colors.red);

        // The one on its way comes last, with as much of its answer as there is.
        let begins = text.length() + 1;
        chat.submit(3);
        let (text, signs) = page(&chat, &colors, &font());
        assert!(
            text.string()
                .to_string()
                .ends_with("\n>>> HomeAssistant > und im Flur?")
        );
        assert_eq!(signs, Some(begins));
        chat.hear(3, Event::Text("Im Flur".into()));
        let (text, _) = page(&chat, &colors, &font());
        assert!(text.string().to_string().ends_with("und im Flur?\nIm Flur"));
    }

    #[test]
    fn leaves_room_to_type() {
        let width = |font: &NSFont| prompt(&Colors::new(&Theme::GLAS), font, None).size().width;
        let small = fitting_font("Menlo", 13.0, 900.0);
        assert_eq!(small.pointSize(), 13.0);
        assert!(width(&fitting_font("Menlo", 48.0, 330.0)) <= 166.0);
        assert!(width(&fitting_font("No such font", 48.0, 330.0)) <= 166.0);
    }
}
