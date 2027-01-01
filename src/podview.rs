//! The list of pods. It opens with a click on the cluster in the status bar, in the place of the
//! lines that ask, and shows the config of a pod in the same place. Logs go to the terminal.

use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::app::{app, on_main, try_app};
use crate::askpage::{Colors, HINTS, draw_hints};
use crate::input::key;
use crate::kube;
use crate::kubectl::{self, Answer, Asking, Question};
use crate::pods::{Act, Health, Ink, Place, Pod, PodList, inks};
use crate::session::login_shell;
use crate::theme::Theme;
use crate::tour::Shown;
use crate::ui::{self, bar_color, color, draw_text, height_of, is_command, mods, rect};
use crate::view::set_pasteboard;

/// Around everything, sideways and up.
const PADDING: (f64, f64) = (14.0, 10.0);
/// Icon, title and field, and the room below them.
const HEADER: f64 = 28.0;
const BELOW_HEADER: f64 = 6.0;
/// The names of the columns, and each of the pods.
const TITLES: f64 = 22.0;
const ROW: f64 = 27.0;
/// Room above the keys.
const ABOVE_HINTS: f64 = 10.0;
/// Between the edge of a row and the text in it.
const INSET: f64 = 8.0;
const FIELD: f64 = 200.0;
/// The config gets as much, if there is room.
const PAGE: f64 = 400.0;
const LINE: f64 = 17.0;

#[derive(Default)]
pub struct Ivars {
    list: RefCell<Option<PodList>>,
    /// The tour shows an example instead.
    display: RefCell<Shown<PodList>>,
    parts: OnceCell<Parts>,
    /// The questions on their way, for the list and for a config, and the number of the last one.
    /// Answers to earlier ones are of no use any more.
    asking: RefCell<Option<Asking>>,
    asking_config: RefCell<Option<Asking>>,
    asked: Cell<u64>,
    /// There is no kubectl here, only its relative from OpenShift.
    is_oc: Cell<bool>,
    /// What can be clicked, and what the mouse is on.
    areas: RefCell<Vec<(NSRect, Act)>>,
    hover: Cell<Option<Act>>,
    /// The config in the page, and the theme its colors are from.
    shown: RefCell<String>,
    painted: RefCell<Option<Theme>>,
}

struct Parts {
    field: Retained<NSTextField>,
    /// Around the rows, and around the page.
    list: Retained<NSScrollView>,
    rows: Retained<PodRows>,
    scroll: Retained<NSScrollView>,
    page: Retained<PodPage>,
}

define_class!(
    /// The rows of the list, all of them. It is in a view that scrolls.
    // SAFETY: NSView has no special requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Cell<Option<Act>>]
    #[name = "CrustPodRows"]
    pub struct PodRows;

    impl PodRows {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool {
            false
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            self.draw(dirty);
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            ui::track(self);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.point(event);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _: &NSEvent) {
            self.ivars().set(None);
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.point(event);
            let view = app().pods();
            view.focus();
            if let Some(act) = self.ivars().get() {
                view.act(act);
            } else if event.clickCount() == 2 && self.row(event).is_some() {
                view.act(Act::Logs);
            }
        }
    }
);

define_class!(
    /// The config of a pod. Its text can be selected.
    // SAFETY: NSTextView has no special requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSTextView))]
    #[thread_kind = MainThreadOnly]
    #[name = "CrustPodPage"]
    pub struct PodPage;

    impl PodPage {
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            app().pods().handle_key(event);
        }
    }
);

define_class!(
    // SAFETY: NSView has no special requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "CrustPodView"]
    pub struct PodView;

    unsafe impl NSObjectProtocol for PodView {}

    impl PodView {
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

        /// The columns have other places now.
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
            for (area, act) in &*self.ivars().areas.borrow() {
                if *act != Act::Choose {
                    self.addCursorRect_cursor(*area, &NSCursor::pointingHandCursor());
                }
            }
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            ui::track(self);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            if !app().tour().is_open() {
                self.set_hover(self.act_at(event));
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _: &NSEvent) {
            self.set_hover(None);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.focus();
            if let Some(act) = self.act_at(event) {
                self.act(act);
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

    unsafe impl NSControlTextEditingDelegate for PodView {
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn does_command(&self, _: &NSControl, _: &NSTextView, command: Sel) -> bool {
            self.command_in_field(command)
        }

        #[unsafe(method(controlTextDidChange:))]
        fn did_change(&self, _: &NSNotification) {
            let text = self.parts().field.stringValue().to_string();
            self.with(|list| list.filter(&text));
            self.update();
            self.show_choice();
        }
    }

    unsafe impl NSTextFieldDelegate for PodView {}
);

impl PodView {
    pub fn new(mtm: MainThreadMarker) -> Retained<PodView> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.setHidden(true);
        // The rows of a long list must not come out of it.
        this.setClipsToBounds(true);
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
            field.setFont(Some(&regular()));
            field.setAccessibilityLabel(Some(ns_string!("Filter the pods")));
            if let Some(cell) = field.cell() {
                cell.setScrollable(true);
                cell.setUsesSingleLineMode(true);
            }
            unsafe { field.setDelegate(Some(ProtocolObject::from_ref(self))) };

            let rows = PodRows::alloc(mtm).set_ivars(Cell::new(None));
            let rows: Retained<PodRows> = unsafe { msg_send![super(rows), init] };
            let page = PodPage::alloc(mtm).set_ivars(());
            let page: Retained<PodPage> =
                unsafe { msg_send![super(page), initWithFrame: rect(0.0, 0.0, 100.0, 100.0)] };
            page.setEditable(false);
            page.setDrawsBackground(false);
            page.setVerticallyResizable(false);
            page.setTextContainerInset(NSSize::new(14.0, 10.0));
            page.setAccessibilityLabel(Some(ns_string!("Config of the pod")));
            // SAFETY: It belongs to the view.
            if let Some(container) = unsafe { page.textContainer() } {
                container.setLineFragmentPadding(0.0);
                // Lines stay whole, the page scrolls sideways instead.
                container.setWidthTracksTextView(false);
                container.setContainerSize(NSSize::new(1.0e6, 1.0e6));
            }
            let scroll = |document: &NSView| {
                let scroll = NSScrollView::new(mtm);
                scroll.setDrawsBackground(false);
                scroll.setHasVerticalScroller(true);
                scroll.setAutohidesScrollers(true);
                scroll.setScrollerStyle(NSScrollerStyle::Overlay);
                scroll.setDocumentView(Some(document));
                self.addSubview(&scroll);
                scroll
            };
            let (list, scroll) = (scroll(&rows), scroll(&page));
            scroll.setHasHorizontalScroller(true);
            self.addSubview(&field);
            Parts {
                field,
                list,
                rows,
                scroll,
                page,
            }
        })
    }

    /// Does something with the list on display, if there is one.
    fn with<T>(&self, f: impl FnOnce(&mut PodList) -> T) -> Option<T> {
        match &mut *self.ivars().display.borrow_mut() {
            Shown::Own => self.ivars().list.borrow_mut().as_mut().map(f),
            Shown::Nothing => None,
            Shown::Example(example) => Some(f(example)),
        }
    }

    /// Looks at the list on display, if there is one.
    pub fn list<T>(&self, f: impl FnOnce(&PodList) -> T) -> Option<T> {
        match &*self.ivars().display.borrow() {
            Shown::Own => self.own(f),
            Shown::Nothing => None,
            Shown::Example(example) => Some(f(example)),
        }
    }

    /// Looks at the list with the pods of the user, whatever is on display.
    fn own<T>(&self, f: impl FnOnce(&PodList) -> T) -> Option<T> {
        self.ivars().list.borrow().as_ref().map(f)
    }

    pub fn is_open(&self) -> bool {
        self.list(|_| ()).is_some()
    }

    /// Whether there is a list with the pods of the user, whatever is on display.
    fn has_own(&self) -> bool {
        self.own(|_| ()).is_some()
    }

    fn is_example(&self) -> bool {
        self.ivars().display.borrow().is_example()
    }

    pub fn show(&self, what: Shown<PodList>) {
        let is_same = what.is_own() && self.ivars().display.borrow().is_own();
        self.ivars().display.replace(what);
        if !is_same {
            self.update();
            self.show_choice();
        }
    }

    fn has_config(&self) -> bool {
        self.list(|list| list.config().is_some()) == Some(true)
    }

    pub fn has_focus(&self) -> bool {
        let first = self.window().and_then(|w| w.firstResponder());
        let view = first.and_then(|f| f.downcast::<NSView>().ok());
        view.is_some_and(|v| v.isDescendantOf(self))
    }

    /// Takes the keyboard, or gives it to the part that needs it now.
    pub fn focus(&self) {
        let Some(window) = self.window().filter(|_| !app().tour().is_open()) else {
            return;
        };
        let Parts { field, page, .. } = self.parts();
        if self.has_config() {
            window.makeFirstResponder(Some(page));
        } else if self.list(PodList::has_rows) != Some(true) {
            window.makeFirstResponder(Some(self));
        } else if field.currentEditor().is_none() {
            // Taking it once more would select everything.
            window.makeFirstResponder(Some(field));
            if let Some(editor) = field.currentEditor() {
                editor.setSelectedRange(NSRange::new(field.stringValue().length(), 0));
            }
        }
    }

    // Questions and answers

    /// A click on the cluster in the status bar.
    pub fn toggle(&self) {
        if self.is_open() {
            self.close();
        } else if let Some(place) = app().place_of_pods() {
            app().close_lines();
            self.open(place);
            self.focus();
        }
    }

    fn open(&self, place: Place) {
        self.ivars().asking_config.take();
        self.ivars().list.replace(Some(PodList::new(place)));
        self.parts().field.setStringValue(ns_string!(""));
        self.ask();
        self.update();
    }

    /// The next command would go somewhere else now, and so does the list.
    pub fn follow(&self, place: Option<Place>) {
        match place {
            _ if !self.has_own() => {}
            Some(place) if self.own(|list| list.place.is_same(&place)) == Some(true) => {}
            Some(place) => self.open(place),
            None => self.close(),
        }
    }

    fn ask(&self) {
        let Some(place) = self.own(|list| list.place.clone()) else {
            return;
        };
        let number = self.ivars().asked.get() + 1;
        self.ivars().asked.set(number);
        let tell = move |answer| on_main(move |app| app.pods().heard(number, answer));
        let asking = Asking::new(Question::Pods, place, shell(), tell);
        self.ivars().asking.replace(Some(asking));
    }

    fn heard(&self, number: u64, answer: Answer) {
        if self.ivars().asked.get() != number || !self.has_own() {
            return;
        }
        let heard = match answer {
            Answer::Pods {
                pods,
                finished,
                is_oc,
            } => {
                self.ivars().is_oc.set(is_oc);
                Ok((pods, finished))
            }
            Answer::Failed(failure) => Err(failure),
            Answer::Config(_) => return,
        };
        if let Some(list) = &mut *self.ivars().list.borrow_mut() {
            list.hear(heard);
        }
        self.update();
        self.refresh_later(number);
    }

    fn refresh_later(&self, number: u64) {
        let Some(Some(pause)) = self.own(PodList::refreshes) else {
            return;
        };
        let soon = dispatch2::DispatchTime::NOW.time(pause.as_nanos() as i64);
        let _ = DispatchQueue::main().after(soon, move || {
            let Some(app) = try_app() else { return };
            let view = app.pods();
            if view.ivars().asked.get() != number || !view.has_own() {
                return;
            }
            let window = view.window();
            let shown = window.map(|w| w.occlusionState());
            // Nobody sees it, so nobody has to answer.
            if shown.is_some_and(|s| s.contains(NSWindowOcclusionState::Visible)) {
                view.ask();
            } else {
                view.refresh_later(number);
            }
        });
    }

    fn show_config(&self) {
        let Some(Some(name)) = self.with(PodList::show_config) else {
            return;
        };
        let place = self.list(|list| list.place.clone()).unwrap_or_default();
        let question = Question::Config(name.clone());
        let tell = move |answer| {
            let text = match answer {
                Answer::Config(text) => Ok(text),
                Answer::Failed(failure) => Err(failure.words().into()),
                Answer::Pods { .. } => return,
            };
            on_main(move |app| {
                let view = app.pods();
                if let Some(list) = &mut *view.ivars().list.borrow_mut() {
                    list.hear_config(&name, text);
                }
                view.update();
            });
        };
        let asking = Asking::new(question, place, shell(), tell);
        self.ivars().asking_config.replace(Some(asking));
    }

    /// Follows the logs of the chosen pod in the terminal, and gets out of the way.
    fn show_logs(&self) {
        let chosen = self.list(|list| {
            let name = list.chosen()?.name.clone();
            Some((name, list.place.clone()))
        });
        let Some(Some((name, place))) = chosen else {
            return;
        };
        let pod = kube::Pod::new(
            &name,
            &place.namespace,
            &place.context,
            self.ivars().is_oc.get(),
        );
        let setting = Some(place.kubeconfig.as_str()).filter(|k| !k.is_empty());
        self.close();
        app().focus_terminal();
        app().run(&pod.logs(None), &pod.logs(setting));
    }

    /// Takes the list away and stops asking.
    pub fn close(&self) {
        if !self.has_own() {
            return;
        }
        let had_focus = self.has_focus();
        let iv = self.ivars();
        iv.asked.set(iv.asked.get() + 1);
        iv.asking.take();
        iv.asking_config.take();
        iv.list.take();
        iv.shown.take();
        self.update();
        if had_focus {
            app().focus_terminal();
        }
    }

    // What the user does

    fn act(&self, act: Act) {
        match act {
            Act::Choose => return,
            Act::Logs => return self.show_logs(),
            Act::Close => return self.close(),
            Act::Config => self.show_config(),
            Act::Copy => self.copy(),
            Act::Back => {
                self.ivars().asking_config.take();
                self.with(PodList::back);
            }
            Act::Retry => {
                // Something may have been installed or set since.
                kubectl::forget_shell();
                self.with(PodList::ask_again);
                self.ask();
            }
        }
        self.update();
        self.focus();
    }

    /// Returns whether it was one for the list and not for the text.
    fn command_in_field(&self, command: Sel) -> bool {
        let page = (self.parts().list.contentSize().height / ROW).max(1.0) as isize;
        if command == sel!(insertNewline:) {
            self.act(Act::Logs);
        } else if command == sel!(cancelOperation:) {
            self.act(Act::Close);
        } else if command == sel!(moveUp:) {
            self.step(-1);
        } else if command == sel!(moveDown:) {
            self.step(1);
        } else if command == sel!(scrollPageUp:) {
            self.step(-page);
        } else if command == sel!(scrollPageDown:) {
            self.step(page);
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

    fn step(&self, by: isize) {
        self.with(|list| list.step(by));
        self.setNeedsDisplay(true);
        self.show_choice();
    }

    /// Scrolls to the chosen row.
    fn show_choice(&self) {
        let rows = &self.parts().rows;
        let at = self.list(PodList::at).unwrap_or_default();
        rows.scrollRectToVisible(rows.place(at));
        rows.setNeedsDisplay(true);
    }

    fn handle_equivalent(&self, event: &NSEvent) -> bool {
        if !mods(event).cmd || !self.has_focus() {
            return false;
        }
        if !self.has_config() {
            let is_return = matches!(event.keyCode(), key::RETURN | key::ENTER);
            if is_return {
                self.act(Act::Config);
            }
            return is_return;
        }
        // With something selected, the menu copies that.
        let is_copy = is_command(event, "c")
            && NSTextInputClient::selectedRange(&**self.parts().page).length == 0;
        if is_copy {
            self.act(Act::Copy);
        }
        is_copy
    }

    /// While the field does not have the keyboard.
    fn handle_key(&self, event: &NSEvent) {
        let (code, m) = (event.keyCode(), mods(event));
        let has_config = self.has_config();
        match code {
            key::TAB if m.ctrl => app().cycle_tab(if m.shift { -1 } else { 1 }),
            key::ESCAPE if has_config => self.act(Act::Back),
            key::ESCAPE => self.close(),
            key::RETURN | key::ENTER if has_config => self.act(Act::Logs),
            key::RETURN | key::ENTER if self.list(PodList::has_failed) == Some(true) => {
                self.act(Act::Retry);
            }
            _ if has_config => {
                let page = (self.parts().scroll.contentSize().height - 2.0 * LINE).max(LINE);
                match code {
                    key::UP => self.scroll_by(-3.0 * LINE),
                    key::DOWN => self.scroll_by(3.0 * LINE),
                    key::PAGE_UP => self.scroll_by(-page),
                    key::PAGE_DOWN => self.scroll_by(page),
                    key::HOME => self.scroll_by(f64::MIN),
                    key::END => self.scroll_by(f64::MAX),
                    _ => {}
                }
            }
            _ if m.cmd || m.ctrl || self.list(PodList::is_asking) != Some(true) => {}
            _ => self.type_ahead(event),
        }
    }

    /// Somebody is faster than the cluster. The text waits in the field, which appears with the
    /// pods.
    fn type_ahead(&self, event: &NSEvent) {
        let field = &self.parts().field;
        let mut text = field.stringValue().to_string();
        if event.keyCode() == key::BACKSPACE {
            text.pop();
        } else if let Some(typed) = event.characters() {
            // The arrows and their like have characters from the private area.
            let is_text = |c: &char| !c.is_control() && !('\u{f700}'..='\u{f8ff}').contains(c);
            text.extend(typed.to_string().chars().filter(is_text));
        }
        field.setStringValue(&NSString::from_str(&text));
        self.with(|list| list.filter(&text));
    }

    fn scroll_by(&self, by: f64) {
        let Parts { scroll, page, .. } = self.parts();
        let clip = scroll.contentView();
        let now = clip.bounds();
        let last = (page.frame().size.height - now.size.height).max(0.0);
        let y = (now.origin.y + by).clamp(0.0, last);
        clip.scrollToPoint(NSPoint::new(now.origin.x, y));
        scroll.reflectScrolledClipView(&clip);
    }

    fn copy(&self) {
        let text = self.list(|list| list.config()?.text.clone()?.ok());
        if let Some(Some(text)) = text {
            set_pasteboard(&text);
        }
    }

    fn act_at(&self, event: &NSEvent) -> Option<Act> {
        let at = self.convertPoint_fromView(event.locationInWindow(), None);
        let areas = self.ivars().areas.borrow();
        let hit = areas.iter().find(|(area, _)| NSPointInRect(at, *area));
        hit.map(|(_, act)| *act)
    }

    fn set_hover(&self, act: Option<Act>) {
        if self.ivars().hover.replace(act) != act {
            self.setNeedsDisplay(true);
        }
    }

    // What it looks like

    /// Something has changed.
    fn update(&self) {
        // What had the keyboard may be about to disappear.
        let had_focus = self.has_focus();
        app().layout();
        app().status_bar().set_open(self.is_open());
        if had_focus && self.is_open() {
            self.focus();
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
            list: around_rows,
            rows,
            scroll,
            page,
        } = self.parts();
        let inner = (width - 2.0 * PADDING.0).max(1.0);
        let theme = app().settings().theme.clone();
        let colors = Colors::new(&theme);
        let (count, found) = self
            .list(|list| (list.rows(), list.found().len()))
            .unwrap_or_default();
        let has_config = self.has_config();
        let has_rows = count > 0 && !has_config;
        // Nobody can type there during the tour.
        field.setHidden(!has_rows || self.is_example());
        around_rows.setHidden(!has_rows);
        scroll.setHidden(!has_config);
        let below = ABOVE_HINTS + HINTS + PADDING.1;
        if has_config {
            let top = PADDING.1 + HEADER + 8.0;
            let height = PAGE.min(most).max(top + below + 2.0 * LINE);
            scroll.setFrame(rect(PADDING.0, top, inner, height - top - below));
            self.fill_page(page, &colors, scroll.contentSize());
            return height;
        }
        if has_rows {
            let top = PADDING.1 + HEADER + BELOW_HEADER + TITLES;
            let room = (count as f64 * ROW).min(most - top - below).max(ROW);
            let old = rows.frame().size;
            let whole = NSSize::new(inner, (found.max(1) as f64 * ROW).max(room));
            if old != whole {
                rows.setFrameSize(whole);
            }
            around_rows.setFrame(rect(PADDING.0, top, inner, room));
            rows.setNeedsDisplay(true);

            field.setTextColor(Some(&colors.text));
            let hint = ui::text(
                "Type to filter",
                &regular(),
                &colors.grey,
                NSTextAlignment::Left,
            );
            field.setPlaceholderAttributedString(Some(&hint));
            let frame = field_frame(width);
            let height = field.intrinsicContentSize().height;
            let y = frame.origin.y + (frame.size.height - height) / 2.0;
            // It keeps two points free on both sides.
            let x = frame.origin.x + 24.0;
            field.setFrame(rect(x, y, frame.size.width - 24.0 - 6.0, height));
            return top + room + below;
        }
        let details = self.list(|list| Some(details(list.details()?, &colors)));
        match details {
            Some(Some(text)) => 12.0 + 24.0 + 4.0 + height_of(&text, inner - 28.0) + 12.0,
            _ => 48.0,
        }
    }

    /// Puts the config in the page, if it is not there already.
    fn fill_page(&self, page: &PodPage, colors: &Colors, room: NSSize) {
        let Some(Some(config)) = self.list(|list| list.config().cloned()) else {
            return;
        };
        let text = match &config.text {
            Some(Ok(text)) | Some(Err(text)) => text.as_str(),
            None => "asking the cluster…",
        };
        let key = format!("{}\n{text}", config.pod.name);
        // SAFETY: Both belong to the view.
        let (storage, manager) = unsafe { (page.textStorage(), page.layoutManager()) };
        let (Some(storage), Some(manager)) = (storage, manager) else {
            return;
        };
        let is_new = self.ivars().shown.replace(key.clone()) != key;
        let theme = Some(app().settings().theme.clone());
        let is_repainted = self.ivars().painted.replace(theme.clone()) != theme;
        if is_new || is_repainted {
            let pieces = match &config.text {
                Some(Ok(text)) => inks(text),
                _ => vec![(text, Ink::Plain)],
            };
            let whole = NSMutableAttributedString::new();
            for (piece, ink) in pieces {
                let tint = match (ink, &config.text) {
                    (_, None) => &colors.light,
                    (_, Some(Err(_))) => &colors.red,
                    (Ink::Key, _) => &colors.blue,
                    (Ink::Text, _) => &colors.green,
                    (Ink::Number, _) => &colors.yellow,
                    (Ink::Plain, _) => &colors.text,
                };
                whole.appendAttributedString(&code(piece, 12.0, tint));
            }
            let selected = page.selectedRanges();
            storage.setAttributedString(&whole);
            // In other colors it is still the same text.
            if is_new {
                page.setSelectedRange(NSRange::new(0, 0));
            } else {
                page.setSelectedRanges(&selected);
            }
        }
        // SAFETY: It belongs to the view.
        if let Some(container) = unsafe { page.textContainer() } {
            manager.ensureLayoutForTextContainer(&container);
            let used = manager.usedRectForTextContainer(&container).size;
            page.setFrameSize(NSSize::new(
                (used.width.ceil() + 28.0).max(room.width),
                (used.height.ceil() + 20.0).max(room.height),
            ));
        }
        if is_new {
            self.scroll_by(f64::MIN);
        }
    }

    fn draw(&self) {
        let theme = app().settings().theme.clone();
        let bounds = self.bounds();
        let (width, height) = (bounds.size.width, bounds.size.height);
        let inner = width - 2.0 * PADDING.0;
        let colors = Colors::new(&theme);
        bar_color(&theme, app().settings().opacity).setFill();
        NSBezierPath::fillRect(bounds);
        color(theme.bg.mix(theme.fg, 0.18), 1.0).setFill();
        NSBezierPath::fillRect(rect(0.0, 0.0, width, 1.0));
        colors.line.setFill();
        NSBezierPath::fillRect(rect(0.0, height - 1.0, width, 1.0));

        let mut areas = Vec::new();
        self.list(|list| {
            if list.config().is_some() {
                self.draw_config(list, &theme, &colors, &mut areas);
            } else {
                self.draw_list(list, &theme, &colors, &mut areas);
            }
            if list.has_rows() || list.config().is_some() {
                let place = rect(PADDING.0, height - PADDING.1 - HINTS, inner, HINTS);
                let is_active = self.has_focus() || app().tour().is_open();
                let end = draw_hints(&list.hints(), place, is_active, &colors, &mut areas);
                let x = PADDING.0 + INSET;
                let area = rect(x, place.origin.y, (end - x - 12.0).max(0.0), HINTS);
                let note = ui::text(&list.footnote(), &regular(), &colors.light, LEFT);
                // Half of it says nothing.
                if list.config().is_none() && note.size().width <= area.size.width {
                    draw_line(&note, area);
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

    /// The header, and what is around the rows.
    fn draw_list(
        &self,
        list: &PodList,
        theme: &Theme,
        colors: &Colors,
        areas: &mut Vec<(NSRect, Act)>,
    ) {
        let width = self.bounds().size.width;
        let inner = width - 2.0 * PADDING.0;
        let has_rows = list.has_rows();
        let (top, header) = match has_rows {
            true => (PADDING.1, HEADER),
            false => (12.0, 24.0),
        };
        let tint = match list.place.is_production {
            true => &colors.red,
            false => &colors.blue,
        };
        if let Some(icon) = ui::symbol("helm", 15.0, tint) {
            let size = icon.size();
            let x = PADDING.0 + (18.0 - size.width) / 2.0;
            let y = top + (header - size.height) / 2.0;
            icon.drawInRect(rect(x, y, size.width, size.height));
        }
        let mut end = PADDING.0 + inner;
        if has_rows && !self.is_example() {
            let frame = field_frame(width);
            end = frame.origin.x - 12.0;
            if list.can_retry() {
                end = self.draw_retry(end, top + 3.0, theme, areas);
            }
            color(theme.bg, 1.0).setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(frame, 6.0, 6.0).fill();
            if let Some(icon) = ui::symbol("magnifyingglass", 11.0, &colors.grey) {
                let size = icon.size();
                let y = frame.origin.y + (frame.size.height - size.height) / 2.0;
                icon.drawInRect(rect(frame.origin.x + 8.0, y, size.width, size.height));
            }
        } else if list.can_retry() {
            end = self.draw_retry(end, top + 1.0, theme, areas);
        }
        let x = PADDING.0 + 28.0;
        let title = ui::text(&list.title(), &title_font(), &colors.text, LEFT);
        let title_width = title.size().width.ceil().min((end - x).max(0.0));
        draw_line(&title, rect(x, top, title_width + 1.0, header));
        let x = x + title_width + 10.0;
        let area = rect(x, top + 1.0, (end - x).max(0.0), header);
        let note = ui::text(&list.note(), &regular(), &colors.light, LEFT);
        draw_line(&breaking(&note, NSLineBreakMode::ByTruncatingTail), area);

        if has_rows {
            let columns = Columns::new(inner);
            let y = PADDING.1 + HEADER + BELOW_HEADER;
            let font = ui::font(11.0, unsafe { NSFontWeightMedium });
            for (column, title) in TITLE.iter().enumerate() {
                let Some(mut area) = columns.cell(column, y, TITLES) else {
                    continue;
                };
                area.origin.x += PADDING.0;
                draw_text(title, &font, &colors.grey, alignment(column), area);
            }
        } else if let Some(text) = list.details() {
            let text = details(text, colors);
            let height = height_of(&text, inner - 28.0);
            let area = rect(PADDING.0 + 28.0, 40.0, inner - 28.0, height);
            text.drawWithRect_options(area, NSStringDrawingOptions::UsesLineFragmentOrigin);
        }
    }

    /// The button to ask once more. Returns where the room left of it ends.
    fn draw_retry(&self, end: f64, y: f64, theme: &Theme, areas: &mut Vec<(NSRect, Act)>) -> f64 {
        let button = Button::new("Try again", 10.0);
        let area = rect(end - button.width, y, button.width, 22.0);
        button.draw(area, self.ivars().hover.get() == Some(Act::Retry), theme);
        areas.push((area, Act::Retry));
        area.origin.x - 12.0
    }

    /// The header, and the paper below the page.
    fn draw_config(
        &self,
        list: &PodList,
        theme: &Theme,
        colors: &Colors,
        areas: &mut Vec<(NSRect, Act)>,
    ) {
        let Some(pod) = list.chosen() else { return };
        let width = self.bounds().size.width;
        let area = rect(PADDING.0, PADDING.1 + 2.0, 26.0, 24.0);
        let is_hot = self.ivars().hover.get() == Some(Act::Back);
        draw_back(area, is_hot, theme);
        areas.push((area, Act::Back));

        let x = PADDING.0 + 36.0;
        let room = (width - PADDING.0 - x).max(0.0);
        let status = ui::text(&pod.status, &regular(), of(pod.health, colors), LEFT);
        let name = name(pod, 13.0, colors);
        let status_width = status.size().width.ceil();
        let name_width = name.size().width.ceil();
        let name_width = name_width.min((room - status_width - 11.0).max(0.0));
        draw_line(&name, rect(x, PADDING.1, name_width + 1.0, HEADER));
        let x = x + name_width + 10.0;
        draw_line(&status, rect(x, PADDING.1, status_width + 1.0, HEADER));

        color(theme.bg, 1.0).setFill();
        let paper = self.parts().scroll.frame();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(paper, 8.0, 8.0).fill();
    }
}

impl PodRows {
    /// Where a row is.
    fn place(&self, row: usize) -> NSRect {
        rect(0.0, row as f64 * ROW, self.bounds().size.width, ROW)
    }

    /// The buttons of the chosen row.
    fn buttons(&self, row: usize) -> [(NSRect, Act, Button); 2] {
        let area = self.place(row);
        let logs = Button::new("Show logs", 9.0);
        let config = Button::new("Show config", 9.0);
        let y = area.origin.y + (ROW - 21.0) / 2.0;
        let x = area.size.width - 4.0 - logs.width;
        let before = x - 6.0 - config.width;
        [
            (rect(before, y, config.width, 21.0), Act::Config, config),
            (rect(x, y, logs.width, 21.0), Act::Logs, logs),
        ]
    }

    /// The row below the mouse.
    fn row(&self, event: &NSEvent) -> Option<usize> {
        let at = self.convertPoint_fromView(event.locationInWindow(), None);
        let row = (at.y / ROW).floor();
        let count = app().pods().list(|list| list.found().len())?;
        (row >= 0.0 && row < count as f64).then_some(row as usize)
    }

    /// The row below the mouse is the chosen one, and a button there lights up.
    fn point(&self, event: &NSEvent) {
        if app().tour().is_open() {
            return;
        }
        let view = app().pods();
        let row = self.row(event);
        let at = self.convertPoint_fromView(event.locationInWindow(), None);
        let button = row.and_then(|row| {
            let buttons = self.buttons(row);
            let hit = buttons.iter().find(|(area, ..)| NSPointInRect(at, *area));
            hit.map(|(_, act, _)| *act)
        });
        let before = view.list(PodList::at);
        if let Some(row) = row {
            view.with(|list| list.choose(row));
        }
        if self.ivars().replace(button) != button || view.list(PodList::at) != before {
            self.setNeedsDisplay(true);
            let cursor = match button {
                Some(_) => NSCursor::pointingHandCursor(),
                None => NSCursor::arrowCursor(),
            };
            cursor.set();
        }
    }

    fn draw(&self, dirty: NSRect) {
        let theme = app().settings().theme.clone();
        let colors = Colors::new(&theme);
        let columns = Columns::new(self.bounds().size.width);
        app().pods().list(|list| {
            let (found, at) = (list.found(), list.at());
            if found.is_empty() {
                let area = rect(INSET, 0.0, self.bounds().size.width - 2.0 * INSET, ROW);
                draw_text(
                    "No pod with that name",
                    &regular(),
                    &colors.light,
                    LEFT,
                    area,
                );
            }
            for (row, pod) in found.into_iter().enumerate() {
                let area = self.place(row);
                if !NSIntersectsRect(area, dirty) {
                    continue;
                }
                if row == at {
                    color(theme.bg.mix(theme.fg, 0.17), 1.0).setFill();
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, 6.0, 6.0).fill();
                }
                self.draw_pod(pod, row, &columns, &colors);
                if row == at {
                    self.draw_buttons(row, &columns, &theme);
                }
            }
        });
    }

    fn draw_pod(&self, pod: &Pod, row: usize, columns: &Columns, colors: &Colors) {
        let y = row as f64 * ROW;
        let tint = of(pod.health, colors);
        if let Some(area) = columns.cell(0, y, ROW) {
            draw_mark(
                pod.health,
                NSPoint::new(area.origin.x, y + (ROW - 10.0) / 2.0),
                tint,
            );
            let x = area.origin.x + 18.0;
            draw_line(
                &name(pod, 12.0, colors),
                rect(x, y, area.size.width - 18.0, ROW),
            );
        }
        let cells = [
            (&pod.status, tint),
            (&pod.ready, &colors.text),
            (&pod.restarts, &colors.text),
            (&pod.age, &colors.light),
        ];
        for (i, (text, tint)) in cells.into_iter().enumerate() {
            if let Some(area) = columns.cell(i + 1, y, ROW) {
                draw_text(text, &regular(), tint, alignment(i + 1), area);
            }
        }
    }

    fn draw_buttons(&self, row: usize, columns: &Columns, theme: &Theme) {
        let buttons = self.buttons(row);
        if !columns.has_buttons {
            // In a small window they are on top of the last columns.
            let x = buttons[0].0.origin.x - 6.0;
            let area = self.place(row);
            let below = rect(x, area.origin.y, area.size.width - x, ROW);
            color(theme.bg.mix(theme.fg, 0.17), 1.0).setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(below, 6.0, 6.0).fill();
        }
        for (area, act, button) in buttons {
            button.draw(area, self.ivars().get() == Some(act), theme);
        }
    }
}

const TITLE: [&str; 5] = ["Pod", "Status", "Ready", "Restarts", "Age"];
const LEFT: NSTextAlignment = NSTextAlignment::Left;

fn alignment(column: usize) -> NSTextAlignment {
    match column {
        0 | 1 => NSTextAlignment::Left,
        _ => NSTextAlignment::Right,
    }
}

/// Where the columns are. Without enough room, the buttons go on top of the others, and then those
/// that matter least disappear.
struct Columns {
    ends: [f64; 5],
    has_buttons: bool,
}

impl Columns {
    fn new(width: f64) -> Columns {
        let has_buttons = width >= 700.0;
        let is_small = width < 460.0;
        // At least so wide, and otherwise this part of everything.
        let wide = |least: f64, part: f64| least.max(width * part);
        let (status, ready) = (wide(130.0, 0.18), wide(54.0, 0.08));
        let (restarts, age) = match is_small {
            true => (0.0, 0.0),
            false => (wide(98.0, 0.1), wide(52.0, 0.07)),
        };
        let buttons = if has_buttons { wide(186.0, 0.22) } else { 0.0 };
        let name = width - status - ready - restarts - age - buttons;
        let mut end = 0.0;
        let ends = [name, status, ready, restarts, age].map(|w| {
            end += w;
            end
        });
        Columns { ends, has_buttons }
    }

    /// The room for the text of a column, if it is there at all.
    fn cell(&self, column: usize, y: f64, height: f64) -> Option<NSRect> {
        let start = column.checked_sub(1).map_or(0.0, |c| self.ends[c]);
        let width = self.ends[column] - start - 2.0 * INSET;
        (width > 0.0).then(|| rect(start + INSET, y, width, height))
    }
}

struct Button {
    title: &'static str,
    width: f64,
}

impl Button {
    /// `side` is the room next to its title.
    fn new(title: &'static str, side: f64) -> Button {
        let text = ui::text(title, &regular(), &NSColor::blackColor(), LEFT);
        Button {
            title,
            width: text.size().width.ceil() + 2.0 * side,
        }
    }

    fn draw(&self, area: NSRect, is_hot: bool, theme: &Theme) {
        let (back, text) = lit(is_hot, theme);
        back.setFill();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, 5.0, 5.0).fill();
        draw_text(self.title, &regular(), &text, NSTextAlignment::Center, area);
    }
}

/// The colors of a button. With the mouse on it, they are the other way round.
fn lit(is_hot: bool, theme: &Theme) -> (Retained<NSColor>, Retained<NSColor>) {
    match is_hot {
        true => (color(theme.fg, 1.0), color(theme.bg, 1.0)),
        false => (color(theme.fg, 0.14), color(theme.fg, 1.0)),
    }
}

fn draw_back(area: NSRect, is_hot: bool, theme: &Theme) {
    let (back, text) = lit(is_hot, theme);
    back.setFill();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, 6.0, 6.0).fill();
    let (x, y) = (area.origin.x + 9.0, area.origin.y + 6.0);
    let path = NSBezierPath::new();
    path.moveToPoint(NSPoint::new(x + 6.5, y + 1.0));
    path.lineToPoint(NSPoint::new(x + 1.5, y + 6.0));
    path.lineToPoint(NSPoint::new(x + 6.5, y + 11.0));
    path.setLineWidth(1.8);
    path.setLineCapStyle(NSLineCapStyle::Round);
    path.setLineJoinStyle(NSLineJoinStyle::Round);
    text.setStroke();
    path.stroke();
}

/// Not only a color, but also a shape: a triangle, a ring or a dot.
fn draw_mark(health: Health, at: NSPoint, tint: &NSColor) {
    let circle = |inset: f64| {
        let size = 10.0 - 2.0 * inset;
        NSBezierPath::bezierPathWithOvalInRect(rect(at.x + inset, at.y + inset, size, size))
    };
    match health {
        Health::Broken => {
            let path = NSBezierPath::new();
            path.moveToPoint(NSPoint::new(at.x + 5.0, at.y));
            path.lineToPoint(NSPoint::new(at.x + 10.0, at.y + 9.5));
            path.lineToPoint(NSPoint::new(at.x, at.y + 9.5));
            path.closePath();
            tint.setFill();
            path.fill();
        }
        Health::Waiting => {
            let path = circle(1.9);
            path.setLineWidth(1.8);
            tint.setStroke();
            path.stroke();
        }
        Health::Good => {
            tint.setFill();
            circle(1.0).fill();
        }
    }
}

fn of(health: Health, colors: &Colors) -> &Retained<NSColor> {
    match health {
        Health::Broken => &colors.red,
        Health::Waiting => &colors.yellow,
        Health::Good => &colors.green,
    }
}

fn regular() -> Retained<NSFont> {
    ui::font(12.0, unsafe { NSFontWeightRegular })
}

fn title_font() -> Retained<NSFont> {
    ui::font(15.0, unsafe { NSFontWeightSemibold })
}

fn code(text: &str, size: f64, tint: &NSColor) -> Retained<NSAttributedString> {
    let font = NSFont::monospacedSystemFontOfSize_weight(size, unsafe { NSFontWeightRegular });
    ui::text(text, &font, tint, LEFT)
}

/// The part of the name somebody has chosen stands out.
fn name(pod: &Pod, size: f64, colors: &Colors) -> Retained<NSAttributedString> {
    let (chosen, rest) = pod.parts();
    let whole = NSMutableAttributedString::new();
    whole.appendAttributedString(&code(chosen, size, &colors.text));
    whole.appendAttributedString(&code(rest, size, &colors.grey));
    Retained::into_super(whole)
}

/// The words of kubectl. They can take several lines.
fn details(text: &str, colors: &Colors) -> Retained<NSAttributedString> {
    let text = code(text, 12.0, &colors.light);
    breaking(&text, NSLineBreakMode::ByWordWrapping)
}

/// Says what happens to a text without enough room.
fn breaking(text: &NSAttributedString, mode: NSLineBreakMode) -> Retained<NSAttributedString> {
    let whole = NSMutableAttributedString::new();
    whole.appendAttributedString(text);
    let style = NSMutableParagraphStyle::new();
    style.setLineBreakMode(mode);
    let all = NSRange::new(0, whole.length());
    // SAFETY: The attribute gets a value of the type it is documented with.
    unsafe { whole.addAttribute_value_range(NSParagraphStyleAttributeName, &style, all) };
    Retained::into_super(whole)
}

/// Draws one line, vertically centered.
fn draw_line(text: &NSAttributedString, area: NSRect) {
    let height = text.size().height;
    let y = area.origin.y + (area.size.height - height) / 2.0;
    text.drawInRect(rect(area.origin.x, y, area.size.width, height));
}

fn field_frame(width: f64) -> NSRect {
    let wide = FIELD.min(width * 0.35);
    rect(width - PADDING.0 - wide, PADDING.1 + 2.0, wide, 24.0)
}

fn shell() -> PathBuf {
    login_shell().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_width_has_room_for_names_and_states() {
        let there = |width| {
            let columns = Columns::new(width);
            let count = (0..5)
                .filter(|c| columns.cell(*c, 0.0, ROW).is_some())
                .count();
            (count, columns.has_buttons)
        };
        assert_eq!(there(932.0), (5, true));
        assert_eq!(there(1800.0), (5, true));
        assert_eq!(there(600.0), (5, false));
        // The smallest window there is.
        assert_eq!(there(332.0), (3, false));
        for width in 332..2000 {
            let columns = Columns::new(width as f64);
            let name = columns.cell(0, 0.0, ROW).unwrap().size.width;
            assert!(name >= 100.0, "{name} at {width}");
            let last = columns.ends[4];
            assert!(last <= width as f64 + 0.01, "{last} at {width}");
        }
    }
}
