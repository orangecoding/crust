//! The terminal itself: draws the active session, takes keyboard and mouse.

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::{Duration, Instant};

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::{Term, TermMode, viewport_to_point};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;
use objc2_metal::{MTLCommandBuffer, MTLDevice};
use objc2_quartz_core::{CADisplayLink, CALayer};

use crate::app::{App, app, on_main, try_app};
use crate::buffers::{Buffer, Buffers};
use crate::click::{self, Next, Walk};
use crate::font::FontSet;
use crate::git;
use crate::input::{self, Action, Key, Mods, MouseKind, Protocol};
use crate::kube::Pod;
use crate::links::{self, Excerpt, Link, Target};
use crate::renderer::{Look, Renderer};
use crate::session::{GridSize, Session, selected_text};
use crate::theme::Rgb;
use crate::ui::mods;

/// Space around the grid, in points.
const PADDING: (f64, f64) = (6.0, 4.0);
/// Pixels per point, as long as there is no window that says it.
const SCALE: f64 = 2.0;
/// How long nothing may change before the additional buffers go.
const QUIET: Duration = Duration::from_secs(1);

pub struct Ivars {
    renderer: RefCell<Renderer>,
    layer: Retained<CALayer>,
    buffers: RefCell<Buffers>,
    /// The frame the GPU is working on.
    drawing: RefCell<Option<Frame>>,
    last_frame: Cell<Instant>,
    trim_due: Cell<bool>,
    frames: Cell<u64>,
    link: RefCell<Option<Retained<CADisplayLink>>>,
    needs_frame: Cell<bool>,
    /// Unfinished input method text, such as a dead key waiting for its letter.
    marked: RefCell<String>,
    /// The key the input method is busy with, for programs that want to know about all keys.
    key: RefCell<Option<Key>>,
    /// Trackpad movement that did not add up to a full line yet.
    scroll_rest: Cell<f64>,
    buttons: Cell<Buttons>,
    last_cell: Cell<(usize, usize)>,
    /// The half of that cell the pointer was on.
    last_side: Cell<Side>,
    /// Lines to scroll per frame while a selection is dragged past the edge.
    edge_scroll: Cell<i32>,
    /// The link under the pointer while Command is held.
    hover: RefCell<Option<Link>>,
    /// Cell that was last searched for a link.
    searched: Cell<Option<(usize, usize)>>,
    /// The link the mouse button went down on.
    pressed: RefCell<Option<Link>>,
    /// Counts what makes a cursor stop that is on its way to a click: keys and other clicks.
    walks: Cell<u64>,
    font: RefCell<(String, f64)>,
}

struct Frame {
    number: u64,
    buffer: Rc<Buffer>,
    commands: Retained<ProtocolObject<dyn MTLCommandBuffer>>,
}

struct Hit {
    col: usize,
    row: usize,
    side: Side,
    /// 1 above what can be seen of the view, -1 below.
    beyond: i32,
}

/// The mouse buttons a program is being told about, one bit for each.
#[derive(Clone, Copy, Default)]
struct Buttons(u8);

impl Buttons {
    fn has(self, button: u8) -> bool {
        self.0 & 1 << button != 0
    }

    /// Returns whether the program wants to know about it. One that has ended since a button went
    /// down does not, and the shell would take the release for something typed.
    fn note(&mut self, kind: MouseKind, button: u8, mode: TermMode, shift: bool) -> bool {
        let wanted = match kind {
            MouseKind::Press => mode.intersects(TermMode::MOUSE_MODE) && !shift,
            MouseKind::Release => self.has(button) && mode.intersects(TermMode::MOUSE_MODE),
            MouseKind::Drag => {
                let all = TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION;
                self.has(button) && mode.intersects(all)
            }
            MouseKind::Move => mode.contains(TermMode::MOUSE_MOTION) && !shift,
        };
        match kind {
            MouseKind::Press if wanted => self.0 |= 1 << button,
            MouseKind::Press | MouseKind::Release => self.0 &= !(1 << button),
            _ => {}
        }
        wanted
    }
}

define_class!(
    // SAFETY: NSView has no special requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "CrustTerminalView"]
    pub struct TerminalView;

    unsafe impl NSObjectProtocol for TerminalView {}

    impl TerminalView {
        #[unsafe(method_id(makeBackingLayer))]
        fn make_backing_layer(&self) -> Retained<CALayer> {
            self.ivars().layer.clone()
        }

        // The layer gets its contents from `draw`. AppKit must not put anything else there.
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        #[unsafe(method(updateLayer))]
        fn update_layer(&self) {}

        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        // The cursor shows where the keyboard is, here or in the line that asks.
        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            self.request_frame();
            // Only after this it has the keyboard.
            on_main(App::watch_password);
            true
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            self.request_frame();
            on_main(App::watch_password);
            true
        }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool {
            false
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            if let Some(old) = self.ivars().link.take() {
                old.invalidate();
            }
            if self.window().is_some() {
                let link = unsafe { self.displayLinkWithTarget_selector(self, sel!(tick:)) };
                unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
                self.ivars().link.replace(Some(link));
                self.geometry_changed();
            }
        }

        #[unsafe(method(viewDidChangeBackingProperties))]
        fn view_did_change_backing_properties(&self) {
            self.geometry_changed();
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            if self.window().is_some() {
                self.geometry_changed();
                if self.inLiveResize() {
                    // Part of the window's own update, so the content does not lag behind the edge.
                    self.draw_now();
                }
            }
        }

        #[unsafe(method(viewDidEndLiveResize))]
        fn view_did_end_live_resize(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidEndLiveResize] };
            self.request_frame();
        }

        #[unsafe(method(tick:))]
        fn tick(&self, link: &CADisplayLink) {
            let scroll = self.ivars().edge_scroll.get();
            if scroll != 0 {
                self.drag_beyond_edge(scroll);
            }
            if self.ivars().needs_frame.replace(false) {
                self.draw();
            } else if scroll == 0 {
                // Nothing to do. Without this the app would wake up for every screen refresh.
                link.setPaused(true);
            }
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            if app().tour().is_open() {
                return;
            }
            let cursor = if self.ivars().hover.borrow().is_some() {
                NSCursor::pointingHandCursor()
            } else {
                NSCursor::IBeamCursor()
            };
            self.addCursorRect_cursor(self.bounds(), &cursor);
        }

        #[unsafe(method(suggestCommand:))]
        fn suggest_command(&self, item: &NSMenuItem) {
            let command = item.representedObject();
            if let Some(command) = command.and_then(|c| c.downcast::<NSString>().ok()) {
                app().suggest(command.to_string());
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            self.handle_key(event);
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            let Some(session) = app().active() else { return };
            let wanted = protocol(session.mode());
            if wanted.events && self.ivars().marked.borrow().is_empty() {
                let key = described(event, Action::Release);
                session.write(input::encode_protocol(&key, wanted, false).unwrap_or_default());
            }
        }

        #[unsafe(method(copy:))]
        fn copy(&self, _sender: Option<&AnyObject>) {
            self.copy_selection();
        }

        #[unsafe(method(paste:))]
        fn paste(&self, _sender: Option<&AnyObject>) {
            let board = NSPasteboard::generalPasteboard();
            if let Some(text) = board.stringForType(unsafe { NSPasteboardTypeString }) {
                let (text, session) = (text.to_string(), app().active());
                let bracketed =
                    session.is_some_and(|s| s.mode().contains(TermMode::BRACKETED_PASTE));
                // Several lines can already be several commands.
                app().typed(input::paste_enters(&text, bracketed));
                self.insert(&text);
            }
        }

        #[unsafe(method(selectAll:))]
        fn select_all(&self, _sender: Option<&AnyObject>) {
            let Some(session) = app().active() else { return };
            session.select_all();
            self.request_frame();
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if let Some(window) = self.window() {
                window.makeFirstResponder(Some(self));
            }
            // Before a program gets the click, because it would have no use for one with Command.
            let link = mods(event).cmd.then(|| self.link_at(event.locationInWindow()));
            self.ivars().pressed.replace(link.flatten());
            if self.ivars().pressed.borrow().is_some()
                || self.report_mouse(event, MouseKind::Press, 0)
            {
                return;
            }
            let (Some(session), hit) = (app().active(), self.hit(event)) else { return };
            let kind = match event.clickCount() {
                1 if mods(event).alt => SelectionType::Block,
                1 => SelectionType::Simple,
                2 => SelectionType::Semantic,
                _ => SelectionType::Lines,
            };
            let mut term = session.on_screen();
            let point = to_grid(&hit, term.grid().display_offset());
            term.selection = Some(Selection::new(kind, point, hit.side));
            drop(term);
            self.request_frame();
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            if self.ivars().pressed.borrow().is_some() {
                return;
            }
            if self.ivars().buttons.get().has(0) {
                self.report_mouse(event, MouseKind::Drag, 0);
                return;
            }
            let hit = self.hit(event);
            self.ivars().edge_scroll.set(hit.beyond);
            self.extend_selection(&hit);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            if let Some(link) = self.ivars().pressed.take() {
                // Moving away before letting go is the usual way to change one's mind.
                if self.link_at(event.locationInWindow()).as_ref() == Some(&link) {
                    match &link.target {
                        Target::Pod(pod) => self.show_pod(pod, event),
                        target => links::open(target),
                    }
                }
                return;
            }
            self.ivars().edge_scroll.set(0);
            if self.ivars().buttons.get().has(0) {
                self.report_mouse(event, MouseKind::Release, 0);
                return;
            }
            let Some(session) = app().active() else { return };
            let mut term = session.on_screen();
            let mut target = None;
            if term.selection.as_ref().is_some_and(|s| s.is_empty()) {
                term.selection = None;
                target = Some(to_grid(&self.hit(event), term.grid().display_offset()));
            }
            drop(term);
            self.request_frame();
            if let Some(target) = target
                && event.clickCount() == 1
                && mods(event) == Mods::default()
            {
                self.walk_to(&session, target);
            }
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.report_mouse(event, MouseKind::Press, 2);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            self.report_mouse(event, MouseKind::Drag, 2);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.report_mouse(event, MouseKind::Release, 2);
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            self.report_mouse(event, MouseKind::Press, 1);
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            self.report_mouse(event, MouseKind::Drag, 1);
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            self.report_mouse(event, MouseKind::Release, 1);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            if app().tour().is_open() {
                return;
            }
            self.look_for_link(mods(event).cmd, event.locationInWindow());
            self.report_mouse(event, MouseKind::Move, 0);
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            if let Some(window) = self.window() {
                let pointer = window.mouseLocationOutsideOfEventStream();
                self.look_for_link(mods(event).cmd, pointer);
            }
            let Some(session) = app().active() else { return };
            let wanted = protocol(session.mode());
            if wanted.all {
                let (code, m) = (event.keyCode(), mods(event));
                let pressed = match code {
                    56 | 60 => m.shift,
                    59 | 62 => m.ctrl,
                    58 | 61 => m.alt,
                    _ => m.cmd,
                };
                let bytes = input::encode_modifier(code, m, pressed, wanted);
                session.write(bytes.unwrap_or_default());
            }
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            self.scroll(event);
        }

        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            true
        }

        #[unsafe(method_id(accessibilityRole))]
        fn accessibility_role(&self) -> Option<Retained<NSString>> {
            Some(unsafe { NSAccessibilityTextAreaRole }.copy())
        }

        /// The visible text, for VoiceOver.
        #[unsafe(method_id(accessibilityValue))]
        fn accessibility_value(&self) -> Option<Retained<AnyObject>> {
            visible_text().map(|t| NSString::from_str(&t).into_super().into_super())
        }
    }

    /// Files can be dropped into the terminal, which types their paths.
    unsafe impl NSDraggingDestination for TerminalView {
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            // The search for a place to drop something looks through the tour.
            let is_ready = app().active().is_some() && !app().tour().is_open();
            if !is_ready || file_paths(&info.draggingPasteboard()).is_empty() {
                return NSDragOperation::None;
            }
            // Never as a move, the file stays where it is.
            let offered = info.draggingSourceOperationMask();
            [
                NSDragOperation::Copy,
                NSDragOperation::Link,
                NSDragOperation::Generic,
            ]
            .into_iter()
            .find(|o| offered.contains(*o))
            .unwrap_or(NSDragOperation::None)
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag_operation(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            let paths = file_paths(&info.draggingPasteboard());
            let usable = !paths.is_empty() && app().active().is_some();
            if usable {
                let quoted = paths.iter().map(|p| input::quote_path(p) + " ");
                app().typed(false);
                self.insert(&quoted.collect::<String>());
                // The next thing is to write the rest of the command.
                app().show();
            }
            usable
        }
    }

    unsafe impl NSTextInputClient for TerminalView {
        #[unsafe(method(insertText:replacementRange:))]
        fn insert_text(&self, string: &AnyObject, _replace: NSRange) {
            let composed = !std::mem::take(&mut *self.ivars().marked.borrow_mut()).is_empty();
            let key = self.ivars().key.take();
            if let Some(session) = app().active() {
                app().typed(false);
                let (text, wanted) = (plain(string), protocol(session.mode()));
                let key = key.filter(|k| wanted.all && !composed && k.text == text);
                let bytes = key.and_then(|k| input::encode_protocol(&k, wanted, true));
                session.type_bytes(bytes.unwrap_or_else(|| input::encode_text(&text, wanted)));
            }
            self.request_frame();
        }

        /// Keys the input method has no use for end up here. Without this method they would beep.
        #[unsafe(method(doCommandBySelector:))]
        fn do_command(&self, _selector: Sel) {}

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked_text(&self, string: &AnyObject, _selected: NSRange, _replace: NSRange) {
            let text = plain(string);
            let begins = self.ivars().marked.borrow().is_empty() && !text.is_empty();
            self.ivars().marked.replace(text);
            if begins && let Some(session) = app().active() {
                // It appears at the cursor, which may be out of sight.
                session.scroll(Scroll::Bottom);
            }
            self.request_frame();
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            self.ivars().marked.borrow_mut().clear();
            self.request_frame();
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            NSRange::new(0, 0)
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            let len = self.ivars().marked.borrow().encode_utf16().count();
            NSRange::new(if len == 0 { NSNotFound as usize } else { 0 }, len)
        }

        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            !self.ivars().marked.borrow().is_empty()
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        fn attributed_substring(
            &self,
            _range: NSRange,
            _actual: NSRangePointer,
        ) -> Option<Retained<NSAttributedString>> {
            None
        }

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            NSArray::new()
        }

        /// Where the emoji picker and candidate lists should appear.
        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        fn first_rect(&self, _range: NSRange, _actual: NSRangePointer) -> NSRect {
            self.cursor_on_screen().unwrap_or(NSRect::ZERO)
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index(&self, _point: NSPoint) -> usize {
            0
        }
    }
);

impl TerminalView {
    pub fn new(mtm: MainThreadMarker, font: (String, f64)) -> Result<Retained<Self>, String> {
        let renderer = Renderer::new(FontSet::new(&font.0, font.1 * SCALE))?;
        let layer = CALayer::new();
        layer.setOpaque(false);
        // The font has been loaded for this one. A screen with another scale gets its own.
        layer.setContentsScale(SCALE);

        let this = Self::alloc(mtm).set_ivars(Ivars {
            renderer: RefCell::new(renderer),
            buffers: RefCell::new(Buffers::new(layer.clone())),
            layer,
            drawing: RefCell::default(),
            last_frame: Cell::new(Instant::now()),
            trim_due: Cell::new(false),
            frames: Cell::new(0),
            link: RefCell::default(),
            needs_frame: Cell::new(true),
            marked: RefCell::default(),
            key: RefCell::default(),
            scroll_rest: Cell::new(0.0),
            buttons: Cell::default(),
            last_cell: Cell::new((0, 0)),
            last_side: Cell::new(Side::Left),
            edge_scroll: Cell::new(0),
            hover: RefCell::default(),
            searched: Cell::new(None),
            pressed: RefCell::default(),
            walks: Cell::new(0),
            font: RefCell::new(font),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::Never);
        this.setWantsLayer(true);
        // SAFETY: A constant of the system.
        let files = unsafe { NSPasteboardTypeFileURL };
        this.registerForDraggedTypes(&NSArray::from_slice(&[files]));
        Ok(this)
    }

    /// Moves the cursor of the program to a cell, if it has one that can be moved.
    fn walk_to(&self, session: &Session, target: Point) {
        let Some(program) = session.takes_clicks() else {
            return;
        };
        let walk = Walk::new(&session.term.lock(), program, target);
        if let Some(walk) = walk {
            self.walk_on(walk, session.id, self.stop_walk());
        }
    }

    /// Returns the number of the next walk.
    fn stop_walk(&self) -> u64 {
        let walks = &self.ivars().walks;
        walks.set(walks.get() + 1);
        walks.get()
    }

    fn walk_on(&self, mut walk: Walk, id: u64, number: u64) {
        let Some(session) = app().active().filter(|s| s.id == id) else {
            return;
        };
        if self.ivars().walks.get() != number {
            return;
        }
        let next = walk.next(&session.term.lock());
        match next {
            Next::Stop => return,
            Next::Press(keys) => session.write(keys),
            Next::Wait => (),
        }
        let soon = DispatchTime::NOW.time(click::PAUSE as i64 * 1_000_000);
        let _ = DispatchQueue::main().after(soon, move || {
            if let Some(app) = try_app() {
                app.view().walk_on(walk, id, number);
            }
        });
    }

    /// Hands text to the program in one piece, so that it can tell it from typing.
    fn insert(&self, text: &str) {
        self.stop_walk();
        let Some(session) = app().active() else {
            return;
        };
        let bracketed = session.mode().contains(TermMode::BRACKETED_PASTE);
        session.type_bytes(input::encode_paste(text, bracketed));
        self.request_frame();
    }

    pub fn set_font(&self, font: (String, f64)) {
        if *self.ivars().font.borrow() != font {
            self.ivars().font.replace(font);
            self.load_font();
            self.geometry_changed();
        }
    }

    fn scale(&self) -> f64 {
        self.window().map_or(SCALE, |w| w.backingScaleFactor())
    }

    fn load_font(&self) {
        let fonts = {
            let font = self.ivars().font.borrow();
            FontSet::new(&font.0, font.1 * self.scale())
        };
        self.ivars().renderer.borrow_mut().set_fonts(fonts);
    }

    /// Adapts layer, font and grid after the size or the screen has changed.
    fn geometry_changed(&self) {
        let (iv, scale) = (self.ivars(), self.scale());
        if iv.layer.contentsScale() != scale {
            iv.layer.setContentsScale(scale);
            self.load_font();
        }
        if let Some(app) = try_app() {
            app.resize_sessions(self.grid_size());
        }
        self.request_frame();
    }

    pub fn grid_size(&self) -> GridSize {
        let renderer = self.ivars().renderer.borrow();
        let (cw, ch) = (renderer.fonts.cell_width, renderer.fonts.cell_height);
        let (scale, size) = (self.scale(), self.bounds().size);
        let fit =
            |len: f64, pad: f64, cell: usize| ((len - 2.0 * pad) * scale / cell as f64) as usize;
        GridSize {
            cols: fit(size.width, PADDING.0, cw).clamp(2, 1000),
            rows: fit(size.height, PADDING.1, ch).clamp(1, 1000),
            cell_width: cw,
            cell_height: ch,
        }
    }

    /// How far to move up if there is no room for the lower `hidden` points.
    pub fn lift<T>(&self, term: &Term<T>, hidden: f64) -> f64 {
        let grid = term.grid();
        let line = self.grid_size().cell_height as f64 / self.scale();
        let (offset, history) = (grid.display_offset(), grid.history_size());
        if offset > 0 {
            // Scrolled up, and the first line of all has to be within reach. The archive always
            // leaves more lines above than are hidden here.
            return hidden.min(history.saturating_sub(offset) as f64 * line);
        }
        let last = (0..grid.screen_lines() as i32).rev().map(Line);
        let mut last = last.take_while(|l| *l > grid.cursor.point.line);
        let last = last.find(|l| !grid[*l].is_clear());
        let used = last.unwrap_or(grid.cursor.point.line).0 + 1;
        let room = self.bounds().size.height - hidden - PADDING.1;
        let lines = ((used as f64 * line + PADDING.1 - room) / line).ceil();
        (lines * line).clamp(0.0, hidden)
    }

    pub fn copy_selection(&self) {
        let Some(session) = app().active() else {
            return;
        };
        let text = selected_text(&session.term.lock());
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            set_pasteboard(&text);
        }
    }

    /// Schedules a redraw for the next screen refresh. Several calls in between count as one.
    pub fn request_frame(&self) {
        self.ivars().needs_frame.set(true);
        if let Some(link) = &*self.ivars().link.borrow() {
            link.setPaused(false);
        }
        // Not only once the frame is done, because none comes while the display sleeps.
        self.trim_later();
    }

    fn draw(&self) {
        let iv = self.ivars();
        if try_app().and_then(|a| a.active()).is_none() {
            return;
        }
        let started = iv.drawing.borrow().is_none() && self.start_frame().is_some();
        if !started {
            // The GPU or the window server is not done yet, so the next refresh has to do.
            return iv.needs_frame.set(true);
        }
        let frame = iv.drawing.borrow();
        let Some(frame) = &*frame else { return };
        let number = frame.number;
        let done = RcBlock::new(move |_: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
            DispatchQueue::main().exec_async(move || {
                if let Some(app) = try_app() {
                    app.view().finish_frame(number);
                }
            });
        });
        // SAFETY: Metal copies the block.
        unsafe { frame.commands.addCompletedHandler(RcBlock::as_ptr(&done)) };
        frame.commands.commit();
    }

    /// Draws and waits for the result, for moments when the content has to be there at once.
    pub fn draw_now(&self) {
        let iv = self.ivars();
        if let Some(old) = iv.drawing.take() {
            old.commands.waitUntilCompleted();
        }
        if self.start_frame().is_none() {
            return self.request_frame();
        }
        let number = iv.drawing.borrow().as_ref().map(|frame| {
            frame.commands.commit();
            frame.commands.waitUntilCompleted();
            frame.number
        });
        number.into_iter().for_each(|n| self.finish_frame(n));
    }

    /// Hands the current state of the terminal to the GPU, short of the final go.
    pub fn has_keyboard(&self) -> bool {
        let Some(window) = self.window().filter(|w| w.isKeyWindow()) else {
            return false;
        };
        let first = window.firstResponder();
        let first = first.and_then(|f| f.downcast::<NSView>().ok());
        first.is_some_and(|f| std::ptr::eq::<NSView>(&*f, &**self))
    }

    fn start_frame(&self) -> Option<()> {
        let iv = self.ivars();
        let app = try_app()?;
        let session = app.active()?;
        let settings = app.settings();
        let marked = iv.marked.borrow();
        let (scale, size) = (self.scale(), self.bounds().size);
        let pixels = |length: f64| (length * scale).round().max(1.0) as usize;
        let found;
        let mut look = Look {
            theme: &settings.theme,
            opacity: settings.opacity,
            focused: self.has_keyboard(),
            marked: &marked,
            padding: ((PADDING.0 * scale) as f32, (PADDING.1 * scale) as f32),
            link: None,
            found: &[],
            color_code: settings.color_code,
        };
        let mut renderer = iv.renderer.borrow_mut();
        let size = (pixels(size.width), pixels(size.height));
        let buffer = iv.buffers.borrow_mut().free(renderer.device(), size)?;
        session.acknowledge();
        {
            let term = session.on_screen();
            let hover = iv.hover.borrow();
            // New output can have moved the text away from under the pointer.
            let link = hover
                .as_ref()
                .filter(|l| look.focused && l.is_current(&term));
            look.link = link.map(|l| (l.start, l.end));
            found = app.search_line().visible(&term);
            look.found = &found;
            renderer.prepare(&term, &look);
        }
        if look.link.is_none() && iv.hover.borrow().is_some() {
            iv.searched.set(None);
            self.set_hover(None);
        }
        let commands = renderer.paint(&buffer.texture, &look)?;
        let number = iv.frames.get() + 1;
        iv.frames.set(number);
        iv.drawing.replace(Some(Frame {
            number,
            buffer,
            commands,
        }));
        Some(())
    }

    fn finish_frame(&self, number: u64) {
        let iv = self.ivars();
        // Anything else is a frame that was given up in the meantime.
        if iv
            .drawing
            .borrow()
            .as_ref()
            .is_none_or(|f| f.number != number)
        {
            return;
        }
        if let Some(frame) = iv.drawing.take() {
            iv.buffers.borrow_mut().show(frame.buffer);
            iv.last_frame.set(Instant::now());
            app().keep_in_view();
            self.trim_later();
        }
    }

    /// Gives back what is only needed for a moment: packs the scrollback soon, also while output
    /// goes on, and frees the additional buffers once it has been quiet.
    pub fn trim_later(&self) {
        self.trim_after(QUIET);
    }

    fn trim_after(&self, wait: Duration) {
        let iv = self.ivars();
        if iv.trim_due.replace(true) {
            return;
        }
        let _ = DispatchQueue::main().after(DispatchTime::NOW.time(wait.as_nanos() as i64), || {
            let Some(app) = try_app() else { return };
            let (view, iv) = (app.view(), app.view().ivars());
            iv.trim_due.set(false);
            app.trim_sessions();
            let rest = QUIET.saturating_sub(iv.last_frame.get().elapsed());
            if iv.drawing.borrow().is_some() {
                view.trim_later();
            } else if rest.is_zero() {
                iv.buffers.borrow_mut().trim();
            } else {
                view.trim_after(rest);
            }
        });
    }

    pub fn device(&self) -> Retained<ProtocolObject<dyn MTLDevice>> {
        self.ivars().renderer.borrow().device().clone()
    }

    /// What is on screen right now.
    pub fn picture(&self) -> Option<Rc<Buffer>> {
        self.ivars().buffers.borrow().front()
    }

    /// Gives all buffers back. The next `draw_now` brings the content up again.
    pub fn release_buffers(&self) {
        self.ivars().drawing.take();
        self.ivars().buffers.borrow_mut().clear();
    }

    fn handle_key(&self, event: &NSEvent) {
        self.stop_walk();
        let (code, m) = (event.keyCode(), mods(event));
        if code == input::key::TAB && m.ctrl {
            return app().cycle_tab(if m.shift { -1 } else { 1 });
        }
        let Some(session) = app().active() else {
            return;
        };
        // While a sequence is unfinished the input method decides about every key.
        if self.ivars().marked.borrow().is_empty() {
            let plain = !(m.cmd || m.ctrl || m.alt || m.shift);
            if code == input::key::ESCAPE && plain && app().ask_line().escape(&session) {
                return;
            }
            app().ask_line().user_types();
            if m.shift && matches!(code, input::key::PAGE_UP | input::key::PAGE_DOWN) {
                let page = if code == input::key::PAGE_UP {
                    Scroll::PageUp
                } else {
                    Scroll::PageDown
                };
                session.scroll(page);
                return self.request_frame();
            }
            let chars = event
                .characters()
                .map(|c| c.to_string())
                .unwrap_or_default();
            let mode = session.mode();
            let wanted = protocol(mode);
            let bytes = if wanted.is_on() && !m.cmd {
                let repeats = event.isARepeat();
                let action = if repeats {
                    Action::Repeat
                } else {
                    Action::Press
                };
                let key = described(event, action);
                let bytes = input::encode_protocol(&key, wanted, false);
                self.ivars().key.replace(Some(key));
                bytes
            } else {
                self.ivars().key.take();
                input::encode_key(code, m, &chars, mode.contains(TermMode::APP_CURSOR))
            };
            if let Some(bytes) = bytes {
                app().typed(matches!(code, input::key::RETURN | input::key::ENTER));
                NSCursor::setHiddenUntilMouseMoves(true);
                session.type_bytes(bytes);
                return self.request_frame();
            }
            if m.cmd {
                return;
            }
        }
        NSCursor::setHiddenUntilMouseMoves(true);
        self.interpretKeyEvents(&NSArray::from_slice(&[event]));
    }

    /// Position of the mouse in the grid, clamped to its edges.
    fn hit(&self, event: &NSEvent) -> Hit {
        self.hit_at(event.locationInWindow())
    }

    fn hit_at(&self, place: NSPoint) -> Hit {
        let p = self.convertPoint_fromView(place, None);
        let (scale, grid) = (self.scale(), self.grid_size());
        let x = (p.x - PADDING.0) * scale / grid.cell_width as f64;
        let col = x.clamp(0.0, grid.cols as f64 - 0.01);
        let (top, bottom) = self.in_sight();
        Hit {
            col: col as usize,
            row: self.row_at(p.y),
            side: if col.fract() < 0.5 {
                Side::Left
            } else {
                Side::Right
            },
            beyond: if p.y < top {
                1
            } else if p.y > bottom {
                -1
            } else {
                0
            },
        }
    }

    /// The row at a height of the view, clamped to the grid.
    fn row_at(&self, y: f64) -> usize {
        let grid = self.grid_size();
        let row = (y - PADDING.1) * self.scale() / grid.cell_height as f64;
        row.clamp(0.0, grid.rows as f64 - 0.01) as usize
    }

    /// From where to where the view can be seen. While a line is open below, a part is cut off.
    fn in_sight(&self) -> (f64, f64) {
        let part = self.visibleRect();
        (part.origin.y, part.origin.y + part.size.height)
    }

    /// The link at a place in the window.
    fn link_at(&self, place: NSPoint) -> Option<Link> {
        let inside = self.convertPoint_fromView(place, None);
        if !self.mouse_inRect(inside, self.bounds()) {
            return None;
        }
        let (session, hit) = (app().active()?, self.hit_at(place));
        let excerpt = {
            let term = session.on_screen();
            Excerpt::new(&term, to_grid(&hit, term.grid().display_offset()))
        };
        // Compilers and git often name files from the top of the project.
        let here = session.directory();
        let top = here.as_deref().and_then(git::find).map(|r| r.top);
        let directories: Vec<_> = here.into_iter().chain(top).collect();
        let pod = || {
            let offset = session.on_screen().grid().display_offset();
            let pod = session.pod_at(to_grid(&hit, offset));
            self.trim_later();
            pod
        };
        // On a server or in a pod the same names belong to other files.
        let is_here = !session.is_elsewhere() && session.far().is_none();
        let directories = is_here.then_some(&directories[..]);
        excerpt?.link(directories).or_else(pod)
    }

    /// Lets the user choose what to do with a pod. While a program is running, the command goes to
    /// a new tab, which has to be told about the clusters.
    fn show_pod(&self, pod: &Pod, event: &NSEvent) {
        let Some(session) = app().active() else {
            return;
        };
        let kubeconfig = session.kubeconfig();
        let elsewhere = !session.takes_commands();
        let kubeconfig = kubeconfig.filter(|k| elsewhere && !k.is_empty());
        let menu = NSMenu::new(self.mtm());
        // Otherwise it would switch off the title, but only that has nobody to go to.
        menu.setAutoenablesItems(false);
        let add = |title: &str, action| {
            let (title, none) = (NSString::from_str(title), ns_string!(""));
            unsafe { menu.addItemWithTitle_action_keyEquivalent(&title, action, none) }
        };
        add(&pod.title(), None).setEnabled(false);
        for (title, command) in pod.commands(kubeconfig.as_deref()) {
            let item = add(title, Some(sel!(suggestCommand:)));
            unsafe {
                item.setTarget(Some(self));
                item.setRepresentedObject(Some(&NSString::from_str(&command)));
            }
        }
        NSMenu::popUpContextMenu_withEvent_forView(&menu, event, self);
    }

    fn look_for_link(&self, wanted: bool, pointer: NSPoint) {
        let iv = self.ivars();
        if !wanted {
            iv.searched.set(None);
            return self.set_hover(None);
        }
        let hit = self.hit_at(pointer);
        if iv.searched.replace(Some((hit.col, hit.row))) != Some((hit.col, hit.row)) {
            self.set_hover(self.link_at(pointer));
        }
    }

    fn set_hover(&self, link: Option<Link>) {
        if *self.ivars().hover.borrow() == link {
            return;
        }
        self.ivars().hover.replace(link);
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self);
        }
        self.request_frame();
    }

    fn extend_selection(&self, hit: &Hit) {
        // Beyond the edge it goes up to the last row that can be seen.
        let (top, bottom) = self.in_sight();
        let row = match hit.beyond {
            0 => hit.row,
            1 => self.row_at(top),
            _ => self.row_at(bottom - 1.0),
        };
        let hit = &Hit { row, ..*hit };
        self.ivars().last_cell.set((hit.col, hit.row));
        self.ivars().last_side.set(hit.side);
        let Some(session) = app().active() else {
            return;
        };
        let mut term = session.on_screen();
        let point = to_grid(hit, term.grid().display_offset());
        if let Some(selection) = &mut term.selection {
            selection.update(point, hit.side);
        }
        drop(term);
        self.request_frame();
    }

    fn drag_beyond_edge(&self, lines: i32) {
        if let Some(session) = app().active() {
            session.scroll(Scroll::Delta(lines));
        }
        let (col, row) = self.ivars().last_cell.get();
        self.extend_selection(&Hit {
            col,
            row,
            side: self.ivars().last_side.get(),
            beyond: lines,
        });
    }

    /// Passes a mouse event on to the program if it asked for them. Holding Shift keeps the mouse
    /// for selecting text.
    fn report_mouse(&self, event: &NSEvent, kind: MouseKind, button: u8) -> bool {
        let iv = self.ivars();
        let Some(session) = app().active() else {
            return false;
        };
        let (mode, m) = (session.mode(), mods(event));
        let mut buttons = iv.buttons.get();
        let wanted = buttons.note(kind, button, mode, m.shift);
        iv.buttons.set(buttons);
        if !wanted {
            return false;
        }
        let hit = self.hit(event);
        let moved = iv.last_cell.replace((hit.col, hit.row)) != (hit.col, hit.row);
        if moved || matches!(kind, MouseKind::Press | MouseKind::Release) {
            let sgr = mode.contains(TermMode::SGR_MOUSE);
            if let Some(bytes) = input::encode_mouse(kind, button, hit.col, hit.row, m, sgr) {
                session.write(bytes);
            }
        }
        true
    }

    fn scroll(&self, event: &NSEvent) {
        let Some(session) = app().active() else {
            return;
        };
        let iv = self.ivars();
        let delta = event.scrollingDeltaY();
        let lines = if event.hasPreciseScrollingDeltas() {
            let line = self.grid_size().cell_height as f64 / self.scale();
            let total = iv.scroll_rest.get() + delta / line;
            iv.scroll_rest.set(total.fract());
            total.trunc() as i32
        } else {
            // A notch of a mouse wheel. macOS accelerates, but starts below one line.
            (delta * 3.0).round() as i32
        };
        if lines == 0 {
            return;
        }
        let (mode, m) = (session.mode(), mods(event));
        if mode.intersects(TermMode::MOUSE_MODE) && !m.shift {
            let hit = self.hit(event);
            let button = if lines > 0 { 64 } else { 65 };
            let sgr = mode.contains(TermMode::SGR_MOUSE);
            let report = input::encode_mouse(MouseKind::Press, button, hit.col, hit.row, m, sgr);
            session.write(
                report
                    .unwrap_or_default()
                    .repeat(lines.unsigned_abs() as usize),
            );
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            // less, man and vim have no scrollback, they get arrow keys instead.
            let code = if lines > 0 {
                input::key::UP
            } else {
                input::key::DOWN
            };
            let app_cursor = mode.contains(TermMode::APP_CURSOR);
            let key = input::encode_key(code, Default::default(), "", app_cursor);
            session.write(
                key.unwrap_or_default()
                    .repeat(lines.unsigned_abs() as usize),
            );
        } else {
            session.scroll(Scroll::Delta(lines));
            self.look_for_link(false, NSPoint::ZERO);
            self.request_frame();
        }
    }

    fn cursor_on_screen(&self) -> Option<NSRect> {
        let session = app().active()?;
        let point = session.term.lock().grid().cursor.point;
        let (scale, grid) = (self.scale(), self.grid_size());
        let (cw, ch) = (
            grid.cell_width as f64 / scale,
            grid.cell_height as f64 / scale,
        );
        let cell = crate::ui::rect(
            PADDING.0 + point.column.0 as f64 * cw,
            PADDING.1 + point.line.0 as f64 * ch,
            cw,
            ch,
        );
        Some(
            self.window()?
                .convertRectToScreen(self.convertRect_toView(cell, None)),
        )
    }
}

fn visible_text() -> Option<String> {
    let session = try_app()?.active()?;
    let term = session.on_screen();
    let offset = term.grid().display_offset();
    let last = Point::new(term.screen_lines() - 1, term.last_column());
    let start = viewport_to_point(offset, Point::new(0, Column(0)));
    Some(
        term.bounds_to_string(start, viewport_to_point(offset, last))
            .trim_end()
            .to_string(),
    )
}

/// Answers programs that ask for a color, for example to find out if the background is dark.
pub fn color_reply(index: usize, session: &Session) -> alacritty_terminal::vte::ansi::Rgb {
    let own = session.term.lock().colors()[index];
    own.unwrap_or_else(|| {
        let Rgb(r, g, b) = app().settings().theme.indexed(index);
        alacritty_terminal::vte::ansi::Rgb { r, g, b }
    })
}

/// What the running program wants to know about keys.
fn protocol(mode: TermMode) -> Protocol {
    Protocol {
        distinct: mode.contains(TermMode::DISAMBIGUATE_ESC_CODES),
        events: mode.contains(TermMode::REPORT_EVENT_TYPES),
        alternates: mode.contains(TermMode::REPORT_ALTERNATE_KEYS),
        all: mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC),
        text: mode.contains(TermMode::REPORT_ASSOCIATED_TEXT),
    }
}

fn described(event: &NSEvent, action: Action) -> Key {
    let with = |m: NSEventModifierFlags| {
        let text = event.charactersByApplyingModifiers(m)?.to_string();
        text.chars().next()
    };
    Key {
        code: event.keyCode(),
        mods: mods(event),
        action,
        text: event.characters().map_or(String::new(), |c| c.to_string()),
        plain: with(NSEventModifierFlags::empty()),
        shifted: with(NSEventModifierFlags::Shift),
    }
}

fn file_paths(board: &NSPasteboard) -> Vec<String> {
    // SAFETY: A constant of the system.
    let kind = unsafe { NSPasteboardTypeFileURL };
    let path = |item: Retained<NSPasteboardItem>| {
        let url = NSURL::URLWithString(&*item.stringForType(kind)?)?;
        // The Finder names files by number, which only means something to macOS.
        let url = url.filePathURL().unwrap_or(url);
        Some(url.path()?.to_string())
    };
    let items = board.pasteboardItems();
    items.map_or(Vec::new(), |i| i.iter().filter_map(path).collect())
}

pub fn set_pasteboard(text: &str) {
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
}

fn to_grid(hit: &Hit, display_offset: usize) -> Point {
    viewport_to_point(display_offset, Point::new(hit.row, Column(hit.col)))
}

/// Input methods hand over either plain or attributed strings.
fn plain(string: &AnyObject) -> String {
    if let Some(s) = string.downcast_ref::<NSAttributedString>() {
        return s.string().to_string();
    }
    string
        .downcast_ref::<NSString>()
        .map(|s| s.to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRAGS: TermMode = TermMode::MOUSE_DRAG;

    #[test]
    fn every_button_that_went_down_comes_up_again() {
        use MouseKind::*;
        let mut buttons = Buttons::default();
        let mut note = |kind, button| buttons.note(kind, button, DRAGS, false);
        assert!(!note(Drag, 2), "not even pressed");
        assert!(note(Press, 0) && note(Press, 2));
        assert!(note(Drag, 0) && note(Drag, 2) && !note(Drag, 1));
        assert!(note(Release, 2));
        assert!(!note(Drag, 2) && note(Drag, 0));
        assert!(note(Release, 0));
        assert!(!note(Release, 0), "only once");
    }

    #[test]
    fn nobody_hears_about_the_mouse_after_the_program_has_ended() {
        use MouseKind::*;
        let mut buttons = Buttons::default();
        assert!(buttons.note(Press, 0, DRAGS, false));
        assert!(!buttons.note(Drag, 0, TermMode::NONE, false));
        assert!(!buttons.note(Release, 0, TermMode::NONE, false));
        assert!(!buttons.has(0));
        assert!(!buttons.note(Press, 2, TermMode::NONE, false));
        assert!(!buttons.note(Drag, 2, DRAGS, false), "not its click");
    }

    #[test]
    fn shift_keeps_one_button_and_not_the_other() {
        use MouseKind::*;
        let mut buttons = Buttons::default();
        assert!(!buttons.note(Press, 0, DRAGS, true));
        assert!(buttons.note(Press, 2, DRAGS, false));
        assert!(!buttons.has(0), "this one selects text");
    }
}
