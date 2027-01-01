//! Ties everything together: window, tabs, settings, hotkey.

use std::cell::{Cell, OnceCell, Ref, RefCell};
use std::path::PathBuf;
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use alacritty_terminal::event::Event;
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::activity::{self, Call, Change};
use crate::askline::AskLine;
use crate::config::{Animation, FONT_SIZES, Settings};
use crate::effects::{self, Toggle};
use crate::git;
use crate::home::{self, Address, Home};
use crate::homeline::HomeLine;
use crate::hotkey::{self, Hotkey, Registration};
use crate::install::{self, Failure, Installed, Ready};
use crate::kube;
use crate::limits::{self, Assistant, Limits};
use crate::login;
use crate::metrics::Sampler;
use crate::network;
use crate::news::NewsWindow;
use crate::notices;
use crate::pods;
use crate::podview::PodView;
use crate::ports;
use crate::profile;
use crate::renderer;
use crate::searchline::{self, SearchLine};
use crate::secure::SecureInput;
use crate::session::{self, GridSize, NAMELESS, News, Session};
use crate::settings::{Page, SettingsWindow};
use crate::signals::{self, Signal, State};
use crate::stage::{Kit, Later, Stage};
use crate::statusbar::{self, StatusBar};
use crate::tabbar::{Tab, TabBar};
use crate::talk::{Notice, Phase};
use crate::tour::Stop;
use crate::tourview::TourView;
use crate::ui::{self, rect};
use crate::updates::{self, Update};
use crate::vault::{self, Vault};
use crate::view::{TerminalView, color_reply, set_pasteboard};

/// How often the status bar updates.
const INTERVAL: f64 = 2.0;
/// The window cannot be made smaller than this.
pub const SMALLEST: NSSize = NSSize::new(360.0, 180.0);
/// How often to see whether it is time to look for a new version. The Mac may have slept.
const LOOK: f64 = 600.0;
/// Tabs to bring back at most. More would only be a sign of something broken.
const MANY: usize = 30;
/// Closed tabs that can be opened again.
const CLOSED: usize = 20;
/// For so long after the start, it may be the login that brings Crust to the front.
const LOGIN: Duration = Duration::from_secs(60);

/// What it takes to bring a tab back.
#[derive(Clone, Debug, Default, PartialEq)]
struct Place {
    directory: String,
    /// Empty if the user has not given it one.
    name: String,
    /// Command that leads to the server or pod it was connected to, or empty.
    connection: String,
}

impl Place {
    fn of(session: &Session) -> Place {
        let directory = session.shell_directory().unwrap_or_default();
        Place {
            directory: directory.to_string_lossy().into(),
            name: session.name.borrow().clone().unwrap_or_default(),
            connection: (session.connection.borrow().command().cloned()).unwrap_or_default(),
        }
    }
}

/// A network the user takes for the one at home. Only good in there.
struct Claim {
    router: String,
    /// By the button, and not just by typing an address or the token there.
    is_said: bool,
}

pub struct App {
    mtm: MainThreadMarker,
    window: Retained<NSWindow>,
    tab_bar: Retained<TabBar>,
    view: Retained<TerminalView>,
    /// Around the terminal. It cuts off what has no room while the line that asks is open.
    frame: Retained<NSView>,
    status_bar: Retained<StatusBar>,
    ask_line: Retained<AskLine>,
    /// In the same place. Only one of them is open.
    home_line: Retained<HomeLine>,
    /// The pods of the cluster in the status bar, also there.
    pods: Retained<PodView>,
    /// And there as well.
    search_line: Retained<SearchLine>,
    /// Above everything else.
    tour: Retained<TourView>,
    /// The token for Home Assistant.
    vault: Vault,
    /// Changes it, one after the other. With a locked keychain that takes until the user has typed
    /// the password.
    keeper: DispatchRetained<DispatchQueue>,
    /// The token that is on its way into the keychain, with its number. An empty one goes out.
    home_token: RefCell<Option<(u64, String)>>,
    /// How the connection to it is, and how many times that was tried.
    home_state: RefCell<home::State>,
    home_marks: RefCell<[home::Mark; 2]>,
    /// The network that is the one at home, says the user.
    home_claimed: RefCell<Option<Claim>>,
    home_checks: Cell<u64>,
    /// What the check is about that is running: the addresses, and the network it began in.
    home_check: RefCell<Option<(Home, bool, Option<String>)>>,
    /// What to say as long as something was typed that is no address.
    home_typo: RefCell<Option<(home::State, [home::Mark; 2])>>,
    menu_items: OnceCell<MenuItems>,
    title_height: f64,

    tabs: RefCell<Vec<Rc<Session>>>,
    active: Cell<usize>,
    next_id: Cell<u64>,
    grid: Cell<GridSize>,
    labels_due: Cell<bool>,
    /// The tabs as they were saved last, and the selected one.
    saved_tabs: RefCell<(Vec<Place>, usize)>,
    /// Closed tabs with the position they had, the last one at the end.
    closed_tabs: RefCell<Vec<(usize, Place)>>,
    git: RefCell<git::Watch>,
    limits: RefCell<limits::Watch>,
    /// What the assistant said about its limits last.
    limits_answer: Cell<limits::Answer>,
    /// The user is writing a command. What the shell prints meanwhile is only its echo.
    typing: Cell<bool>,
    /// On while the user types a password here.
    secure_input: SecureInput,
    /// When the system has started it at login, as long as nobody has used it since.
    in_background: Cell<Option<Instant>>,
    /// A second look at the running commands is on its way.
    look_again: Cell<bool>,

    prefs: Retained<NSUserDefaults>,
    settings: RefCell<Settings>,
    settings_window: OnceCell<Retained<SettingsWindow>>,

    hotkey: RefCell<Option<Registration>>,
    toggle: Cell<Option<Toggle>>,
    stage: RefCell<Option<Stage>>,
    /// Shaders of the selected animation, if it needs any.
    kit: RefCell<Option<(Animation, Later)>>,
    /// How many times the stage was used.
    stages: Cell<u32>,
    /// Icon in the menu bar. Stands in for the menus, which disappear together with the Dock icon.
    menu_icon: RefCell<Option<Retained<NSStatusItem>>>,
    /// The app is about to come to the front for the settings, not for the terminal.
    without_terminal: Cell<bool>,
    /// When the Dock icon was last switched on or off, and the window in front at that time.
    dock_switched: Cell<Option<(Instant, isize)>>,
    kube: RefCell<kube::Watch>,
    updates: RefCell<updates::Watch>,
    /// A newer version than this one.
    update: RefCell<Option<Update>>,
    news_window: RefCell<Option<Retained<NewsWindow>>>,
    /// A new version is being loaded.
    is_updating: Cell<bool>,
    /// The new version is in place, and nothing may stop the restart any more.
    is_restarting: Cell<bool>,
    sampler: RefCell<Sampler>,
    timer: RefCell<Option<Retained<NSTimer>>>,
}

/// Those that share a key. Who gets it depends on whether there is somebody to ask.
struct MenuItems {
    ask: Retained<NSMenuItem>,
    clear: Retained<NSMenuItem>,
    home: Retained<NSMenuItem>,
    hide: Retained<NSMenuItem>,
}

thread_local! {
    static APP: Cell<Option<&'static App>> = const { Cell::new(None) };
}

/// The running app. Only available on the main thread and after launch.
pub fn app() -> &'static App {
    try_app().expect("app is running")
}

pub fn try_app() -> Option<&'static App> {
    APP.get()
}

pub fn run() {
    let mtm = MainThreadMarker::new().expect("main runs on the main thread");
    // From Info.plist and only meant for this process, which has read it by now.
    // SAFETY: No other thread is running yet.
    unsafe { std::env::remove_var("MallocSpaceEfficient") };
    renderer::warm_up();
    let ns_app = NSApplication::sharedApplication(mtm);
    let saved = Settings::load(&NSUserDefaults::standardUserDefaults());
    ns_app.setActivationPolicy(policy(saved.is_none_or(|s| s.dock_icon)));
    let delegate = Delegate::new(mtm);
    ns_app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    ns_app.run();
}

/// Without an icon in the Dock an app has no menu bar and no place in Command-Tab either.
fn policy(dock_icon: bool) -> NSApplicationActivationPolicy {
    if dock_icon {
        NSApplicationActivationPolicy::Regular
    } else {
        NSApplicationActivationPolicy::Accessory
    }
}

pub fn on_main(f: impl FnOnce(&'static App) + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        if let Some(app) = try_app() {
            f(app);
        }
    });
}

/// Does something from the run loop, and not before a question that is open has been answered.
/// Asking on the main queue would hold up the output of all tabs until then.
fn from_run_loop(f: impl FnOnce(&'static App) + 'static) {
    let f = Cell::new(Some(f));
    let block = RcBlock::new(move || {
        if let (Some(app), Some(f)) = (try_app(), f.take()) {
            f(app);
        }
    });
    // SAFETY: It is called once by the run loop of the main thread, which is where this happens.
    unsafe { NSRunLoop::mainRunLoop().performBlock(&block) };
}

/// Whether the login has just brought Crust to the front, which it does once at most.
fn is_login(started: &Cell<Option<Instant>>) -> bool {
    started.take().is_some_and(|at| at.elapsed() < LOGIN)
}

/// The selected tab after one has gone, and the one to the left of the last if that was it.
fn selected_after(removed: usize, active: usize, left: usize) -> usize {
    if removed < active {
        active - 1
    } else {
        active.min(left.saturating_sub(1))
    }
}

/// What ends with Crust, or `None` if nobody would miss anything: a question and what it is about.
/// `verb` is what the user wants to do, `house` whether Home Assistant is carrying something out.
fn what_ends(verb: &str, busy: &[String], house: bool) -> Option<(String, String)> {
    let halfway = "Home Assistant has not answered yet. It stops halfway if Crust ends now.";
    let (mut names, nameless): (Vec<_>, Vec<_>) =
        busy.iter().cloned().partition(|name| name != NAMELESS);
    match (nameless.len(), names.is_empty()) {
        (0, _) => {}
        (1, true) => names.push(NAMELESS.into()),
        (n, true) => names.push(format!("{n} programs")),
        (n, false) => names.push(format!("{n} more")),
    }
    let programs = format!("Still running: {}", names.join(", "));
    match (busy.is_empty(), house) {
        (true, false) => None,
        (true, true) => Some((
            format!("{verb} before Home Assistant is done?"),
            halfway.into(),
        )),
        (false, false) => Some((format!("{verb} and end running programs?"), programs)),
        (false, true) => Some((
            format!("{verb} and end running programs?"),
            format!("{programs}\n\n{halfway}"),
        )),
    }
}

extern "C" fn hotkey_pressed() {
    app().toggle();
}

impl App {
    fn start(mtm: MainThreadMarker, delegate: &Delegate) -> Result<(), String> {
        let prefs = NSUserDefaults::standardUserDefaults();
        // Holding a key repeats it instead of offering accents.
        prefs.setBool_forKey(false, ns_string!("ApplePressAndHoldEnabled"));
        let saved = Settings::load(&prefs);
        let is_new = saved.is_none();
        let settings = saved.unwrap_or_else(|| {
            let mut s = Settings::first(&prefs);
            if let Some(profile) = profile::installed() {
                s.adopt(profile);
            }
            s.save(&prefs);
            s
        });

        NSWindow::setAllowsAutomaticWindowTabbing(false, mtm);
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect(0.0, 0.0, 960.0, 560.0),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable
                    | NSWindowStyleMask::Resizable
                    | NSWindowStyleMask::FullSizeContentView,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitlebarAppearsTransparent(true);
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setAppearance(
            NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).as_deref(),
        );
        window.setContentMinSize(SMALLEST);
        window.setAcceptsMouseMovedEvents(true);
        // Appears on the space the user is looking at, not where it was last.
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::MoveToActiveSpace
                | NSWindowCollectionBehavior::FullScreenPrimary,
        );
        let title_height = window.frame().size.height - window.contentLayoutRect().size.height;

        let view = TerminalView::new(mtm, (settings.font.clone(), settings.font_size))?;
        let app: &'static App = Box::leak(Box::new(App {
            mtm,
            tab_bar: TabBar::new(mtm),
            status_bar: StatusBar::new(mtm),
            frame: NSView::new(mtm),
            ask_line: AskLine::new(mtm),
            home_line: HomeLine::new(mtm),
            pods: PodView::new(mtm),
            search_line: SearchLine::new(mtm),
            tour: TourView::new(mtm),
            // Every program that contains this has its own, also the test.
            vault: Vault::new(&format!(
                "{} Home Assistant",
                NSProcessInfo::processInfo().processName()
            )),
            keeper: DispatchQueue::new("keychain", DispatchQueueAttr::SERIAL),
            home_token: RefCell::default(),
            home_state: RefCell::default(),
            home_marks: RefCell::default(),
            home_claimed: RefCell::default(),
            home_checks: Cell::new(0),
            home_check: RefCell::default(),
            home_typo: RefCell::default(),
            menu_items: OnceCell::new(),
            view,
            window,
            title_height,
            tabs: RefCell::default(),
            active: Cell::new(0),
            next_id: Cell::new(1),
            grid: Cell::new(GridSize {
                cols: 80,
                rows: 24,
                cell_width: 8,
                cell_height: 16,
            }),
            labels_due: Cell::new(false),
            saved_tabs: RefCell::default(),
            closed_tabs: RefCell::default(),
            git: RefCell::default(),
            limits: RefCell::default(),
            limits_answer: Cell::default(),
            typing: Cell::new(false),
            secure_input: SecureInput::default(),
            in_background: Cell::new(None),
            look_again: Cell::new(false),
            prefs,
            settings: RefCell::new(settings),
            settings_window: OnceCell::new(),
            hotkey: RefCell::default(),
            toggle: Cell::new(None),
            stage: RefCell::default(),
            kit: RefCell::default(),
            stages: Cell::default(),
            menu_icon: RefCell::default(),
            without_terminal: Cell::new(false),
            dock_switched: Cell::new(None),
            kube: RefCell::default(),
            updates: RefCell::default(),
            update: RefCell::default(),
            news_window: RefCell::default(),
            is_updating: Cell::new(false),
            is_restarting: Cell::new(false),
            sampler: RefCell::default(),
            timer: RefCell::default(),
        }));
        APP.set(Some(app));

        app.window.center();
        app.window.setFrameAutosaveName(ns_string!("main"));
        app.layout();
        let root = app
            .window
            .contentView()
            .expect("new windows have a content view");
        app.frame.setClipsToBounds(true);
        app.frame.addSubview(&app.view);
        for part in [
            &*app.frame as &NSView,
            &app.tab_bar,
            &app.status_bar,
            &app.ask_line,
            &app.home_line,
            &app.search_line,
            &app.pods,
            &app.tour,
        ] {
            root.addSubview(part);
        }
        app.window
            .setDelegate(Some(ProtocolObject::from_ref(delegate)));
        app.window.makeFirstResponder(Some(&app.view));

        hotkey::install(hotkey_pressed);
        app.pause_hotkey(false);
        // After a login the window only appears once somebody asks for it, if there is a way to.
        let hidden = app.hotkey.borrow().is_some() && login::is_reason_for_start();
        app.in_background.set(hidden.then(Instant::now));
        if !hidden {
            app.show();
        }
        // Only once. From now on there are settings.
        if is_new && !hidden {
            app.show_tour();
        }
        // Comes after the window, which does not need to wait for it.
        let _ = app.menu_items.set(build_menu(mtm));
        app.update_menu_items();
        app.update_menu_icon();
        // Not needed before the first use of the hotkey, and starting is busy enough as it is.
        let later = dispatch2::DispatchTime::NOW.time(1_000_000_000);
        let _ = DispatchQueue::main().after(later, || {
            let app = self::app();
            app.prepare_animation();
            let wanted = app.settings().start_at_login;
            if login::sync(wanted, &app.prefs) != wanted {
                app.change(|s| s.start_at_login = !wanted);
            }
            std::thread::spawn(install::tidy_up);
            app.look_for_update();
            let look = RcBlock::new(|_: NonNull<NSTimer>| self::app().look_for_update());
            let timer =
                unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(LOOK, true, &look) };
            timer.setTolerance(LOOK / 5.0);
        });
        Ok(())
    }

    // Layout and settings

    pub fn layout(&self) {
        let size = self
            .window
            .contentView()
            .expect("content view")
            .bounds()
            .size;
        let settings = self.settings.borrow();
        let has_bar = settings.status_bar || self.tour.needs_status_bar();
        let bottom = if has_bar { statusbar::HEIGHT } else { 0.0 };
        let (w, h, top) = (size.width, size.height, self.title_height);
        let stretch = NSAutoresizingMaskOptions::ViewWidthSizable;
        self.tab_bar
            .setAutoresizingMask(stretch | NSAutoresizingMaskOptions::ViewMinYMargin);
        self.status_bar
            .setAutoresizingMask(stretch | NSAutoresizingMaskOptions::ViewMaxYMargin);
        for part in [&*self.view as &NSView, &self.frame] {
            part.setAutoresizingMask(stretch | NSAutoresizingMaskOptions::ViewHeightSizable);
        }
        let lines = [
            &*self.ask_line as &NSView,
            &self.home_line,
            &self.pods,
            &self.search_line,
        ];
        for line in lines {
            line.setAutoresizingMask(stretch | NSAutoresizingMaskOptions::ViewMaxYMargin);
        }
        self.status_bar.setHidden(!has_bar);
        drop(settings);
        // The terminal keeps the larger part. Those that are closed need nothing.
        let most = ((h - top - bottom) * 0.6).floor();
        let ask = self.ask_line.arrange(w, most)
            + self.home_line.arrange(w, most)
            + self.pods.arrange(w, most)
            + self.search_line.arrange(w);
        self.tab_bar.setFrame(rect(0.0, h - top, w, top));
        self.status_bar
            .setFrame(rect(0.0, 0.0, w, statusbar::HEIGHT));
        for line in lines {
            line.setFrame(rect(0.0, bottom, w, ask));
        }
        // The terminal does not get smaller. Programs would have to draw everything again with
        // every line of an answer, and what was cleared would come back once the line closes.
        let below = bottom + ask;
        self.frame.setAutoresizesSubviews(false);
        self.frame
            .setFrame(rect(0.0, below, w, (h - top - below).max(1.0)));
        self.frame.setAutoresizesSubviews(true);
        self.view
            .setFrameSize(NSSize::new(w, (h - top - bottom).max(1.0)));
        self.keep_in_view();
        self.tour
            .setAutoresizingMask(stretch | NSAutoresizingMaskOptions::ViewHeightSizable);
        self.tour.setFrame(rect(0.0, 0.0, w, h));
        self.tour.follow();
    }

    /// Moves the terminal up as far as it takes to see the last line above the line that asks.
    pub fn keep_in_view(&self) {
        let hidden = self.view.frame().size.height - self.frame.frame().size.height;
        let lift = match self.active() {
            Some(session) if hidden > 0.0 => self.view.lift(&session.term.lock(), hidden),
            _ => 0.0,
        };
        let place = NSPoint::new(0.0, lift - hidden);
        if self.view.frame().origin != place {
            self.view.setFrameOrigin(place);
        }
    }

    pub fn ask_line(&self) -> &AskLine {
        &self.ask_line
    }

    pub fn home_line(&self) -> &HomeLine {
        &self.home_line
    }

    pub fn pods(&self) -> &PodView {
        &self.pods
    }

    pub fn search_line(&self) -> &SearchLine {
        &self.search_line
    }

    pub fn tour(&self) -> &TourView {
        &self.tour
    }

    /// Shows new users what there is, and everybody else who asks for it.
    pub fn show_tour(&self) {
        // Even if it is visible, another window may be in front of it.
        self.show();
        self.tour.begin(Stop::Welcome);
    }

    /// What would change something behind the tour has to wait until it is over.
    fn may_do(&self, action: Sel) -> bool {
        let waits = [
            sel!(ask:),
            sel!(askHome:),
            sel!(newTab:),
            sel!(reopenTab:),
            sel!(renameTab:),
            sel!(nextTab:),
            sel!(previousTab:),
            sel!(selectTab:),
            sel!(clearBuffer:),
            sel!(find:),
            sel!(findNext:),
            sel!(findPrevious:),
        ];
        // This one can also be about another window.
        let closes_tab = action == sel!(closeTab:) && self.window.isKeyWindow();
        !self.tour.is_open() || !closes_tab && !waits.contains(&action)
    }

    pub fn status_bar(&self) -> &StatusBar {
        &self.status_bar
    }

    /// Makes room for something else in their place.
    pub fn close_lines(&self) {
        if self.ask_line.phase().is_some() {
            self.ask_line.close();
        }
        self.home_line.close();
        self.search_line.close();
    }

    /// Opens the line that searches, or goes to another match.
    fn search(&self, act: Option<searchline::Act>) {
        if !self.is_shown() {
            self.show();
        }
        self.window.makeKeyWindow();
        match act {
            Some(act) => self.search_line.walk(act),
            None => self.search_line.open(),
        }
    }

    pub fn vault(&self) -> &Vault {
        &self.vault
    }

    /// The menu says who will be asked. Without anybody, Command-K clears the buffer as ever, and
    /// Command-H hides the app.
    fn update_menu_items(&self) {
        let Some(MenuItems {
            ask,
            clear,
            home,
            hide,
        }) = self.menu_items.get()
        else {
            return;
        };
        let assistant = self.settings.borrow().asks();
        if let Some(assistant) = assistant {
            let title = format!("Ask {}…", assistant.name());
            ask.setTitle(&NSString::from_str(&title));
        } else {
            self.ask_line.close_all();
        }
        ask.setHidden(assistant.is_none());
        let (key, shift) = match assistant {
            Some(_) => (ns_string!("K"), NSEventModifierFlags::Shift),
            None => (ns_string!("k"), NSEventModifierFlags::empty()),
        };
        // Hidden or not, two items must not have the same one.
        ask.setKeyEquivalent(if assistant.is_some() {
            ns_string!("k")
        } else {
            ns_string!("")
        });
        clear.setKeyEquivalent(key);
        clear.setKeyEquivalentModifierMask(NSEventModifierFlags::Command | shift);

        let has_home = self.settings.borrow().home().is_some();
        if !has_home {
            self.home_line.close_all();
        }
        home.setHidden(!has_home);
        let (with, without) = if has_home { (home, hide) } else { (hide, home) };
        without.setKeyEquivalent(ns_string!(""));
        with.setKeyEquivalent(ns_string!("h"));
    }

    pub fn settings(&self) -> Ref<'_, Settings> {
        self.settings.borrow()
    }

    /// Changes settings, saves them and applies them right away.
    pub fn change(&self, f: impl FnOnce(&mut Settings)) {
        f(&mut self.settings.borrow_mut());
        self.settings.borrow().save(&self.prefs);
        self.apply();
    }

    fn apply(&self) {
        let (font, blur) = {
            let s = self.settings.borrow();
            ((s.font.clone(), s.font_size), s.blur)
        };
        effects::set_blur(&self.window, blur);
        self.view.set_font(font);
        self.layout();
        self.view.request_frame();
        self.tab_bar.setNeedsDisplay(true);
        self.status_bar.setNeedsDisplay(true);
        self.window.invalidateShadow();
        self.prepare_animation();
        self.update_menu_items();
        self.refresh_settings();
    }

    fn refresh_settings(&self) {
        if let Some(w) = self.settings_window.get() {
            w.refresh(&self.settings.borrow(), self.limits_answer.get());
        }
        self.tour.refresh();
    }

    /// Opens the settings, at a certain tab or where they were last.
    pub fn open_settings(&self, page: Option<Page>) {
        let window = self
            .settings_window
            .get_or_init(|| SettingsWindow::new(self.mtm));
        window.refresh(&self.settings.borrow(), self.limits_answer.get());
        if let Some(page) = page {
            window.select(page);
        }
        self.show_alone(|_| window.show());
        self.tour.step_aside();
    }

    /// Shows a window without the terminal, since the icon in the menu bar can be used from any
    /// other app.
    fn show_alone(&self, show: impl FnOnce(&NSApplication)) {
        let ns_app = self.ns_app();
        if !ns_app.isActive() {
            self.in_background.set(None);
            self.without_terminal.set(true);
            ns_app.unhideWithoutActivation();
        }
        show(&ns_app);
        #[allow(deprecated)] // See `show`.
        ns_app.activateIgnoringOtherApps(true);
    }

    /// How many windows the user has open besides the terminal, like the settings.
    fn other_windows(&self) -> usize {
        let open = |w: &Retained<NSWindow>| {
            w.isVisible() && w.styleMask().contains(NSWindowStyleMask::Closable)
        };
        let windows = self.ns_app().windows();
        let others = windows.iter().filter(|w| *w != self.window);
        others.filter(open).count()
    }

    /// Without a menu bar there is nothing left to do here once the last window is closed.
    pub fn window_closes(&self) {
        // The one that is about to close still counts.
        let last = self.other_windows() <= 1;
        if last && !self.settings.borrow().dock_icon && !self.is_shown() {
            self.ns_app().hide(None);
        }
    }

    /// There is always one way to the settings that can be seen: the menus or this icon.
    fn update_menu_icon(&self) {
        let wanted = !self.settings.borrow().dock_icon;
        let mut icon = self.menu_icon.borrow_mut();
        if wanted && icon.is_none() {
            *icon = Some(menu_icon(self.mtm));
            drop(icon);
            self.show_update();
        } else if !wanted && let Some(old) = icon.take() {
            NSStatusBar::systemStatusBar().removeStatusItem(&old);
        }
    }

    pub fn menu_icon(&self) -> Option<Retained<NSStatusItem>> {
        self.menu_icon.borrow().clone()
    }

    pub fn set_start_at_login(&self, on: bool) {
        let result = login::set(on, &self.prefs);
        self.change(|s| s.start_at_login = login::applies(on && result.is_ok()));
        if let Err(e) = result {
            ui::inform(self.mtm, "Crust could not change the login items.", &e);
        }
    }

    /// The user may have just been in the System Settings.
    pub fn check_login(&self) {
        let wanted = self.settings.borrow().start_at_login;
        if login::applies(wanted) != wanted {
            self.change(|s| s.start_at_login = !wanted);
        }
    }

    pub fn set_restore_tabs(&self, on: bool) {
        self.change(|s| s.restore_tabs = on);
        self.save_tabs();
    }

    pub fn set_dock_icon(&self, on: bool) {
        self.change(|s| s.dock_icon = on);
        let ns_app = self.ns_app();
        let front = ns_app.keyWindow().map_or(0, |w| w.windowNumber());
        self.dock_switched.set(Some((Instant::now(), front)));
        ns_app.setActivationPolicy(policy(on));
        self.update_menu_icon();
        self.show_marks();
        // Without the icon macOS puts the app in the background by itself. With it the menu bar
        // stays with the app before, until this one comes to the front anew. The Dock can take
        // over for a moment without anything to see, since it has no windows.
        if on {
            let dock = NSRunningApplication::runningApplicationsWithBundleIdentifier(ns_string!(
                "com.apple.dock"
            ));
            if let Some(dock) = dock.firstObject() {
                dock.activateWithOptions(NSApplicationActivationOptions::empty());
            }
        }
    }

    /// Brings the app back if it only lost the focus because of the Dock icon.
    fn resigned(&self) {
        let Some((when, front)) = self.dock_switched.get() else {
            return;
        };
        if when.elapsed() > Duration::from_millis(500) {
            return self.dock_switched.set(None);
        }
        on_main(move |app| {
            let ns_app = app.ns_app();
            #[allow(deprecated)] // See `show`.
            ns_app.activateIgnoringOtherApps(true);
            if let Some(window) = ns_app.windowWithWindowNumber(front) {
                window.makeKeyAndOrderFront(None);
            }
        });
    }

    fn zoom_font(&self, step: Option<f64>) {
        self.change(|s| {
            let size = step.map_or(Settings::default().font_size, |d| s.font_size + d);
            s.font_size = size.clamp(*FONT_SIZES.start(), *FONT_SIZES.end());
        });
    }

    // New versions

    fn look_for_update(&self) {
        let wanted = self.settings.borrow().check_updates;
        if !wanted || !self.updates.borrow_mut().is_due(SystemTime::now()) {
            return;
        }
        std::thread::spawn(|| {
            let found = updates::look(env!("CARGO_PKG_VERSION"));
            on_main(move |app| {
                let mut watch = app.updates.borrow_mut();
                watch.answered(SystemTime::now(), found.is_ok());
                drop(watch);
                if let Ok(update) = found {
                    app.set_update(update);
                }
            });
        });
    }

    pub fn set_check_updates(&self, on: bool) {
        self.change(|s| s.check_updates = on);
        if on {
            self.updates.take();
            self.look_for_update();
        } else {
            self.set_update(None);
        }
    }

    pub fn set_update(&self, update: Option<Update>) {
        // The answer may come after the user has switched it off.
        let update = update.filter(|_| self.settings.borrow().check_updates);
        self.update.replace(update);
        self.show_update();
    }

    /// The menus always lead to the news. The arrow next to the tabs goes away once they have been
    /// read, until there is another version.
    fn show_update(&self) {
        let version = self.update.borrow().as_ref().map(|u| u.version.clone());
        let title = match &version {
            Some(version) => format!("Crust {version} Is Here…"),
            None => String::new(),
        };
        let main = self.ns_app().mainMenu();
        let first = main.and_then(|m| m.itemAtIndex(0)?.submenu());
        let icon = self.menu_icon().and_then(|i| i.menu(self.mtm));
        for menu in [first, icon].into_iter().flatten() {
            let i = unsafe { menu.indexOfItemWithTarget_andAction(None, Some(sel!(showNews:))) };
            if let Some(item) = menu.itemAtIndex(i) {
                item.setTitle(&NSString::from_str(&title));
                item.setHidden(version.is_none());
            }
        }
        let read = self.prefs.stringForKey(ns_string!("newsRead"));
        let read = read.map(|r| r.to_string());
        self.tab_bar.set_news(version.is_some() && version != read);
    }

    pub fn show_news(&self) {
        // Closing the window calls off what it is loading.
        let loading = self.news_window.borrow().clone();
        if let Some(window) = loading.filter(|w| w.is_loading()) {
            return self.show_alone(|_| window.show());
        }
        let Some(update) = self.update.borrow().clone() else {
            return;
        };
        let version = NSString::from_str(&update.version);
        // SAFETY: Preferences can hold a string.
        unsafe {
            self.prefs
                .setObject_forKey(Some(&version), ns_string!("newsRead"))
        };
        self.show_update();
        if let Some(old) = self.news_window.take() {
            old.close();
        }
        let window = NewsWindow::new(self.mtm, &update);
        self.show_alone(|_| window.show());
        self.news_window.replace(Some(window));
    }

    /// Loads a new version, puts it in the place of this one and starts again with it.
    pub fn install_update(&self, place: Installed, version: String) {
        // One that is still on its way does it for this window as well.
        if self.is_updating.replace(true) {
            return;
        }
        std::thread::spawn(move || {
            let ready = install::load(&place, &version);
            on_main(move |_| {
                from_run_loop(move |app| {
                    app.is_updating.set(false);
                    app.update_loaded(&place, ready);
                });
            });
        });
    }

    fn update_loaded(&self, place: &Installed, ready: Result<Ready, Failure>) {
        let window = self.news_window.borrow().clone();
        let Some(window) = window.filter(|w| w.is_loading()) else {
            return;
        };
        if ready.is_ok() && !self.may_end_all("Restart", home::is_busy()) {
            return window.offer_to_install();
        }
        // It may have been called off while the question was open.
        if !window.is_loading() {
            return;
        }
        if let Err(failure) = ready.and_then(Ready::install) {
            return window.failed(failure);
        }
        self.is_restarting.set(true);
        install::start_again(place);
        self.ns_app().terminate(None);
    }

    // Hotkey

    pub fn set_hotkey(&self, key: Option<Hotkey>) {
        self.hotkey.replace(None);
        if let Some(key) = &key
            && Registration::new(key).is_none()
        {
            self.pause_hotkey(false);
            ui::inform(
                self.mtm,
                &format!("macOS does not take {} as a hotkey.", key.label),
                "Please choose a different one.",
            );
            return;
        }
        self.change(|s| s.hotkey = key);
        self.pause_hotkey(false);
    }

    /// Releases the hotkey, or claims it again.
    pub fn pause_hotkey(&self, pause: bool) {
        self.hotkey.replace(None);
        if !pause {
            let key = self
                .settings
                .borrow()
                .hotkey
                .as_ref()
                .and_then(Registration::new);
            self.hotkey.replace(key);
        }
    }

    // Showing and hiding

    fn ns_app(&self) -> Retained<NSApplication> {
        NSApplication::sharedApplication(self.mtm)
    }

    pub fn view(&self) -> &TerminalView {
        &self.view
    }

    fn is_shown(&self) -> bool {
        self.window.isVisible() && !self.ns_app().isHidden() && !self.window.isMiniaturized()
    }

    fn is_full_screen(&self) -> bool {
        let style = self.window.styleMask();
        style.contains(NSWindowStyleMask::FullScreen)
    }

    /// Gives the window the keyboard, which another one of Crust may have.
    fn come_forward(&self) {
        if !self.is_shown() {
            self.show();
        }
        self.window.makeKeyWindow();
    }

    /// Hides the window if it is in front, otherwise brings it there.
    fn toggle(&self) {
        let leaving = self.toggle.get().is_some_and(|t| !t.showing);
        let in_front = self.is_shown()
            && self.ns_app().isActive()
            && self.window.isOnActiveSpace()
            && !leaving;
        if !in_front {
            self.show();
        } else if self.is_full_screen() {
            // A full screen window has its own space, macOS does the transition there.
            self.ns_app().hide(None);
        } else {
            self.animate(false, self.animation());
        }
    }

    pub fn show(&self) {
        let first = self.tabs.borrow().is_empty();
        self.in_background.set(None);
        if first {
            self.open_first_tabs();
        }
        let appear = !self.is_shown();
        let ns_app = self.ns_app();
        ns_app.unhideWithoutActivation();
        if self.window.isMiniaturized() {
            self.window.deminiaturize(None);
        } else if appear {
            self.window.setAlphaValue(0.0);
        }
        if appear {
            self.view.draw_now();
        }
        self.window.makeKeyAndOrderFront(None);
        #[allow(deprecated)] // The new call only asks politely, the hotkey has to work every time.
        ns_app.activateIgnoringOtherApps(true);
        effects::set_blur(&self.window, self.settings.borrow().blur);
        self.view.request_frame();
        if appear || self.toggle.get().is_some() {
            // Starting should be quick, whatever is selected.
            let fade = first.then_some(Animation::Fade);
            self.animate(true, fade.unwrap_or(self.animation()));
        }
    }

    fn animation(&self) -> Animation {
        let selected = self.settings.borrow().animation;
        let calm = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        if selected.is_staged() && calm {
            Animation::Fade
        } else {
            selected
        }
    }

    /// Compiles what the selected animation needs and forgets the rest.
    fn prepare_animation(&self) {
        let selected = self.animation();
        if !selected.is_staged() {
            self.kit.take();
        } else if self.kit.borrow().as_ref().is_none_or(|k| k.0 != selected) {
            let kit = Kit::prepare(selected, &self.view.device());
            self.kit.replace(Some((selected, kit)));
        }
    }

    /// Returns false if the animation cannot be shown.
    fn set_stage(&self, kind: Animation) -> bool {
        self.prepare_animation();
        let bottom = if self.settings.borrow().status_bar {
            statusbar::HEIGHT
        } else {
            0.0
        };
        let kit = self.kit.borrow();
        let stage = kit
            .as_ref()
            .zip(self.view.picture())
            .and_then(|(kit, picture)| {
                // Different every time.
                let seed = self.stages.replace(self.stages.get() + 1) % 64;
                let ask = self.ask_line.frame().size.height;
                let lift = ask + self.view.frame().origin.y;
                let bars = (self.title_height, bottom + ask, lift);
                Stage::new(kind, &kit.1, &self.window, picture, bars, seed as f32)
            });
        *self.stage.borrow_mut() = stage;
        self.stage.borrow().is_some()
    }

    fn animate(&self, showing: bool, mut kind: Animation) {
        if let Some(mut running) = self.toggle.get() {
            running.showing = showing;
            self.toggle.set(Some(running));
            return;
        }
        if kind.is_staged() && !self.set_stage(kind) {
            kind = Animation::Fade;
        }
        let length = self.settings.borrow().durations[kind as usize];
        self.toggle.set(Some(Toggle::new(showing, length)));
        if self.animation_step(Duration::ZERO) {
            return;
        }
        let last = Cell::new(Instant::now());
        let step = RcBlock::new(move |timer: NonNull<NSTimer>| {
            let elapsed = last.replace(Instant::now()).elapsed();
            if app().animation_step(elapsed) {
                // SAFETY: The timer is alive while its block runs.
                unsafe { timer.as_ref() }.invalidate();
            }
        });
        let timer =
            unsafe { NSTimer::timerWithTimeInterval_repeats_block(1.0 / 120.0, true, &step) };
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
    }

    /// Returns true when the animation is over.
    fn animation_step(&self, elapsed: Duration) -> bool {
        let Some(mut t) = self.toggle.get() else {
            return true;
        };
        // After a hitch it goes on from where it was, without a leap.
        t.advance(elapsed.min(Duration::from_millis(50)));
        if let Some(stage) = &mut *self.stage.borrow_mut() {
            let window = t.handover();
            stage.draw(t.gone(), 1.0 - window);
            self.window.setAlphaValue(window);
            if !t.showing && window == 0.0 {
                self.leave();
            }
        } else {
            let (alpha, mut scale, mut drop) = t.values();
            if NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion() {
                (scale, drop) = (1.0, 0.0);
            }
            self.window.setAlphaValue(alpha);
            effects::set_scale(&self.window, scale, drop);
        }
        if !t.finished() {
            self.toggle.set(Some(t));
            return false;
        }
        self.toggle.set(None);
        if t.showing {
            self.window.invalidateShadow();
        } else {
            self.leave();
            effects::set_scale(&self.window, 1.0, 0.0);
            self.window.setAlphaValue(1.0);
        }
        self.stage.take();
        true
    }

    /// Puts the window away and gives the keyboard back to the app that had it before.
    fn leave(&self) {
        if self.window.isVisible() {
            self.window.orderOut(None);
            self.ns_app().hide(None);
        }
    }

    // Tabs

    pub fn active(&self) -> Option<Rc<Session>> {
        self.tabs.borrow().get(self.active.get()).cloned()
    }

    /// Index of the selected tab and number of tabs.
    pub fn tab_position(&self) -> (usize, usize) {
        (self.active.get(), self.tabs.borrow().len())
    }

    pub fn session(&self, id: u64) -> Option<Rc<Session>> {
        self.tabs.borrow().iter().find(|s| s.id == id).cloned()
    }

    /// Opens a tab in the directory of the current one, and on the same server.
    pub fn new_tab(&self) {
        if self.tabs.borrow().is_empty() {
            // The tabs of last time may still be waiting. A single new one would replace them.
            return self.show();
        }
        let active = self.active();
        let directory = active.as_ref().and_then(|s| s.directory());
        let server = active.and_then(|s| s.another_connection());
        let tab = self.add_tab(directory);
        if let Some((tab, server)) = tab.zip(server) {
            tab.connection.borrow_mut().open(server);
        }
        self.come_forward();
    }

    /// Opens a tab like one that was there before. The way to its server is only put at the prompt,
    /// because nobody should be connected to anything without having asked for it.
    fn bring_back(&self, place: &Place) {
        // A directory that is gone, or on a drive that is not there, leads home.
        let directory = Some(PathBuf::from(&place.directory)).filter(|d| d.is_dir());
        let Some(tab) = self.add_tab(directory) else {
            return;
        };
        if !place.name.is_empty() {
            tab.name.replace(Some(place.name.clone()));
        }
        if !place.connection.is_empty() {
            let command = place.connection.clone();
            tab.connection.borrow_mut().offer(command);
        }
        self.update_labels();
    }

    /// Puts a command at the prompt, or at that of a new tab if this one is busy. It is up to the
    /// user to run it.
    pub fn suggest(&self, command: String) {
        let Some(session) = self.active() else {
            return;
        };
        if !session.takes_commands() {
            self.suggest_in_new_tab(&session, command);
        } else if session.is_full_elsewhere() {
            set_pasteboard(&command);
            ui::inform(
                self.mtm,
                "A program fills the screen there.",
                "The command is on the clipboard.",
            );
        } else {
            session.suggest(command);
        }
    }

    /// The same at the prompt of a new tab, next to a program that is running.
    pub fn suggest_in_new_tab(&self, beside: &Session, command: String) -> Option<Rc<Session>> {
        let tab = self.add_tab(beside.directory())?;
        tab.connection.borrow_mut().prepare(command);
        Some(tab)
    }

    /// Runs a command here, or in a new tab if this one is busy. That one may have to be told more.
    pub fn run(&self, here: &str, elsewhere: &str) {
        let Some(session) = self.active() else {
            return;
        };
        if session.run(here) {
            self.typing.set(false);
            self.view.request_frame();
        } else if let Some(tab) = self.add_tab(session.shell_directory()) {
            tab.connection.borrow_mut().open(elsewhere.into());
        }
    }

    /// Opens a tab and runs something in it.
    pub fn open_with(&self, directory: PathBuf, command: String) {
        if let Some(tab) = self.add_tab(Some(directory)) {
            tab.connection.borrow_mut().open(command);
        }
    }

    /// Opens the tab that was closed last, where it was.
    pub fn reopen_tab(&self) {
        let Some((position, place)) = self.closed_tabs.borrow_mut().pop() else {
            return;
        };
        let before = self.tabs.borrow().len();
        self.bring_back(&place);
        if self.tabs.borrow().len() > before {
            self.move_tab(before, position.min(before));
        }
        self.come_forward();
    }

    /// Puts a tab at another position. The selected one stays selected.
    pub fn move_tab(&self, from: usize, to: usize) {
        let active = self.active().map(|s| s.id);
        {
            let mut tabs = self.tabs.borrow_mut();
            if from.max(to) >= tabs.len() {
                return;
            }
            let tab = tabs.remove(from);
            tabs.insert(to, tab);
            let place = tabs.iter().position(|s| Some(s.id) == active);
            self.active.set(place.unwrap_or(0));
        }
        self.update_labels();
    }

    /// Without a name, the tab goes back to finding one itself.
    pub fn rename_tab(&self, id: u64, name: &str) {
        if let Some(session) = self.session(id) {
            let name = Some(name.trim()).filter(|n| !n.is_empty());
            session.name.replace(name.map(String::from));
            self.update_labels();
        }
    }

    /// Gives the keyboard back to the terminal, or to the tour in front of it.
    pub fn focus_terminal(&self) {
        if self.tour.is_open() {
            self.tour.focus();
        } else {
            self.window.makeFirstResponder(Some(&self.view));
        }
    }

    /// Whether nothing in the window has the keyboard, as after a field has gone.
    pub fn is_keyboard_free(&self) -> bool {
        let first = self.window.firstResponder();
        first.is_none_or(|first| first.isEqual(Some(&self.window)))
    }

    /// Whether the user is typing a name for a tab.
    pub fn is_naming_tab(&self) -> bool {
        self.tab_bar.is_editing()
    }

    /// Opens the tabs of last time, or a single new one.
    fn open_first_tabs(&self) {
        let (mut places, mut selected) = (Vec::new(), 0);
        if self.settings.borrow().restore_tabs {
            places = self.load_tabs();
            selected = self.prefs.integerForKey(ns_string!("selectedTab")).max(0) as usize;
        }
        for place in &places {
            self.bring_back(place);
        }
        if self.tabs.borrow().is_empty() {
            self.add_tab(None);
        }
        self.select_tab(selected);
    }

    /// The tabs of last time. Names and connections are in lists of their own, which versions before
    /// 2.0 did not write.
    fn load_tabs(&self) -> Vec<Place> {
        let list = |key: &NSString| {
            let saved = self.prefs.stringArrayForKey(key);
            let texts = saved.map(|s| s.iter().map(|t| t.to_string()).collect::<Vec<_>>());
            texts.unwrap_or_default().into_iter()
        };
        let mut names = list(ns_string!("tabNames"));
        let mut connections = list(ns_string!("tabConnections"));
        list(ns_string!("tabs"))
            .take(MANY)
            .map(|directory| Place {
                directory,
                name: names.next().unwrap_or_default(),
                connection: connections.next().unwrap_or_default(),
            })
            .collect()
    }

    /// Remembers the tabs for the next start. Happens all the time, because nobody announces a
    /// crash or a power cut.
    fn save_tabs(&self) {
        let mut now = (Vec::new(), 0);
        if self.settings.borrow().restore_tabs {
            now.0 = self.tabs.borrow().iter().map(|s| Place::of(s)).collect();
            now.1 = self.active.get();
        }
        if *self.saved_tabs.borrow() == now {
            return;
        }
        type Part = fn(&Place) -> &str;
        let parts: [(&NSString, Part); 3] = [
            (ns_string!("tabs"), |p| &p.directory),
            (ns_string!("tabNames"), |p| &p.name),
            (ns_string!("tabConnections"), |p| &p.connection),
        ];
        for (key, part) in parts {
            let list: Vec<_> = now.0.iter().map(|p| NSString::from_str(part(p))).collect();
            let list = NSArray::from_retained_slice(&list);
            // SAFETY: A list of strings is what the preferences can hold.
            unsafe { self.prefs.setObject_forKey(Some(&list), key) };
        }
        self.prefs
            .setInteger_forKey(now.1 as isize, ns_string!("selectedTab"));
        self.saved_tabs.replace(now);
    }

    fn add_tab(&self, directory: Option<PathBuf>) -> Option<Rc<Session>> {
        let id = self.next_id.replace(self.next_id.get() + 1);
        let notify = |id, news| match news {
            News::Terminal(Event::Wakeup) => on_main(move |app| app.output(id)),
            News::Terminal(event) => on_main(move |app| app.session_event(id, event)),
            News::Program(signal) => on_main(move |app| app.program_says(id, signal)),
        };
        let color_code = self.settings.borrow().color_code;
        let size = self.view.grid_size();
        match Session::spawn(id, size, directory, None, color_code, notify) {
            Ok(session) => {
                self.tabs.borrow_mut().push(Rc::new(session));
                self.select_tab(self.tabs.borrow().len() - 1);
                self.active()
            }
            Err(e) => {
                let reason = e.to_string();
                from_run_loop(move |app| {
                    ui::inform(app.mtm, "The shell could not be started.", &reason);
                });
                None
            }
        }
    }

    pub fn select_tab(&self, i: usize) {
        // Whoever goes to a tab, or opens one, wants to do something there. Those who are signing in
        // get the rest of the tour after that, whichever tab they are in.
        if self.tour.is_open() {
            self.tour.end();
        }
        if i < self.tabs.borrow().len() {
            self.leave_tab();
            self.turn_to(i, self.active());
        }
    }

    /// Before another tab is the selected one. What an input method has not finished yet still
    /// belongs to this one, and ends as soon as the keyboard goes back to the terminal.
    fn leave_tab(&self) {
        self.ask_line.leave();
        self.home_line.leave();
        if !self.pods.has_focus() {
            self.focus_terminal();
        }
    }

    /// `before` is the tab that was selected, unless it is gone.
    fn turn_to(&self, i: usize, before: Option<Rc<Session>>) {
        self.active.set(i);
        let now = self.active();
        let is_same = before.as_ref().map(|s| s.id) == now.as_ref().map(|s| s.id);
        if !is_same {
            // Another tab can be about another cluster, and has printed something else.
            self.pods.close();
            self.search_line.close();
            // Otherwise they hear about it when the window gets the keyboard.
            if self.window.isKeyWindow() {
                if let Some(s) = before {
                    s.focus_changed(false);
                }
                if let Some(s) = now {
                    s.focus_changed(true);
                }
            }
        }
        if self.ns_app().isActive() && self.is_shown() {
            self.seen();
        }
        if !self.pods.has_focus() {
            self.focus_terminal();
        }
        self.ask_line.update();
        self.ask_line.selected();
        self.home_line.update();
        self.home_line.selected();
        self.watch_password();
        self.view.request_frame();
        self.update_labels();
    }

    pub fn cycle_tab(&self, step: isize) {
        let n = self.tabs.borrow().len() as isize;
        if n > 1 {
            self.select_tab((self.active.get() as isize + step).rem_euclid(n) as usize);
        }
    }

    /// Closes a tab, after asking if a program is still running in it and the user wants that.
    pub fn close_tab_at(&self, i: usize) {
        let Some(session) = self.tabs.borrow().get(i).cloned() else {
            return;
        };
        let ask = self.settings.borrow().confirm_close;
        let busy = session.busy().filter(|_| ask);
        if busy.is_none_or(|name| {
            let question = match &*name {
                NAMELESS => "Close the tab with a running program?".into(),
                name => format!("Close the tab with “{name}”?"),
            };
            ui::confirm(
                self.mtm,
                &question,
                "The program is still running and will be ended.",
                "Close",
            )
        }) {
            self.remove_tab(session.id);
        }
    }

    fn remove_tab(&self, id: u64) {
        let Some(i) = self.tabs.borrow().iter().position(|s| s.id == id) else {
            return;
        };
        if i != self.active.get() {
            // Whoever types something meanwhile goes on with that.
            self.end_tab(i);
            return self.update_labels();
        }
        self.leave_tab();
        self.pods.close();
        self.search_line.close();
        self.end_tab(i);
        if self.tabs.borrow().is_empty() {
            // Whoever closes everything wants to begin anew.
            self.tour.end();
            self.save_tabs();
            if self.is_full_screen() {
                // See `toggle`. Without the window, its space would stay there empty.
                self.ns_app().hide(None);
            } else {
                self.window.orderOut(None);
            }
            return;
        }
        self.turn_to(self.active.get(), None);
    }

    /// Ends all tabs, because the window closes.
    fn end_all(&self) {
        self.tour.end();
        self.leave_tab();
        self.pods.close();
        self.search_line.close();
        // In the loop itself, the list would stay borrowed.
        let count = self.tabs.borrow().len();
        for i in (0..count).rev() {
            self.end_tab(i);
        }
        self.ask_line.update();
        self.home_line.update();
        self.save_tabs();
    }

    /// Takes a tab out of the list and ends what belongs to it.
    fn end_tab(&self, i: usize) {
        let removed = self.tabs.borrow_mut().remove(i);
        let (id, left) = (removed.id, self.tabs.borrow().len());
        self.active.set(selected_after(i, self.active.get(), left));
        self.ask_line.forget(id);
        self.home_line.forget(id);
        {
            let mut closed = self.closed_tabs.borrow_mut();
            closed.push((i, Place::of(&removed)));
            if closed.len() > CLOSED {
                closed.remove(0);
            }
        }
        if removed.activity.borrow().unseen {
            notices::withdraw(id);
            self.show_marks();
        }
    }

    /// Asks before ending running programs. `verb` names the button, and `house` says whether
    /// Home Assistant would stop halfway as well.
    fn may_end_all(&self, verb: &str, house: bool) -> bool {
        let busy: Vec<String> = self.tabs.borrow().iter().filter_map(|s| s.busy()).collect();
        what_ends(verb, &busy, house)
            .is_none_or(|(question, detail)| ui::confirm(self.mtm, &question, &detail, verb))
    }

    pub fn resize_sessions(&self, size: GridSize) {
        if self.grid.replace(size) != size {
            for session in &*self.tabs.borrow() {
                session.resize(size);
            }
        }
    }

    pub fn trim_sessions(&self) {
        for session in &*self.tabs.borrow() {
            // Nobody draws tabs in the background, so they would not report any more output.
            session.acknowledge();
            session.trim();
        }
        // The last output before that may have been the end of a command.
        self.watch_commands();
    }

    // Events from the sessions

    fn output(&self, id: u64) {
        if self.active().is_some_and(|s| s.id == id) {
            self.view.request_frame();
            self.search_line.output();
            // What asks for a password shows that only after it has switched the echo off.
            self.watch_password();
        }
        self.view.trim_later();
        // A command may have changed the directory or started a program. Looking a moment later
        // catches the result and keeps the effort low while a program prints a lot.
        if !self.labels_due.replace(true) {
            let soon = dispatch2::DispatchTime::NOW.time(150_000_000);
            let _ = DispatchQueue::main().after(soon, || {
                if let Some(app) = try_app() {
                    app.labels_due.set(false);
                    // Commands change files, and the prompt after them says that they are done.
                    let running = || app.active().is_some_and(|s| s.running().is_some());
                    if !app.typing.get() || running() {
                        app.git.borrow_mut().touch();
                    }
                    app.watch_commands();
                    app.update_labels();
                    app.watch_password();
                }
            });
        }
    }

    /// Nobody else reads along on the keyboard as long as a password is typed into the terminal.
    pub fn watch_password(&self) {
        let session = self.active().filter(|_| self.view.has_keyboard());
        let hides = session.is_some_and(|s| s.hides_typing());
        self.secure_input.set(hides);
    }

    pub fn has_secure_input(&self) -> bool {
        self.secure_input.is_on()
    }

    // Calling the user

    /// Finds out which commands have ended.
    fn watch_commands(&self) {
        let tabs = self.tabs.borrow().clone();
        let mut unsure = false;
        for session in &tabs {
            let running = session.running();
            let change = session.activity.borrow_mut().watch(running, Instant::now());
            session.watch_connection(matches!(change, Change::Over(_)));
            match change {
                Change::None => {}
                Change::Unsure => unsure = true,
                Change::Over(call) => {
                    session.tidy_keyboard();
                    if let Some(call) = call {
                        self.call_user(session, call);
                    }
                }
            }
        }
        if unsure && !self.look_again.replace(true) {
            let soon = dispatch2::DispatchTime::NOW.time(activity::PAUSE.as_nanos() as i64);
            let _ = DispatchQueue::main().after(soon, || {
                app().look_again.set(false);
                app().watch_commands();
            });
        }
    }

    fn program_says(&self, id: u64, signal: Signal) {
        let Some(session) = self.session(id) else {
            return;
        };
        let call = match signal {
            Signal::AsksForStatus => return session.write(signals::STATUS_ANSWER),
            Signal::Status(status) => {
                let resting = matches!(status.state, State::Idle | State::Done | State::Error);
                let assistant = self.settings.borrow().assistant;
                let app = assistant.zip(status.app.as_deref());
                if resting && app.is_some_and(|(assistant, app)| assistant.is_called(app)) {
                    self.limits.borrow_mut().touch();
                }
                session.activity.borrow_mut().report(status)
            }
            Signal::Message { title, text } => {
                session.take_message();
                // This is how Codex says that it is done.
                let assistant = self.settings.borrow().assistant;
                if assistant.is_some_and(|a| session.running().as_deref() == Some(a.program())) {
                    self.limits.borrow_mut().touch();
                }
                Some(Call {
                    title: title.unwrap_or_else(|| shown(&session.label())),
                    text,
                })
            }
        };
        if let Some(call) = call {
            self.call_user(&session, call);
        }
    }

    /// Marks a tab, and shows a message if the whole app is out of sight.
    fn call_user(&self, session: &Session, call: Call) {
        let in_front = self.is_shown() && self.ns_app().isActive();
        if in_front && self.active().is_some_and(|s| s.id == session.id) {
            return;
        }
        let mut activity = session.activity.borrow_mut();
        activity.unseen = true;
        let notify = !in_front && self.settings.borrow().notify;
        if notify && activity.may_call(Instant::now()) {
            let home = std::env::var("HOME").unwrap_or_default();
            let place = session.shell_directory().unwrap_or_default();
            let place = session::shorten(&place.to_string_lossy(), &home);
            notices::show(session.id, call, place);
        }
        drop(activity);
        self.show_marks();
    }

    /// The user looks at the selected tab, so its mark has done its job.
    fn seen(&self) {
        let Some(session) = self.active() else { return };
        if std::mem::take(&mut session.activity.borrow_mut().unseen) {
            notices::withdraw(session.id);
            self.show_marks();
        }
    }

    fn show_marks(&self) {
        let unseen = |s: &Rc<Session>| s.activity.borrow().unseen;
        let count = self.tabs.borrow().iter().filter(|s| unseen(s)).count();
        let text = (count > 0).then(|| NSString::from_str(&count.to_string()));
        self.ns_app().dockTile().setBadgeLabel(text.as_deref());
        if let Some(icon) = &*self.menu_icon.borrow() {
            draw_menu_icon(icon, self.mtm, count > 0);
        }
        self.update_labels();
    }

    /// Opens the tab a message came from, or just the window if it is gone.
    pub fn show_tab(&self, id: Option<u64>) {
        let place = self.tabs.borrow().iter().position(|s| Some(s.id) == id);
        if let Some(i) = place {
            self.select_tab(i);
        }
        self.show();
    }

    pub fn set_notify(&self, on: bool) {
        self.change(|s| s.notify = on);
        if on {
            notices::ask(|granted| {
                if !granted {
                    from_run_loop(|app| {
                        ui::inform(
                            app.mtm,
                            "macOS does not allow Crust to show messages.",
                            "You can change that in System Settings under Notifications.",
                        );
                    });
                }
            });
        }
    }

    fn session_event(&self, id: u64, event: Event) {
        let Some(session) = self.session(id) else {
            return;
        };
        match event {
            Event::Title(_) | Event::ResetTitle => {
                session.take_title();
                self.update_labels();
            }
            Event::PtyWrite(text) => session.write(text.into_bytes()),
            Event::ColorRequest(index, format) => {
                session.write(format(color_reply(index, &session)).into_bytes());
            }
            Event::TextAreaSizeRequest(format) => {
                session.write(format(self.grid.get().into()).into_bytes());
            }
            Event::ClipboardStore(_, text) => set_pasteboard(&text),
            Event::Bell => {
                session.take_bell();
                NSBeep();
                // Whoever has something better to say than that says it, too.
                if !session.activity.borrow().unseen {
                    let title = shown(&session.label());
                    let text = "Rang the bell".into();
                    self.call_user(&session, Call { title, text });
                }
            }
            Event::ChildExit(_) | Event::Exit => self.remove_tab(id),
            _ => {}
        }
    }

    fn update_labels(&self) {
        let tab = |s: &Rc<Session>| Tab {
            id: s.id,
            label: s.label(),
            mark: s.activity.borrow().unseen,
            ports: s.ports.borrow().clone(),
        };
        let tabs: Vec<Tab> = self.tabs.borrow().iter().map(tab).collect();
        if let Some(tab) = tabs.get(self.active.get()) {
            self.window.setTitle(&NSString::from_str(&tab.label));
        }
        self.tab_bar.update(tabs, self.active.get());
        self.save_tabs();
        self.watch_git();
        self.watch_kube();
    }

    /// Notes a key press. `entered` says whether it has started a command.
    pub fn typed(&self, entered: bool) {
        self.typing.set(!entered);
        if entered {
            self.git.borrow_mut().touch();
            if let Some(session) = self.active() {
                session.entered();
                self.ask_line.entered(&session);
            }
            // Not everything prints something after a password.
            let soon = dispatch2::DispatchTime::NOW.time(150_000_000);
            let _ = DispatchQueue::main().after(soon, || {
                if let Some(app) = try_app() {
                    app.watch_password();
                }
            });
        }
    }

    /// The cluster the next command of a tab would go to. On a server nobody knows which one it is,
    /// and showing the one of this Mac would be worse than nothing.
    pub fn kube_context(&self, session: &Session) -> Option<kube::Context> {
        if !self.settings.borrow().kube || session.is_elsewhere() {
            return None;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let directory = session.shell_directory().unwrap_or_default();
        let setting = session.kubeconfig()?;
        self.kube.borrow_mut().look(&setting, &home, &directory)
    }

    /// Keeps the cluster in the status bar up to date.
    fn watch_kube(&self) {
        let session = self.active().filter(|_| self.settings.borrow().status_bar);
        let context = session.and_then(|s| self.kube_context(&s));
        self.status_bar.set_kube(context);
        if self.pods.is_open() {
            self.pods.follow(self.place_of_pods());
        }
    }

    /// Where the pods of the cluster in the status bar are.
    pub fn place_of_pods(&self) -> Option<pods::Place> {
        let session = self
            .active()
            .filter(|_| self.settings.borrow().status_bar)?;
        let context = self.kube_context(&session)?;
        let namespace = context.namespace.clone().filter(|n| !n.is_empty());
        Some(pods::Place {
            cluster: context.short_name(),
            namespace: namespace.unwrap_or("default".into()),
            is_production: context.is_production(),
            context: context.name,
            kubeconfig: session.kubeconfig().unwrap_or_default(),
            directory: session.shell_directory().unwrap_or_default(),
        })
    }

    /// Keeps the branch in the status bar up to date, as long as somebody can see it.
    fn watch_git(&self) {
        let visible = self
            .window
            .occlusionState()
            .contains(NSWindowOcclusionState::Visible);
        let Some(session) = self.active() else {
            return;
        };
        if !visible || !self.settings.borrow().status_bar {
            return;
        }
        // On a server or in a pod, the branch of this Mac would be the wrong one.
        let is_far = session.is_elsewhere() || session.far().is_some();
        let directory = session.directory().filter(|_| !is_far);
        let last = self.git.borrow_mut().last(directory.as_deref());
        if let Some(summary) = last {
            self.status_bar.set_git(summary);
        } else {
            let soon = dispatch2::DispatchTime::NOW.time(git::MOMENT.as_nanos() as i64);
            let _ = DispatchQueue::main().after(soon, || {
                if let Some(app) = try_app() {
                    app.watch_git();
                }
            });
        }
        let Some(directory) = directory else { return };
        let in_use = self.window.isKeyWindow();
        if !self.git.borrow_mut().ask(&directory, in_use) {
            return;
        }
        std::thread::spawn(move || {
            let summary = git::summarize(&directory, git::PATIENCE);
            on_main(move |app| {
                app.git.borrow_mut().answered(&directory, summary);
                // By now it may be another tab or directory, so this finds out what to show.
                app.watch_git();
            });
        });
    }

    /// Keeps the limits of the assistant in the status bar up to date. Only called while somebody can
    /// see it.
    fn watch_limits(&self) {
        let (assistant, wanted) = {
            let s = self.settings.borrow();
            (s.assistant, s.assistant.is_some() && s.limits)
        };
        let known = match self.limits_answer.get() {
            limits::Answer::Known(limits) if wanted => limits,
            _ => Limits::default(),
        };
        let now = known.at(NSDate::now().timeIntervalSince1970());
        self.status_bar
            .set_limits(assistant.unwrap_or_default(), now);
        if now != known {
            self.limits.borrow_mut().touch();
        }
        let waits = self.tour.waits();
        if waits {
            self.limits.borrow_mut().touch();
        }
        if wanted || waits {
            self.ask_limits();
        }
    }

    /// Asks the assistant for its limits, if it is time. The answer also tells whether it is there.
    fn ask_limits(&self) {
        let (assistant, chosen) = {
            let s = self.settings.borrow();
            (s.assistant, s.assistant_path().to_string())
        };
        let Some(assistant) = assistant else { return };
        if !self.limits.borrow_mut().is_due(Instant::now()) {
            return;
        }
        std::thread::spawn(move || {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
            let answer = limits::ask(assistant, &chosen, &home);
            on_main(move |app| app.limits_answered(assistant, &chosen, answer));
        });
    }

    /// Says so if nothing is left of a limit, and when it will be back.
    pub fn used_up(&self) -> Option<String> {
        let limits::Answer::Known(limits) = self.limits_answer.get() else {
            return None;
        };
        let now = NSDate::now().timeIntervalSince1970();
        let used = limits.at(now).used_up()?;
        let mut text = format!("The {} is used up.", used.name().to_lowercase());
        if let Some(at) = used.resets {
            let clock = NSDateFormatter::new();
            // A time alone would be wrong for another day.
            let soon = at - now < 20.0 * 3600.0;
            let parts = if soon {
                ns_string!("jmm")
            } else {
                ns_string!("Mdjmm")
            };
            clock.setLocalizedDateFormatFromTemplate(parts);
            let at = clock.stringFromDate(&NSDate::dateWithTimeIntervalSince1970(at));
            text += &format!(" It is back {} {at}.", if soon { "at" } else { "on" });
        }
        Some(text)
    }

    /// The assistant is done with a question from the line, which has cost something. In another
    /// tab, or out of sight, the user has to hear about it.
    pub fn answered(&self, id: u64, news: String) {
        self.limits.borrow_mut().touch();
        if let Some(session) = self.session(id) {
            let call = Call {
                title: shown(&session.label()),
                text: news,
            };
            self.call_user(&session, call);
        }
    }

    pub fn limits_answer(&self) -> limits::Answer {
        self.limits_answer.get()
    }

    /// Looks again whether the assistant can be used, unless that is known already.
    pub fn check_assistant(&self) {
        if !matches!(self.limits_answer.get(), limits::Answer::Known(_)) {
            self.limits.take();
            self.ask_limits();
        }
    }

    /// Asks there right away, so that the settings can tell whether it works.
    pub fn set_assistant_path(&self, path: &str) {
        if self.settings.borrow().assistant_path() != path {
            self.change(|s| s.set_assistant_path(path));
            self.ask_limits_again();
        }
    }

    pub fn set_assistant(&self, assistant: Option<Assistant>) {
        if self.settings.borrow().assistant != assistant {
            self.change(|s| s.assistant = assistant);
            self.ask_limits_again();
        }
    }

    /// Puts the command that signs in at the prompt of a new tab.
    pub fn sign_in(&self) {
        let command = {
            let s = self.settings.borrow();
            s.assistant
                .map(|a| a.command(s.assistant_path(), a.login()))
        };
        self.show();
        let is_in_tour = self.tour.is_open();
        if let Some((tab, command)) = self.add_tab(None).zip(command) {
            tab.connection.borrow_mut().prepare(command);
        }
        if is_in_tour {
            self.tour.leave_to_sign_in();
        }
    }

    /// Forgets the last answer, which was from somebody else.
    fn ask_limits_again(&self) {
        self.limits.take();
        self.limits_answer.take();
        self.show_limits();
        self.ask_limits();
    }

    fn show_limits(&self) {
        self.watch_limits();
        self.refresh_settings();
    }

    fn limits_answered(&self, assistant: Assistant, chosen: &str, answer: limits::Answer) {
        let asked = {
            let s = self.settings.borrow();
            s.assistant == Some(assistant) && s.assistant_path() == chosen
        };
        if !asked {
            return;
        }
        self.limits.borrow_mut().answered();
        let before = self.limits_answer.get();
        let answer = before.followed_by(answer, NSDate::now().timeIntervalSince1970());
        if answer == before {
            return;
        }
        self.limits_answer.set(answer);
        self.show_limits();
        if self.tour.waits() && matches!(answer, limits::Answer::Known(_)) {
            self.tour.begin(Stop::Ask);
        }
    }

    // Home Assistant

    pub fn home_state(&self) -> home::State {
        self.home_state.borrow().clone()
    }

    /// How the two addresses are, the one at home first.
    pub fn home_marks(&self) -> [home::Mark; 2] {
        self.home_marks.borrow().clone()
    }

    fn set_home_state(&self, state: home::State, marks: [home::Mark; 2]) {
        // What is still on its way was about something else.
        self.home_checks.set(self.home_checks.get() + 1);
        self.home_check.take();
        self.show_home_state(state, marks);
    }

    fn show_home_state(&self, state: home::State, marks: [home::Mark; 2]) {
        self.home_state.replace(state);
        self.home_marks.replace(marks);
        self.refresh_settings();
    }

    /// Takes the addresses the way the user has written them, the one at home and the one from
    /// everywhere else. Nothing removes one, and what cannot be one leaves the old ones in place.
    pub fn set_home_servers(&self, inside: &str, outside: &str) {
        let addresses = [
            (inside, Address::parse(inside)),
            (outside, Address::parse_outside(outside)),
        ];
        let is_wrong = |(text, address): &(&str, Option<Address>)| {
            address.is_none() && !text.trim().is_empty()
        };
        if let Some((text, _)) = addresses.iter().find(|a| is_wrong(a)) {
            let marks = addresses.each_ref().map(|address| match is_wrong(address) {
                true => home::Mark::NoAddress,
                false => home::Mark::None,
            });
            let state = home::State::NoAddress(text.trim().into());
            self.home_typo.replace(Some((state, marks)));
            return self.check_home();
        }
        let [inside, outside] = addresses.map(|(_, a)| a.map(|a| a.base()).unwrap_or_default());
        let (new_inside, new_outside) = {
            let s = self.settings.borrow();
            (s.home_server != inside, s.home_outside != outside)
        };
        let was_at_home = self.is_at_home();
        let was_wrong = self.home_typo.take().is_some();
        if new_inside || new_outside || was_wrong {
            self.forget_home_state();
            self.change(|s| {
                // With a single address it did not matter which network it was, and older versions
                // have remembered some it only works in through a VPN.
                if new_inside || new_outside && s.home_outside.is_empty() {
                    s.home_networks.clear();
                }
                (s.home_server, s.home_outside) = (inside, outside);
            });
            // Whoever only adds the address for elsewhere may well be there.
            if new_outside && !new_inside && !was_at_home {
                self.check_home();
            } else {
                self.try_new_home();
            }
        }
    }

    /// Nothing removes it.
    pub fn set_home_token(&self, token: &str) {
        let (_, marks) = self.home_typo.borrow().clone().unwrap_or_default();
        let has_token = !token.is_empty();
        if has_token && !vault::is_token(token) {
            return self.set_home_state(home::State::NoToken, marks);
        }
        // Leaving the field and the window tells about the same one again.
        let is_same = |(_, before): &(u64, String)| before == token;
        if self.home_token.borrow().as_ref().is_some_and(is_same) {
            return;
        }
        self.set_home_state(home::State::Trying, marks);
        let (number, token) = (self.home_checks.get(), token.to_string());
        self.home_token.replace(Some((number, token.clone())));
        let vault = self.vault.clone();
        self.keeper.exec_async(move || {
            let is_done = match has_token {
                true => vault.save(&token),
                false => vault.remove(),
            };
            on_main(move |app| app.home_token_kept(number, is_done));
        });
    }

    /// Only now the settings may say that there is a token, or that there is none any more.
    fn home_token_kept(&self, number: u64, is_done: bool) {
        let is_it = |token: &mut (u64, String)| token.0 == number;
        let Some((_, token)) = self.home_token.borrow_mut().take_if(is_it) else {
            return;
        };
        self.forget_home_state();
        if is_done {
            self.change(|s| s.home_token = !token.is_empty());
            self.try_new_home();
        } else {
            let state = home::State::Bad(home::Failure::Keychain);
            self.set_home_state(state, self.home_marks());
        }
        if let Some(window) = self.settings_window.get() {
            window.home_token_kept(&token);
        }
    }

    /// Whether a token is on its way into the keychain, or out of it.
    pub fn is_keeping_home_token(&self) -> bool {
        self.home_token.borrow().is_some()
    }

    /// Back to what there is to say without asking anybody.
    fn forget_home_state(&self) {
        let (state, marks) = self.home_typo.borrow().clone().unwrap_or_default();
        self.home_state.replace(state);
        self.home_marks.replace(marks);
        self.home_check.take();
    }

    /// Whether this is the network in which the address for home is good.
    pub fn is_at_home(&self) -> bool {
        self.is_home(network::router().as_deref())
    }

    /// The same for the network with this router.
    fn is_home(&self, router: Option<&str>) -> bool {
        let claimed = self.home_claimed.borrow();
        let is_claimed = claimed.as_ref().is_some_and(|c| Some(&*c.router) == router);
        is_claimed || self.settings.borrow().is_at_home(router)
    }

    /// The user says so. That counts until the address for home has worked, because then Crust
    /// knows the network, or until Crust ends.
    pub fn claim_home(&self) {
        self.claim(true);
    }

    fn claim(&self, is_said: bool) {
        let router = network::router();
        // What was said stays, also if something is typed later.
        let before = self.home_claimed.take();
        let before = before.filter(|c| c.is_said && Some(&c.router) == router.as_ref());
        let claim = before.or(router.map(|router| Claim { router, is_said }));
        self.home_claimed.replace(claim);
        self.check_home();
    }

    /// As long as the address for home has not worked anywhere, whoever has just typed something
    /// wants to know whether it does here.
    fn try_new_home(&self) {
        let is_new = self.settings.borrow().home_networks.is_empty();
        if is_new {
            self.claim(false);
        } else {
            self.check_home();
        }
    }

    /// Tries whether Home Assistant can be reached and takes the token, for the settings. A network
    /// in which the address for home works is remembered, if it can be the one at home.
    pub fn check_home(&self) {
        let typo = self.home_typo.borrow().clone();
        if let Some((state, marks)) = typo {
            return self.set_home_state(state, marks);
        }
        // That ends with a check.
        if self.is_keeping_home_token() {
            return self.set_home_state(home::State::Trying, Default::default());
        }
        let router = network::router();
        let is_at_home = self.is_home(router.as_deref());
        let Some(home) = self.settings.borrow().home() else {
            return self.set_home_state(home::State::Empty, Default::default());
        };
        // One at a time is enough. Each of them asks the keychain, and a locked one the user.
        let about = Some((home.clone(), is_at_home, router.clone()));
        if *self.home_check.borrow() == about {
            return;
        }
        // What has worked before may stay until it is known to be different.
        let state = match self.home_state() {
            good @ home::State::Good(_) => good,
            _ => home::State::Trying,
        };
        self.set_home_state(state, self.new_marks(home.marks(is_at_home, &[], false)));
        self.home_check.replace(about);
        let (number, vault) = (self.home_checks.get(), self.vault.clone());
        std::thread::spawn(move || {
            let tell = |tried: &[home::Tried], is_done: bool| {
                let (home, tried, router) = (home.clone(), tried.to_vec(), router.clone());
                on_main(move |app| {
                    if app.home_checks.get() == number {
                        let marks = home.marks(is_at_home, &tried, is_done);
                        if marks[0] == home::Mark::Good
                            && let Some(router) = router
                        {
                            app.remember_home(router);
                        }
                        let state = match home::sum(&tried) {
                            Ok(way) => home::State::Good(way),
                            Err(failure) if is_done => home::State::Bad(failure),
                            Err(_) => app.home_state(),
                        };
                        app.show_home_state(state, app.new_marks(marks));
                    }
                });
            };
            match vault.read() {
                Some(token) => home::check(&home.clone().ways(is_at_home), &token, tell),
                None => tell(&[], true),
            }
            on_main(move |app| app.home_checked(number));
        });
    }

    /// It has told all there is, and the next one may begin.
    fn home_checked(&self, number: u64) {
        if self.home_checks.get() == number {
            self.home_check.take();
        }
    }

    /// The same for the marks: they only change once something else is known.
    fn new_marks(&self, mut marks: [home::Mark; 2]) -> [home::Mark; 2] {
        for (new, old) in marks.iter_mut().zip(self.home_marks()) {
            if *new == home::Mark::Trying && old == home::Mark::Good {
                *new = old;
            }
        }
        marks
    }

    /// The address for home has worked in this network. Through a VPN for single networks it does
    /// that anywhere, and back there without the VPN it may belong to somebody else. So that alone is
    /// not enough, unless the user has said that this is home.
    fn remember_home(&self, router: String) {
        let is_known = self.settings.borrow().is_at_home(Some(&router));
        let is_said = |c: &Claim| c.is_said && c.router == router;
        if is_known || self.home_claimed.borrow().as_ref().is_some_and(is_said) {
            return self.keep_home(router);
        }
        let Some(address) = Address::parse(&self.settings.borrow().home_server) else {
            return;
        };
        let number = self.home_checks.get();
        std::thread::spawn(move || {
            let (name, port) = address.target();
            let is_direct = network::is_direct(name, port);
            // This Mac may be in another one by now.
            let is_home = is_direct && network::router().as_ref() == Some(&router);
            on_main(move |app| {
                if app.home_checks.get() != number {
                    return;
                }
                if is_home {
                    app.keep_home(router);
                } else if app.home_claimed.take().is_some() {
                    // From now on it is a strange one, and the settings offer to say otherwise.
                    app.check_home();
                }
            });
        });
    }

    fn keep_home(&self, router: String) {
        self.home_claimed.take();
        if !self.settings.borrow().is_at_home(Some(&router)) {
            self.change(|s| s.home_networks.push(router));
        }
    }

    // Window events

    /// The status bar only costs time while somebody can see it.
    fn visibility_changed(&self) {
        let visible = self
            .window
            .occlusionState()
            .contains(NSWindowOcclusionState::Visible);
        if !visible {
            if let Some(timer) = self.timer.take() {
                timer.invalidate();
            }
            // A window that is merely covered still shows up in Mission Control.
            if !self.window.isVisible() {
                self.view.release_buffers();
            }
        } else if self.timer.borrow().is_none() {
            self.sampler.borrow_mut().restart();
            self.measure();
            let block = RcBlock::new(|_: NonNull<NSTimer>| app().measure());
            let timer = unsafe {
                NSTimer::scheduledTimerWithTimeInterval_repeats_block(INTERVAL, true, &block)
            };
            timer.setTolerance(INTERVAL / 5.0);
            self.timer.replace(Some(timer));
            self.view.request_frame();
        }
    }

    fn measure(&self) {
        if self.settings.borrow().status_bar {
            self.status_bar.push(self.sampler.borrow_mut().sample());
        }
        if self.settings.borrow().status_bar || self.tour.waits() {
            self.watch_limits();
        }
        for session in &*self.tabs.borrow() {
            session.ports.replace(ports::listening(session.shell()));
        }
        self.update_labels();
    }

    fn focus_changed(&self, focused: bool) {
        if focused {
            self.seen();
            self.tour.come_back();
            // Signing in happens in the browser.
            if self.tour.waits() {
                self.check_assistant();
            }
        } else {
            self.tour.stop_recording();
        }
        if let Some(session) = self.active() {
            session.focus_changed(focused);
        }
        // Whoever has the keyboard now may need what this keeps away from them.
        match focused {
            true => self.watch_password(),
            false => self.secure_input.set(false),
        }
        self.view.request_frame();
    }
}

/// Turns App Nap off. macOS would otherwise slow the app down and hold back its timers as soon as
/// the window is hidden, while programs keep running in it and the hotkey has to react at once.
/// The Mac itself may still go to sleep.
fn stay_awake() {
    let options = NSActivityOptions::UserInitiatedAllowingIdleSystemSleep;
    let reason = NSString::from_str("Programs run in the terminal");
    let activity = NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &reason);
    // It lasts for as long as the object lives, which is until the app quits.
    std::mem::forget(activity);
}

define_class!(
    // SAFETY: NSObject has no requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "CrustDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _: &NSNotification) {
            stay_awake();
            if let Err(e) = App::start(self.mtm(), self) {
                ui::inform(self.mtm(), "Crust cannot start.", &e);
                NSApplication::sharedApplication(self.mtm()).terminate(None);
            }
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _: &NSApplication) -> NSApplicationTerminateReply {
            let may_quit =
                |a: &App| a.is_restarting.get() || a.may_end_all("Quit", home::is_busy());
            if try_app().is_none_or(may_quit) {
                // The size of the window is about to be saved.
                if let Some(app) = try_app() {
                    app.tour.end();
                }
                if let Some(app) = try_app().filter(|a| !a.tabs.borrow().is_empty()) {
                    app.save_tabs();
                }
                NSApplicationTerminateReply::TerminateNow
            } else {
                NSApplicationTerminateReply::TerminateCancel
            }
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _: &NSApplication, _visible: bool) -> bool {
            app().show();
            false
        }

        #[unsafe(method(applicationDidHide:))]
        fn did_hide(&self, _: &NSNotification) {
            if let Some(app) = try_app() {
                app.view.release_buffers();
            }
        }

        #[unsafe(method(applicationWillUnhide:))]
        fn will_unhide(&self, _: &NSNotification) {
            if let Some(app) = try_app() {
                app.view.draw_now();
            }
        }

        /// Switching to the app with Command-Tab should bring the window back as well.
        #[unsafe(method(applicationDidBecomeActive:))]
        fn did_become_active(&self, _: &NSNotification) {
            if let Some(app) = try_app()
                && !app.without_terminal.take()
                && (!app.window.isVisible() || app.tabs.borrow().is_empty())
                && app.toggle.get().is_none()
            {
                if is_login(&app.in_background) {
                    // Not a person but the login has brought it to the front.
                    app.ns_app().hide(None);
                } else if app.window.isVisible() || app.other_windows() == 0 {
                    // Either it has no tab, or there is nothing else to come back to.
                    app.show();
                }
            }
        }

        #[unsafe(method(applicationDidResignActive:))]
        fn did_resign_active(&self, _: &NSNotification) {
            if let Some(app) = try_app() {
                app.resigned();
            }
        }

        #[unsafe(method(applicationSupportsSecureRestorableState:))]
        fn supports_secure_restorable_state(&self, _: &NSApplication) -> bool {
            true
        }
    }

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _: &NSWindow) -> bool {
            // What Home Assistant has begun goes on, because Crust does.
            let close = app().may_end_all("Close", false);
            if close {
                app().end_all();
            }
            close
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, _: &NSNotification) {
            app().focus_changed(true);
        }

        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _: &NSNotification) {
            app().focus_changed(false);
        }

        #[unsafe(method(windowDidChangeOcclusionState:))]
        fn window_did_change_occlusion_state(&self, _: &NSNotification) {
            app().visibility_changed();
        }

        #[unsafe(method(windowDidEnterFullScreen:))]
        fn window_did_enter_full_screen(&self, _: &NSNotification) {
            app().tab_bar.setNeedsDisplay(true);
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn window_did_exit_full_screen(&self, _: &NSNotification) {
            app().tab_bar.setNeedsDisplay(true);
            effects::set_blur(&app().window, app().settings().blur);
            app().tour.left_full_screen();
        }
    }

    impl Delegate {
        #[unsafe(method(newTab:))]
        fn new_tab(&self, _: Option<&AnyObject>) {
            app().new_tab();
        }

        /// Command-W closes whatever is in front, which can also be the settings window.
        #[unsafe(method(closeTab:))]
        fn close_tab(&self, _: Option<&AnyObject>) {
            let app = app();
            match app.ns_app().keyWindow() {
                Some(w) if *w != *app.window => w.performClose(None),
                _ if app.is_shown() => app.close_tab_at(app.active.get()),
                // Nobody sees what would be closed.
                _ => {}
            }
        }

        #[unsafe(method(reopenTab:))]
        fn reopen_tab(&self, _: Option<&AnyObject>) {
            app().reopen_tab();
        }

        #[unsafe(method(renameTab:))]
        fn rename_tab(&self, _: Option<&AnyObject>) {
            app().come_forward();
            app().tab_bar.edit(app().active.get());
        }

        #[unsafe(method(nextTab:))]
        fn next_tab(&self, _: Option<&AnyObject>) {
            app().cycle_tab(1);
        }

        #[unsafe(method(previousTab:))]
        fn previous_tab(&self, _: Option<&AnyObject>) {
            app().cycle_tab(-1);
        }

        #[unsafe(method(selectTab:))]
        fn select_tab(&self, item: &NSMenuItem) {
            app().come_forward();
            app().select_tab(item.tag() as usize);
        }

        #[unsafe(method(showTerminal:))]
        fn show_terminal(&self, _: Option<&AnyObject>) {
            app().show();
        }

        #[unsafe(method(openSettings:))]
        fn open_settings(&self, _: Option<&AnyObject>) {
            // One of the lines may say that this is where to go on.
            let app = app();
            let missing = app.ask_line.phase() == Some(Phase::Notice(Notice::NotFound));
            let refused = app.home_line.chat(|c| c.is_open && c.is_refused()) == Some(true);
            let page = match (missing, refused) {
                (true, _) => Some(Page::Ai),
                (_, true) => Some(Page::Home),
                _ => None,
            };
            let page = match app.tour.stop() {
                Some(Stop::Ask) => Some(Page::Ai),
                Some(Stop::Home) => Some(Page::Home),
                _ => page,
            };
            app.open_settings(page);
        }

        #[unsafe(method(showTour:))]
        fn show_tour(&self, _: Option<&AnyObject>) {
            app().show_tour();
        }

        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            item.action().is_none_or(|action| app().may_do(action))
        }

        #[unsafe(method(ask:))]
        fn ask(&self, _: Option<&AnyObject>) {
            let app = app();
            if !app.is_shown() {
                app.show();
            }
            app.window.makeKeyWindow();
            app.home_line.close();
            app.pods.close();
            app.search_line.close();
            app.ask_line.toggle();
        }

        #[unsafe(method(askHome:))]
        fn ask_home(&self, _: Option<&AnyObject>) {
            let app = app();
            if !app.is_shown() {
                app.show();
            }
            app.window.makeKeyWindow();
            if app.ask_line.phase().is_some() {
                app.ask_line.close();
            }
            app.pods.close();
            app.search_line.close();
            app.home_line.toggle();
        }

        #[unsafe(method(find:))]
        fn find(&self, _: Option<&AnyObject>) {
            app().search(None);
        }

        #[unsafe(method(findNext:))]
        fn find_next(&self, _: Option<&AnyObject>) {
            app().search(Some(searchline::Act::Up));
        }

        #[unsafe(method(findPrevious:))]
        fn find_previous(&self, _: Option<&AnyObject>) {
            app().search(Some(searchline::Act::Down));
        }

        #[unsafe(method(showNews:))]
        fn show_news(&self, _: Option<&AnyObject>) {
            app().show_news();
        }

        #[unsafe(method(openAbout:))]
        fn open_about(&self, _: Option<&AnyObject>) {
            let ns_app = app().ns_app();
            let before = ns_app.windows();
            app().show_alone(|ns_app| ns_app.orderFrontStandardAboutPanel(None));
            // macOS makes a new panel whenever the last one has been closed.
            let mut windows = ns_app.windows().into_iter();
            if let Some(panel) = windows.find(|w| !before.containsObject(w)) {
                unsafe {
                    NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                        self,
                        sel!(aboutCloses:),
                        Some(NSWindowWillCloseNotification),
                        Some(&panel),
                    )
                };
            }
        }

        #[unsafe(method(aboutCloses:))]
        fn about_closes(&self, note: &NSNotification) {
            let center = NSNotificationCenter::defaultCenter();
            let (name, panel) = (note.name(), note.object());
            unsafe { center.removeObserver_name_object(self, Some(&name), panel.as_deref()) };
            app().window_closes();
        }

        #[unsafe(method(clearBuffer:))]
        fn clear_buffer(&self, _: Option<&AnyObject>) {
            if let Some(session) = app().active() {
                session.clear_buffer();
                app().view.request_frame();
            }
        }

        #[unsafe(method(fontBigger:))]
        fn font_bigger(&self, _: Option<&AnyObject>) {
            app().zoom_font(Some(1.0));
        }

        #[unsafe(method(fontSmaller:))]
        fn font_smaller(&self, _: Option<&AnyObject>) {
            app().zoom_font(Some(-1.0));
        }

        #[unsafe(method(fontReset:))]
        fn font_reset(&self, _: Option<&AnyObject>) {
            app().zoom_font(None);
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker) -> Retained<Delegate> {
        let this = Self::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), init] }
    }
}

fn menu_item(mtm: MainThreadMarker, title: &str, action: Sel, key: &str) -> Retained<NSMenuItem> {
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(key),
        )
    }
}

/// Leads to a new version. Without one, nobody gets to see it.
fn news_item(mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let item = menu_item(mtm, "", sel!(showNews:), "");
    item.setHidden(true);
    item
}

/// Filled as long as a tab waits for the user.
fn draw_menu_icon(icon: &NSStatusItem, mtm: MainThreadMarker, waiting: bool) {
    let Some(button) = icon.button(mtm) else {
        return;
    };
    let (symbol, name) = if waiting {
        (ns_string!("terminal.fill"), "Crust, a tab needs you")
    } else {
        (ns_string!("terminal"), "Crust")
    };
    let name = NSString::from_str(name);
    // A symbol without a color of its own, so macOS adapts it to the menu bar.
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(symbol, Some(&name));
    button.setImage(image.as_deref());
    button.setToolTip(Some(&name));
}

/// The title of a tab comes from a program and may contain anything.
fn shown(label: &str) -> String {
    signals::readable(label).unwrap_or_else(|| "Crust".into())
}

fn menu_icon(mtm: MainThreadMarker) -> Retained<NSStatusItem> {
    let icon = NSStatusBar::systemStatusBar().statusItemWithLength(NSSquareStatusItemLength);
    draw_menu_icon(&icon, mtm, false);
    let menu = NSMenu::new(mtm);
    for item in [
        menu_item(mtm, "Show Crust", sel!(showTerminal:), ""),
        news_item(mtm),
        NSMenuItem::separatorItem(mtm),
        menu_item(mtm, "Settings…", sel!(openSettings:), ","),
        menu_item(mtm, "Show Tour", sel!(showTour:), ""),
        NSMenuItem::separatorItem(mtm),
        menu_item(mtm, "Quit Crust", sel!(terminate:), "q"),
        NSMenuItem::separatorItem(mtm),
        menu_item(mtm, "About Crust", sel!(openAbout:), ""),
    ] {
        menu.addItem(&item);
    }
    icon.setMenu(Some(&menu));
    icon
}

fn build_menu(mtm: MainThreadMarker) -> MenuItems {
    let item = |title: &str, action: Sel, key: &str| menu_item(mtm, title, action, key);
    let with_shift = |title: &str, action: Sel, key: &str| {
        let item = item(title, action, key);
        item.setKeyEquivalentModifierMask(
            NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
        );
        item
    };
    let line = || NSMenuItem::separatorItem(mtm);
    let bar = NSMenu::new(mtm);
    let add = |title: &str, items: Vec<Retained<NSMenuItem>>| {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
        for i in &items {
            menu.addItem(i);
        }
        let holder = NSMenuItem::new(mtm);
        holder.setSubmenu(Some(&menu));
        bar.addItem(&holder);
        menu
    };

    let hide_others = item("Hide Others", sel!(hideOtherApplications:), "h");
    hide_others
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
    let hide = item("Hide Crust", sel!(hide:), "");
    add(
        "Crust",
        vec![
            item("About Crust", sel!(orderFrontStandardAboutPanel:), ""),
            news_item(mtm),
            line(),
            item("Settings…", sel!(openSettings:), ","),
            item("Show Tour", sel!(showTour:), ""),
            line(),
            hide.clone(),
            hide_others,
            item("Show All", sel!(unhideAllApplications:), ""),
            line(),
            item("Quit Crust", sel!(terminate:), "q"),
        ],
    );
    let ask = item("Ask…", sel!(ask:), "k");
    let home = item("Ask Home Assistant…", sel!(askHome:), "");
    let clear = item("Clear Buffer", sel!(clearBuffer:), "");
    add(
        "Shell",
        vec![
            ask.clone(),
            home.clone(),
            item("New Tab", sel!(newTab:), "t"),
            with_shift("Reopen Closed Tab", sel!(reopenTab:), "T"),
            with_shift("Rename Tab", sel!(renameTab:), "R"),
            item("Close Tab", sel!(closeTab:), "w"),
        ],
    );
    add(
        "Edit",
        vec![
            item("Copy", sel!(copy:), "c"),
            item("Paste", sel!(paste:), "v"),
            item("Select All", sel!(selectAll:), "a"),
            line(),
            item("Find…", sel!(find:), "f"),
            item("Find Next", sel!(findNext:), "g"),
            with_shift("Find Previous", sel!(findPrevious:), "G"),
            line(),
            clear.clone(),
        ],
    );
    let full_screen = item("Enter Full Screen", sel!(toggleFullScreen:), "f");
    full_screen.setKeyEquivalentModifierMask(
        NSEventModifierFlags::Command | NSEventModifierFlags::Control,
    );
    add(
        "View",
        vec![
            item("Bigger", sel!(fontBigger:), "+"),
            item("Smaller", sel!(fontSmaller:), "-"),
            item("Default Size", sel!(fontReset:), "0"),
            line(),
            full_screen,
        ],
    );
    // The function key characters AppKit uses for the arrow keys. Without Shift they jump by words.
    let mut items = vec![
        item("Minimize", sel!(performMiniaturize:), "m"),
        item("Zoom", sel!(performZoom:), ""),
        line(),
        with_shift("Previous Tab", sel!(previousTab:), "\u{f702}"),
        with_shift("Next Tab", sel!(nextTab:), "\u{f703}"),
        line(),
    ];
    for i in 1..=9 {
        let tab = item(&format!("Tab {i}"), sel!(selectTab:), &i.to_string());
        tab.setTag(i - 1);
        items.push(tab);
    }
    let window_menu = add("Window", items);

    let ns_app = NSApplication::sharedApplication(mtm);
    ns_app.setMainMenu(Some(&bar));
    ns_app.setWindowsMenu(Some(&window_menu));
    MenuItems {
        ask,
        clear,
        home,
        hide,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_login_brings_it_to_the_front_only_once() {
        let started = Cell::new(Some(Instant::now()));
        assert!(is_login(&started));
        assert!(!is_login(&started), "this is the user");
        started.set(Instant::now().checked_sub(LOGIN));
        assert!(!is_login(&started), "it has not done so in time");
    }

    #[test]
    fn closing_a_tab_keeps_the_selected_one() {
        assert_eq!(selected_after(0, 2, 3), 1);
        assert_eq!(selected_after(2, 0, 3), 0);
        assert_eq!(selected_after(1, 1, 3), 1, "the next one takes its place");
        assert_eq!(selected_after(3, 3, 3), 2, "there is none after it");
        assert_eq!(selected_after(0, 0, 0), 0);
    }

    #[test]
    fn says_what_would_end() {
        let ends = |names: &[&str], house| {
            let busy: Vec<_> = names.iter().map(|n| n.to_string()).collect();
            what_ends("Quit", &busy, house)
        };
        assert_eq!(ends(&[], false), None);
        let programs = |names: &[&str]| {
            let (question, detail) = ends(names, false).unwrap();
            assert_eq!(question, "Quit and end running programs?");
            detail
        };
        let (one, two) = (["vim", "top"], ["vim", NAMELESS, NAMELESS]);
        assert_eq!(programs(&one), "Still running: vim, top");
        assert_eq!(programs(&two), "Still running: vim, 2 more");
        assert_eq!(programs(&two[1..]), "Still running: 2 programs");
        assert_eq!(programs(&two[2..]), "Still running: a program");
        let (question, detail) = ends(&[], true).unwrap();
        assert_eq!(question, "Quit before Home Assistant is done?");
        assert!(detail.contains("halfway"));
        let (question, detail) = ends(&one, true).unwrap();
        assert_eq!(question, "Quit and end running programs?");
        assert!(detail.contains("vim, top") && detail.contains("halfway"));
    }
}
