//! Starts the real app and operates it with keyboard and mouse events of its own making.
//!
//! It opens a window and takes the keyboard for about a minute, so it needs an unlocked screen and
//! only runs on request:
//!   CRUST_UI_TEST=<folder for screenshots> cargo test --test ui
//! Settings go to a separate preferences domain and are removed at the end. The shell reads its
//! configuration from an empty folder, so the commands typed here stay out of your history.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::TermMode;
use crust::app::{app, try_app};
use crust::config::Animation;
use crust::hotkey::Hotkey;
use crust::syntax::Kind;
use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Imp, ProtocolObject, Sel};
use objc2::{AnyThread, ClassType, DefinedClass, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;

const T: u16 = 17;
const W: u16 = 13;
const RETURN: u16 = 36;

fn main() {
    let Some(folder) = std::env::var_os("CRUST_UI_TEST").map(PathBuf::from) else {
        println!("ui test skipped, set CRUST_UI_TEST to run it");
        return;
    };
    let zsh = std::env::temp_dir().join(format!("crust-ui-{}", std::process::id()));
    std::fs::create_dir_all(&zsh).unwrap();
    std::fs::write(zsh.join(".zshrc"), "unset HISTFILE\nPS1='%~ > '\n").unwrap();
    // Stands in for Claude Code, so that the real one is left alone.
    let claude = zsh.join("claude");
    let report = r#"{"type":"assistant","usage_report":{"rate_limits":{"limits":[{"kind":"session","percent":42,"resets_at":"2099-01-01T00:00:00Z"},{"kind":"weekly_all","percent":93,"resets_at":null}]}}}"#;
    std::fs::write(&claude, format!("#!/bin/sh\necho '{report}'\n")).unwrap();
    std::fs::set_permissions(&claude, PermissionsExt::from_mode(0o755)).unwrap();
    // SAFETY: No other thread is running yet.
    unsafe {
        std::env::set_var("ZDOTDIR", &zsh);
        std::env::set_var("SHELL", "/bin/zsh");
    }
    // As if three tabs had been open last time, one of them in a folder that is gone by now.
    let tabs = ["/usr/share", "/no/such/folder", "/usr"].map(NSString::from_str);
    let defaults = NSUserDefaults::standardUserDefaults();
    unsafe {
        defaults.setObject_forKey(
            Some(&NSArray::from_retained_slice(&tabs)),
            ns_string!("tabs"),
        );
        let claude = NSString::from_str(&claude.to_string_lossy());
        defaults.setObject_forKey(Some(&claude), ns_string!("claudePath"));
    };
    defaults.setInteger_forKey(2, ns_string!("selectedTab"));
    catch_opening();
    std::thread::spawn(move || {
        while !main_do(|| try_app().is_some()) {
            pause(10);
        }
        let saved = main_do(clipboard);
        let result = std::panic::catch_unwind(|| script(&folder));
        let name = main_do(|| NSProcessInfo::processInfo().processName().to_string());
        let home = std::env::var("HOME").unwrap();
        let preferences = format!("{home}/Library/Preferences/{name}.plist");
        main_do(|| {
            restore_clipboard(&saved);
            let domain = NSProcessInfo::processInfo().processName();
            NSUserDefaults::standardUserDefaults().removePersistentDomainForName(&domain);
        });
        // The preferences service writes an empty file a moment later.
        pause(800);
        let _ = std::fs::remove_file(preferences);
        let _ = std::fs::remove_dir_all(&zsh);
        println!("ui test {}", if result.is_ok() { "ok" } else { "FAILED" });
        std::process::exit(result.is_err() as i32);
    });
    crust::app::run();
}

fn main_do<R: Send>(f: impl Send + FnOnce() -> R) -> R {
    let mut out = None;
    DispatchQueue::main().exec_sync(|| out = Some(f()));
    out.unwrap()
}

fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().unwrap()
}

fn wait(what: &str, check: impl Fn() -> bool + Send + Sync) {
    let start = Instant::now();
    while !main_do(&check) {
        if start.elapsed() > Duration::from_secs(8) {
            let state = main_do(|| {
                let shown = main_window().occlusionState();
                let session = app().active();
                let session = session.map(|s| (s.label(), s.running()));
                format!("title {}, {session:?}, {shown:?}", main_window().title())
            });
            panic!(
                "timed out waiting for: {what}\n{state}\n{}",
                main_do(screen)
            );
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    println!("  ok: {what}");
}

fn on_screen() -> bool {
    let state = main_window().occlusionState();
    state.contains(NSWindowOcclusionState::Visible)
}

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn window(title_or_class: &str) -> Option<Retained<NSWindow>> {
    let windows = NSApplication::sharedApplication(mtm()).windows();
    windows
        .iter()
        .find(|w| w.title().to_string() == title_or_class || find(w, title_or_class).is_some())
}

fn find(window: &NSWindow, class_name: &str) -> Option<Retained<NSView>> {
    let views = window.contentView()?.subviews();
    views
        .iter()
        .find(|v| v.class().name().to_str() == Ok(class_name))
}

/// Everything inside of it.
fn all_views(view: &NSView) -> Vec<Retained<NSView>> {
    let below = view.subviews();
    below
        .iter()
        .flat_map(|v| {
            let mut all = all_views(&v);
            all.push(v);
            all
        })
        .collect()
}

fn main_window() -> Retained<NSWindow> {
    window("CrustTerminalView").unwrap()
}

fn part(class_name: &str) -> Retained<NSView> {
    find(&main_window(), class_name).unwrap()
}

/// The text on screen, by the route VoiceOver takes.
fn screen() -> String {
    let view = part("CrustTerminalView");
    let value: Option<Retained<AnyObject>> = unsafe { msg_send![&view, accessibilityValue] };
    value
        .and_then(|v| v.downcast::<NSString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn key(code: u16, chars: &str, mut flags: NSEventModifierFlags) {
    // Arrows come with these from a real keyboard, and the menu makes a difference.
    if (123..=126).contains(&code) {
        flags |= NSEventModifierFlags::Function | NSEventModifierFlags::NumericPad;
    }
    let ns_app = NSApplication::sharedApplication(mtm());
    let chars = NSString::from_str(chars);
    let number = ns_app.keyWindow().map_or(0, |w| w.windowNumber());
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown, NSPoint::ZERO, flags, 0.0, number, None, &chars, &chars, false, code,
    );
    ns_app.sendEvent(&event.unwrap());
}

fn command(code: u16, chars: &str) {
    key(code, chars, NSEventModifierFlags::Command);
}

/// Text as an input method delivers it.
fn type_text(text: &str) {
    let view = part("CrustTerminalView");
    let none = NSRange::new(NSNotFound as usize, 0);
    let text = NSString::from_str(text);
    let _: () = unsafe { msg_send![&view, insertText: &*text, replacementRange: none] };
}

/// A dead key: the input method shows it, but it is not text yet.
fn mark_text(text: &str) {
    let view = part("CrustTerminalView");
    let none = NSRange::new(NSNotFound as usize, 0);
    let text = NSString::from_str(text);
    let selected = NSRange::new(1, 0);
    let _: () = unsafe {
        msg_send![&view, setMarkedText: &*text, selectedRange: selected, replacementRange: none]
    };
}

fn run_line(line: &str) {
    main_do(|| {
        type_text(line);
        key(RETURN, "\r", NSEventModifierFlags::empty());
    });
}

/// What a click would have opened. The test keeps other apps out of it.
static OPENED: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn catch_opening() {
    extern "C-unwind" fn one(_: &AnyObject, _: Sel, url: &NSURL) -> Bool {
        OPENED
            .lock()
            .unwrap()
            .push(url.absoluteString().unwrap().to_string());
        Bool::YES
    }
    extern "C-unwind" fn with_app(
        _: &AnyObject,
        _: Sel,
        urls: &NSArray<NSURL>,
        _app: &NSURL,
        _: &AnyObject,
        _: *const AnyObject,
    ) {
        let url = urls.firstObject().unwrap().absoluteString().unwrap();
        OPENED.lock().unwrap().push(format!("edit {url}"));
    }
    let class = NSWorkspace::class();
    let method = |s| class.instance_method(s).unwrap();
    // SAFETY: Both have the signature of the method they replace.
    unsafe {
        type One = extern "C-unwind" fn(&AnyObject, Sel, &NSURL) -> Bool;
        method(sel!(openURL:)).set_implementation(std::mem::transmute::<One, Imp>(one));
        let place = sel!(openURLs:withApplicationAtURL:configuration:completionHandler:);
        method(place).set_implementation(std::mem::transmute::<*const (), Imp>(with_app as _));
    }
}

fn command_click(text: &str) {
    click_with(text, 1.5, NSEventModifierFlags::Command);
}

/// Clicks on the first letter of a text on screen.
fn click_text(text: &str) {
    click_with(text, 0.5, NSEventModifierFlags::empty());
}

/// Clicks some letters behind the start of a text on screen.
fn click_with(text: &str, letters: f64, flags: NSEventModifierFlags) {
    let screen = screen();
    let row = screen.lines().position(|l| l.contains(text)).unwrap();
    let line = screen.lines().nth(row).unwrap();
    let column = line[..line.find(text).unwrap()].chars().count();
    let (window, view) = (main_window(), part("CrustTerminalView"));
    let (grid, scale) = (app().view().grid_size(), window.backingScaleFactor());
    let x = 6.0 + (column as f64 + letters) * grid.cell_width as f64 / scale;
    let y = 4.0 + (row as f64 + 0.5) * grid.cell_height as f64 / scale;
    let at = view.convertPoint_toView(NSPoint::new(x, y), None);
    let event = |kind| {
        NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind, at, flags, 0.0, window.windowNumber(), None, 0, 1, 1.0,
        ).unwrap()
    };
    unsafe {
        let _: () = msg_send![&view, mouseMoved: &*event(NSEventType::MouseMoved)];
        let _: () = msg_send![&view, mouseDown: &*event(NSEventType::LeftMouseDown)];
        let _: () = msg_send![&view, mouseUp: &*event(NSEventType::LeftMouseUp)];
    }
}

define_class!(
    /// Stands in for what the system hands over when something is dropped.
    // SAFETY: NSObject has no requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[ivars = Retained<NSPasteboard>]
    struct Dragged;

    impl Dragged {
        #[unsafe(method_id(draggingPasteboard))]
        fn dragging_pasteboard(&self) -> Retained<NSPasteboard> {
            self.ivars().clone()
        }

        #[unsafe(method(draggingSourceOperationMask))]
        fn dragging_source_operation_mask(&self) -> NSDragOperation {
            NSDragOperation::Every
        }
    }
);

fn drop_files(paths: &[&str]) {
    let board = NSPasteboard::pasteboardWithUniqueName();
    board.clearContents();
    let url = |path: &&str| NSURL::fileURLWithPath(&NSString::from_str(path));
    let urls = paths.iter().map(url).map(ProtocolObject::from_retained);
    let urls: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = urls.collect();
    board.writeObjects(&NSArray::from_retained_slice(&urls));
    let info = Dragged::alloc().set_ivars(board);
    let info: Retained<Dragged> = unsafe { msg_send![super(info), init] };
    let view = part("CrustTerminalView");
    let offer: NSDragOperation = unsafe { msg_send![&view, draggingEntered: &*info] };
    assert_eq!(offer, NSDragOperation::Copy);
    let taken: bool = unsafe { msg_send![&view, performDragOperation: &*info] };
    assert!(taken);
}

fn choose_from_menu_icon(title: &str) {
    let icon = app().menu_icon().expect("there is an icon");
    let menu = icon.menu(mtm()).expect("it has a menu");
    menu.performActionForItemAtIndex(menu.indexOfItemWithTitle(&NSString::from_str(title)));
}

fn saved_tabs() -> Vec<String> {
    let saved = NSUserDefaults::standardUserDefaults().stringArrayForKey(ns_string!("tabs"));
    saved.map_or(Vec::new(), |s| s.iter().map(|d| d.to_string()).collect())
}

/// A click at a position counted from the upper left corner of a part of the window.
fn click(class_name: &str, x: f64, y: f64) {
    let (window, view) = (main_window(), part(class_name));
    let at = view.convertPoint_toView(NSPoint::new(x, y), None);
    // The window's frame decides who gets the click, including the title bar on top.
    let frame = unsafe { window.contentView().unwrap().superview() }.unwrap();
    let hit = frame
        .hitTest(at)
        .map(|v| v.class().name().to_string_lossy().into_owned());
    assert_eq!(
        hit.as_deref(),
        Some(class_name),
        "something else covers {class_name} at {x},{y}"
    );
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseDown, at, NSEventModifierFlags::empty(), 0.0, window.windowNumber(), None, 0, 1, 1.0,
    );
    let _: () = unsafe { msg_send![&view, mouseDown: &*event.unwrap()] };
}

fn save(view: &NSView, folder: &std::path::Path, name: &str) {
    let bounds = view.bounds();
    let rep = view.bitmapImageRepForCachingDisplayInRect(bounds).unwrap();
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
    let empty = NSDictionary::new();
    let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &empty) };
    let path = folder.join(format!("{name}.png"));
    std::fs::write(path, png.unwrap().to_vec()).unwrap();
}

/// Index of the selected tab and number of tabs.
fn tabs() -> (usize, usize) {
    app().tab_position()
}

fn script(folder: &std::path::Path) {
    std::fs::create_dir_all(folder).unwrap();
    pause(1000);
    if !main_do(on_screen) {
        // Without a visible window there is no keyboard focus and no redrawing to test.
        panic!("the window is not visible, is the screen locked?");
    }
    println!("start");
    wait("window is visible and has faded in", || {
        main_window().isVisible() && main_window().alphaValue() == 1.0
    });
    wait("the tabs of last time are back", || {
        tabs() == (2, 3)
            && saved_tabs()[..] == ["/usr/share", &std::env::var("HOME").unwrap(), "/usr"]
    });
    main_do(|| command(18, "1"));
    wait("the first is where it was", || {
        tabs().0 == 0 && main_window().title().to_string() == "/usr/share"
    });
    for left in [2, 1] {
        main_do(|| command(W, "w"));
        wait("closed", move || tabs().1 == left);
    }
    run_line("cd ~");
    wait("shell shows a prompt", || !screen().is_empty());

    println!("typing");
    run_line("cd /usr/share && echo \"größe $((6*7)) $LANG\"");
    wait("output with umlauts", || {
        screen().contains("größe 42 ") && screen().contains("UTF-8")
    });
    main_do(|| {
        for (code, c) in [(14, "e"), (8, "c"), (4, "h"), (31, "o")] {
            key(code, c, NSEventModifierFlags::empty());
        }
        key(49, " ", NSEventModifierFlags::empty());
    });
    main_do(|| type_text("ke''ys"));
    main_do(|| key(RETURN, "\r", NSEventModifierFlags::empty()));
    wait("single key presses arrive in order", || {
        screen().lines().any(|l| l == "keys")
    });
    main_do(|| {
        type_text("echo caf");
        mark_text("´");
    });
    pause(60);
    assert!(
        !main_do(screen).contains("´"),
        "an unfinished dead key must not reach the shell"
    );
    main_do(|| {
        type_text("é");
        key(RETURN, "\r", NSEventModifierFlags::empty());
    });
    wait("dead keys combine", || {
        screen().lines().any(|l| l == "café")
    });
    main_do(|| {
        type_text("echo eins zwei drei");
        command(123, "\u{f702}");
        command(123, "\u{f702}");
        type_text("X");
        command(124, "\u{f703}");
        type_text("Y");
        key(115, "\u{f729}", NSEventModifierFlags::empty());
        type_text("true; ");
        key(119, "\u{f72b}", NSEventModifierFlags::empty());
        type_text("Z");
        key(RETURN, "\r", NSEventModifierFlags::empty());
    });
    wait(
        "Command-Left and -Right jump by words, Home and End by lines",
        || screen().lines().any(|l| l == "eins Xzwei YdreiZ"),
    );

    println!("links");
    run_line("clear; echo 'see https://example.com/a(b).' /etc/hosts");
    wait("link on screen", || {
        screen().contains("/etc/hosts") && !screen().contains("echo")
    });
    main_do(|| command_click("https://example"));
    main_do(|| command_click("/etc/hosts"));
    main_do(|| command_click("see "));
    main_do(|| save(&part("CrustTerminalView"), folder, "links"));
    let opened = OPENED.lock().unwrap().clone();
    assert_eq!(
        opened,
        ["https://example.com/a(b)", "edit file:///private/etc/hosts"]
    );
    println!("  ok: Command-click opens {opened:?}");

    println!("dropping files");
    run_line("clear");
    main_do(|| {
        type_text("ls -d1 ");
        drop_files(&["/System/Library/Sounds", "/Library/Application Support"]);
        key(RETURN, "\r", NSEventModifierFlags::empty());
    });
    wait("dropped files arrive as paths", || {
        let screen = screen();
        let shown = |path: &str| screen.lines().any(|l| l == path);
        shown("/System/Library/Sounds") && shown("/Library/Application Support")
    });

    println!("code in color");
    run_line(
        r##"cd $ZDOTDIR; clear; printf 'import os\n\n# Greets.\ndef hello(name):\n    return "Hello " + name * 42\n' > hello.py; nano hello.py"##,
    );
    wait("nano shows code in color", || {
        let session = app().active().unwrap();
        let term = session.term.lock();
        crust::syntax::Page::new(&term).is_some_and(|p| p.kind(2, 0) == Some(Kind::Keyword))
    });
    pause(200);
    main_do(|| save(&part("CrustTerminalView"), folder, "nano"));
    main_do(|| click_text("name * 42"));
    wait("a click moves its cursor", || {
        let cursor = app().active().unwrap().term.lock().grid().cursor.point;
        (cursor.line.0, cursor.column.0) == (6, 22)
    });
    main_do(|| key(7, "\u{18}", NSEventModifierFlags::Control));
    wait("nano is closed", || !screen().contains("UW PICO"));
    run_line("vi hello.py");
    wait("vi is open", || {
        screen().contains("hello.py\" 5L") && screen().contains("# Greets.")
    });
    pause(300);
    main_do(|| save(&part("CrustTerminalView"), folder, "vi"));
    run_line(":q");
    wait("vi is closed", || !screen().contains("# Greets."));
    run_line("rm hello.py");

    println!("git");
    run_line("cd $ZDOTDIR && git init -qb feature/branch . && touch a b && git add a; clear");
    pause(3500);
    main_do(|| save(&part("CrustStatusBar"), folder, "git"));
    // Something to find again later.
    run_line("cd /usr/share; echo größe 42");

    run_line("sleep 30");
    wait("running program names the tab", || {
        main_window().title().to_string() == "sleep"
    });
    main_do(|| key(8, "\u{3}", NSEventModifierFlags::Control));
    wait("Control-C ends it, the tab shows the directory", || {
        main_window().title().to_string() == "/usr/share"
    });

    println!("tabs");
    main_do(|| command(T, "t"));
    wait("Command-T opens a tab", || tabs() == (1, 2));
    run_line("pwd; echo tab-$((1+1))");
    wait("new tab starts in the same directory", || {
        screen().contains("tab-2") && screen().lines().any(|l| l == "/usr/share")
    });
    main_do(|| command(18, "1"));
    wait("Command-1 returns to the first tab", || {
        tabs().0 == 0 && screen().contains("größe 42") && !screen().contains("tab-2")
    });
    main_do(|| {
        let bar = part("CrustTabBar").bounds().size;
        click("CrustTabBar", bar.width - 12.0, bar.height / 2.0);
    });
    wait("plus button opens a third tab", || tabs() == (2, 3));
    run_line("printf '\\033]0;root@ubuntu: ~\\007'; sleep 1");
    wait("programs can set the title", || {
        main_window().title().to_string() == "root@ubuntu: ~"
    });
    main_do(|| save(&part("CrustTabBar"), folder, "tabs"));
    main_do(|| {
        let both = NSEventModifierFlags::Command | NSEventModifierFlags::Shift;
        key(124, "\u{f703}", both);
    });
    wait("Command-Shift-Right wraps around", || tabs().0 == 0);
    pause(1200);
    main_do(|| {
        let bar = part("CrustTabBar").bounds().size;
        click(
            "CrustTabBar",
            80.0 + (bar.width - 112.0) / 2.0,
            bar.height / 2.0,
        );
    });
    wait("a click selects the middle tab", || tabs().0 == 1);
    main_do(|| command(W, "w"));
    wait("Command-W closes it", || tabs().1 == 2);
    run_line("exit");
    wait("exit closes the tab as well", || tabs().1 == 1);

    main_do(|| app().change(|s| s.confirm_close = false));
    main_do(|| command(T, "t"));
    wait("another tab", || tabs().1 == 2);
    run_line("sleep 30");
    wait("a program is running in it", || {
        app().active().unwrap().running().as_deref() == Some("sleep")
    });
    main_do(|| command(W, "w"));
    wait(
        "it closes without a question if the user wants that",
        || tabs().1 == 1,
    );
    main_do(|| app().change(|s| s.confirm_close = true));

    println!("clipboard and selection");
    main_do(|| crust::view::set_pasteboard("echo eins\necho zwei"));
    main_do(|| command(9, "v"));
    wait("pasted lines wait for Return", || {
        screen().contains("echo zwei") && !screen().lines().any(|l| l == "zwei")
    });
    main_do(|| key(RETURN, "\r", NSEventModifierFlags::empty()));
    wait("and then run", || screen().lines().any(|l| l == "zwei"));
    main_do(|| command(0, "a"));
    main_do(|| command(8, "c"));
    let copied = main_do(|| {
        let board = NSPasteboard::generalPasteboard();
        board
            .stringForType(unsafe { NSPasteboardTypeString })
            .map(|s| s.to_string())
    });
    assert!(copied.unwrap().contains("größe 42"), "select all and copy");
    println!("  ok: select all and copy");

    println!("size");
    let before = main_do(|| app().active().unwrap().term.lock().columns());
    main_do(|| {
        let mut frame = main_window().frame();
        frame.size.width += 200.0;
        main_window().setFrame_display(frame, true);
    });
    let after = main_do(|| app().active().unwrap().term.lock().columns());
    assert!(after > before + 20, "{before} -> {after}");
    run_line("echo cols=$(tput cols)");
    wait("programs learn the new size", move || {
        screen().contains(&format!("cols={after}"))
    });
    main_do(|| command(27, "-"));
    wait("Command-Minus makes the font smaller", move || {
        app().active().unwrap().term.lock().columns() > after
    });
    main_do(|| command(29, "0"));
    wait("Command-0 resets it", move || {
        app().active().unwrap().term.lock().columns() == after
    });

    println!("status bar and settings");
    pause(4500);
    let limits = || {
        let bar = part("CrustStatusBar");
        let nothing: *mut std::ffi::c_void = std::ptr::null_mut();
        let text: Retained<NSString> = unsafe {
            msg_send![&bar, view: &*bar, stringForToolTip: 0isize, point: NSPoint::ZERO, userData: nothing]
        };
        text.to_string()
    };
    wait("Claude Code was asked for its limits", || {
        limits().contains("5-hour limit: 42% used, resets ")
            && limits().ends_with("Weekly limit: 93% used")
    });
    main_do(|| save(&part("CrustStatusBar"), folder, "status"));
    main_do(|| app().change(|s| s.limits = false));
    wait("the limits can be switched off", || {
        !limits().contains("limit:")
    });
    main_do(|| app().change(|s| s.limits = true));
    wait("and on again", || limits().contains("42%"));
    main_do(|| save(&part("CrustTabBar"), folder, "title"));
    main_do(|| command(43, ","));
    wait("Command-Comma opens the settings", || {
        window("Settings").is_some_and(|w| w.isVisible())
    });
    main_do(|| {
        let w = window("Settings").unwrap();
        let recorder = find(&w, "CrustHotkeyRecorder").unwrap();
        w.makeKeyWindow();
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            NSEventType::LeftMouseDown, NSPoint::ZERO, NSEventModifierFlags::empty(), 0.0, w.windowNumber(), None, 0, 1, 1.0,
        );
        let _: () = unsafe { msg_send![&recorder, mouseDown: &*event.unwrap()] };
        // A menu shortcut, to see that recording comes first.
        let all = NSEventModifierFlags::Command
            | NSEventModifierFlags::Control
            | NSEventModifierFlags::Option
            | NSEventModifierFlags::Shift;
        key(T, "t", all);
    });
    wait("a hotkey can be recorded", || {
        app()
            .settings()
            .hotkey
            .as_ref()
            .is_some_and(|k| k.label == "⌃⌥⇧⌘T")
    });
    assert_eq!(main_do(tabs).1, 1, "recording must not trigger the menu");
    let path = |text: Option<&str>| {
        let views = window("Settings")
            .unwrap()
            .contentView()
            .unwrap()
            .subviews();
        let mut fields = views
            .iter()
            .filter_map(|v| v.downcast::<NSTextField>().ok());
        let field = fields.find(|f| f.action() == Some(sel!(claudePathChanged:)));
        let field = field.unwrap();
        if let Some(text) = text {
            field.setStringValue(&NSString::from_str(text));
            unsafe { field.sendAction_to(field.action(), field.target().as_deref()) };
        }
        field.stringValue().to_string()
    };
    let says = |text: &str| {
        let views = window("Settings")
            .unwrap()
            .contentView()
            .unwrap()
            .subviews();
        let mut fields = views
            .iter()
            .filter_map(|v| v.downcast::<NSTextField>().ok());
        fields.any(|f| f.stringValue().to_string().starts_with(text))
    };
    let fake = main_do(|| path(None));
    assert!(fake.ends_with("/claude"), "{fake}");
    main_do(|| path(Some(" /no/such/program ")));
    wait("a wrong path to Claude Code is noticed", || {
        says("No program at this path") && !limits().contains("limit:")
    });
    main_do(|| path(Some(&fake)));
    wait("the right one is asked immediately", || {
        says("5 hours and 7 days") && limits().contains("42%")
    });
    main_do(|| {
        let views = window("Settings")
            .unwrap()
            .contentView()
            .unwrap()
            .subviews();
        let mut buttons = views.iter().filter_map(|v| v.downcast::<NSButton>().ok());
        let help = buttons.find(|b| b.action() == Some(sel!(explainClaudePath:)));
        unsafe { help.unwrap().performClick(None) };
    });
    let help = || {
        let windows = NSApplication::sharedApplication(mtm()).windows();
        let texts = |w: &NSWindow| {
            let views = w.contentView().map(|v| all_views(&v)).unwrap_or_default();
            let mut fields = views
                .into_iter()
                .filter_map(|v| v.downcast::<NSTextField>().ok());
            fields.any(|f| f.stringValue().to_string().contains("ssh -o BatchMode"))
        };
        windows.iter().find(|w| w.isVisible() && texts(w))
    };
    wait("the question mark shows the script", || help().is_some());
    pause(400);
    main_do(|| save(&help().unwrap().contentView().unwrap(), folder, "help"));
    main_do(|| help().unwrap().close());
    main_do(|| window("Settings").unwrap().makeKeyWindow());
    main_do(|| app().change(|s| (s.opacity, s.blur) = (0.5, 33.0)));
    main_do(|| {
        save(
            &window("Settings").unwrap().contentView().unwrap(),
            folder,
            "settings",
        )
    });
    main_do(|| {
        let root = window("Settings").unwrap().contentView().unwrap();
        let sliders = root.subviews();
        let slider = |action| {
            let mut all = sliders.iter().filter_map(|v| v.downcast::<NSSlider>().ok());
            all.find(|s| s.action() == Some(action)).unwrap()
        };
        let opacity = slider(sel!(opacityChanged:)).doubleValue();
        assert_eq!(opacity, 0.5, "slider follows the setting");
        let duration = slider(sel!(durationChanged:));
        let usual = app().settings().durations;
        duration.setDoubleValue(0.43);
        unsafe { duration.sendAction_to(duration.action(), duration.target().as_deref()) };
        let mut wanted = usual;
        wanted[Animation::Fade as usize] = 0.45;
        assert_eq!(
            app().settings().durations,
            wanted,
            "setting follows the slider"
        );
        app().change(|s| s.durations = usual);
    });
    main_do(|| command(W, "w"));
    wait("Command-W closes only the settings", || {
        !window("Settings").is_some_and(|w| w.isVisible()) && tabs().1 == 1
    });

    println!("effects");
    assert!(
        main_do(|| crust::effects::set_blur(&main_window(), 33.0)),
        "blur"
    );
    assert!(
        main_do(|| crust::effects::set_scale(&main_window(), 0.9, 5.0)),
        "scale"
    );
    assert!(
        main_do(|| crust::effects::set_scale(&main_window(), 1.0, 0.0)),
        "scale back"
    );
    println!("  ok: the window server accepts blur and scale");

    println!("hotkey");
    main_do(|| main_window().makeKeyAndOrderFront(None));
    pause(300);
    let hide = watch_toggle();
    wait("hidden", || {
        !main_window().isVisible() && NSApplication::sharedApplication(mtm()).isHidden()
    });
    pause(500);
    let show = watch_toggle();
    wait("shown again with the keyboard", || {
        main_window().isVisible()
            && main_window().isKeyWindow()
            && main_window().alphaValue() == 1.0
    });
    println!("  hide {hide:?}\n  show {show:?}");
    assert!(hide.iter().any(|a| (0.05..0.95).contains(a)), "fades out");
    assert!(show.iter().any(|a| (0.05..0.95).contains(a)), "fades in");
    run_line("echo still-$((40+2))");
    wait("the shell is still the same", || {
        screen().contains("still-42") && screen().contains("cols=")
    });
    main_do(|| {
        app().set_hotkey(Some(Hotkey {
            code: 111,
            modifiers: 0,
            label: "F12".into(),
        }))
    });
    assert_eq!(
        main_do(|| app().settings().hotkey.clone().unwrap().label),
        "F12"
    );

    println!("animations");
    let gone = || !main_window().isVisible() && stage().is_none();
    let back =
        || main_window().isKeyWindow() && main_window().alphaValue() == 1.0 && stage().is_none();
    for kind in [Animation::BlackHole, Animation::Explosion] {
        println!("  {}", kind.name());
        main_do(|| app().change(|s| s.animation = kind));
        main_do(press_hotkey);
        wait("the keyboard is free while it still plays", || {
            NSApplication::sharedApplication(mtm()).isHidden() && stage().is_some()
        });
        pause(330);
        wait("hidden", gone);
        main_do(press_hotkey);
        wait("plays for showing too", || stage().is_some());
        pause(330);
        wait("shown again with the keyboard", back);
        for moment in [30, 400, 800] {
            main_do(press_hotkey);
            pause(moment);
            main_do(press_hotkey);
            wait("turns around while hiding", back);
        }
        main_do(press_hotkey);
        wait("hidden", gone);
        main_do(press_hotkey);
        pause(300);
        main_do(press_hotkey);
        wait("turns around while showing", gone);
        main_do(press_hotkey);
        wait("shown again with the keyboard", back);
    }
    for seconds in [0.3, 1.5] {
        main_do(|| {
            app().change(|s| {
                s.animation = Animation::Explosion;
                s.durations[Animation::Explosion as usize] = seconds;
            })
        });
        for (what, done) in [
            ("hidden", &gone as &(dyn Fn() -> bool + Sync)),
            ("shown", &back),
        ] {
            let start = Instant::now();
            main_do(press_hotkey);
            wait(what, done);
            let took = start.elapsed().as_secs_f64();
            println!("  {what} after {took:.2} s of {seconds} s");
            assert!(took > seconds - 0.05 && took < seconds + 0.5);
        }
    }
    main_do(|| app().change(|s| s.animation = Animation::None));
    main_do(press_hotkey);
    assert!(main_do(gone), "without animation it is gone at once");
    pause(300);
    main_do(press_hotkey);
    wait("shown again with the keyboard", back);
    main_do(|| app().change(|s| s.animation = Animation::Fade));

    println!("without Dock icon");
    let in_dock = || {
        let policy = NSApplication::sharedApplication(mtm()).activationPolicy();
        policy == NSApplicationActivationPolicy::Regular
    };
    assert!(main_do(in_dock));
    assert!(main_do(|| app().menu_icon().is_none()));
    main_do(|| command(43, ","));
    wait("settings open again", || {
        window("Settings").is_some_and(|w| w.isKeyWindow())
    });
    main_do(|| app().set_dock_icon(false));
    pause(500);
    wait(
        "switching it off leaves both windows where they are",
        || {
            !in_dock()
                && NSApplication::sharedApplication(mtm()).isActive()
                && window("Settings").is_some_and(|w| w.isKeyWindow())
                && main_window().isVisible()
        },
    );
    main_do(|| command(W, "w"));
    wait("shortcuts work without the menu bar", || {
        !window("Settings").is_some_and(|w| w.isVisible()) && main_window().isKeyWindow()
    });
    main_do(press_hotkey);
    wait("hidden", || !main_window().isVisible());
    pause(500);
    main_do(|| choose_from_menu_icon("Settings…"));
    wait("the icon in the menu bar opens the settings alone", || {
        window("Settings").is_some_and(|w| w.isKeyWindow()) && !main_window().isVisible()
    });
    pause(500);
    assert!(!main_do(|| main_window().isVisible()));
    main_do(|| command(W, "w"));
    wait("closing them gives the keyboard back", || {
        NSApplication::sharedApplication(mtm()).isHidden() && !main_window().isVisible()
    });
    pause(500);
    let about = || {
        let windows = NSApplication::sharedApplication(mtm()).windows();
        let is_panel = |w: &NSWindow| w.isKindOfClass(NSPanel::class()) && w.title().is_empty();
        windows.iter().find(|w| w.isVisible() && is_panel(w))
    };
    for _ in 0..2 {
        main_do(|| choose_from_menu_icon("About Crust"));
        wait("the icon shows the About window alone", || {
            about().is_some_and(|w| w.isKeyWindow()) && !main_window().isVisible()
        });
        pause(500);
        assert!(!main_do(|| main_window().isVisible()));
        main_do(|| about().unwrap().performClose(None));
        wait("closing it gives the keyboard back", || {
            NSApplication::sharedApplication(mtm()).isHidden() && !main_window().isVisible()
        });
        pause(500);
    }
    main_do(|| choose_from_menu_icon("Show Crust"));
    wait("the icon brings the terminal back", || {
        main_window().isKeyWindow() && main_window().alphaValue() == 1.0
    });
    main_do(press_hotkey);
    wait("hidden", || !main_window().isVisible());
    pause(500);
    main_do(press_hotkey);
    wait("shown again with the keyboard", || {
        main_window().isKeyWindow() && main_window().alphaValue() == 1.0
    });
    main_do(|| app().set_dock_icon(true));
    pause(500);
    wait("the icon comes back", || {
        in_dock() && main_window().isKeyWindow() && app().menu_icon().is_none()
    });

    println!("keys and marks");
    run_line(r"printf '\e[>1u'; read -rsk 7 k; printf '\e[<u'; print -r -- got ${(V)k}");
    wait("a program can ask for more about keys", || {
        let session = app().active().unwrap();
        session.mode().contains(TermMode::DISAMBIGUATE_ESC_CODES)
    });
    main_do(|| key(RETURN, "\r", NSEventModifierFlags::Shift));
    wait("Shift-Return is not Return", || {
        screen().contains("got ^[[13;2u")
    });
    let badge = || {
        let tile = NSApplication::sharedApplication(mtm()).dockTile();
        tile.badgeLabel().map(|l| l.to_string())
    };
    run_line(r"sleep 0.4; printf '\e]9;Look here\a'");
    main_do(|| command(T, "t"));
    wait("a message marks the tab it comes from", || {
        badge().as_deref() == Some("1")
    });
    main_do(|| save(&part("CrustTabBar"), folder, "marks"));
    main_do(|| command(18, "1"));
    wait("looking at the tab removes the mark", || badge().is_none());
    run_line(r"printf '\e]9;Look here\a'; echo seen");
    wait("printed", || screen().lines().any(|l| l == "seen"));
    assert!(main_do(badge).is_none(), "the user is already looking");
    main_do(|| command(19, "2"));
    main_do(|| command(W, "w"));

    println!("last tab");
    run_line("exit");
    wait("closing the last tab closes the window", || {
        !main_window().isVisible() && saved_tabs().is_empty()
    });
    main_do(press_hotkey);
    wait("the hotkey brings back a fresh one", || {
        main_window().isVisible() && tabs().1 == 1
    });

    println!("footprint");
    pause(1500);
    println!("  one tab: {} MB", footprint());
    let before = in_use();
    for n in 1..=3 {
        if n > 1 {
            main_do(|| command(T, "t"));
        }
        run_line("seq 1 60000 | sed 's/$/ some text to fill the line with/'; echo full");
        wait("scrollback filled", || {
            screen().lines().any(|l| l == "full")
        });
    }
    // Compared to what is in use, because macOS keeps some of what has been freed.
    wait("the old lines are packed", || {
        in_use() < before + (12 << 20)
    });
    println!("  three tabs with 10000 lines each: {} MB", footprint());
    pause(1000);
    let cpu = |secs: u64| {
        let before = cpu_time();
        pause(secs * 1000);
        (cpu_time() - before) / secs as f64 * 100.0
    };
    println!("  idle, visible: {:.2}% CPU", cpu(8));
    main_do(press_hotkey);
    pause(1000);
    let hidden = cpu(6);
    println!("  idle, hidden: {hidden:.2}% CPU");
    assert!(hidden < 0.2, "a hidden window must not cost anything");
}

type Clipboard = Vec<Vec<(String, Vec<u8>)>>;

/// Everything on the clipboard, in every format it is there in.
fn clipboard() -> Clipboard {
    let items = NSPasteboard::generalPasteboard().pasteboardItems();
    let formats = |item: Retained<NSPasteboardItem>| {
        let types = item.types();
        let data = |t: Retained<NSString>| Some((t.to_string(), item.dataForType(&t)?.to_vec()));
        types.iter().filter_map(data).collect()
    };
    items.map_or(Vec::new(), |items| items.iter().map(formats).collect())
}

fn restore_clipboard(saved: &Clipboard) {
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    let items: Vec<_> = saved
        .iter()
        .map(|formats| {
            let item = NSPasteboardItem::new();
            for (name, data) in formats {
                item.setData_forType(&NSData::with_bytes(data), &NSString::from_str(name));
            }
            ProtocolObject::from_retained(item)
        })
        .collect();
    board.writeObjects(&NSArray::from_retained_slice(&items));
}

/// Memory the way Activity Monitor counts it, in MB.
fn footprint() -> u64 {
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        let out = (&raw mut info).cast();
        assert_eq!(
            libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, out),
            0
        );
        info.ri_phys_footprint >> 20
    }
}

/// Bytes that are allocated right now.
fn in_use() -> usize {
    #[repr(C)]
    #[derive(Default)]
    struct Statistics {
        blocks_in_use: libc::c_uint,
        size_in_use: usize,
        max_size_in_use: usize,
        size_allocated: usize,
    }
    unsafe extern "C" {
        fn malloc_zone_statistics(zone: *const u8, out: *mut Statistics);
    }
    let mut all = Statistics::default();
    // SAFETY: Without a zone it adds up all of them.
    unsafe { malloc_zone_statistics(std::ptr::null(), &mut all) };
    all.size_in_use
}

fn cpu_time() -> f64 {
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        let secs = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
        secs(usage.ru_utime) + secs(usage.ru_stime)
    }
}

/// Sends the event the system sends for a registered hotkey, through the installed handler.
fn press_hotkey() {
    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn CreateEvent(
            allocator: *const u8,
            class: u32,
            kind: u32,
            time: f64,
            flags: u32,
            out: *mut *mut u8,
        ) -> i32;
        fn GetEventDispatcherTarget() -> *mut u8;
        fn SendEventToEventTarget(event: *mut u8, target: *mut u8) -> i32;
        fn ReleaseEvent(event: *mut u8);
    }
    unsafe {
        let mut event = std::ptr::null_mut();
        let class = u32::from_be_bytes(*b"keyb");
        assert_eq!(
            CreateEvent(std::ptr::null(), class, 5, 0.0, 0, &mut event),
            0
        );
        assert_eq!(SendEventToEventTarget(event, GetEventDispatcherTarget()), 0);
        ReleaseEvent(event);
    }
}

/// The window the larger animations play in.
fn stage() -> Option<Retained<NSWindow>> {
    let windows = NSApplication::sharedApplication(mtm()).windows();
    let mut all = windows.iter();
    all.find(|w| w.isVisible() && w.level() == NSFloatingWindowLevel)
}

/// Presses the hotkey and records the window's opacity while the effect runs.
fn watch_toggle() -> Vec<f64> {
    main_do(press_hotkey);
    let start = Instant::now();
    let mut seen = Vec::new();
    while start.elapsed() < Duration::from_millis(350) {
        seen.push(main_do(|| {
            (main_window().alphaValue() * 100.0).round() / 100.0
        }));
        pause(12);
    }
    seen.dedup();
    seen
}
