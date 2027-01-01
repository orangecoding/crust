//! The tour as it looks: everything is dimmed but the part it is about, and a card above that part
//! says what it is for. It covers the whole window and takes the mouse and the keyboard, because
//! what can be seen through the hole are only examples. See `tour` for where it goes.

use std::cell::{Cell, OnceCell, RefCell};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::app::app;
use crate::askpage::Colors;
use crate::home;
use crate::input::key;
use crate::limits::Light;
use crate::settings::Recorder;
use crate::statusbar::Example;
use crate::theme::{Rgb, Theme};
use crate::tour::{self, Act, Setup, Shown, Spot, Stop};
use crate::ui::{self, color, height_of, is_command, mods, rect};

/// Width of a card.
const CARD: f64 = 420.0;
/// The notch, from the edge of the card to its tip.
const NOTCH: f64 = 9.0;
/// With less than this the cards would cover what they are about.
const ROOM: NSSize = NSSize::new(760.0, 520.0);
/// How long the ring answers to a key.
const NUDGE: f64 = 0.4;
/// Whoever takes longer to sign in has something else in mind by now.
const PATIENCE: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
pub struct Ivars {
    /// Nothing while there is no tour.
    stop: Cell<Option<Stop>>,
    /// The settings are open, and the card would only be in the way.
    is_aside: Cell<bool>,
    /// The user went away to sign in, and wants to go on after that.
    left: Cell<Option<Instant>>,
    card: RefCell<Card>,
    /// Where everything was at the last stop, where it goes, and since when.
    from: Cell<Scene>,
    to: Cell<Scene>,
    began: Cell<Option<Instant>>,
    nudged: Cell<Option<Instant>>,
    timer: RefCell<Option<Retained<NSTimer>>>,
    hover: Cell<Option<Act>>,
    recorder: OnceCell<Retained<Recorder>>,
    /// Whether the keyboard was in the line that asks, in that for the home or in the list of pods.
    returns_to: Cell<[bool; 3]>,
    /// The frame of the window before it had to grow, and after that.
    grown: Cell<Option<(NSRect, NSRect)>>,
}

/// The bright part, without a size if there is none, and the lower left corner of the card with the
/// middle of its notch.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Scene {
    hole: NSRect,
    /// Of the corners of the hole.
    radius: f64,
    corner: NSPoint,
    notch: Option<f64>,
}

/// What a card consists of. Places are counted from its upper left corner.
#[derive(Default)]
struct Card {
    height: f64,
    parts: Vec<Part>,
    /// For VoiceOver.
    words: Vec<String>,
}

struct Part {
    area: NSRect,
    piece: Piece,
}

enum Piece {
    Text(Retained<NSAttributedString>),
    /// Below the part about how to set it up.
    Paper,
    Key(Retained<NSAttributedString>),
    Light(Light),
    /// All three of them.
    Chevrons,
    /// The one of a stop. It has the color of the stop once that was reached.
    Chevron(Stop, usize),
    Button(&'static str, Style, Act),
    Recorder,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Main,
    Soft,
    Quiet,
}

define_class!(
    // SAFETY: NSView has no special requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "CrustTour"]
    pub struct TourView;

    unsafe impl NSObjectProtocol for TourView {}

    impl TourView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        /// The one below would do that for the title bar, clicks on the tabs included.
        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool {
            false
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            self.draw();
        }

        /// Everything else has its new place already, because this view comes last.
        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.follow();
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            ui::track(self);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let act = self.act_at(event);
            if self.ivars().hover.replace(act) != act {
                self.setNeedsDisplay(true);
            }
            // What is below has a cursor of its own.
            match act {
                Some(_) => NSCursor::pointingHandCursor(),
                None => NSCursor::arrowCursor(),
            }
            .set();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _: &NSEvent) {
            self.ivars().hover.take();
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            self.addCursorRect_cursor(self.bounds(), &NSCursor::arrowCursor());
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if let Some(act) = self.act_at(event) {
                self.act(act);
            } else if let Some(window) = self.window() {
                window.performWindowDragWithEvent(event);
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            self.handle_key(event);
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            // The field for the hotkey gets them from there.
            self.handle_equivalent(event)
                || unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }
    }
);

impl TourView {
    pub fn new(mtm: MainThreadMarker) -> Retained<TourView> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.setHidden(true);
        this.setAccessibilityElement(true);
        this.setAccessibilityRole(Some(unsafe { NSAccessibilityGroupRole }));
        this
    }

    pub fn stop(&self) -> Option<Stop> {
        self.ivars().stop.get()
    }

    pub fn is_open(&self) -> bool {
        self.stop().is_some()
    }

    /// Two of the stops are about the status bar, even for those who have switched it off.
    pub fn needs_status_bar(&self) -> bool {
        matches!(self.stop(), Some(Stop::Pods | Stop::Git))
    }

    // Beginning and end

    pub fn begin(&self, stop: Stop) {
        self.ivars().left.take();
        self.ivars().is_aside.set(false);
        if !self.is_open() {
            let app = app();
            app.search_line().close();
            self.ivars().returns_to.set([
                app.ask_line().has_focus(),
                app.home_line().has_focus(),
                app.pods().has_focus(),
            ]);
            self.make_room();
        }
        self.setHidden(false);
        self.go(stop);
        self.renew_cursors();
    }

    /// Leaves everything as it was before.
    pub fn end(&self) {
        let iv = self.ivars();
        iv.left.take();
        if iv.stop.take().is_none() {
            return;
        }
        self.setHidden(true);
        self.show_example(None);
        for time in [&iv.began, &iv.nudged] {
            time.take();
        }
        self.stop_timer();
        iv.hover.take();
        if let Some(recorder) = iv.recorder.get() {
            recorder.setHidden(true);
        }
        iv.card.take();
        self.give_room_back();
        let app = app();
        app.focus_terminal();
        // Whoever was typing in one of these goes on there, if it is still open.
        let [ask, home, pods] = iv.returns_to.take();
        if ask && app.ask_line().phase().is_some() {
            app.ask_line().focus();
        } else if home && app.home_line().is_open() {
            app.home_line().focus();
        } else if pods && app.pods().is_open() {
            app.pods().focus();
        }
        self.renew_cursors();
    }

    /// Makes way for signing in, and goes on when that is done.
    pub fn leave_to_sign_in(&self) {
        self.end();
        self.ivars().left.set(Some(Instant::now()));
    }

    /// Whether somebody has left to sign in and may still come back.
    pub fn waits(&self) -> bool {
        let left = self.ivars().left.get();
        left.is_some_and(|left| left.elapsed() < PATIENCE)
    }

    /// The settings have opened in front of it.
    pub fn step_aside(&self) {
        if self.is_open() {
            self.ivars().is_aside.set(true);
            self.setNeedsDisplay(true);
            self.place_recorder();
        }
    }

    /// The window has lost the keyboard. The field for the hotkey would keep waiting, and the current
    /// one would stay switched off.
    pub fn stop_recording(&self) {
        if let Some(recorder) = self.ivars().recorder.get() {
            recorder.set_recording(false);
        }
    }

    /// The window has the keyboard again.
    pub fn come_back(&self) {
        if self.ivars().is_aside.replace(false) {
            self.setNeedsDisplay(true);
            self.place_recorder();
            // The field for the hotkey was hidden and has lost it.
            self.focus();
        }
    }

    /// The cards need some room. A window that has less gets more until the end of the tour.
    fn make_room(&self) {
        let Some(window) = self.window() else { return };
        if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
            return;
        }
        let (old, size) = (window.frame(), self.bounds().size);
        let more = NSSize::new(
            (ROOM.width - size.width).max(0.0),
            (ROOM.height - size.height).max(0.0),
        );
        window.setContentMinSize(ROOM);
        if more == NSSize::ZERO {
            return;
        }
        // Down and to the right, unless the screen ends there.
        let mut new = rect(
            old.origin.x,
            old.origin.y - more.height,
            old.size.width + more.width,
            old.size.height + more.height,
        );
        if let Some(screen) = window.screen() {
            let all = screen.visibleFrame();
            let right = all.origin.x + all.size.width - new.size.width;
            new.origin.x = new.origin.x.min(right).max(all.origin.x);
            new.origin.y = new.origin.y.max(all.origin.y);
        }
        window.setFrame_display(new, true);
        self.ivars().grown.set(Some((old, window.frame())));
    }

    fn give_room_back(&self) {
        let Some(window) = self.window() else { return };
        window.setContentMinSize(crate::app::SMALLEST);
        // It fills the screen now and gets its size from before back later, see `left_full_screen`.
        if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
            return;
        }
        let Some((old, grown)) = self.ivars().grown.take() else {
            return;
        };
        // Not if the user has found a better size for it in the meantime.
        let now = window.frame();
        if now.size != grown.size {
            return;
        }
        // Wherever it is by now, its upper left corner stays there.
        let has_moved = now.origin != grown.origin;
        let top = now.origin.y + now.size.height;
        let moved = NSPoint::new(now.origin.x, top - old.size.height);
        let origin = if has_moved { moved } else { old.origin };
        window.setFrame_display(NSRect::new(origin, old.size), true);
    }

    /// The window is one among others again, and what had to wait for that can be done.
    pub fn left_full_screen(&self) {
        match self.is_open() {
            true => self.make_room(),
            false => self.give_room_back(),
        }
    }

    fn renew_cursors(&self) {
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self);
            window.invalidateCursorRectsForView(app().view());
        }
    }

    // What the user does

    fn act(&self, act: Act) {
        let Some(stop) = self.stop() else { return };
        match act {
            Act::Next => {
                if let Some(next) = stop.next() {
                    self.go(next);
                }
            }
            Act::Back => {
                if let Some(before) = stop.before() {
                    self.go(before);
                }
            }
            Act::Go(stop) => self.go(stop),
            Act::End => self.end(),
            Act::Settings(page) => app().open_settings(Some(page)),
            Act::SignIn => app().sign_in(),
        }
    }

    pub fn handle_key(&self, event: &NSEvent) {
        let (Some(stop), Some(window)) = (self.stop(), self.window()) else {
            return;
        };
        // The field for the hotkey in the settings sends its keys here as well. And whoever holds
        // Return would be through all of it at once.
        if !window.isKeyWindow() || event.isARepeat() {
            return;
        }
        if stop == Stop::Last && event.keyCode() == key::TAB {
            self.recorder().begin();
        } else if let Some(act) = tour::act_for(stop, event.keyCode(), mods(event)) {
            self.act(act);
        }
    }

    /// A card says which keys to press, so somebody will. They must not do anything else here.
    fn handle_equivalent(&self, event: &NSEvent) -> bool {
        let wanted = match self.stop() {
            Some(Stop::Ask) => "k",
            Some(Stop::Home) => "h",
            _ => return false,
        };
        let is_it = is_command(event, wanted);
        if is_it && !is_calm() {
            self.ivars().nudged.set(Some(Instant::now()));
            self.start_timer();
        }
        is_it
    }

    fn act_at(&self, event: &NSEvent) -> Option<Act> {
        let at = self.convertPoint_fromView(event.locationInWindow(), None);
        let mut buttons = self.buttons().into_iter();
        let hit = buttons.find(|(area, _)| NSPointInRect(at, *area));
        hit.map(|(_, act)| act)
    }

    /// What there is to click on, and where it is right now.
    pub fn buttons(&self) -> Vec<(NSRect, Act)> {
        if self.ivars().is_aside.get() {
            return Vec::new();
        }
        let corner = self.corner();
        let card = self.ivars().card.borrow();
        let place = |part: &Part| Some((NSOffsetRect(part.area, corner.x, corner.y), part.act()?));
        card.parts.iter().filter_map(place).collect()
    }

    // The stops

    fn go(&self, stop: Stop) {
        let iv = self.ivars();
        let before = iv.stop.replace(Some(stop));
        let was = self.scene(self.way());
        // On these cards the user wants to know how things are now.
        match stop {
            Stop::Ask => app().check_assistant(),
            Stop::Home if app().home_state().is_worth_another_try() => app().check_home(),
            _ => {}
        }
        iv.hover.take();
        // Before anything disappears: a field that loses the keyboard still takes what was not
        // finished there, an accent for example.
        self.focus();
        self.show_example(Some(stop));
        self.refresh();
        // A card in the middle has not come from anywhere, but the bright part grows out of it.
        let to = iv.to.get();
        let is_new = before.is_some_and(|before| before != stop);
        iv.began.take();
        if is_new && !is_calm() {
            let stays = was.notch.is_none() || to.notch.is_none();
            iv.from.set(Scene {
                hole: was.hole,
                radius: was.radius,
                corner: if stays { to.corner } else { was.corner },
                notch: if stays { to.notch } else { was.notch },
            });
            iv.began.set(Some(Instant::now()));
            self.start_timer();
        }
    }

    pub fn focus(&self) {
        if let Some(window) = self.window().filter(|_| self.is_open()) {
            window.makeFirstResponder(Some(self));
        }
    }

    /// Puts the example of a stop where the real thing would be, and nothing else next to it.
    fn show_example(&self, stop: Option<Stop>) {
        let app = app();
        let at = |s| stop == Some(s);
        let assistant = app.settings().assistant.unwrap_or_default();
        app.status_bar().show_example(Example {
            kube: at(Stop::Pods).then(tour::cluster),
            git: at(Stop::Git).then(tour::branch),
        });
        app.ask_line().show(match stop {
            None => Shown::Own,
            Some(Stop::Ask) => Shown::Example(tour::talk(assistant)),
            Some(_) => Shown::Nothing,
        });
        app.home_line().show(match stop {
            None => Shown::Own,
            Some(Stop::Home) => Shown::Example(tour::chat()),
            Some(_) => Shown::Nothing,
        });
        app.pods().show(match stop {
            None => Shown::Own,
            Some(Stop::Pods) => Shown::Example(tour::pod_list()),
            Some(_) => Shown::Nothing,
        });
        // The status bar may come and go.
        app.layout();
        app.status_bar().displayIfNeeded();
    }

    /// Something in the settings has changed, and a card may be about that.
    pub fn refresh(&self) {
        let Some(stop) = self.stop() else { return };
        let card = card(stop);
        // Whoever cannot see the buttons needs to know the keys.
        let words = card.words.join(" ") + " Return: go on. Escape: end the tour.";
        self.setAccessibilityLabel(Some(&NSString::from_str(&words)));
        self.ivars().card.replace(card);
        self.follow();
    }

    /// Something has moved, and the hole and the card go with it.
    pub fn follow(&self) {
        let Some(stop) = self.stop() else { return };
        let size = NSSize::new(CARD, self.ivars().card.borrow().height);
        let about = self.about(stop);
        let Spot { area, notch } = tour::spot(about, size, self.bounds().size);
        let middle = NSPoint::new(
            area.origin.x + size.width / 2.0,
            area.origin.y + size.height / 2.0,
        );
        // In the corners of the window, the ring would otherwise be cut off.
        let bottom = self.bounds().size.height - 4.0;
        let is_in_corner = stop != Stop::Git
            && about.is_some_and(|hole| hole.origin.y + hole.size.height > bottom);
        let scene = Scene {
            radius: if is_in_corner { 13.0 } else { 8.0 },
            hole: about.unwrap_or(NSRect::new(middle, NSSize::ZERO)),
            corner: NSPoint::new(area.origin.x, area.origin.y + size.height),
            notch,
        };
        self.ivars().to.set(scene);
        self.place_recorder();
        self.setNeedsDisplay(true);
    }

    /// The part of the window a stop is about.
    fn about(&self, stop: Stop) -> Option<NSRect> {
        let app = app();
        let of = |view: &NSView| self.convertRect_fromView(view.bounds(), Some(view));
        let bar = app.status_bar();
        let whole = match stop {
            Stop::Welcome | Stop::Last => return None,
            Stop::Ask => of(app.ask_line()),
            Stop::Home => of(app.home_line()),
            // The way there is in the status bar, right below.
            Stop::Pods => NSUnionRect(of(app.pods()), of(bar)),
            Stop::Git if bar.git_area().size.width > 0.0 => {
                self.convertRect_fromView(bar.git_area(), Some(bar))
            }
            Stop::Git => of(bar),
        };
        let side = if stop == Stop::Git { 0.0 } else { 3.0 };
        Some(NSInsetRect(whole, side, 2.5))
    }

    fn recorder(&self) -> &Recorder {
        self.ivars().recorder.get_or_init(|| {
            let recorder = Recorder::new(self.mtm(), true);
            self.addSubview(&recorder);
            recorder
        })
    }

    fn place_recorder(&self) {
        let iv = self.ivars();
        let card = iv.card.borrow();
        let part = card
            .parts
            .iter()
            .find(|part| matches!(part.piece, Piece::Recorder));
        match part.filter(|_| !iv.is_aside.get()) {
            Some(part) => {
                let corner = iv.to.get().corner;
                let top = corner.y - card.height;
                let recorder = self.recorder();
                let key = app().settings().hotkey.as_ref().map(|k| k.label.clone());
                recorder.show_key(key);
                recorder.setFrame(NSOffsetRect(part.area, corner.x, top));
                recorder.setHidden(false);
            }
            None => {
                if let Some(recorder) = iv.recorder.get() {
                    recorder.setHidden(true);
                }
            }
        }
    }

    // Movement

    /// How much of the way from the last stop is done.
    fn way(&self) -> f64 {
        let began = self.ivars().began.get();
        began.map_or(1.0, |t| (t.elapsed().as_secs_f64() / tour::WAY).min(1.0))
    }

    fn scene(&self, way: f64) -> Scene {
        let (from, to) = (self.ivars().from.get(), self.ivars().to.get());
        if way >= 1.0 {
            return to;
        }
        let way = tour::ease(way);
        let mix = |a: f64, b: f64| a + (b - a) * way;
        Scene {
            hole: tour::between(from.hole, to.hole, way),
            radius: mix(from.radius, to.radius),
            corner: NSPoint::new(
                mix(from.corner.x, to.corner.x),
                mix(from.corner.y, to.corner.y),
            ),
            notch: from.notch.zip(to.notch).map(|(a, b)| mix(a, b)),
        }
    }

    /// The upper left corner of the card right now.
    fn corner(&self) -> NSPoint {
        let corner = self.scene(self.way()).corner;
        NSPoint::new(corner.x, corner.y - self.ivars().card.borrow().height)
    }

    fn start_timer(&self) {
        let mut timer = self.ivars().timer.borrow_mut();
        if timer.is_none() {
            let tick = RcBlock::new(|_: NonNull<NSTimer>| app().tour().tick());
            let new = unsafe {
                NSTimer::scheduledTimerWithTimeInterval_repeats_block(1.0 / 60.0, true, &tick)
            };
            timer.replace(new);
        }
    }

    fn stop_timer(&self) {
        if let Some(timer) = self.ivars().timer.take() {
            timer.invalidate();
        }
    }

    fn tick(&self) {
        let iv = self.ivars();
        if self.way() >= 1.0 {
            iv.began.take();
        }
        let is_over = |t: Instant| t.elapsed().as_secs_f64() >= NUDGE;
        if iv.nudged.get().is_some_and(is_over) {
            iv.nudged.take();
        }
        if iv.began.get().is_none() && iv.nudged.get().is_none() {
            self.stop_timer();
        }
        self.setNeedsDisplay(true);
    }

    // What it looks like

    fn draw(&self) {
        let Some(stop) = self.stop() else { return };
        let iv = self.ivars();
        let theme = app().settings().theme.clone();
        let colors = Colors::new(&theme);
        let way = self.way();
        let Scene {
            hole,
            radius,
            corner,
            notch,
        } = self.scene(way);
        let has_hole = hole.size.width > 1.0;

        let dim = NSBezierPath::bezierPathWithRect(self.bounds());
        if has_hole {
            let r = (hole.size.height / 2.0).min(radius);
            dim.appendBezierPathWithRoundedRect_xRadius_yRadius(hole, r, r);
            dim.setWindingRule(NSWindingRule::EvenOdd);
        }
        color(theme.bg.mix(Rgb(0, 0, 0), 0.55), 0.7).setFill();
        dim.fill();
        if has_hole {
            let nudge = iv.nudged.get().map_or(0.0, |t| {
                let part = (t.elapsed().as_secs_f64() / NUDGE).min(1.0);
                (part * std::f64::consts::PI).sin()
            });
            draw_ring(hole, radius, 2.0 + 3.0 * nudge, &colors.blue);
        }
        if stop == Stop::Pods && way >= 1.0 {
            // This is where to click.
            let bar = app().status_bar();
            let area = self.convertRect_fromView(bar.kube_area(), Some(bar));
            if area.size.width > 0.0 {
                let area = rect(area.origin.x, area.origin.y + 3.0, area.size.width, 20.0);
                draw_ring(area, 5.0, 2.0, &colors.blue);
            }
        }
        if iv.is_aside.get() {
            return;
        }
        if matches!(stop, Stop::Ask | Stop::Home | Stop::Pods) && way >= 1.0 {
            draw_tag(hole, &theme, &colors);
        }

        let card = iv.card.borrow();
        let area = rect(corner.x, corner.y - card.height, CARD, card.height);
        draw_back(area, notch, &theme);
        let step = Stop::SIGHTS.iter().position(|s| *s == stop);
        for part in &card.parts {
            let area = NSOffsetRect(part.area, area.origin.x, area.origin.y);
            let is_hot = part.act().is_some() && part.act() == iv.hover.get();
            part.draw(area, is_hot, step, &theme, &colors);
        }
    }
}

/// Whether nothing is to move.
fn is_calm() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

/// Around an area, outside of it.
fn draw_ring(area: NSRect, radius: f64, width: f64, tint: &NSColor) {
    let half = -width / 2.0;
    let r = (area.size.height / 2.0).min(radius) - half;
    let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        NSInsetRect(area, half, half),
        r,
        r,
    );
    path.setLineWidth(width);
    tint.setStroke();
    path.stroke();
}

/// Nobody should take the example for the real thing.
fn draw_tag(hole: NSRect, theme: &Theme, colors: &Colors) {
    let font = ui::font(11.0, unsafe { NSFontWeightSemibold });
    let dark = color(theme.bg, 1.0);
    let text = ui::text("Example", &font, &dark, NSTextAlignment::Center);
    let width = text.size().width.ceil() + 14.0;
    let right = hole.origin.x + hole.size.width - 13.0;
    let area = rect(right - width, hole.origin.y + 9.0, width, 18.0);
    colors.blue.setFill();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, 4.0, 4.0).fill();
    ui::draw_text("Example", &font, &dark, NSTextAlignment::Center, area);
}

/// The card itself with its notch.
fn draw_back(area: NSRect, notch: Option<f64>, theme: &Theme) {
    const RADIUS: f64 = 12.0;
    let (left, top) = (area.origin.x, area.origin.y);
    let (right, bottom) = (left + area.size.width, top + area.size.height);
    let at = NSPoint::new;
    let path = NSBezierPath::new();
    path.moveToPoint(at(left + RADIUS, top));
    let corners = [
        (at(right, top), at(right, bottom)),
        (at(right, bottom), at(left, bottom)),
        (at(left, bottom), at(left, top)),
        (at(left, top), at(right, top)),
    ];
    for (i, (corner, next)) in corners.into_iter().enumerate() {
        path.appendBezierPathWithArcFromPoint_toPoint_radius(corner, next, RADIUS);
        if let Some(x) = notch.filter(|_| i == 1) {
            path.lineToPoint(at(x + NOTCH, bottom));
            path.lineToPoint(at(x, bottom + NOTCH));
            path.lineToPoint(at(x - NOTCH, bottom));
        }
    }
    path.closePath();

    NSGraphicsContext::saveGraphicsState_class();
    let shadow = NSShadow::new();
    shadow.setShadowColor(Some(&color(Rgb(0, 0, 0), 0.45)));
    shadow.setShadowBlurRadius(36.0);
    shadow.setShadowOffset(NSSize::new(0.0, -14.0));
    shadow.set();
    color(theme.bg.mix(theme.fg, 0.127), 1.0).setFill();
    path.fill();
    NSGraphicsContext::restoreGraphicsState_class();
    color(theme.bg.mix(theme.fg, 0.29), 1.0).setStroke();
    path.setLineWidth(1.0);
    path.stroke();
}

impl Part {
    fn act(&self) -> Option<Act> {
        match self.piece {
            Piece::Button(_, _, act) => Some(act),
            Piece::Chevron(stop, _) => Some(Act::Go(stop)),
            _ => None,
        }
    }

    /// `step` is the number of the stop the tour is at.
    fn draw(
        &self,
        area: NSRect,
        is_hot: bool,
        step: Option<usize>,
        theme: &Theme,
        colors: &Colors,
    ) {
        let fill = |radius: f64, tint: &NSColor| {
            tint.setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, radius, radius).fill();
        };
        let tones = [&colors.red, &colors.yellow, &colors.green, &colors.blue];
        match &self.piece {
            Piece::Text(text) => {
                text.drawWithRect_options(area, NSStringDrawingOptions::UsesLineFragmentOrigin);
            }
            Piece::Paper => fill(8.0, &color(theme.bg.mix(theme.fg, 0.058), 1.0)),
            Piece::Key(text) => {
                fill(5.0, &colors.key);
                let size = text.size();
                text.drawAtPoint(NSPoint::new(
                    area.origin.x + (area.size.width - size.width) / 2.0,
                    area.origin.y + (area.size.height - size.height) / 2.0,
                ));
            }
            Piece::Light(light) => {
                let dot = NSBezierPath::bezierPathWithOvalInRect(NSInsetRect(area, 0.7, 0.7));
                let tint = match light {
                    Light::Off => &colors.light,
                    Light::Good => &color(theme.ansi[2], 1.0),
                    Light::Almost => &colors.yellow,
                    Light::Bad => &colors.red,
                };
                tint.setStroke();
                dot.setLineWidth(1.4);
                dot.stroke();
                if *light != Light::Off {
                    tint.setFill();
                    dot.fill();
                }
            }
            Piece::Chevrons => ui::draw_chevrons(area, [tones[0], tones[1], tones[2]]),
            Piece::Chevron(_, i) => {
                let is_reached = step.is_some_and(|step| *i <= step);
                let grey = color(theme.bg.mix(theme.fg, 0.38), 1.0);
                let tint = match (is_reached, is_hot) {
                    (true, _) => tones[*i],
                    (_, true) => &colors.light,
                    _ => &grey,
                };
                let at = NSPoint::new(area.origin.x + 6.0, area.origin.y + area.size.height / 2.0);
                ui::draw_chevron(at, 0.85, tint);
            }
            Piece::Button(title, style, _) => {
                let fg = |alpha| color(theme.fg, alpha);
                let (back, ink) = match (style, is_hot) {
                    (Style::Main, false) => (fg(0.94), color(theme.bg, 1.0)),
                    (Style::Main, true) => (fg(1.0), color(theme.bg, 1.0)),
                    (Style::Soft, false) => (fg(0.14), fg(1.0)),
                    (Style::Soft, true) => (fg(0.24), fg(1.0)),
                    (Style::Quiet, false) => (fg(0.0), colors.light.clone()),
                    (Style::Quiet, true) => (fg(0.08), fg(1.0)),
                };
                fill(6.0, &back);
                let font = button_font(*style, area.size.height);
                ui::draw_text(title, &font, &ink, NSTextAlignment::Center, area);
            }
            Piece::Recorder => {}
        }
    }
}

fn button_font(style: Style, height: f64) -> Retained<NSFont> {
    let (regular, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightSemibold) };
    let weight = if style == Style::Main {
        semibold
    } else {
        regular
    };
    ui::font(if height >= 30.0 { 13.0 } else { 12.0 }, weight)
}

// The cards

/// Puts a card together from top to bottom.
struct Builder {
    card: Card,
    colors: Colors,
    /// Where the next piece begins, and the room on both sides.
    y: f64,
    side: f64,
}

impl Builder {
    fn new(side: f64, top: f64) -> Builder {
        Builder {
            card: Card::default(),
            colors: Colors::new(&app().settings().theme),
            y: top,
            side,
        }
    }

    fn inner(&self) -> f64 {
        CARD - 2.0 * self.side
    }

    fn add(&mut self, area: NSRect, piece: Piece) {
        self.card.parts.push(Part { area, piece });
    }

    /// Text of several lines and colors. Returns its height.
    fn text(&mut self, x: f64, y: f64, width: f64, text: Retained<NSAttributedString>) -> f64 {
        let height = height_of(&text, width);
        self.card.words.push(text.string().to_string());
        self.add(rect(x, y, width, height), Piece::Text(text));
        height
    }

    fn title(&mut self, title: &str, size: f64) {
        let font = NSFont::boldSystemFontOfSize(size);
        let text = lines(&[(title, &font, &self.colors.text)], 0.0);
        self.y += self.text(self.side, self.y, self.inner(), text);
    }

    /// The part below the title.
    fn body(&mut self, words: &str, size: f64) {
        let font = NSFont::systemFontOfSize(size);
        let text = lines(&[(words, &font, &self.colors.light)], 3.0);
        self.add_body(text);
    }

    fn add_body(&mut self, text: Retained<NSAttributedString>) {
        self.y += 6.0;
        self.y += self.text(self.side, self.y, self.inner(), text);
    }

    /// Small and at the right.
    fn aside(&mut self, words: &str, y: f64, height: f64) {
        let font = ui::font(12.0, unsafe { NSFontWeightRegular });
        let text = ui::text(words, &font, &self.colors.light, NSTextAlignment::Right);
        let size = text.size();
        let width = size.width.ceil() + 1.0;
        let place = rect(
            CARD - self.side - width,
            y + (height - size.height) / 2.0,
            width,
            size.height,
        );
        self.card.words.push(words.into());
        self.add(place, Piece::Text(text));
    }

    /// The keys that belong to a card, next to its title.
    fn key(&mut self, name: &str) {
        let font = ui::font(14.0, unsafe { NSFontWeightSemibold });
        let text = ui::text(name, &font, &self.colors.text, NSTextAlignment::Left);
        let width = text.size().width.ceil() + 18.0;
        let area = rect(CARD - self.side - width, self.y - 1.0, width, 24.0);
        self.card.words.push(name.into());
        self.add(area, Piece::Key(text));
    }

    /// A button that begins or ends at `x`. Returns its width.
    fn button(
        &mut self,
        title: &'static str,
        style: Style,
        act: Act,
        (x, is_end): (f64, bool),
        (y, height): (f64, f64),
        side: f64,
    ) -> f64 {
        let font = button_font(style, height);
        let text = ui::text(title, &font, &self.colors.text, NSTextAlignment::Left);
        let width = text.size().width.ceil() + 2.0 * side;
        let x = if is_end { x - width } else { x };
        self.add(rect(x, y, width, height), Piece::Button(title, style, act));
        width
    }

    /// The box with what there is to set up.
    fn paper(&mut self, fill: impl FnOnce(&mut Builder, f64, f64)) {
        const PADDING: (f64, f64) = (12.0, 10.0);
        self.y += 12.0;
        let (top, at) = (self.y, self.card.parts.len());
        self.y += PADDING.1;
        fill(self, self.side + PADDING.0, self.inner() - 2.0 * PADDING.0);
        self.y += PADDING.1;
        let area = rect(self.side, top, self.inner(), self.y - top);
        let piece = Piece::Paper;
        // Below everything that is on it.
        self.card.parts.insert(at, Part { area, piece });
    }

    fn small(&mut self, x: f64, width: f64, words: &str) {
        let font = NSFont::systemFontOfSize(12.0);
        let text = lines(&[(words, &font, &self.colors.light)], 3.0);
        self.y += self.text(x, self.y, width, text);
    }

    /// How it is at the moment, and the button that changes it.
    fn setup(&mut self, x: f64, width: f64, setup: &Setup) {
        const HEIGHT: f64 = 24.0;
        const DOT: f64 = 9.0;
        self.y += 8.0;
        let at = self.card.parts.len();
        let end = (x + width, true);
        let (title, act) = (setup.button, setup.act);
        let button = self.button(title, Style::Soft, act, end, (self.y, HEIGHT), 10.0);
        let font = NSFont::systemFontOfSize(12.0);
        let text = lines(&[(&setup.text, &font, &self.colors.text)], 2.0);
        let room = width - DOT - 8.0 - button - 10.0;
        let used = height_of(&text, room);
        let height = used.max(HEIGHT);
        let y = self.y + (height - used) / 2.0;
        self.text(x + DOT + 8.0, y, room, text);
        let dot = rect(x, self.y + (height - DOT) / 2.0, DOT, DOT);
        self.add(dot, Piece::Light(setup.light));
        self.card.parts[at].area.origin.y += (height - HEIGHT) / 2.0;
        self.y += height;
    }

    /// The way through the tour, below everything else.
    fn footer(mut self) -> Card {
        const HEIGHT: f64 = 28.0;
        const STEP: f64 = 17.0;
        self.y += 14.0;
        let row = (self.y, HEIGHT);
        let mut x = self.side - 3.0;
        for (i, stop) in Stop::SIGHTS.into_iter().enumerate() {
            self.add(rect(x, self.y, STEP, HEIGHT), Piece::Chevron(stop, i));
            x += STEP;
        }
        let start = (x + 6.0, false);
        self.button("End tour", Style::Quiet, Act::End, start, row, 8.0);
        let end = CARD - self.side;
        let next = self.button("Next", Style::Main, Act::Next, (end, true), row, 14.0);
        let end = (end - next - 6.0, true);
        self.button("Back", Style::Soft, Act::Back, end, row, 12.0);
        self.y += HEIGHT;
        self.finish(14.0)
    }

    fn finish(mut self, below: f64) -> Card {
        self.card.height = (self.y + below).ceil();
        self.card
    }
}

fn card(stop: Stop) -> Card {
    match stop {
        Stop::Welcome => welcome(),
        Stop::Ask => ask(),
        Stop::Home => home(),
        Stop::Pods => pods(),
        Stop::Git => git(),
        Stop::Last => last(),
    }
}

fn welcome() -> Card {
    let mut b = Builder::new(28.0, 28.0);
    b.add(rect(b.side - 3.0, b.y, 44.0, 32.0), Piece::Chevrons);
    b.y += 44.0;
    b.title("Welcome to Crust", 22.0);
    let text = "It explains errors, talks to your home, lists your pods and keeps an eye on your \
                branch. Here is where to find all that, and how to set it up.";
    b.body(text, 14.0);
    b.y += 22.0;
    let row = (b.y, 30.0);
    let start = b.side;
    let main = b.button("Show me", Style::Main, Act::Next, (start, false), row, 16.0);
    let start = (start + main + 10.0, false);
    b.button("Not now", Style::Quiet, Act::End, start, row, 8.0);
    b.aside("4 stops, about a minute", b.y, 30.0);
    b.y += 30.0;
    b.finish(22.0)
}

fn ask() -> Card {
    let (state, promise) = {
        let settings = app().settings();
        let answer = app().limits_answer();
        let state = tour::ask_state(settings.assistant, settings.ask, answer);
        (state, tour::ask_promise(settings.black_out))
    };
    let mut b = Builder::new(18.0, 16.0);
    b.key("⌘K");
    b.title("Ask what went wrong", 17.0);
    let text = "Press ⌘K, then Return. Claude Code or Codex reads what the last command printed \
                and explains it. Return puts a suggested command at the prompt, nothing runs by \
                itself.";
    b.body(text, 13.0);
    b.paper(|b, x, width| {
        b.small(x, width, promise);
        b.setup(x, width, &state);
    });
    b.footer()
}

fn home() -> Card {
    let state = app().home_state();
    let is_ready = matches!(state, home::State::Good(_));
    let state = tour::home_state(&state);
    let mut b = Builder::new(18.0, 16.0);
    b.key("⌘H");
    b.title("Talk to your home", 17.0);
    // Until then, this key hides the app, as everywhere.
    let text = if is_ready {
        "Press ⌘H and type what you want. It goes to your Home Assistant, and the answer comes \
         back as text."
    } else {
        "Once this is set up, press ⌘H and type what you want. It goes to your Home Assistant, \
         and the answer comes back as text."
    };
    b.body(text, 13.0);
    b.paper(|b, x, width| {
        const NUMBER: f64 = 18.0;
        let steps = [
            "Enter the address of your server in the settings.",
            "“Create…” opens the page for a token. Paste it.",
            "Expose your devices to the voice assistant. “How to configure” shows where, with \
             pictures.",
        ];
        for (i, step) in steps.into_iter().enumerate() {
            let y = b.y;
            b.small(x, NUMBER, &format!("{}.", i + 1));
            b.y = y;
            b.small(x + NUMBER, width - NUMBER, step);
            b.y += 3.0;
        }
        b.setup(x, width, &state);
    });
    b.footer()
}

fn pods() -> Card {
    let mut b = Builder::new(18.0, 16.0);
    b.aside("click on the cluster", b.y, 22.0);
    b.title("See your pods", 17.0);
    let text = "The status bar names the cluster kubectl would use, in red if it looks like \
                production. Click on it for the pods. Their logs run in the terminal, and the \
                config is a click away.";
    b.body(text, 13.0);
    b.paper(|b, x, width| {
        let text = "Nothing to set up. It appears once kubectl has a cluster.";
        b.small(x, width, text);
    });
    b.footer()
}

fn git() -> Card {
    let mut b = Builder::new(18.0, 16.0);
    b.aside("in every git repository", b.y, 22.0);
    b.title("Know your branch", 17.0);
    let Colors {
        light,
        red,
        yellow,
        green,
        ..
    } = b.colors.clone();
    let regular = NSFont::systemFontOfSize(13.0);
    let strong = unsafe { NSFont::systemFontOfSize_weight(13.0, NSFontWeightSemibold) };
    let pieces: [(&str, &NSFont, &NSColor); 7] = [
        (
            "The status bar shows the branch you are on.\n",
            &regular,
            &light,
        ),
        ("Green", &strong, &green),
        (": nothing to commit. ", &regular, &light),
        ("Yellow", &strong, &yellow),
        (": changes. ", &regular, &light),
        ("Red", &strong, &red),
        (": conflicts.", &regular, &light),
    ];
    b.add_body(lines(&pieces, 3.0));
    b.paper(|b, x, width| {
        const SIGN: f64 = 34.0;
        const ROW: f64 = 21.0;
        let font = unsafe { NSFont::monospacedSystemFontOfSize_weight(12.0, NSFontWeightRegular) };
        // In the order of the bar below, first down and then to the right.
        let signs = [
            ("↓2", "commits to pull"),
            ("↑1", "commit to push"),
            ("+1", "staged file"),
            ("!3", "changed files"),
            ("?2", "new files"),
        ];
        let (top, half) = (b.y, width / 2.0);
        for (i, (sign, meaning)) in signs.into_iter().enumerate() {
            let (column, row) = if i < 2 { (0, i) } else { (1, i - 2) };
            let x = x + column as f64 * half;
            b.y = top + row as f64 * ROW;
            let text = lines(&[(sign, &font, &yellow)], 0.0);
            b.text(x, b.y, SIGN, text);
            b.small(x + SIGN, half - SIGN, meaning);
        }
        b.y = top + 3.0 * ROW - 4.0;
    });
    b.y += 10.0;
    let text = "Nothing to set up. The branch down here is an example.";
    b.small(b.side, b.inner(), text);
    b.footer()
}

fn last() -> Card {
    let key = app().settings().hotkey.as_ref().map(|k| k.label.clone());
    let (title, text) = match key {
        None => (
            "One key is missing",
            "Pick one that brings up Crust from anywhere and hides it again. You can change it \
             later in the settings."
                .to_string(),
        ),
        Some(key) => (
            "One key away",
            format!(
                "{key} brings up Crust from anywhere and hides it again. You can change it here, \
                 or later in the settings."
            ),
        ),
    };
    let mut b = Builder::new(28.0, 26.0);
    b.title(title, 20.0);
    b.body(&text, 14.0);
    b.y += 16.0;
    b.add(rect(b.side, b.y, b.inner(), 34.0), Piece::Recorder);
    b.y += 34.0 + 20.0;
    let start = (b.side, false);
    b.button("Start", Style::Main, Act::End, start, (b.y, 30.0), 16.0);
    // Without the Dock icon there is no menu Crust.
    let again = if app().settings().dock_icon {
        "See this again: menu Crust, Show Tour"
    } else {
        "See this again: menu-bar icon, Show Tour"
    };
    b.aside(again, b.y, 30.0);
    b.y += 30.0;
    b.finish(22.0)
}

/// Text that wraps.
fn lines(pieces: &[(&str, &NSFont, &NSColor)], spacing: f64) -> Retained<NSAttributedString> {
    let style = NSMutableParagraphStyle::new();
    style.setLineSpacing(spacing);
    let whole = NSMutableAttributedString::new();
    for (words, font, tint) in pieces {
        whole.appendAttributedString(&ui::text(words, font, tint, NSTextAlignment::Left));
    }
    let all = NSRange::new(0, whole.length());
    // SAFETY: The attribute gets a value of the type it is documented with.
    unsafe { whole.addAttribute_value_range(NSParagraphStyleAttributeName, &style, all) };
    Retained::into_super(whole)
}
