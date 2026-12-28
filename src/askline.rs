//! The line that asks the assistant. It opens above the status bar with Command-K, and the terminal
//! stays in view.
//!
//! Crust never runs anything the assistant suggests. A command goes to the prompt, and it is the
//! user who presses Return.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::time::Duration;

use alacritty_terminal::term::TermMode;
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::agent::{self, Asking, Event, Question};
use crate::app::{app, on_main, try_app};
use crate::askpage::{AskPage, Colors, Hit, SIGN};
use crate::context::{Context, Source};
use crate::git;
use crate::input::key;
use crate::limits;
use crate::links;
use crate::session::{self, Session};
use crate::settings::Page;
use crate::talk::{Act, Notice, Partner, Phase, Talk};
use crate::ui::{self, bar_color, mods, rect};
use crate::verdict::Verdict;
use crate::view::set_pasteboard;

/// Around everything, sideways and up.
const PADDING: (f64, f64) = (16.0, 14.0);
const GAP: f64 = 12.0;
/// Heights of the row to type in, of a single line, and of the one with the hints.
const FIELD: f64 = 26.0;
const LINE: f64 = 24.0;
const HINTS: f64 = 22.0;
/// Beside the text that would be sent.
const SIDE: f64 = 230.0;
/// How often the sign moves, and how often to see whether a password is still asked for.
const STEP: f64 = 0.25;
/// While an answer comes in, the panel grows no more often than that.
const PAUSE: Duration = Duration::from_millis(120);

/// Where things are, from the upper edge.
#[derive(Clone, Copy, Debug, Default)]
struct Rows {
    height: f64,
    page: Option<NSRect>,
    /// A box around the page.
    paper: Option<NSRect>,
    field: Option<f64>,
    line: Option<f64>,
    hints: Option<f64>,
}

#[derive(Default)]
pub struct Ivars {
    /// By the number of the tab.
    talks: RefCell<HashMap<u64, Talk>>,
    parts: OnceCell<Parts>,
    rows: Cell<Rows>,
    /// What can be clicked.
    areas: RefCell<Vec<(NSRect, Act)>>,
    step: Cell<usize>,
    timer: RefCell<Option<Retained<NSTimer>>>,
    questions: Cell<u64>,
    update_due: Cell<bool>,
}

struct Parts {
    field: Retained<NSTextField>,
    scroll: Retained<NSScrollView>,
    page: Retained<AskPage>,
    /// Output, place and Kubernetes.
    boxes: [Retained<NSButton>; 3],
    note: Retained<NSTextField>,
}

define_class!(
    // SAFETY: NSView has no special requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "CrustAskLine"]
    pub struct AskLine;

    unsafe impl NSObjectProtocol for AskLine {}

    impl AskLine {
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
            let hit = areas.iter().find(|(area, _)| NSPointInRect(at, *area));
            if let Some((_, act)) = hit {
                return self.act(*act);
            }
            let page = &self.parts().page;
            let place = page.convertPoint_fromView(event.locationInWindow(), None);
            let seen = NSPointInRect(place, page.visibleRect());
            match page.hit(place).filter(|_| seen) {
                Some(Hit::Command(i)) => {
                    self.with(|talk| talk.chosen = i);
                    self.act(Act::Suggest);
                }
                Some(Hit::Link(target)) => links::open(&target),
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

        #[unsafe(method(copy:))]
        fn copy(&self, _sender: Option<&AnyObject>) {
            self.act(Act::Copy);
        }

        #[unsafe(method(partsChanged:))]
        fn parts_changed(&self, _sender: Option<&AnyObject>) {
            let on = |i: usize| self.parts().boxes[i].state() == NSControlStateValueOn;
            let parts = crate::context::Parts {
                output: on(0),
                place: on(1),
                kube: on(2),
            };
            self.with(|talk| talk.parts = parts);
            self.update();
        }
    }

    unsafe impl NSControlTextEditingDelegate for AskLine {
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn does_command(&self, _: &NSControl, _: &NSTextView, command: Sel) -> bool {
            self.command_in_field(command)
        }

        #[unsafe(method(controlTextDidChange:))]
        fn did_change(&self, _: &NSNotification) {
            let text = self.parts().field.stringValue().to_string();
            self.with(|talk| talk.draft = text);
        }
    }

    unsafe impl NSTextFieldDelegate for AskLine {}
);

impl AskLine {
    pub fn new(mtm: MainThreadMarker) -> Retained<AskLine> {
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
            field.setFont(Some(&NSFont::systemFontOfSize(15.0)));
            if let Some(cell) = field.cell() {
                cell.setScrollable(true);
                cell.setUsesSingleLineMode(true);
            }
            unsafe { field.setDelegate(Some(ProtocolObject::from_ref(self))) };
            let scroll = NSScrollView::new(mtm);
            let page = AskPage::new(mtm);
            scroll.setDrawsBackground(false);
            scroll.setHasVerticalScroller(true);
            scroll.setAutohidesScrollers(true);
            scroll.setScrollerStyle(NSScrollerStyle::Overlay);
            scroll.setDocumentView(Some(&page));
            let target: &AnyObject = self;
            let boxes = ["", "Folder and branch", "Kubernetes context"].map(|title| unsafe {
                NSButton::checkboxWithTitle_target_action(
                    &NSString::from_str(title),
                    Some(target),
                    Some(sel!(partsChanged:)),
                    mtm,
                )
            });
            let note = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
            note.setFont(Some(&NSFont::systemFontOfSize(12.0)));
            note.setSelectable(false);
            for view in [&*field as &NSView, &scroll, &note] {
                self.addSubview(view);
            }
            for view in &boxes {
                self.addSubview(view);
            }
            Parts {
                field,
                scroll,
                page,
                boxes,
                note,
            }
        })
    }

    /// Does something with the conversation of the selected tab, if there is one.
    fn with<T>(&self, f: impl FnOnce(&mut Talk) -> T) -> Option<T> {
        let id = app().active()?.id;
        self.ivars().talks.borrow_mut().get_mut(&id).map(f)
    }

    /// What the selected tab is doing with the assistant, as long as the line is open.
    pub fn phase(&self) -> Option<Phase> {
        self.with(|talk| talk.phase).filter(|p| *p != Phase::Away)
    }

    fn has_focus(&self) -> bool {
        let first = self.window().and_then(|w| w.firstResponder());
        let view = first.and_then(|f| f.downcast::<NSView>().ok());
        view.is_some_and(|v| v.isDescendantOf(self))
    }

    /// Takes the keyboard, or gives it to the field.
    fn focus(&self) {
        let Some(window) = self.window() else { return };
        if self.phase() == Some(Phase::Asking) {
            let field = &self.parts().field;
            // Taking it once more would select everything.
            if field.currentEditor().is_none() {
                window.makeFirstResponder(Some(field));
                if let Some(editor) = field.currentEditor() {
                    let end = NSRange::new(field.stringValue().length(), 0);
                    editor.setSelectedRange(end);
                }
            }
        } else {
            window.makeFirstResponder(Some(self));
        }
    }

    // What the user does

    /// Command-K: opens the line, goes on with the next question, or closes an empty one.
    pub fn toggle(&self) {
        let Some(session) = app().active() else {
            return;
        };
        match self.phase() {
            None | Some(Phase::AtPrompt) => self.ask(&session, ""),
            Some(Phase::Notice(_)) => self.close(),
            Some(Phase::Asking) if self.has_focus() => {
                if self.with(|t| t.draft.trim().is_empty()) == Some(true) {
                    self.close();
                }
            }
            Some(Phase::Answered | Phase::Failed) if self.has_focus() => {
                self.ask(&session, "");
            }
            Some(_) => self.focus(),
        }
    }

    /// Opens the field for the first question or another one, about what is in the terminal by now.
    fn ask(&self, session: &Session, draft: &str) {
        let Some(partner) = partner(session) else {
            return;
        };
        // Then not even a look at the screen.
        let is_secret = session.asks_for_password();
        let context = match is_secret {
            true => Context::new(Source::Screen, ""),
            false => collect(session),
        };
        {
            let mut talks = self.ivars().talks.borrow_mut();
            let talk = talks.entry(session.id).or_insert_with(|| {
                let nothing = Context::new(Source::Screen, "");
                Talk::new(Phase::Away, nothing, partner.clone())
            });
            talk.is_followed = talk.phase == Phase::Answered;
            talk.set_partner(partner);
            (talk.context, talk.draft) = (context, draft.into());
            if is_secret {
                talk.phase = Phase::Notice(Notice::Password);
            } else {
                talk.phase = Phase::Asking;
                is_possible(talk);
            }
        }
        self.update();
        // Whoever types a password there goes on doing that.
        if !is_secret {
            self.focus();
        }
    }

    /// Returns whether it was one for the line and not for the text.
    fn command_in_field(&self, command: Sel) -> bool {
        if command == sel!(insertNewline:) {
            self.act(Act::Send);
        } else if command == sel!(cancelOperation:) {
            self.escape_pressed();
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

    fn escape_pressed(&self) {
        let back = self.with(|talk| match talk.phase {
            Phase::Preview => {
                talk.phase = Phase::Asking;
                true
            }
            Phase::Asking if talk.is_followed => {
                talk.phase = Phase::Answered;
                true
            }
            _ => false,
        });
        if back == Some(true) {
            self.update();
            self.focus();
        } else {
            self.close();
        }
    }

    fn act(&self, act: Act) {
        let Some(session) = app().active() else {
            return;
        };
        match act {
            Act::Send => {
                let phase = self.phase();
                if phase == Some(Phase::AtPrompt) {
                    self.ask(&session, "");
                } else if phase == Some(Phase::Notice(Notice::UsedUp)) {
                    self.with(|talk| (talk.phase, talk.is_paid) = (Phase::Asking, true));
                    self.update();
                } else if phase == Some(Phase::Asking) && app().settings().preview {
                    self.act(Act::Preview);
                } else {
                    self.send(session.id);
                }
            }
            Act::Preview => {
                let shows = self.with(|talk| {
                    let shows = talk.phase == Phase::Asking;
                    if shows {
                        talk.phase = Phase::Preview;
                    }
                    shows
                });
                if shows == Some(true) {
                    self.update();
                    self.focus();
                }
            }
            Act::Close | Act::Back => self.escape_pressed(),
            Act::Choose => {
                self.with(|talk| talk.choose(true));
                self.update();
            }
            Act::Copy => {
                if let Some(text) = self.with(|talk| match talk.phase {
                    Phase::Preview => message(talk).0,
                    _ => talk.to_copy(),
                }) {
                    set_pasteboard(&text);
                }
            }
            Act::Suggest => self.suggest(&session),
            Act::GoOn => self.go_on(&session),
            Act::New => {
                let draft = self.with(|talk| match talk.phase {
                    Phase::Asking => std::mem::take(&mut talk.draft),
                    _ => String::new(),
                });
                self.forget(session.id);
                self.ask(&session, &draft.unwrap_or_default());
            }
            Act::ShowSettings => {
                self.close();
                app().open_settings(Some(Page::Ai));
            }
        }
    }

    fn handle_equivalent(&self, event: &NSEvent) -> bool {
        if !mods(event).cmd || !self.has_focus() {
            return false;
        }
        let act = match event.keyCode() {
            key::RETURN | key::ENTER => Act::GoOn,
            _ => {
                let char = event.charactersIgnoringModifiers();
                match char.is_some_and(|c| c.to_string() == "n") {
                    true => Act::New,
                    false => return false,
                }
            }
        };
        let is_offered = self.with(|talk| match act {
            Act::GoOn => talk.conversation.is_some(),
            _ => talk.hints().iter().any(|h| h.2 == act),
        });
        if is_offered == Some(true) {
            self.act(act);
        }
        is_offered == Some(true)
    }

    fn handle_key(&self, event: &NSEvent) {
        let (code, m) = (event.keyCode(), mods(event));
        let phase = self.phase();
        match code {
            key::TAB if m.ctrl => app().cycle_tab(if m.shift { -1 } else { 1 }),
            key::ESCAPE => self.escape_pressed(),
            key::RETURN | key::ENTER if !m.cmd => match phase {
                Some(Phase::Preview | Phase::Failed | Phase::Notice(Notice::UsedUp)) => {
                    self.act(Act::Send);
                }
                Some(Phase::Answered) => self.act(Act::Suggest),
                _ => {}
            },
            key::UP | key::DOWN if !m.cmd => {
                let down = code == key::DOWN;
                let several = |talk: &mut Talk| {
                    talk.phase == Phase::Answered && talk.commands().len() > 1 && {
                        talk.choose(down);
                        true
                    }
                };
                if self.with(several) == Some(true) {
                    self.update();
                } else {
                    self.scroll_by(if down { 40.0 } else { -40.0 });
                }
            }
            key::PAGE_UP | key::PAGE_DOWN => {
                let page = self.parts().scroll.contentSize().height - 20.0;
                self.scroll_by(if code == key::PAGE_DOWN { page } else { -page });
            }
            _ => {
                // Whoever just goes on typing has another question.
                let chars = event.characters().map(|c| c.to_string());
                let chars = chars.filter(|c| !c.chars().any(|c| c.is_control() || is_function(c)));
                let types = !m.cmd && !m.ctrl;
                if let Some(chars) = chars.filter(|c| types && !c.trim().is_empty())
                    && matches!(phase, Some(Phase::Answered | Phase::Failed))
                    && let Some(session) = app().active()
                {
                    self.ask(&session, &chars);
                }
            }
        }
    }

    fn scroll_by(&self, distance: f64) {
        let parts = self.parts();
        let clip = parts.scroll.contentView();
        let last = parts.page.frame().size.height - clip.bounds().size.height;
        let y = (clip.bounds().origin.y + distance).clamp(0.0, last.max(0.0));
        clip.scrollToPoint(NSPoint::new(0.0, y));
        parts.scroll.reflectScrolledClipView(&clip);
    }

    /// Takes the line away, and calls off what is still on its way. Command-K goes on with the
    /// conversation.
    pub fn close(&self) {
        let had_focus = self.has_focus();
        if self.with(Talk::put_away) == Some(false)
            && let Some(session) = app().active()
        {
            self.forget(session.id);
        }
        self.update();
        if had_focus {
            app().focus_terminal();
        }
    }

    pub fn close_all(&self) {
        self.ivars().talks.borrow_mut().clear();
        self.close();
    }

    /// The tab is gone, or its conversation is not needed any more.
    pub fn forget(&self, id: u64) {
        self.ivars().talks.borrow_mut().remove(&id);
    }

    // Questions and answers

    fn send(&self, id: u64) {
        let number = self
            .ivars()
            .questions
            .replace(self.ivars().questions.get() + 1);
        let mut talks = self.ivars().talks.borrow_mut();
        let Some(talk) = talks.get_mut(&id) else {
            return;
        };
        if is_possible(talk) {
            let (text, _) = message(talk);
            talk.question = talk.wording().into();
            talk.answer.clear();
            (talk.phase, talk.number, talk.user_types) = (Phase::Busy, number, false);
            let question = Question {
                assistant: talk.partner.assistant,
                program: talk.partner.program.clone(),
                directory: talk.partner.directory.clone(),
                conversation: talk.conversation.clone(),
                text,
            };
            talk.asking = Some(Asking::new(question, move |event| {
                on_main(move |app| app.ask_line().heard(id, number, event));
            }));
        }
        drop(talks);
        self.update();
    }

    fn heard(&self, id: u64, number: u64, event: Event) {
        let mut talks = self.ivars().talks.borrow_mut();
        let talk = talks.get_mut(&id);
        // It may be the answer to a question that was called off.
        let Some(talk) = talk.filter(|t| t.number == number && t.phase == Phase::Busy) else {
            return;
        };
        let is_over = talk.hear(event);
        if talk.is_forgotten() {
            // The assistant cleans up after some weeks. Then it begins with a new one.
            talk.conversation = None;
            drop(talks);
            return self.send(id);
        }
        let quiet = talk.user_types;
        drop(talks);
        if !is_over {
            return self.update_soon();
        }
        app().answered(id);
        self.update();
        let is_here = app().active().is_some_and(|s| s.id == id);
        if is_here && !quiet && !self.has_focus() {
            self.focus();
        }
    }

    /// Puts the selected command at the prompt.
    fn suggest(&self, session: &Session) {
        let chosen = self.with(|talk| {
            let command = talk.commands().get(talk.chosen).map(|c| c.to_string());
            command.filter(|_| matches!(talk.phase, Phase::Answered | Phase::Asking))
        });
        let Some(command) = chosen.flatten() else {
            return;
        };
        let mut id = session.id;
        if session.takes_commands() || session.far().is_some() {
            session.suggest_instead(command.clone());
        } else {
            // Something else is running here. The conversation goes along with the command.
            let Some(tab) = app().suggest_in_new_tab(session, command.clone()) else {
                return;
            };
            let talk = self.ivars().talks.borrow_mut().remove(&id);
            id = tab.id;
            if let Some(talk) = talk {
                self.ivars().talks.borrow_mut().insert(id, talk);
            }
        }
        if let Some(talk) = self.ivars().talks.borrow_mut().get_mut(&id) {
            let cluster = talk.context.kube.as_ref().map(|k| k.short_name());
            talk.verdict = Verdict::of(&command, cluster.as_deref());
            (talk.phase, talk.command) = (Phase::AtPrompt, command);
        }
        self.update();
        app().focus_terminal();
    }

    /// Goes on in the assistant itself, with all of its tools.
    fn go_on(&self, session: &Session) {
        let Some(Some((conversation, partner))) = self.with(|talk| {
            let conversation = talk.conversation.clone()?;
            Some((conversation, talk.partner.clone()))
        }) else {
            return;
        };
        let assistant = partner.assistant;
        let arguments = format!("{} {conversation}", assistant.resume());
        let path = app().settings().path_of(assistant).to_string();
        self.forget(session.id);
        app().open_with(partner.directory, assistant.command(&path, &arguments));
    }

    // What happens in the terminal

    /// The user has pressed Return in the terminal. What comes out of it stays there, until the user
    /// asks about it.
    pub fn entered(&self, session: &Session) {
        let (line, is_command) = (session.cursor_line(), session.takes_commands());
        let was = self.phase();
        self.with(|talk| talk.entered(&line, is_command));
        if self.phase() != was {
            self.update();
        }
    }

    /// The user types in the terminal, and must not lose the keyboard to an answer.
    pub fn user_types(&self) {
        self.with(|talk| talk.user_types = true);
    }

    /// Escape in the terminal. Returns whether it was meant for the line, which is the case while a
    /// command waits at the prompt, but not for a program that fills the screen.
    pub fn escape(&self, session: &Session) -> bool {
        let is_waiting = self.phase() == Some(Phase::AtPrompt);
        let is_ours = is_waiting && !session.mode().contains(TermMode::ALT_SCREEN);
        if is_ours {
            self.close();
        }
        is_ours
    }

    /// Runs as long as something moves or has to be waited for.
    fn tick(&self) {
        self.ivars().step.set(self.ivars().step.get() + 1);
        let mut is_done = false;
        self.ivars().talks.borrow_mut().retain(|id, talk| {
            let waits = talk.phase == Phase::Notice(Notice::Password)
                && app().session(*id).is_some_and(|s| !s.asks_for_password());
            is_done |= waits;
            !waits || talk.put_away()
        });
        if is_done {
            self.update();
        }
        if self.phase() == Some(Phase::Busy) {
            let step = self.with(|talk| self.step_of(talk)).flatten();
            self.parts().page.set_step(step);
            self.setNeedsDisplay(true);
        }
        self.watch();
    }

    /// Starts and ends the timer.
    fn watch(&self) {
        let waits = |t: &Talk| matches!(t.phase, Phase::Busy | Phase::Notice(Notice::Password));
        let wanted = self.ivars().talks.borrow().values().any(waits);
        let mut timer = self.ivars().timer.borrow_mut();
        if wanted && timer.is_none() {
            let tick = RcBlock::new(|_: NonNull<NSTimer>| app().ask_line().tick());
            let new =
                unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(STEP, true, &tick) };
            timer.replace(new);
        } else if !wanted && let Some(timer) = timer.take() {
            timer.invalidate();
        }
    }

    // What it looks like

    /// Another tab is selected, or something has changed.
    pub fn update(&self) {
        // What had the keyboard may be about to disappear.
        let had_focus = self.has_focus();
        app().layout();
        self.watch();
        if had_focus && self.phase().is_some() {
            self.focus();
        }
    }

    fn update_soon(&self) {
        if !self.ivars().update_due.replace(true) {
            let soon = dispatch2::DispatchTime::NOW.time(PAUSE.as_nanos() as i64);
            let _ = DispatchQueue::main().after(soon, || {
                if let Some(app) = try_app() {
                    app.ask_line().ivars().update_due.set(false);
                    app.ask_line().update();
                }
            });
        }
    }

    /// Takes the keyboard after a change of the tab, if the user was typing here before.
    pub fn selected(&self) {
        let phase = self.phase();
        if matches!(phase, Some(Phase::Asking | Phase::Preview)) {
            self.focus();
        }
    }

    /// Puts everything in its place and returns the height it needs, which is not more than `most`.
    pub fn arrange(&self, width: f64, most: f64) -> f64 {
        let iv = self.ivars();
        let rows = self.with(|talk| match talk.phase {
            Phase::Away => Rows::default(),
            _ => self.place(talk, width, most),
        });
        let rows = rows.unwrap_or_default();
        iv.rows.set(rows);
        self.setHidden(rows.height == 0.0);
        if rows.height > 0.0 {
            self.setNeedsDisplay(true);
        } else {
            iv.areas.borrow_mut().clear();
        }
        rows.height
    }

    fn place(&self, talk: &Talk, width: f64, most: f64) -> Rows {
        let parts = self.parts();
        let colors = Colors::new(&app().settings().theme);
        let inner = (width - 2.0 * PADDING.0).max(1.0);
        let (mut rows, mut y) = (Rows::default(), PADDING.1);
        let is_asking = talk.phase == Phase::Asking;
        let is_preview = talk.phase == Phase::Preview;
        if let Some(line) = talk.line() {
            rows.line = Some(y);
            rows.height = y + LINE + PADDING.1;
            self.setAccessibilityLabel(Some(&NSString::from_str(&line)));
        } else if is_preview {
            let (text, secrets) = message(talk);
            // The title is above it, and the hints below.
            y += LINE;
            let paper = inner - SIDE - 18.0;
            let page = parts.page.show_message(paper - 28.0, &colors, &text);
            let room = most - y - 2.0 * GAP - HINTS - PADDING.1;
            let height = (page + 24.0).min(room).max(120.0);
            rows.paper = Some(rect(PADDING.0, y, paper, height));
            rows.page = Some(rect(
                PADDING.0 + 14.0,
                y + 12.0,
                paper - 28.0,
                height - 24.0,
            ));
            self.place_choice(talk, PADDING.0 + paper + 18.0, y, secrets, &colors);
            y += height + GAP;
            rows.hints = Some(y);
            rows.height = y + HINTS + PADDING.1;
        } else {
            let rest = if is_asking { FIELD + GAP } else { 0.0 } + GAP + HINTS + PADDING.1;
            if !is_asking || talk.is_begun {
                let question = Some(talk.question.as_str()).filter(|q| !q.is_empty());
                let cluster = talk.context.kube.as_ref().map(|k| k.short_name());
                let judge = |c: &str| Verdict::of(c, cluster.as_deref());
                let verdicts: Vec<_> = talk.commands().into_iter().map(judge).collect();
                let directory = talk.context.directory.as_deref();
                let reason;
                let answer = if talk.phase == Phase::Failed {
                    reason = [crate::markdown::plain(&talk.reason)];
                    &reason[..]
                } else {
                    &talk.answer[..]
                };
                let page = &parts.page;
                let height =
                    page.show_answer(inner, &colors, question, answer, &verdicts, directory);
                let several = verdicts.len() > 1 && talk.phase == Phase::Answered;
                page.set_chosen(several.then_some(talk.chosen));
                page.set_step(self.step_of(talk));
                let height = height.min((most - y - rest).max(40.0));
                rows.page = Some(rect(PADDING.0, y, inner, height));
                y += height + GAP;
                self.setAccessibilityLabel(Some(&NSString::from_str(&talk.to_copy())));
            }
            if is_asking {
                rows.field = Some(y);
                y += FIELD + GAP;
            }
            rows.hints = Some(y);
            rows.height = y + HINTS + PADDING.1;
        }

        for view in &parts.boxes {
            view.setHidden(!is_preview);
        }
        if !is_preview {
            parts.note.setHidden(true);
        }
        parts.scroll.setHidden(rows.page.is_none());
        if let Some(page) = rows.page {
            parts.scroll.setFrame(page);
        }
        let field = &parts.field;
        if let Some(y) = rows.field {
            let height = field.intrinsicContentSize().height.max(18.0);
            // It keeps two points free on both sides.
            let x = PADDING.0 + SIGN - 2.0;
            let place = rect(x, y + (FIELD - height) / 2.0, inner - SIGN + 4.0, height);
            field.setFrame(place);
            field.setTextColor(Some(&colors.text));
            let font = NSFont::systemFontOfSize(15.0);
            let hint = ui::text(talk.hint(), &font, &colors.grey, NSTextAlignment::Left);
            field.setPlaceholderAttributedString(Some(&hint));
            if field.stringValue().to_string() != talk.draft {
                field.setStringValue(&NSString::from_str(&talk.draft));
            }
        }
        field.setHidden(rows.field.is_none());
        rows
    }

    /// What of it is to be sent, next to the text.
    fn place_choice(&self, talk: &Talk, x: f64, top: f64, secrets: usize, colors: &Colors) {
        let parts = self.parts();
        let c = &talk.context;
        let title = match c.source {
            Source::Selection => ns_string!("The selection"),
            _ => ns_string!("Output on the screen"),
        };
        parts.boxes[0].setTitle(title);
        let states = [
            (talk.parts.output, !c.text.is_empty()),
            (
                talk.parts.place,
                c.directory.is_some() || c.branch.is_some(),
            ),
            (talk.parts.kube, c.kube.is_some()),
        ];
        let mut y = top;
        for (view, (is_on, is_there)) in parts.boxes.iter().zip(states) {
            view.setState(if is_on {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
            view.setEnabled(is_there);
            view.setFrame(rect(x, y, SIDE, 26.0));
            y += 28.0;
        }
        let note = match secrets {
            _ if !app().settings().black_out => "Passwords and keys are not blacked out.".into(),
            0 => String::new(),
            1 => "1 secret is blacked out before anything leaves this Mac.".into(),
            n => format!("{n} secrets are blacked out before anything leaves this Mac."),
        };
        parts.note.setStringValue(&NSString::from_str(&note));
        parts.note.setTextColor(Some(&colors.light));
        parts.note.setFrame(rect(x, y + 4.0, SIDE, 34.0));
        parts.note.setHidden(note.is_empty());
    }

    fn draw(&self) {
        let (colors, bar) = {
            let settings = app().settings();
            let bar = bar_color(&settings.theme, settings.opacity);
            (Colors::new(&settings.theme), bar)
        };
        let bounds = self.bounds();
        bar.setFill();
        NSBezierPath::fillRect(bounds);
        colors.line.setFill();
        let width = bounds.size.width;
        NSBezierPath::fillRect(rect(0.0, bounds.size.height - 1.0, width, 1.0));

        let rows = self.ivars().rows.get();
        let mut areas = Vec::new();
        self.with(|talk| {
            let is_off = matches!(talk.phase, Phase::Notice(_));
            let is_preview = talk.phase == Phase::Preview;
            if let Some(y) = rows.field.or(rows.line) {
                let height = if rows.field.is_some() { FIELD } else { LINE };
                let sign = colors.sign(self.step_of(talk), is_off);
                let area = rect(PADDING.0, y + (height - 17.0) / 2.0, 24.0, 17.0);
                ui::draw_chevrons(area, sign.each_ref().map(|c| &**c));
            }
            if let Some(y) = rows.line {
                let end = self.draw_hints(talk, y + (LINE - HINTS) / 2.0, &colors, &mut areas);
                let tint = match talk.phase {
                    Phase::AtPrompt if !talk.verdict.only_reads() => &colors.red,
                    Phase::Notice(Notice::UsedUp) => &colors.yellow,
                    _ => &colors.light,
                };
                let x = PADDING.0 + SIGN;
                let font = ui::font(14.0, unsafe { NSFontWeightRegular });
                let place = rect(x, y, (end - 18.0 - x).max(0.0), LINE);
                let line = talk.line().unwrap_or_default();
                ui::draw_text(&line, &font, tint, NSTextAlignment::Left, place);
            }
            if is_preview {
                let name = talk.partner.assistant.name();
                let title = format!("This goes to {name}, and nothing else");
                let font = ui::font(14.0, unsafe { NSFontWeightSemibold });
                let place = rect(PADDING.0, PADDING.1 - 4.0, width, 18.0);
                ui::draw_text(&title, &font, &colors.text, NSTextAlignment::Left, place);
            }
            if let Some(paper) = rows.paper {
                colors.paper.setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(paper, 8.0, 8.0).fill();
            }
            if let Some(y) = rows.hints {
                let end = self.draw_hints(talk, y, &colors, &mut areas);
                if talk.phase == Phase::Asking {
                    draw_chips(talk, y, end - 18.0, &colors, &mut areas);
                }
            }
        });
        let before = self.ivars().areas.replace(areas);
        if *self.ivars().areas.borrow() != before
            && let Some(window) = self.window()
        {
            window.invalidateCursorRectsForView(self);
        }
    }

    /// `None` as long as the sign rests, and always for those who do not want anything to move.
    fn step_of(&self, talk: &Talk) -> Option<usize> {
        let calm = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        (talk.phase == Phase::Busy && !calm).then(|| self.ivars().step.get())
    }

    /// From the right, as many as there is room for. Returns where they begin.
    fn draw_hints(
        &self,
        talk: &Talk,
        y: f64,
        colors: &Colors,
        areas: &mut Vec<(NSRect, Act)>,
    ) -> f64 {
        // In these the terminal has the keyboard, and the keys work from there.
        let alpha = if talk.phase == Phase::AtPrompt || self.has_focus() {
            1.0
        } else {
            0.45
        };
        let (key_font, font) = (
            ui::font(12.0, unsafe { NSFontWeightSemibold }),
            ui::font(12.0, unsafe { NSFontWeightRegular }),
        );
        let text = colors.text.colorWithAlphaComponent(alpha);
        let light = colors.light.colorWithAlphaComponent(alpha);
        let back = colors.key.colorWithAlphaComponent(alpha);
        let mut x = self.bounds().size.width - PADDING.0;
        for (key, label, act) in talk.hints().iter().rev() {
            let label = ui::text(label, &font, &light, NSTextAlignment::Left);
            let key = ui::text(key, &key_font, &text, NSTextAlignment::Left);
            let (label_size, key_size) = (label.size(), key.size());
            let key_width = key_size.width.ceil() + 14.0;
            let total = key_width + 7.0 + label_size.width.ceil();
            if x - total < PADDING.0 {
                break;
            }
            let start = x - total;
            let cap = rect(start, y, key_width, HINTS);
            back.setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(cap, 5.0, 5.0).fill();
            let middle = |size: NSSize| y + (HINTS - size.height) / 2.0;
            key.drawAtPoint(NSPoint::new(start + 7.0, middle(key_size)));
            label.drawAtPoint(NSPoint::new(start + key_width + 7.0, middle(label_size)));
            areas.push((rect(start, y, total, HINTS), *act));
            x = start - 18.0;
        }
        x + 18.0
    }
}

/// What the question is about. A click shows all of it.
fn draw_chips(talk: &Talk, y: f64, end: f64, colors: &Colors, areas: &mut Vec<(NSRect, Act)>) {
    let c = &talk.context;
    let home = home();
    let mut chips = Vec::new();
    if talk.parts.output && !c.text.is_empty() {
        chips.push((c.title(), &colors.light));
    }
    if let Some(far) = &c.far {
        chips.push((far.clone(), &colors.yellow));
    }
    if talk.parts.place {
        if let Some(directory) = &c.directory {
            let path = session::shorten(&directory.to_string_lossy(), &home.to_string_lossy());
            chips.push((path, &colors.light));
        }
        chips.extend(c.branch.iter().map(|b| (b.clone(), &colors.light)));
    }
    if let Some(kube) = c.kube.as_ref().filter(|_| talk.parts.kube) {
        let tint = if kube.is_production() {
            &colors.red
        } else {
            &colors.light
        };
        chips.push((kube.label(), tint));
    }
    let font = ui::font(12.0, unsafe { NSFontWeightRegular });
    let mut x = PADDING.0;
    for (label, tint) in chips {
        let text = ui::text(&label, &font, tint, NSTextAlignment::Left);
        let size = text.size();
        // A long branch gets shorter, but not the rest because of it.
        let width = size.width.ceil().min(220.0) + 16.0;
        if x + width > end {
            break;
        }
        let area = rect(x, y, width, HINTS);
        let edge = NSInsetRect(area, 0.5, 0.5);
        colors.edge.setStroke();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(edge, 6.0, 6.0).stroke();
        let top = y + (HINTS - size.height) / 2.0;
        text.drawInRect(rect(x + 8.0, top, width - 16.0, size.height));
        areas.push((area, Act::Preview));
        x += width + 6.0;
    }
}

/// The keys for which AppKit has invented characters, such as F5.
fn is_function(c: char) -> bool {
    ('\u{f700}'..='\u{f8ff}').contains(&c)
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

/// The one from the settings. `None` if nobody is to be asked.
fn partner(session: &Session) -> Option<Partner> {
    let settings = app().settings();
    let assistant = settings.asks()?;
    let home = home();
    let program = limits::find(assistant, settings.assistant_path(), &home);
    Some(Partner {
        assistant,
        program: program.unwrap_or_default(),
        directory: agent::place(session.directory(), &home),
    })
}

/// Everything a tab knows about itself right now.
fn collect(session: &Session) -> Context {
    let (source, text) = session.excerpt();
    // The whole scrollback may have been unpacked for that.
    app().view().trim_later();
    let mut context = Context::new(source, &text);
    context.far = session.far();
    if context.far.is_none() {
        context.directory = session.directory();
        context.branch = context.directory.as_deref().and_then(git::branch);
        context.kube = app().kube_context(session);
    }
    context
}

fn message(talk: &Talk) -> (String, usize) {
    // It knows them already if it goes on.
    let rules = talk
        .conversation
        .is_none()
        .then_some(talk.partner.assistant);
    let black_out = app().settings().black_out;
    let home: &Path = &home();
    talk.context
        .message(talk.parts, talk.wording(), rules, black_out, home)
}

/// Changes to a notice if there is nobody to ask or nothing left of the limits.
fn is_possible(talk: &mut Talk) -> bool {
    if talk.partner.program.as_os_str().is_empty() {
        talk.phase = Phase::Notice(Notice::NotFound);
        return false;
    }
    if let Some(reason) = app().used_up().filter(|_| !talk.is_paid) {
        talk.reason = reason;
        talk.phase = Phase::Notice(Notice::UsedUp);
        return false;
    }
    true
}
