//! Starts the real app and operates it with keyboard and mouse events of its own making.
//!
//! It opens a window and takes the keyboard for about two minutes, so it needs an unlocked screen and
//! only runs on request:
//!   CRUST_UI_TEST=<folder for screenshots> cargo test --test ui
//! Settings go to a separate preferences domain and are removed at the end. The shell reads its
//! configuration from an empty folder, so the commands typed here stay out of your history.

mod standin;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::term::TermMode;
use crust::app::{app, try_app};
use crust::config::Animation;
use crust::home::{Failure, State, Way};
use crust::hotkey::Hotkey;
use crust::install::Installed;
use crust::limits::Assistant;
use crust::search::Count;
use crust::settings::Page;
use crust::syntax::Kind;
use crust::talk::{Notice, Phase};
use crust::tour::{self, Stop};
use crust::updates::Update;
use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Imp, ProtocolObject, Sel};
use objc2::{AnyThread, ClassType, DefinedClass, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;
use standin::{StandIn, TOKEN};

const T: u16 = 17;
const W: u16 = 13;
const RETURN: u16 = 36;
const ESCAPE: u16 = 53;
const TAB: u16 = 48;
const LEFT: u16 = 123;
const RIGHT: u16 = 124;
const F: u16 = 3;
const G: u16 = 5;
const H: u16 = 4;
const C: u16 = 8;
const K: u16 = 40;
const N: u16 = 45;
const UP: u16 = 126;
const DOWN: u16 = 125;

fn main() {
    let mut arguments = std::env::args();
    let name = PathBuf::from(arguments.next().unwrap_or_default());
    // Without a path if it was found in PATH.
    match name.file_name().and_then(|n| n.to_str()) {
        Some("ssh") => return pretend_to_be_ssh(&arguments.next_back().unwrap()),
        Some("kubectl") => return pretend_to_be_kubectl(arguments.collect()),
        Some("claude-code") => return pretend_to_talk(),
        _ => {}
    }
    let Some(folder) = std::env::var_os("CRUST_UI_TEST").map(PathBuf::from) else {
        println!("ui test skipped, set CRUST_UI_TEST to run it");
        return;
    };
    let zsh = std::env::temp_dir().join(format!("crust-ui-{}", std::process::id()));
    std::fs::create_dir_all(&zsh).unwrap();
    std::fs::write(zsh.join(".zshrc"), ZSHRC).unwrap();
    // Stands in for Claude Code, so that the real one is left alone.
    let claude = zsh.join("claude");
    let report = r#"{"type":"assistant","usage_report":{"rate_limits":{"limits":[{"kind":"session","percent":42,"resets_at":"2099-01-01T00:00:00Z"},{"kind":"weekly_all","percent":93,"resets_at":null}]}}}"#;
    std::fs::write(&claude, CLAUDE.replace("REPORT", report)).unwrap();
    let codex = zsh.join("codex");
    let report = r#"{"id":1,"result":{"rateLimits":{"primary":{"usedPercent":12,"windowDurationMins":300,"resetsAt":4070908800},"secondary":{"usedPercent":75,"windowDurationMins":10080,"resetsAt":null}}}}"#;
    let answers = format!(
        "#!/bin/sh\nread x; echo '{{\"id\":0,\"result\":{{}}}}'; read x; read x; echo '{report}'\n"
    );
    std::fs::write(&codex, answers).unwrap();
    for program in [&claude, &codex] {
        std::fs::set_permissions(program, PermissionsExt::from_mode(0o755)).unwrap();
    }
    for name in ["ssh", "kubectl", "claude-code"] {
        std::fs::copy(std::env::current_exe().unwrap(), zsh.join(name)).unwrap();
    }
    for (name, namespace) in [("staging", "shop"), ("eu-prod", "payments")] {
        let config = format!(
            "contexts:\n- context:\n    cluster: main\n    namespace: {namespace}\n  name: {name}\ncurrent-context: {name}\n"
        );
        std::fs::write(zsh.join(name), config).unwrap();
    }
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
        let codex = NSString::from_str(&codex.to_string_lossy());
        defaults.setObject_forKey(Some(&codex), ns_string!("codexPath"));
    };
    defaults.setBool_forKey(false, ns_string!("checkUpdates"));
    defaults.setInteger_forKey(2, ns_string!("selectedTab"));
    catch_opening();
    catch_menus();
    catch_window_pulls();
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
            app().vault().remove();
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

/// The shells in the tabs, and the one the app asks where kubectl is, find the one from here.
const ZSHRC: &str = "unset HISTFILE\nPS1='%~ > '\nPATH=$ZDOTDIR:$PATH\n";

/// Tells its limits, answers questions, goes on with a conversation, and notes what it was asked.
const CLAUDE: &str = r#"#!/bin/sh
case "$*" in
*/usage*)
    if [ -e "$ZDOTDIR/signed-out" ]; then echo '{"type":"assistant"}'; exit; fi
    if [ -e "$ZDOTDIR/full" ]; then echo 'REPORT' | sed 's/42/100/'; else echo 'REPORT'; fi
    exit;;
"--resume "*) echo "going on with $2"; exec cat;;
esac
asked=$(cat)
echo "$asked
====" >> "$ZDOTDIR/asked"
echo '{"type":"system","subtype":"init","session_id":"5f0c1e9a"}'
piece() { sleep 0.3; echo '{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"'"$1"'"}}}'; }
case "$asked" in
*"I ran it."*)
    text='**Version 2.14.0 needs `PAYMENT_URL`, and that is not set here.** Nothing is down, the old pods go on working. Either you add the variable, or you go back for now:\n```sh\nkubectl rollout undo deployment/web -n payments\n```';;
*"fail please"*)
    echo '{"type":"result","is_error":true,"result":"The server is having a bad day, for reasons that take more than one line to explain when the window is as small as this one, which is why they have to be wrapped."}'
    exit;;
*"which file"*)
    text='The loop reads **passes** while you add to it. Collect the new ones first, in `bin/env:12`, see [the book](https://doc.rust-lang.org):\n\n```rust\nlet next: Vec<_> = passes.iter().collect();\npasses.extend(next);\n```';;
*"two ways"*)
    text='Put it aside or keep it:\n```sh\ngit stash\n```\n```sh\ngit log --oneline -20\n```';;
*)
    piece 'One of three pods '
    piece 'does not start: '
    text='One of three pods does not start: **web-x2k4p** ends right after it began, for the twelfth time. The other one goes on working. The reason is in the log of the last attempt.\n\n```sh\nkubectl logs --previous -n payments web-x2k4p\n```';;
esac
sleep 0.5
printf '%s' '{"type":"result","is_error":false,"result":"'
printf '%s' "$text"
echo '"}'
"#;

/// Under the name of ssh, this program stands in for it: a server that can be lost.
fn pretend_to_be_ssh(server: &str) {
    println!("welcome to {server}");
    for line in std::io::stdin().lines() {
        match line.unwrap().as_str() {
            "lose" => {
                println!("Connection to {server} closed by remote host.");
                break;
            }
            "exit" => break,
            _ => {}
        }
    }
    println!("Connection to {server} closed.");
}

const TALK: &str = "85c9b8e3-5fa5-40e3-9c3d-65e7256fdc5a";

/// And for Claude Code, while somebody talks to it. The script of that name only answers. This one
/// leaves the notes behind from which others learn about a conversation.
fn pretend_to_talk() {
    let folder = PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap());
    let here = std::env::current_dir().unwrap().display().to_string();
    let project = folder.join("projects").join(here.replace('/', "-"));
    let note = folder.join(format!("sessions/{}.json", std::process::id()));
    std::fs::create_dir_all(folder.join("sessions")).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis();
    let text = format!(
        r#"{{"sessionId":"{TALK}","cwd":"{here}","startedAt":{now},"kind":"interactive"}}"#
    );
    std::fs::write(&note, text).unwrap();
    println!("what can I do for you?");
    for line in std::io::stdin().lines() {
        if line.unwrap() == "exit" {
            break;
        }
        std::fs::write(project.join(format!("{TALK}.jsonl")), "{}").unwrap();
        println!("done");
    }
    std::fs::remove_file(note).unwrap();
}

/// The same for kubectl. It needs a moment for everything, like the real one.
fn pretend_to_be_kubectl(arguments: Vec<String>) {
    pause(700);
    let has = |argument: &str| arguments.iter().any(|a| a == argument);
    if arguments.iter().any(|a| a.starts_with("--namespace=")) {
        return answer_the_list(has);
    }
    match arguments[0].as_str() {
        "get" => {
            println!("NAME          READY   STATUS             RESTARTS      AGE");
            println!("web-7d9f8     1/1     Running            0             3d");
            println!("web-x2k4p     0/1     CrashLoopBackOff   12 (3m ago)   3d");
            if arguments.contains(&"-w".into()) {
                pause(60_000);
            }
        }
        "logs" => {
            println!("18:59:07 web 2.14.0 is starting");
            println!("18:59:07 config: PAYMENT_URL is not set");
            println!("18:59:07 exit 1");
            for second in (10..60).filter(|_| has("-f")) {
                pause(300);
                println!("18:59:{second} GET /health 200");
            }
        }
        "port-forward" => {
            let (port, _) = arguments[2].split_once(':').unwrap();
            let _port = std::net::TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
            println!("Forwarding from 127.0.0.1:{port} -> 80");
            let _ = std::io::stdin().read_line(&mut String::new());
            println!("error: lost connection to pod");
        }
        _ => {}
    }
}

/// What the list above the status bar asks.
fn answer_the_list(has: impl Fn(&str) -> bool) {
    let folder = PathBuf::from(std::env::var("ZDOTDIR").unwrap());
    let kubeconfig = std::env::var("KUBECONFIG").unwrap_or_default();
    let is_right = has("--context=eu-prod")
        && has("--namespace=payments")
        && kubeconfig == folder.join("eu-prod").to_string_lossy();
    if !is_right {
        eprintln!("error: this is the wrong cluster, {kubeconfig}");
        std::process::exit(1);
    } else if let Ok(complaint) = std::fs::read_to_string(folder.join("complaint")) {
        eprintln!("{complaint}");
        std::process::exit(1);
    } else if has("--output=yaml") {
        println!("{CONFIG}");
    } else if folder.join("recovered").exists() {
        println!(
            "{}",
            PODS.replace(
                "0/1     CrashLoopBackOff   12 (2m ago)",
                "1/1     Running            13 (9s ago)"
            )
        );
    } else {
        println!("{PODS}");
    }
}

const PODS: &str = "\
NAME                        READY   STATUS             RESTARTS       AGE
backup-28371920-zk2vx       0/1     Completed          0              9h
backup-28373360-m7dcw       0/1     Completed          0              9h
backup-28374800-b8h6n       0/1     Completed          0              9h
checkout-5f6c8b7d9-t4wlj    2/2     Running            1 (3d ago)     9d
mailer-84d5f7c6b-zk2vx      1/1     Running            0              9d
redis-0                     1/1     Running            0              41d
search-6f7d5c9b4-n8q2s      1/1     Running            0              2d
web-7d9f8c6b5-b8h6n         1/1     Running            0              1h
web-7d9f8c6b5-m7dcw         1/1     Running            0              1h
web-7d9f8c6b5-x2k4p         0/1     CrashLoopBackOff   12 (2m ago)    1h
worker-6c7b9d4f88-q9zrt     0/1     Pending            0              4m";

const CONFIG: &str = "\
apiVersion: v1
kind: Pod
metadata:
  labels:
    app: web
  name: web-7d9f8c6b5-x2k4p
  namespace: payments
spec:
  containers:
  - env:
    - name: LOG_LEVEL
      value: info
    - name: DB_PASSWORD
      valueFrom:
        secretKeyRef:
          key: password
          name: shop-db
    image: registry.example.com/shop/web:2.14.0
    imagePullPolicy: IfNotPresent
    name: web
    ports:
    - containerPort: 8080
      protocol: TCP
    resources:
      limits:
        cpu: 500m
        memory: 256Mi
    startupProbe:
      httpGet:
        path: /health
        port: 8080
  dnsPolicy: ClusterFirst
  nodeName: node-3
  restartPolicy: Always
status:
  phase: Running";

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

/// Shows the window after Command-H. macOS brings the next app to the front with a delay, and if
/// that comes later than this, the window ends up behind it.
fn show_again() {
    pause(400);
    main_do(|| app().show());
}

fn window(title_or_class: &str) -> Option<Retained<NSWindow>> {
    let windows = NSApplication::sharedApplication(mtm()).windows();
    windows
        .iter()
        .find(|w| w.title().to_string() == title_or_class || find(w, title_or_class).is_some())
}

fn find(window: &NSWindow, class_name: &str) -> Option<Retained<NSView>> {
    let views = all_views(&*window.contentView()?);
    let mut views = views.into_iter();
    views.find(|v| v.class().name().to_str() == Ok(class_name))
}

/// Everything inside of it.
/// The visible window with this text somewhere, such as a popover.
fn window_with(text: &str) -> Option<Retained<NSWindow>> {
    let has_text = |w: &NSWindow| {
        let views = w.contentView().map(|v| all_views(&v)).unwrap_or_default();
        let mut fields = views
            .into_iter()
            .filter_map(|v| v.downcast::<NSTextField>().ok());
        fields.any(|f| f.stringValue().to_string().contains(text))
    };
    let windows = NSApplication::sharedApplication(mtm()).windows();
    windows.iter().find(|w| w.isVisible() && has_text(w))
}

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

/// The only window with tabs in its title bar.
fn settings() -> Option<Retained<NSWindow>> {
    let windows = NSApplication::sharedApplication(mtm()).windows();
    windows.iter().find(|w| w.toolbar().is_some())
}

/// The controls of the settings on all of their tabs.
fn controls() -> Vec<Retained<NSView>> {
    all_views(&settings().unwrap().contentView().unwrap())
}

fn control<T: objc2::DowncastTarget + AsRef<NSControl>>(action: Sel) -> Retained<T> {
    let all = controls()
        .into_iter()
        .filter_map(|v| v.downcast::<T>().ok());
    let mut all = all.filter(|c| c.as_ref().action() == Some(action));
    all.next().unwrap()
}

fn choose_tab(name: &str) {
    let items = settings().unwrap().toolbar().unwrap().items();
    let item = items
        .iter()
        .find(|i| i.label().to_string() == name)
        .unwrap();
    let app = NSApplication::sharedApplication(mtm());
    let target = item.target();
    let sent =
        unsafe { app.sendAction_to_from(item.action().unwrap(), target.as_deref(), Some(&item)) };
    assert!(sent, "{name}");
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

fn key(code: u16, chars: &str, flags: NSEventModifierFlags) {
    send_key(code, chars, flags, false);
}

fn send_key(code: u16, chars: &str, mut flags: NSEventModifierFlags, is_repeat: bool) {
    // Arrows come with these from a real keyboard, and the menu makes a difference.
    if (123..=126).contains(&code) {
        flags |= NSEventModifierFlags::Function | NSEventModifierFlags::NumericPad;
    }
    let ns_app = NSApplication::sharedApplication(mtm());
    // Command makes the letters small again. The menu compares both.
    let typed = if flags.contains(NSEventModifierFlags::Command) {
        chars.to_lowercase()
    } else {
        chars.into()
    };
    let (typed, chars) = (NSString::from_str(&typed), NSString::from_str(chars));
    let number = ns_app.keyWindow().map_or(0, |w| w.windowNumber());
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown, NSPoint::ZERO, flags, 0.0, number, None, &typed, &chars, is_repeat, code,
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

/// The line that asks, and what the assistant was asked last.
fn ask_line() -> Retained<NSView> {
    part("CrustAskLine")
}

fn phase() -> Option<Phase> {
    app().ask_line().phase()
}

fn asked() -> String {
    let folder = std::env::var("ZDOTDIR").unwrap();
    let all = std::fs::read_to_string(format!("{folder}/asked")).unwrap_or_default();
    let mut questions = all.rsplit("\n====\n");
    questions.nth(1).unwrap_or_default().into()
}

/// The line for Home Assistant, what is in its field, and what was said in the selected tab.
fn home_line() -> Retained<NSView> {
    part("CrustHomeLine")
}

fn sentence() -> Option<String> {
    app().home_line().chat(|chat| chat.draft.clone())
}

fn turns() -> Vec<(String, String)> {
    let all = app().home_line().chat(|chat| {
        let turns = chat.turns.iter();
        turns
            .map(|t| (t.sentence.clone(), t.answer.clone()))
            .collect()
    });
    all.unwrap_or_default()
}

/// The list of pods, its title with what stands behind it, the names in it, and the chosen one.
fn pod_view() -> Retained<NSView> {
    part("CrustPodView")
}

fn pod_note() -> String {
    let note = app()
        .pods()
        .list(|list| format!("{}: {}", list.title(), list.note()));
    note.unwrap_or_default()
}

fn pod_names() -> Vec<String> {
    let names = app().pods().list(|list| {
        let found = list.found();
        found.iter().map(|p| p.name.clone()).collect()
    });
    names.unwrap_or_default()
}

fn chosen_pod() -> String {
    let chosen = app()
        .pods()
        .list(|list| list.chosen().map(|p| p.name.clone()));
    chosen.flatten().unwrap_or_default()
}

/// Back in a tab, it takes a moment until its cluster is in the status bar again.
fn click_cluster() {
    let area = || app().status_bar().kube_area();
    wait("the cluster is there to click on", move || {
        app().place_of_pods().is_some() && area().size.width > 0.0
    });
    main_do(|| click("CrustStatusBar", area().origin.x + 12.0, 13.0));
}

/// Where the tour is.
fn stop() -> Option<Stop> {
    app().tour().stop()
}

/// All that a card of the tour says, by the route VoiceOver takes.
fn card() -> String {
    let label = part("CrustTour").accessibilityLabel();
    label.map(|l| l.to_string()).unwrap_or_default()
}

/// Clicks on a button of the card.
fn click_on_card(act: tour::Act) {
    let button = app().tour().buttons().into_iter().find(|b| b.1 == act);
    let (area, _) = button.unwrap_or_else(|| panic!("no button for {act:?}: {}", card()));
    let (at, size) = (area.origin, area.size);
    click(
        "CrustTour",
        at.x + size.width / 2.0,
        at.y + size.height / 2.0,
    );
}

fn has_tour_focus() -> bool {
    let first = main_window().firstResponder();
    first.is_some_and(|f| f.class().name().to_str() == Ok("CrustTour"))
}

fn has_terminal_focus() -> bool {
    let first = main_window().firstResponder();
    first.is_some_and(|f| f.class().name().to_str() == Ok("CrustTerminalView"))
}

/// Moves the mouse to a place in the rows, or clicks there.
fn at_row(kind: NSEventType, x: f64, row: usize, clicks: isize) {
    let (window, view) = (main_window(), part("CrustPodRows"));
    let place = NSPoint::new(x, (row as f64 + 0.5) * 27.0);
    let at = view.convertPoint_toView(place, None);
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind, at, NSEventModifierFlags::empty(), 0.0, window.windowNumber(), None, 0, clicks, 1.0,
    );
    let event = &*event.unwrap();
    unsafe {
        match kind {
            NSEventType::MouseMoved => msg_send![&view, mouseMoved: event],
            _ => msg_send![&view, mouseDown: event],
        }
    }
}

/// Types into the field that has the keyboard.
fn type_question(text: &str) {
    let first = main_window().firstResponder().unwrap();
    let editor = first.downcast::<NSTextView>().unwrap();
    let none = NSRange::new(NSNotFound as usize, 0);
    unsafe { editor.insertText_replacementRange(&NSString::from_str(text), none) };
}

fn press(code: u16, chars: &str) {
    main_do(|| key(code, chars, NSEventModifierFlags::empty()));
}

fn press_command(code: u16, chars: &str) {
    main_do(|| command(code, chars));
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

/// The menu that was opened last, and which of its items to choose. A real one would wait for a
/// real mouse.
static MENU: Mutex<(Vec<String>, isize)> = Mutex::new((Vec::new(), 0));

fn catch_menus() {
    extern "C-unwind" fn pop_up(_: &AnyObject, _: Sel, menu: &NSMenu, _: &NSEvent, _: &NSView) {
        let items = menu.itemArray();
        let titles = items.iter().map(|i| i.title().to_string());
        let choice = {
            let mut last = MENU.lock().unwrap();
            last.0 = titles.collect();
            last.1
        };
        menu.performActionForItemAtIndex(choice);
    }
    let method = NSMenu::class().class_method(sel!(popUpContextMenu:withEvent:forView:));
    // SAFETY: It has the signature of the method it replaces.
    unsafe {
        type PopUp = extern "C-unwind" fn(&AnyObject, Sel, &NSMenu, &NSEvent, &NSView);
        method
            .unwrap()
            .set_implementation(std::mem::transmute::<PopUp, Imp>(pop_up));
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

fn drag_files(paths: &[&str]) -> Retained<Dragged> {
    let board = NSPasteboard::pasteboardWithUniqueName();
    board.clearContents();
    let url = |path: &&str| NSURL::fileURLWithPath(&NSString::from_str(path));
    let urls = paths.iter().map(url).map(ProtocolObject::from_retained);
    let urls: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = urls.collect();
    board.writeObjects(&NSArray::from_retained_slice(&urls));
    let info = Dragged::alloc().set_ivars(board);
    unsafe { msg_send![super(info), init] }
}

fn offer_files(info: &Dragged) -> NSDragOperation {
    unsafe { msg_send![&part("CrustTerminalView"), draggingEntered: info] }
}

fn drop_files(paths: &[&str]) {
    let info = drag_files(paths);
    assert_eq!(offer_files(&info), NSDragOperation::Copy);
    let view = part("CrustTerminalView");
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

/// Any other thing a mouse does to the tabs, halfway between top and bottom.
fn mouse(kind: NSEventType, x: f64, clicks: isize) {
    mouse_below(0.0, kind, x, clicks);
}

/// The same some way below the middle.
fn mouse_below(down: f64, kind: NSEventType, x: f64, clicks: isize) {
    let (window, view) = (main_window(), part("CrustTabBar"));
    let middle = view.bounds().size.height / 2.0;
    let at = view.convertPoint_toView(NSPoint::new(x, middle + down), None);
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind, at, NSEventModifierFlags::empty(), 0.0, window.windowNumber(), None, 0, clicks, 1.0,
    );
    let event = &*event.unwrap();
    unsafe {
        match kind {
            NSEventType::LeftMouseDown => msg_send![&view, mouseDown: event],
            NSEventType::LeftMouseDragged => msg_send![&view, mouseDragged: event],
            NSEventType::MouseMoved => msg_send![&view, mouseMoved: event],
            _ => msg_send![&view, mouseUp: event],
        }
    }
}

/// Whether the system moves the window by itself if somebody pulls at this place of the tabs. That
/// happens outside of the app, so none of the events made here would show it.
fn system_moves_window(x: f64) -> bool {
    let (window, view) = (main_window(), part("CrustTabBar"));
    let middle = view.bounds().size.height / 2.0;
    let at = view.convertPoint_toView(NSPoint::new(x, middle), None);
    let areas: Option<Retained<NSString>> =
        unsafe { msg_send![&window, _lastDragRegionDataDescription] };
    // One "{{x, y}, {width, height}}" per line.
    areas.is_some_and(|text| {
        text.to_string().lines().any(|line| {
            let area = NSRectFromString(&NSString::from_str(line.trim()));
            let (from, size) = (area.origin, area.size);
            (from.x..from.x + size.width).contains(&at.x)
                && (from.y..from.y + size.height).contains(&at.y)
        })
    })
}

/// How often the tabs have handed the window to the user. For real, it would stick to the mouse.
static WINDOW_PULLS: AtomicUsize = AtomicUsize::new(0);

fn catch_window_pulls() {
    extern "C-unwind" fn pull(_: &AnyObject, _: Sel, _: &NSEvent) {
        WINDOW_PULLS.fetch_add(1, Ordering::SeqCst);
    }
    let method = NSWindow::class().instance_method(sel!(performWindowDragWithEvent:));
    // SAFETY: It has the signature of the method it replaces.
    unsafe {
        type Pull = extern "C-unwind" fn(&AnyObject, Sel, &NSEvent);
        method
            .unwrap()
            .set_implementation(std::mem::transmute::<Pull, Imp>(pull));
    }
}

/// The middle of a tab.
fn middle(i: usize) -> f64 {
    let room = part("CrustTabBar").bounds().size.width - 112.0;
    80.0 + (i as f64 + 0.5) * room / tabs().1 as f64
}

fn picture(view: &NSView) -> Vec<u8> {
    let bounds = view.bounds();
    let rep = view.bitmapImageRepForCachingDisplayInRect(bounds).unwrap();
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
    let empty = NSDictionary::new();
    let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &empty) };
    png.unwrap().to_vec()
}

fn save(view: &NSView, folder: &std::path::Path, name: &str) {
    std::fs::write(folder.join(format!("{name}.png")), picture(view)).unwrap();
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
    wait("new users get the tour", || {
        stop() == Some(Stop::Welcome) && card().starts_with("Welcome to Crust")
    });
    pause(300);
    main_do(|| save(&main_window().contentView().unwrap(), folder, "tour-first"));
    press(ESCAPE, "\u{1b}");
    wait("Escape ends it", || {
        stop().is_none() && has_terminal_focus()
    });
    assert_eq!(main_do(tabs), (2, 3), "and nothing has changed");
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

    println!("moving, naming and reopening tabs");
    main_do(|| command(T, "t"));
    main_do(|| command(T, "t"));
    wait("three tabs", || tabs() == (2, 3));
    run_line("cd /usr/lib; clear");
    wait("the last one is somewhere else", || {
        saved_tabs().last().is_some_and(|t| t == "/usr/lib")
    });
    main_do(|| {
        mouse(NSEventType::LeftMouseDown, middle(2), 1);
        mouse(NSEventType::LeftMouseDragged, middle(2) - 10.0, 1);
        mouse(NSEventType::LeftMouseDragged, middle(0) + 60.0, 1);
        save(&part("CrustTabBar"), folder, "dragging");
        mouse(NSEventType::LeftMouseUp, middle(0) + 60.0, 1);
    });
    wait("a tab can be dragged to another place", || {
        tabs() == (0, 3) && saved_tabs()[0] == "/usr/lib"
    });
    for i in 0..3 {
        let moves = main_do(|| system_moves_window(middle(i)));
        assert!(!moves, "the system moves the window along with tab {i}");
    }
    // Where the tab and the window are afterwards.
    let state = || (tabs(), WINDOW_PULLS.load(Ordering::SeqCst));
    let (after, pictures) = main_do(|| {
        // Further than the tab can go, so that it is exactly in its place while it is held.
        let (from, to) = (middle(0), middle(2) + 30.0);
        mouse(NSEventType::MouseMoved, from, 0);
        mouse(NSEventType::LeftMouseDown, from, 1);
        // No hand is steady when it begins to pull.
        mouse_below(5.0, NSEventType::LeftMouseDragged, from + 3.0, 1);
        mouse_below(5.0, NSEventType::LeftMouseDragged, from + 12.0, 1);
        mouse_below(5.0, NSEventType::LeftMouseDragged, to, 1);
        let held = picture(&part("CrustTabBar"));
        mouse_below(5.0, NSEventType::LeftMouseUp, to, 1);
        let dropped = picture(&part("CrustTabBar"));
        mouse(NSEventType::MouseMoved, to, 0);
        (state(), [held, dropped, picture(&part("CrustTabBar"))])
    });
    assert_eq!(after, ((2, 3), 0), "a shaky start moves the tab");
    let [held, dropped, pointed_at] = pictures;
    assert!(held == pointed_at, "the tab in the hand is not lit up");
    assert!(dropped == pointed_at, "another one is lit up after that");
    let after = main_do(|| {
        mouse(NSEventType::LeftMouseDown, middle(2), 1);
        mouse(NSEventType::LeftMouseDragged, middle(0), 1);
        mouse(NSEventType::LeftMouseUp, middle(0), 1);
        state()
    });
    assert_eq!(after, ((0, 3), 0), "and back again");
    let after = main_do(|| {
        let from = middle(0);
        mouse(NSEventType::LeftMouseDown, from, 1);
        mouse_below(8.0, NSEventType::LeftMouseDragged, from + 1.0, 1);
        mouse_below(20.0, NSEventType::LeftMouseDragged, from + 3.0, 1);
        mouse_below(20.0, NSEventType::LeftMouseUp, from + 3.0, 1);
        state()
    });
    assert_eq!(after, ((0, 3), 1), "pulling down moves the window");
    println!("  ok: a drag moves either the tab or the window");
    let edit = |text: &str| {
        main_do(|| {
            mouse(NSEventType::LeftMouseDown, middle(0), 2);
            let editor = main_window().firstResponder().unwrap();
            let editor = editor.downcast::<NSTextView>().expect("a field to type in");
            let all = NSRange::new(NSNotFound as usize, 0);
            let text = NSString::from_str(text);
            let _: () = unsafe { msg_send![&editor, insertText: &*text, replacementRange: all] };
            if text.to_string() == "deploy" {
                save(&part("CrustTabBar"), folder, "naming");
            }
        });
    };
    edit("deploy");
    main_do(|| key(RETURN, "\r", NSEventModifierFlags::empty()));
    wait("a double click gives it a name", || {
        main_window().title().to_string() == "deploy"
    });
    edit("nonsense");
    main_do(|| key(53, "\u{1b}", NSEventModifierFlags::empty()));
    pause(200);
    run_line("cd /usr/bin; clear");
    wait(
        "the name stays, and the keyboard is back in the terminal",
        || saved_tabs()[0] == "/usr/bin" && main_window().title().to_string() == "deploy",
    );
    main_do(|| command(W, "w"));
    wait("closed", || tabs().1 == 2);
    let both = NSEventModifierFlags::Command | NSEventModifierFlags::Shift;
    main_do(|| key(T, "T", both));
    wait("Command-Shift-T brings it back", || {
        tabs() == (0, 3)
            && saved_tabs()[0] == "/usr/bin"
            && main_window().title().to_string() == "deploy"
    });
    edit("");
    main_do(|| key(RETURN, "\r", NSEventModifierFlags::empty()));
    wait("without a name it finds one itself", || {
        main_window().title().to_string() == "/usr/bin"
    });
    main_do(|| command(T, "t"));
    wait("another one", || tabs() == (3, 4));
    run_line("sleep 2; exit");
    main_do(|| command(18, "1"));
    main_do(|| mouse(NSEventType::LeftMouseDown, middle(0), 2));
    wait("it ends while the first one gets a name", || {
        tabs() == (0, 3)
    });
    pause(200);
    assert!(main_do(has_field), "the name keeps the keyboard");
    press_command(F, "f");
    pause(200);
    assert!(main_do(has_field), "and then the search has it");
    press(ESCAPE, "\u{1b}");
    wait("and the terminal after that", has_terminal_focus);

    println!("servers");
    let welcomes = || screen().matches("welcome to web1").count();
    run_line("clear; $ZDOTDIR/ssh web1");
    wait("connected", || welcomes() == 1);
    pause(400);
    main_do(|| command(T, "t"));
    wait("a new tab goes to the same server", || {
        tabs() == (3, 4) && welcomes() == 1
    });
    pause(400);
    run_line("lose");
    wait("a lost connection is offered again", || {
        screen().trim_end().ends_with("/ssh web1") && welcomes() == 1
    });
    main_do(|| key(RETURN, "\r", NSEventModifierFlags::empty()));
    wait("Return is enough to be back", || welcomes() == 2);
    pause(400);
    run_line("exit");
    wait("logged out", || {
        screen().contains("Connection to web1 closed.\n")
    });
    pause(1800);
    assert!(
        main_do(|| screen().trim_end().ends_with('>')),
        "nobody wants to go back after an exit"
    );
    for left in [3, 2, 1] {
        main_do(|| app().change(|s| s.confirm_close = false));
        main_do(|| command(W, "w"));
        wait("closed", move || tabs().1 == left);
    }
    main_do(|| app().change(|s| s.confirm_close = true));
    run_line("exit");
    wait("logged out there, too", || {
        app().active().unwrap().running().is_none()
    });

    println!("web servers");
    let port = (18_000..19_000).find(|p| std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok());
    let port = port.unwrap();
    run_line(&format!("nc -l 127.0.0.1 {port}"));
    wait("a port shows up", move || {
        app().active().unwrap().ports.borrow()[..] == [port]
    });
    main_do(|| save(&part("CrustTabBar"), folder, "port"));
    main_do(|| {
        let width = part("CrustTabBar").bounds().size.width;
        click("CrustTabBar", width - 32.0 - 15.0, 14.0);
    });
    let opened = OPENED.lock().unwrap().last().cloned();
    assert_eq!(opened, Some(format!("http://localhost:{port}")));
    println!("  ok: a click on it opens {opened:?}");
    main_do(|| key(8, "\u{3}", NSEventModifierFlags::Control));
    wait("and goes away with the server", || {
        app().active().unwrap().ports.borrow().is_empty()
    });

    println!("clusters");
    // Wherever it is in the bar, or nothing.
    let cluster = || {
        let bar = part("CrustStatusBar");
        let nothing: *mut std::ffi::c_void = std::ptr::null_mut();
        let text = |x: f64| -> String {
            let at = NSPoint::new(x, 10.0);
            let text: Retained<NSString> = unsafe {
                msg_send![&bar, view: &*bar, stringForToolTip: 0isize, point: at, userData: nothing]
            };
            text.to_string()
        };
        let width = bar.bounds().size.width as i32;
        let texts = (0..width).step_by(10).map(|x| text(x.into()));
        texts.into_iter().find(|t| t.starts_with("Kubernetes"))
    };
    let shows = move |context: &str| cluster().is_some_and(|t| t.contains(context));
    run_line("clear; export KUBECONFIG=$ZDOTDIR/staging; $ZDOTDIR/kubectl get pods -n shop");
    wait("the list is there", || {
        screen().contains("CrashLoopBackOff")
    });
    wait("the tab shows where its commands would go", move || {
        shows("Context: staging\nCluster: main\nNamespace: shop")
    });
    main_do(|| save(&part("CrustStatusBar"), folder, "cluster"));
    let choose = |item: isize, pod: &'static str| {
        main_do(move || {
            MENU.lock().unwrap().1 = item;
            command_click(pod);
        });
    };
    choose(2, "web-x2k4p");
    let menu = MENU.lock().unwrap().0.join(", ");
    assert_eq!(menu, "web-x2k4p in shop, Follow Logs, Describe, Open Shell");
    wait("a command for the pod is at the prompt", || {
        screen()
            .trim_end()
            .ends_with("> kubectl describe pod --context staging -n shop web-x2k4p")
    });
    choose(1, "web-7d9f8");
    wait("another one takes its place", || {
        let logs = "> kubectl logs -f --tail=100 --context staging -n shop web-7d9f8";
        screen().trim_end().ends_with(logs)
    });
    main_do(|| key(8, "\u{3}", NSEventModifierFlags::Control));
    run_line("clear; $ZDOTDIR/kubectl get pods -w");
    let runs_kubectl = || app().active().unwrap().running().as_deref() == Some("kubectl");
    wait("a list that stays", move || {
        runs_kubectl() && screen().contains("CrashLoopBackOff")
    });
    choose(3, "web-7d9f8");
    wait(
        "then it goes to a new tab, with the way to the cluster",
        || {
            let screen = screen();
            tabs().1 == 2
                && screen.contains("> KUBECONFIG=")
                && screen.trim_end().ends_with(
                    "/staging kubectl exec -it --context staging -n shop web-7d9f8 -- sh",
                )
        },
    );
    main_do(|| command(W, "w"));
    wait("closed", || tabs().1 == 1);
    main_do(|| key(8, "\u{3}", NSEventModifierFlags::Control));
    run_line("clear; export KUBECONFIG=$ZDOTDIR/eu-prod; $ZDOTDIR/kubectl get pods");
    wait("another cluster", move || shows("Context: eu-prod"));
    main_do(|| save(&part("CrustStatusBar"), folder, "production"));
    // Nobody can read a line that is typed while a program is still running.
    wait("the prompt after it", || {
        screen().contains("CrashLoopBackOff") && screen().trim_end().ends_with('>')
    });
    run_line("clear; KUBECONFIG=$ZDOTDIR/staging $ZDOTDIR/kubectl get pods");
    wait("listed", || screen().contains("CrashLoopBackOff"));
    pause(2300);
    assert!(
        main_do(move || shows("Context: eu-prod")),
        "that was for one command"
    );
    main_do(|| app().change(|s| s.kube = false));
    wait("it can be switched off", move || cluster().is_none());
    main_do(|| app().change(|s| s.kube = true));
    wait("and on again", move || shows("Context: eu-prod"));

    let forward = format!("kubectl port-forward svc/web {port}:80");
    run_line(&format!("clear; $ZDOTDIR/{forward}"));
    wait("forwarding", || screen().contains("Forwarding from"));
    wait("the tab shows the port", move || {
        *app().active().unwrap().ports.borrow() == [port]
    });
    main_do(|| key(RETURN, "\r", NSEventModifierFlags::empty()));
    let offered = forward.clone();
    wait("a broken port-forward is offered again", move || {
        let screen = screen();
        screen.contains("lost connection to pod\n") && screen.trim_end().ends_with(&offered)
    });
    main_do(|| key(RETURN, "\r", NSEventModifierFlags::empty()));
    wait("Return starts it", || {
        screen().matches("Forwarding from").count() == 2
    });
    pause(400);
    main_do(|| key(8, "\u{3}", NSEventModifierFlags::Control));
    let ends_with_prompt = || screen().trim_end().ends_with('>');
    wait("ended", ends_with_prompt);
    pause(1800);
    assert!(
        main_do(ends_with_prompt),
        "nobody wants it back after Control-C"
    );
    run_line(&format!("clear; $ZDOTDIR/{forward} | cat"));
    wait("forwarding, with something behind it", runs_kubectl);
    pause(1100);
    main_do(|| key(RETURN, "\r", NSEventModifierFlags::empty()));
    wait("lost", || screen().contains("lost connection to pod"));
    pause(1800);
    assert!(main_do(ends_with_prompt), "half a command is not offered");

    println!("asking");
    let picture = |name: &str| {
        pause(150);
        main_do(|| save(&ask_line(), folder, name));
    };
    run_line("clear; export KUBECONFIG=$ZDOTDIR/eu-prod; PATH=$ZDOTDIR:$PATH");
    pause(300);
    run_line("clear");
    run_line("kubectl get pods -n payments");
    wait("a pod that does not start", || {
        screen().contains("CrashLoopBackOff") && screen().trim_end().ends_with('>')
    });
    let rows = main_do(|| app().view().grid_size().rows);
    main_do(|| command(K, "k"));
    wait("Command-K opens a line below the terminal", || {
        phase() == Some(Phase::Asking) && has_field() && !ask_line().isHidden()
    });
    assert_eq!(main_do(|| app().view().grid_size().rows), rows);
    picture("ask-1");
    press(RETURN, "\r");
    wait("Return alone asks what is going on", || {
        phase() == Some(Phase::Busy)
    });
    picture("ask-2");
    pause(500);
    picture("ask-3");
    wait("and there is an answer", || {
        phase() == Some(Phase::Answered)
    });
    let question = asked();
    for part in [
        "Kubernetes context eu-prod · payments",
        "> kubectl get pods -n payments\nNAME",
        "CrashLoopBackOff",
        "Question: What is going on here?",
        "Claude Code itself",
    ] {
        assert!(question.contains(part), "{part} in {question}");
    }
    picture("ask-4");
    press(RETURN, "\r");
    let logs = "> kubectl logs --previous -n payments web-x2k4p";
    wait("Return puts the command at the prompt", || {
        phase() == Some(Phase::AtPrompt) && screen().ends_with(logs)
    });
    picture("ask-5");
    press(RETURN, "\r");
    wait("once more runs it and closes the line", || {
        phase().is_none() && ask_line().isHidden() && screen().contains("PAYMENT_URL is not set")
    });
    pause(1500);
    assert_eq!(asked(), question, "nothing goes back by itself");
    main_do(|| command(K, "k"));
    wait("Command-K goes on with the conversation", || {
        phase() == Some(Phase::Asking) && has_field()
    });
    picture("ask-6");
    assert_eq!(asked(), question);
    press(RETURN, "\r");
    wait("and only now the output is sent", || {
        phase() == Some(Phase::Answered) && asked().contains("PAYMENT_URL is not set")
    });
    assert!(asked().contains("Question: I ran it."));
    // The rules belong to the first question of a conversation.
    assert!(!asked().contains("CrashLoopBackOff") && !asked().contains("Claude Code itself"));
    picture("ask-7");
    press(RETURN, "\r");
    wait("a command that changes something", || {
        screen().ends_with("> kubectl rollout undo deployment/web -n payments")
    });
    picture("ask-8");
    press(ESCAPE, "\u{1b}");
    wait("Escape closes the line and leaves the command", || {
        phase().is_none() && ask_line().isHidden() && screen().ends_with("-n payments")
    });
    assert_eq!(main_do(|| app().view().grid_size().rows), rows);
    main_do(|| key(32, "\u{15}", NSEventModifierFlags::Control));

    run_line("clear; cd /usr; echo API_TOKEN=tok_example_51c09e");
    wait("a secret on the screen, and nothing from before", || {
        screen().starts_with("API_TOKEN")
    });
    main_do(|| command(K, "k"));
    wait("the conversation is still there", || {
        phase() == Some(Phase::Asking) && ask_line().frame().size.height > 150.0
    });
    main_do(|| type_question("which"));
    // The letter of this key on a Russian keyboard. Shortcuts go by the one it has with Command.
    press_command(N, "т");
    wait("Command-N begins a new one and keeps the question", || {
        let first = main_window().firstResponder();
        let editor = first.and_then(|f| f.downcast::<NSTextView>().ok());
        phase() == Some(Phase::Asking)
            && ask_line().frame().size.height < 100.0
            && editor.is_some_and(|e| e.string().to_string() == "which")
    });
    main_do(|| type_question(" file?"));
    picture("ask-8b");
    main_do(|| {
        let view = ask_line();
        // The first of the labels at the lower left.
        let y = view.bounds().size.height - 25.0;
        click("CrustAskLine", 60.0, y);
    });
    wait("a click shows what would be sent", || {
        phase() == Some(Phase::Preview)
    });
    picture("ask-9");
    press(ESCAPE, "\u{1b}");
    wait("Escape leads back to the question", || {
        phase() == Some(Phase::Asking) && has_field()
    });
    press(RETURN, "\r");
    wait("an answer with code", || phase() == Some(Phase::Answered));
    assert!(asked().contains("API_TOKEN=██████") && !asked().contains("51c09e"));
    assert!(asked().contains("Folder /usr, ") && asked().contains("Question: which file?"));
    assert!(asked().contains("Claude Code itself"), "a new conversation");
    picture("ask-10");
    main_do(|| command(C, "c"));
    let copied = || {
        let board = NSPasteboard::generalPasteboard();
        board.stringForType(unsafe { NSPasteboardTypeString })
    };
    wait("Command-C copies it", move || {
        copied().is_some_and(|t| t.to_string().starts_with("let next") && t.length() == 64)
    });
    press_command(RETURN, "\r");
    wait("Command-Return goes on in Claude Code itself", || {
        tabs().1 == 2 && screen().contains("going on with 5f0c1e9a")
    });
    main_do(|| key(8, "\u{3}", NSEventModifierFlags::Control));
    pause(300);
    main_do(|| command(W, "w"));
    wait("the first tab is free again", || {
        tabs().1 == 1 && phase().is_none()
    });

    main_do(|| command(K, "k"));
    main_do(|| type_question("two ways?"));
    press(RETURN, "\r");
    wait("two commands", || phase() == Some(Phase::Answered));
    press(125, "\u{f701}");
    picture("ask-11");
    press(16, "y");
    wait("typing on asks the next question", || {
        phase() == Some(Phase::Asking) && has_field()
    });
    main_do(|| type_question(" fail please"));
    picture("ask-12");
    press(RETURN, "\r");
    wait("a reason instead of an answer", || {
        phase() == Some(Phase::Failed)
    });
    assert!(asked().contains("Question: y fail please"));
    picture("ask-13");
    press(ESCAPE, "\u{1b}");
    wait("closed", || phase().is_none());

    run_line("clear; python3 -c 'import getpass; getpass.getpass()'");
    wait("a program asks for a password", || {
        screen().contains("Password:")
    });
    main_do(|| command(K, "k"));
    wait("then nothing is read", || {
        phase() == Some(Phase::Notice(Notice::Password))
    });
    picture("ask-14");
    run_line("geheim");
    wait("until it is over", || phase().is_none());

    let full = format!("{}/full", std::env::var("ZDOTDIR").unwrap());
    std::fs::write(&full, "").unwrap();
    let path = main_do(|| app().settings().assistant_path().to_string());
    main_do(|| app().set_assistant_path("/no/such/program"));
    main_do(|| command(K, "k"));
    wait("nobody to ask", || {
        phase() == Some(Phase::Notice(Notice::NotFound))
    });
    picture("ask-15");
    press(ESCAPE, "\u{1b}");
    main_do(|| app().set_assistant_path(&path));
    wait("nothing left of the limit", || app().used_up().is_some());
    main_do(|| command(K, "k"));
    wait("so nothing is asked", || {
        phase() == Some(Phase::Notice(Notice::UsedUp))
    });
    picture("ask-16");
    press(RETURN, "\r");
    wait("unless the user wants to", || {
        phase() == Some(Phase::Asking)
    });
    main_do(|| command(K, "k"));
    wait("Command-K closes an empty line", || phase().is_none());
    std::fs::remove_file(full).unwrap();
    main_do(|| app().set_assistant_path("/no/such/program"));
    main_do(|| app().set_assistant_path(&path));
    wait("the limits are back", || app().used_up().is_none());

    run_line("clear; echo to'p'; seq 200; echo en'd'");
    wait("a full screen", || {
        let text = screen();
        text.contains("end") && text.trim_end().ends_with('>')
    });
    let before = main_do(screen);
    main_do(|| command(K, "k"));
    // The lowest line of the terminal, above the line that asks and not behind it.
    wait("the last line stays in view", || {
        let (view, line) = (part("CrustTerminalView"), ask_line());
        let edge = |v: &NSView, y: f64| v.convertPoint_toView(NSPoint::new(0.0, y), None).y;
        let (low, high) = (edge(&view, view.bounds().size.height), edge(&view, 0.0));
        (low.min(high) - edge(&line, 0.0)).abs() < 0.5
    });
    main_do(|| app().active().unwrap().scroll(Scroll::Top));
    main_do(|| app().view().request_frame());
    wait("and the first line can be reached", || {
        let (view, frame) = (part("CrustTerminalView"), main_window());
        let top = |v: &NSView| v.convertRect_toView(v.bounds(), None).max().y;
        screen().contains("top") && (top(&view) + 32.0 - frame.frame().size.height).abs() < 0.5
    });
    main_do(|| app().active().unwrap().scroll(Scroll::Bottom));
    press(ESCAPE, "\u{1b}");
    wait("closing it changes nothing", || screen() == before);

    run_line("clear; echo some'thing'");
    wait("something to clear", || screen().contains("something"));
    main_do(|| {
        let flags = NSEventModifierFlags::Command | NSEventModifierFlags::Shift;
        key(K, "K", flags);
    });
    wait("Command-Shift-K clears the buffer", || {
        !screen().contains("something")
    });
    main_do(|| app().change(|s| s.ask = false));
    run_line("echo some'thing'");
    wait("something again", || screen().contains("something"));
    main_do(|| command(K, "k"));
    wait("without anybody to ask Command-K does it", || {
        !screen().contains("something") && phase().is_none()
    });
    main_do(|| app().change(|s| s.ask = true));

    search(folder);
    conversation();
    secure_input();

    home_assistant(folder);

    println!("pods");
    let picture = |name: &str| {
        pause(200);
        main_do(|| save(&main_window().contentView().unwrap(), folder, name));
    };
    let place = |name: &str| PathBuf::from(std::env::var("ZDOTDIR").unwrap()).join(name);
    let copied = || {
        let board = NSPasteboard::generalPasteboard();
        let text = board.stringForType(unsafe { NSPasteboardTypeString });
        text.map(|t| t.to_string()).unwrap_or_default()
    };
    let is_open = || app().pods().is_open();
    let is_ready = || !pod_names().is_empty() && has_field();
    let count = main_do(tabs).1;
    run_line("clear; export KUBECONFIG=$ZDOTDIR/eu-prod");
    pause(300);
    run_line("clear; kubectl version");
    wait("the cluster is in the status bar", || {
        let place = app().place_of_pods();
        place.is_some_and(|p| p.context == "eu-prod")
            && app().status_bar().kube_area().size.width > 0.0
    });
    let at_prompt = || app().active().is_some_and(|s| s.takes_commands());
    wait("a prompt", at_prompt);
    run_line("clear");
    pause(300);
    main_do(|| app().status_bar().display());
    let rows = main_do(|| app().view().grid_size().rows);
    click_cluster();
    assert_eq!(
        main_do(pod_note),
        "payments: on eu-prod · asking the cluster…"
    );
    picture("pods-1");
    wait("a click on the cluster lists its pods", is_ready);
    assert_eq!(
        main_do(pod_note),
        "payments: on eu-prod · 8 pods, 2 are not ready"
    );
    assert!(main_do(chosen_pod).starts_with("web-") && main_do(chosen_pod).ends_with("x2k4p"));
    assert_eq!(main_do(|| app().view().grid_size().rows), rows);
    picture("pods-2");
    press(DOWN, "\u{f701}");
    press(DOWN, "\u{f701}");
    assert_eq!(main_do(chosen_pod), "checkout-5f6c8b7d9-t4wlj");
    press(UP, "\u{f700}");
    assert_eq!(main_do(chosen_pod), "worker-6c7b9d4f88-q9zrt");
    main_do(|| at_row(NSEventType::MouseMoved, 40.0, 4, 0));
    assert_eq!(main_do(chosen_pod), "redis-0", "the mouse chooses as well");
    let width = main_do(|| part("CrustPodRows").bounds().size.width);
    main_do(|| at_row(NSEventType::MouseMoved, width - 30.0, 2, 0));
    picture("pods-3");
    main_do(|| type_question("web"));
    wait("typing filters", || pod_names().len() == 3);
    let height = main_do(|| pod_view().frame().size.height);
    picture("pods-4");
    main_do(|| type_question("no"));
    wait("nothing is left", || pod_names().is_empty());
    assert_eq!(main_do(|| pod_view().frame().size.height), height);
    picture("pods-5");
    for _ in 0..5 {
        press(51, "\u{7f}");
    }
    wait("and everything is back", || pod_names().len() == 8);

    press_command(RETURN, "\r");
    let config = || app().pods().list(|l| l.config().cloned()).flatten();
    wait("Command-Return opens the config", || config().is_some());
    picture("pods-6");
    wait("and there it is", || {
        config().is_some_and(|c| c.text.is_some_and(|t| t.unwrap().starts_with("apiVersion")))
    });
    picture("pods-7");
    press(121, "\u{f72d}");
    picture("pods-8");
    press_command(C, "c");
    wait("Command-C copies all of it", move || {
        copied().starts_with("apiVersion: v1\nkind: Pod")
            && copied().trim_end().ends_with("phase: Running")
    });
    press(ESCAPE, "\u{1b}");
    wait("Escape leads back to the list", || {
        config().is_none() && is_ready() && pod_names().len() == 8
    });
    main_do(|| at_row(NSEventType::LeftMouseDown, width - 130.0, 0, 1));
    wait("a click on Show config does the same", || {
        config().is_some()
    });
    main_do(|| click("CrustPodView", 26.0, 24.0));
    wait("and one on the arrow leads back", || {
        config().is_none() && is_ready()
    });

    main_do(|| {
        command(RETURN, "\r");
        app().show_tour();
    });
    pause(1500);
    press(ESCAPE, "\u{1b}");
    wait(
        "a config that came during the tour is there after it",
        || {
            let text = config().and_then(|c| c.text);
            stop().is_none() && text.is_some_and(|t| t.unwrap().starts_with("apiVersion"))
        },
    );
    press(ESCAPE, "\u{1b}");
    wait("and the keyboard, too", || {
        stop().is_none() && config().is_none() && is_ready()
    });
    main_do(|| {
        main_window().makeFirstResponder(Some(&part("CrustTerminalView")));
        app().show_tour();
    });
    press(ESCAPE, "\u{1b}");
    wait("unless it was in the terminal", || {
        stop().is_none() && is_open() && has_terminal_focus()
    });
    main_do(|| click("CrustPodView", width / 2.0, 24.0));
    wait("a click brings it back", is_ready);

    std::fs::write(place("recovered"), "").unwrap();
    wait("the list keeps up", || {
        pod_note().ends_with("8 pods, 1 is not ready")
    });
    let logs = "kubectl logs -f --tail=100 --context eu-prod -n payments web-7d9f8c6b5-x2k4p";
    main_do(|| type_question("x2k4p"));
    press(RETURN, "\r");
    wait("Return shows the logs in the terminal", move || {
        !is_open() && pod_view().isHidden() && screen().contains(logs) && has_terminal_focus()
    });
    wait("live", || screen().matches("GET /health").count() > 2);
    assert_eq!(main_do(tabs).1, count);
    picture("pods-9");

    click_cluster();
    wait("open again", is_ready);
    main_do(|| at_row(NSEventType::LeftMouseDown, 40.0, 1, 1));
    main_do(|| at_row(NSEventType::LeftMouseDown, 40.0, 1, 2));
    wait(
        "a busy tab goes on, and a new one shows the logs",
        move || {
            let logs = "KUBECONFIG=";
            tabs().1 == count + 1 && screen().contains(logs) && screen().contains("GET /health")
        },
    );
    assert!(!main_do(is_open));
    main_do(|| key(C, "\u{3}", NSEventModifierFlags::Control));
    wait("Control-C ends them", at_prompt);
    main_do(|| command(W, "w"));
    wait("back in the first tab", move || tabs().1 == count);
    main_do(|| key(C, "\u{3}", NSEventModifierFlags::Control));
    wait("free again", at_prompt);

    main_do(|| type_text("echo half a line"));
    pause(200);
    click_cluster();
    wait("open", is_ready);
    press(RETURN, "\r");
    wait("nothing is run behind something half typed", move || {
        tabs().1 == count + 1 && screen().contains("GET /health")
    });
    main_do(|| key(C, "\u{3}", NSEventModifierFlags::Control));
    wait("over", at_prompt);
    main_do(|| command(W, "w"));
    wait("the line is still there", move || {
        tabs().1 == count && screen().trim_end().ends_with("> echo half a line")
    });
    main_do(|| key(C, "\u{3}", NSEventModifierFlags::Control));

    for (name, complaint, note) in [
        (
            "pods-10",
            "Unable to connect to the server: dial tcp 10.20.0.1:6443: i/o timeout",
            "eu-prod does not answer: Maybe the VPN is off.",
        ),
        (
            "pods-11",
            "Error from server (Forbidden): pods is forbidden: User \"dev\" cannot list resource \"pods\" in API group \"\" in the namespace \"payments\"",
            "You may not see the pods in payments: Your account on eu-prod is missing the right to list them.",
        ),
    ] {
        std::fs::write(place("complaint"), complaint).unwrap();
        click_cluster();
        wait(note, move || pod_note() == note);
        picture(name);
        std::fs::remove_file(place("complaint")).unwrap();
        main_do(|| {
            let width = pod_view().bounds().size.width;
            click("CrustPodView", width - 40.0, 24.0);
        });
        wait("Try again tries again", is_ready);
        press(ESCAPE, "\u{1b}");
        wait("Escape closes it", move || {
            !is_open() && has_terminal_focus()
        });
    }

    click_cluster();
    wait("open", is_ready);
    main_do(|| command(K, "k"));
    wait("Command-K takes its place", move || {
        !is_open() && pod_view().isHidden() && phase() == Some(Phase::Asking)
    });
    click_cluster();
    wait("and the other way round", move || {
        is_open() && phase().is_none() && ask_line().isHidden()
    });
    wait("ready", is_ready);
    click_cluster();
    wait("a second click closes it", move || !is_open());

    main_do(|| {
        let bar = part("CrustStatusBar");
        bar.updateTrackingAreas();
        let owners = bar.trackingAreas().into_iter().map(|a| a.owner());
        let owners: Vec<_> = owners.flatten().collect();
        let own = |o: &Retained<AnyObject>| std::ptr::eq(&**o, (&*bar as *const NSView).cast());
        assert_eq!(owners.iter().filter(|o| own(o)).count(), 1);
        assert!(
            owners.iter().any(|o| !own(o)),
            "the tooltips are still there"
        );
    });

    main_do(|| command(T, "t"));
    wait("a second tab", move || {
        tabs() == (count, count + 1) && at_prompt()
    });
    run_line("sleep 3; exit");
    main_do(|| command(18, "1"));
    wait("the first", || tabs().0 == 0);
    click_cluster();
    for (code, char) in [(W, "w"), (14, "e"), (7, "x"), (51, "\u{7f}"), (11, "b")] {
        press(code, char);
    }
    assert!(
        main_do(pod_names).is_empty(),
        "the cluster was too fast for this"
    );
    wait("what is typed too early is not lost", || {
        pod_names().len() == 3 && has_field()
    });
    wait("another tab ends", move || tabs().1 == count);
    assert!(
        main_do(is_open) && main_do(has_field),
        "that does not matter here"
    );
    for _ in 0..3 {
        press(51, "\u{7f}");
    }

    let complaint = "error: You must be logged in to the server (Unauthorized)";
    std::fs::write(place("complaint"), complaint).unwrap();
    let note = "payments: on eu-prod · 8 pods, but you are not signed in any more";
    wait("an old list says so", move || pod_note() == note);
    picture("pods-14");
    std::fs::remove_file(place("complaint")).unwrap();
    main_do(|| {
        let width = pod_view().bounds().size.width;
        click("CrustPodView", width - 14.0 - 200.0 - 12.0 - 30.0, 24.0);
    });
    wait("Try again helps there as well", || {
        pod_note() == "payments: on eu-prod · 8 pods, 1 is not ready" && has_field()
    });
    click_cluster();
    click_cluster();
    wait("open", is_ready);
    main_do(|| app().focus_terminal());
    std::fs::copy(place("staging"), place("eu-prod")).unwrap();
    run_line("");
    wait("the list goes where the next command would go", || {
        pod_note().starts_with("No pods from shop") || pod_note().starts_with("shop: on staging")
    });
    main_do(|| {
        main_window().setContentSize(NSSize::new(380.0, 420.0));
    });
    std::fs::remove_file(place("recovered")).unwrap();
    std::fs::write(
        place("eu-prod"),
        std::fs::read_to_string(place("staging"))
            .unwrap()
            .replace("staging", "eu-prod")
            .replace("shop", "payments"),
    )
    .unwrap();
    run_line("");
    wait("and back", || pod_names().len() == 8);
    picture("pods-12");
    main_do(|| {
        main_window().setContentSize(NSSize::new(620.0, 500.0));
    });
    picture("pods-13");
    click_cluster();
    main_do(|| {
        main_window().setContentSize(NSSize::new(960.0, 600.0));
    });

    println!("tour");
    let show_tour = || {
        let menu = NSApplication::sharedApplication(mtm()).mainMenu().unwrap();
        let menu = menu.itemAtIndex(0).unwrap().submenu().unwrap();
        menu.performActionForItemAtIndex(menu.indexOfItemWithTitle(ns_string!("Show Tour")));
    };
    let picture = |name: &str| {
        pause(500);
        main_do(|| save(&main_window().contentView().unwrap(), folder, name));
    };
    let size = || main_window().contentView().unwrap().bounds().size;
    let ask_field = || {
        let line = all_views(&ask_line());
        let mut fields = line
            .into_iter()
            .filter_map(|v| v.downcast::<NSTextField>().ok());
        let field = fields.find(|f| f.isEditable() && !f.isHidden());
        field.map(|f| f.stringValue().to_string())
    };
    run_line("cd; clear");
    wait("an empty screen", || screen().trim() == "~ >");
    main_do(|| {
        app().change(|s| s.status_bar = false);
        app().pods().close();
        let mut frame = main_window().frame();
        frame.size = NSSize::new(480.0, 330.0);
        main_window().setFrame_display(frame, true);
    });
    let (small, before, count) = main_do(|| (size(), asked(), tabs().1));
    let text = main_do(screen);
    press_command(K, "k");
    main_do(|| {
        type_question("my own question");
        // A dead key that still waits for its letter.
        let editor = main_window().firstResponder().unwrap();
        let editor = editor.downcast::<NSTextView>().unwrap();
        let (one, none) = (NSRange::new(1, 0), NSRange::new(NSNotFound as usize, 0));
        let accent = ns_string!("´");
        unsafe { editor.setMarkedText_selectedRange_replacementRange(accent, one, none) };
    });
    main_do(show_tour);
    wait(
        "the menu shows it again, in a window with enough room",
        || stop() == Some(Stop::Welcome) && size().width >= 760.0 && size().height >= 520.0,
    );
    assert!(main_do(has_tour_focus) && main_do(|| ask_line().isHidden()));
    picture("tour-0");
    press(LEFT, "\u{f702}");
    assert_eq!(
        main_do(stop),
        Some(Stop::Welcome),
        "there is nothing before"
    );
    press(RETURN, "\r");
    wait("asking comes first, with an example", || {
        stop() == Some(Stop::Ask)
            && phase().is_some()
            && !ask_line().isHidden()
            && card().contains("⌘K")
            && part("CrustStatusBar").isHidden()
    });
    picture("tour-1");
    let promises = || card().contains("blacks out passwords");
    assert!(main_do(promises));
    main_do(|| app().change(|s| s.black_out = false));
    assert!(!main_do(promises), "not if that is switched off");
    main_do(|| app().change(|s| s.black_out = true));
    press_command(K, "k");
    press_command(T, "t");
    press_command(W, "w");
    main_do(|| send_key(RETURN, "\r", NSEventModifierFlags::empty(), true));
    let files = || offer_files(&drag_files(&["/usr"]));
    assert_eq!(main_do(files), NSDragOperation::None);
    pause(200);
    assert_eq!(main_do(stop), Some(Stop::Ask), "the keys do nothing here");
    assert_eq!(main_do(tabs).1, count);
    press_command(43, ",");
    wait("the settings open at the page of the stop", || {
        settings().is_some_and(|w| w.isKeyWindow() && w.title().to_string() == "AI")
    });
    picture("tour-aside");
    press_command(W, "w");
    wait("closing them leads back to the tour", || {
        !settings().is_some_and(|w| w.isVisible())
            && main_window().isKeyWindow()
            && stop() == Some(Stop::Ask)
            && has_tour_focus()
    });
    press(RIGHT, "\u{f703}");
    wait("then the home, also with one", || {
        stop() == Some(Stop::Home)
            && phase().is_none()
            && ask_line().isHidden()
            && !turns().is_empty()
            && !home_line().isHidden()
    });
    picture("tour-2");
    main_do(|| {
        let is_ready = matches!(app().home_state(), State::Good(_));
        assert_ne!(is_ready, card().contains("Once this is set up"));
    });
    press_command(H, "h");
    pause(300);
    let is_hidden = || NSApplication::sharedApplication(mtm()).isHidden();
    assert!(!main_do(is_hidden), "Command-H does not hide Crust here");
    press(RETURN, "\r");
    wait("then the pods with the status bar", || {
        stop() == Some(Stop::Pods)
            && turns().is_empty()
            && pod_note().starts_with("shop: on eu-prod")
            && !part("CrustStatusBar").isHidden()
    });
    picture("tour-3");
    press(RETURN, "\r");
    wait("then the branch", || {
        stop() == Some(Stop::Git)
            && pod_view().isHidden()
            && app().status_bar().git_area().size.width > 0.0
    });
    picture("tour-4");
    press(LEFT, "\u{f702}");
    wait("there is a way back", || {
        stop() == Some(Stop::Pods) && !pod_view().isHidden()
    });
    press(RETURN, "\r");
    press(RETURN, "\r");
    wait("the hotkey comes last", || stop() == Some(Stop::Last));
    picture("tour-5");
    press(TAB, "\t");
    picture("tour-6");
    press(ESCAPE, "\u{1b}");
    pause(100);
    assert_eq!(main_do(stop), Some(Stop::Last), "only recording has ended");
    press(TAB, "\t");
    // The menu has this one, but recording comes first.
    main_do(|| {
        let both = NSEventModifierFlags::Command | NSEventModifierFlags::Shift;
        key(K, "K", both);
    });
    wait("a hotkey can be chosen here", || {
        let label = app().settings().hotkey.as_ref().map(|k| k.label.clone());
        label.as_deref() == Some("⇧⌘K") && card().contains("⇧⌘K brings up Crust")
    });
    main_do(|| app().set_hotkey(None));
    picture("tour-7");
    press(TAB, "\t");
    main_do(|| app().open_settings(None));
    wait("the settings are in front", || {
        settings().is_some_and(|w| w.isKeyWindow())
    });
    press_command(W, "w");
    wait("and gone", || main_window().isKeyWindow());
    // Somebody moves the window a little.
    main_do(|| {
        let at = main_window().frame().origin;
        main_window().setFrameOrigin(NSPoint::new(at.x + 1.0, at.y));
    });
    // This ends the tour, because recording is over since the window has lost the keyboard.
    press(ESCAPE, "\u{1b}");
    wait("everything is as it was", move || {
        stop().is_none()
            && size() == small
            && home_line().isHidden()
            && pod_view().isHidden()
            && phase() == Some(Phase::Asking)
            && ask_field().as_deref() == Some("my own question´")
    });
    assert!(main_do(has_field), "with the keyboard where it was");
    assert!(main_do(|| part("CrustStatusBar").isHidden()));
    assert_eq!(main_do(asked), before, "nobody was asked anything");
    // In a larger window, some of what was above came back.
    assert!(
        main_do(screen).ends_with(&text),
        "nothing came into the terminal"
    );

    press(RETURN, "\r");
    main_do(show_tour);
    main_do(|| click_on_card(tour::Act::Next));
    main_do(|| click_on_card(tour::Act::Go(Stop::Git)));
    wait("a click on a chevron goes there", || {
        stop() == Some(Stop::Git) && phase().is_none()
    });
    let since = before.clone();
    wait("the question is on its way", move || asked() != since);
    pause(3000);
    assert!(
        main_do(has_tour_focus),
        "its answer does not take the keyboard"
    );
    main_do(|| click_on_card(tour::Act::End));
    wait("it is there after the tour", || {
        stop().is_none() && phase() == Some(Phase::Answered)
    });
    main_do(|| app().ask_line().close());

    let signed_out = PathBuf::from(std::env::var("ZDOTDIR").unwrap()).join("signed-out");
    std::fs::write(&signed_out, "").unwrap();
    main_do(|| app().set_assistant(Some(Assistant::Codex)));
    main_do(|| app().set_assistant(Some(Assistant::Claude)));
    main_do(show_tour);
    press(RETURN, "\r");
    wait("the card offers to sign in", || {
        let buttons = app().tour().buttons();
        buttons.iter().any(|b| b.1 == tour::Act::SignIn)
    });
    picture("tour-8");
    main_do(|| click_on_card(tour::Act::SignIn));
    wait("which has a tab of its own", move || {
        stop().is_none() && tabs().1 == count + 1 && has_terminal_focus()
    });
    // Back from the browser, in another tab. It would find out by itself as well, but later.
    main_do(|| app().select_tab(0));
    std::fs::remove_file(&signed_out).unwrap();
    main_do(press_hotkey);
    wait("hidden for the browser", || !main_window().isVisible());
    main_do(press_hotkey);
    wait("and then it goes on where it was", || {
        stop() == Some(Stop::Ask) && card().contains("Claude Code: connected")
    });
    press(ESCAPE, "\u{1b}");
    main_do(|| {
        app().change(|s| s.confirm_close = false);
        app().select_tab(count);
    });
    press_command(W, "w");
    wait("closed", move || tabs().1 == count);
    main_do(|| app().change(|s| s.confirm_close = true));
    main_do(|| {
        app().set_hotkey(None);
        app().change(|s| s.status_bar = true);
    });

    new_version(folder);

    println!("clipboard and selection");
    // What comes out is not on the clipboard yet.
    main_do(|| crust::view::set_pasteboard("echo 'grö'ße 42\necho zwei"));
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
    main_do(|| app().set_assistant(Some(Assistant::Codex)));
    wait("Codex can be asked instead", || {
        limits().starts_with("Codex\n5-hour limit: 12% used, resets ")
            && limits().ends_with("Weekly limit: 75% used")
    });
    main_do(|| save(&part("CrustStatusBar"), folder, "codex"));
    main_do(|| app().set_assistant(Some(Assistant::Claude)));
    wait("and Claude Code again", || {
        limits().starts_with("Claude Code\n") && limits().contains("42%")
    });
    main_do(|| save(&part("CrustTabBar"), folder, "title"));
    main_do(|| command(43, ","));
    wait("Command-Comma opens the settings", || {
        settings().is_some_and(|w| w.isVisible())
    });
    main_do(|| choose_tab("Window"));
    main_do(|| {
        let w = settings().unwrap();
        let mut views = controls().into_iter();
        let recorder = views.find(|v| v.class().name() == c"CrustHotkeyRecorder");
        let recorder = recorder.unwrap();
        assert!(!recorder.isHiddenOrHasHiddenAncestor());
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
        let field: Retained<NSTextField> = control(sel!(assistantPathChanged:));
        if let Some(text) = text {
            field.setStringValue(&NSString::from_str(text));
            unsafe { field.sendAction_to(field.action(), field.target().as_deref()) };
        }
        field.stringValue().to_string()
    };
    let says = |text: &str| {
        let mut fields = controls()
            .into_iter()
            .filter_map(|v| v.downcast::<NSTextField>().ok());
        fields.any(|f| f.stringValue().to_string().ends_with(text))
    };
    let usable = || control::<NSButton>(sel!(askChanged:)).isEnabled();
    main_do(|| choose_tab("AI"));
    let fake = main_do(|| path(None));
    assert!(fake.ends_with("/claude"), "{fake}");
    main_do(|| path(Some(" /no/such/program ")));
    wait("a wrong path to Claude Code is noticed", || {
        says("Scripts need chmod +x.") && !limits().contains("limit:") && !usable()
    });
    main_do(|| path(Some(&fake)));
    wait("the right one is asked immediately", || {
        says("signed in to your Claude plan") && limits().contains("42%") && usable()
    });
    let choose = |name: &str| {
        let menu: Retained<NSPopUpButton> = control(sel!(assistantChanged:));
        menu.selectItemWithTitle(&NSString::from_str(name));
        unsafe { menu.sendAction_to(menu.action(), menu.target().as_deref()) };
    };
    main_do(|| choose("None"));
    wait("there can be no AI at all", || {
        let field: Retained<NSTextField> = control(sel!(assistantPathChanged:));
        app().settings().assistant.is_none()
            && field.isHidden()
            && !usable()
            && !limits().contains("limit:")
    });
    main_do(|| choose("Claude Code"));
    wait("and one again, with its path", || {
        says("signed in to your Claude plan") && path(None) == fake
    });
    main_do(|| {
        let field: Retained<NSTextField> = control(sel!(assistantPathChanged:));
        settings().unwrap().makeFirstResponder(Some(&field));
        let editor = settings().unwrap().firstResponder().unwrap();
        let none = NSRange::new(NSNotFound as usize, 0);
        let editor = editor.downcast::<NSTextView>().unwrap();
        unsafe { editor.insertText_replacementRange(ns_string!("/typed"), none) };
        choose("Codex");
    });
    let (chosen, typed) = main_do(|| {
        let s = app().settings();
        (s.assistant, s.claude_path.clone())
    });
    assert_eq!(chosen, Some(Assistant::Codex), "right after typing a path");
    assert_eq!(typed, "/typed", "which belongs to the one before");
    main_do(|| {
        choose("Claude Code");
        path(Some(&fake));
    });
    wait("back to the first one", || {
        says("signed in to your Claude plan") && limits().contains("42%") && path(None) == fake
    });
    main_do(|| unsafe { control::<NSButton>(sel!(explainAssistantPath:)).performClick(None) });
    let help = || window_with("-o BatchMode");
    wait("the question mark shows the script", || help().is_some());
    pause(400);
    main_do(|| save(&help().unwrap().contentView().unwrap(), folder, "help"));
    main_do(|| help().unwrap().close());
    main_do(|| settings().unwrap().makeKeyWindow());
    main_do(|| app().change(|s| (s.opacity, s.blur) = (0.5, 33.0)));
    for name in ["General", "Window", "Appearance", "AI", "Home Assistant"] {
        main_do(|| choose_tab(name));
        pause(300);
        main_do(|| {
            let w = settings().unwrap();
            assert_eq!(w.title().to_string(), name);
            // With the row of tabs above it.
            let whole = unsafe { w.contentView().unwrap().superview() }.unwrap();
            save(&whole, folder, &format!("settings-{}", name.to_lowercase()));
        });
    }
    main_do(|| {
        let slider = control::<NSSlider>;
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
        !settings().is_some_and(|w| w.isVisible()) && tabs().1 == 1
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
    main_do(|| {
        let app = NSApplication::sharedApplication(mtm());
        unsafe { app.sendAction_to_from(sel!(closeTab:), None, None) };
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
        settings().is_some_and(|w| w.isKeyWindow())
    });
    let count = tabs_now().1;
    main_do(|| command(T, "t"));
    wait("a new tab takes the keyboard from them", move || {
        tabs().1 == count + 1 && main_window().isKeyWindow()
    });
    main_do(|| command(W, "w"));
    wait("closed", move || tabs().1 == count);
    main_do(|| settings().unwrap().makeKeyWindow());
    main_do(|| app().set_dock_icon(false));
    pause(500);
    wait(
        "switching it off leaves both windows where they are",
        || {
            !in_dock()
                && NSApplication::sharedApplication(mtm()).isActive()
                && settings().is_some_and(|w| w.isKeyWindow())
                && main_window().isVisible()
        },
    );
    main_do(|| command(W, "w"));
    wait("shortcuts work without the menu bar", || {
        !settings().is_some_and(|w| w.isVisible()) && main_window().isKeyWindow()
    });
    main_do(press_hotkey);
    wait("hidden", || !main_window().isVisible());
    pause(500);
    main_do(|| choose_from_menu_icon("Settings…"));
    wait("the icon in the menu bar opens the settings alone", || {
        settings().is_some_and(|w| w.isKeyWindow()) && !main_window().isVisible()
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
    main_do(|| command(T, "t"));
    wait("with a second one", || {
        tabs() == (1, 2) && main_window().isKeyWindow()
    });
    press_command(F, "f");
    wait("somebody searches", || app().search_line().is_open());
    main_do(|| main_window().performClose(None));
    wait("the red button ends both", || {
        !main_window().isVisible() && tabs().1 == 0 && saved_tabs().is_empty()
    });
    main_do(press_hotkey);
    wait("and nothing of them is left", || {
        main_window().isVisible()
            && tabs() == (0, 1)
            && !app().search_line().is_open()
            && has_terminal_focus()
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

/// Whether somebody could type into a line now.
fn has_field() -> bool {
    let first = main_window().firstResponder();
    first.is_some_and(|f| f.downcast_ref::<NSTextView>().is_some())
}

/// Talks to a Home Assistant that is not one.
fn home_assistant(folder: &std::path::Path) {
    println!("home assistant");
    let server = StandIn::start();
    let address = server.address();
    let ns_app = || NSApplication::sharedApplication(mtm());
    main_do(|| command(H, "h"));
    wait("without Home Assistant, Command-H hides Crust", || {
        ns_app().isHidden()
    });
    show_again();
    wait("and back", || {
        main_window().isKeyWindow() && main_window().alphaValue() == 1.0
    });
    main_do(|| app().set_home_servers(&address, ""));
    main_do(|| app().set_home_token("wrong"));
    wait("a wrong token is noticed", || {
        app().home_state() == State::Bad(Failure::Refused)
    });
    main_do(|| app().set_home_token(TOKEN));
    let is_good = || matches!(app().home_state(), State::Good(_));
    wait("the right one is accepted", is_good);

    main_do(|| app().open_settings(Some(Page::Home)));
    wait("the settings have a tab for it", || {
        settings().is_some_and(|w| w.isKeyWindow() && w.title().to_string() == "Home Assistant")
    });
    let is_saved = || {
        let field: Retained<NSTextField> = control(sel!(homeTokenChanged:));
        let shown = field.stringValue().to_string();
        assert_eq!(shown, "·".repeat(16), "never the token itself");
        app().settings().home_token && app().vault().read().as_deref() == Some(TOKEN)
    };
    main_do(|| {
        let token: Retained<NSTextField> = control(sel!(homeTokenChanged:));
        settings().unwrap().makeFirstResponder(Some(&token));
        settings().unwrap().makeFirstResponder(None);
    });
    assert!(main_do(is_saved), "looking at the token does not change it");
    main_do(|| app().set_home_token(""));
    wait("the token is gone", || !app().settings().home_token);
    let (shown, has_token) = main_do(|| {
        let token: Retained<NSTextField> = control(sel!(homeTokenChanged:));
        settings().unwrap().makeFirstResponder(Some(&token));
        let editor = settings().unwrap().firstResponder().unwrap();
        let none = NSRange::new(NSNotFound as usize, 0);
        let editor = editor.downcast::<NSTextView>().unwrap();
        unsafe { editor.insertText_replacementRange(&NSString::from_str(TOKEN), none) };
        let shown = token.stringValue().to_string();
        (shown, app().settings().home_token)
    });
    assert!(shown == TOKEN && !has_token, "not before it is saved");
    wait("a pasted token is tried immediately", is_good);
    assert!(main_do(is_saved), "and saved");
    let enter = |text: &str| {
        let field: Retained<NSTextField> = control(sel!(homeServerChanged:));
        field.setStringValue(&NSString::from_str(text));
        unsafe { field.sendAction_to(field.action(), field.target().as_deref()) };
        field.stringValue().to_string()
    };
    assert_eq!(main_do(|| enter("ha local")), "ha local");
    let no_address = State::NoAddress("ha local".into());
    assert_eq!(main_do(|| app().home_state()), no_address);
    assert_eq!(main_do(|| app().settings().home_server.clone()), address);
    let server_field = || {
        let field: Retained<NSTextField> = control(sel!(homeServerChanged:));
        field.stringValue().to_string()
    };
    main_do(|| choose_tab("AI"));
    main_do(|| choose_tab("Home Assistant"));
    assert_eq!(main_do(|| app().home_state()), no_address, "still there");
    assert_eq!(main_do(server_field), "ha local");
    main_do(|| app().set_home_token("two words"));
    assert_eq!(main_do(|| app().home_state()), State::NoToken);
    assert_eq!(main_do(server_field), "ha local");
    main_do(|| app().set_home_token(TOKEN));
    wait("after the token, the address is wrong again", || {
        !app().is_keeping_home_token() && app().home_state() == no_address
    });
    assert_eq!(main_do(server_field), "ha local");
    let typed = format!("{address}/lovelace/0");
    assert_eq!(main_do(|| enter(&typed)), address);
    wait("connected again", is_good);
    two_addresses(folder, &address);
    main_do(|| unsafe { control::<NSButton>(sel!(createToken:)).performClick(None) });
    let opened = OPENED.lock().unwrap().last().cloned();
    assert_eq!(opened, Some(format!("{address}/profile/security")));
    pause(300);
    main_do(|| {
        let whole = unsafe { settings().unwrap().contentView().unwrap().superview() };
        save(&whole.unwrap(), folder, "home-5");
    });
    main_do(|| {
        let all = controls()
            .into_iter()
            .filter_map(|v| v.downcast::<NSButton>().ok());
        let help: Vec<_> = all
            .filter(|b| b.action() == Some(sel!(explainHome:)))
            .collect();
        let [text, mark] = &help[..] else {
            panic!("a text and a question mark")
        };
        assert_eq!(text.title().to_string(), "How to configure");
        let page = unsafe { mark.superview() }.unwrap().bounds().size;
        let (text_at, at) = (text.frame(), mark.frame());
        assert!(at.max().x > page.width - 30.0 && at.max().y > page.height - 20.0);
        assert!(text_at.max().x <= at.origin.x, "the text is next to it");
        unsafe { text.performClick(None) };
    });
    let help = || window_with("Set as preferred");
    wait("the question mark explains what it needs", || {
        help().is_some()
    });
    let pages = [
        (sel!(openAssistants:), "assistants"),
        (sel!(openExposed:), "expose?assistants=conversation"),
    ];
    for (action, page) in pages {
        main_do(|| {
            let views = all_views(&help().unwrap().contentView().unwrap());
            let mut buttons = views
                .into_iter()
                .filter_map(|v| v.downcast::<NSButton>().ok());
            let button = buttons.find(|b| b.action() == Some(action)).unwrap();
            unsafe { button.performClick(None) };
        });
        let opened = OPENED.lock().unwrap().last().cloned();
        let wanted = format!("{address}/config/voice-assistants/{page}");
        assert_eq!(opened, Some(wanted));
    }
    pause(300);
    main_do(|| {
        let shown = help().unwrap().contentView().unwrap();
        let shown = shown.downcast::<NSScrollView>().unwrap();
        save(&shown.documentView().unwrap(), folder, "home-6");
        save(&shown, folder, "home-7");
        help().unwrap().close();
        settings().unwrap().makeKeyWindow();
    });
    main_do(|| command(W, "w"));
    wait("closed", || !settings().is_some_and(|w| w.isVisible()));
    main_do(|| main_window().makeKeyAndOrderFront(None));

    let picture = |name: &str| {
        pause(150);
        main_do(|| save(&home_line(), folder, name));
    };
    let is_ready = || !home_line().isHidden() && has_field();
    let say = |text: &str| {
        main_do(|| type_question(text));
        press(RETURN, "\r");
    };
    run_line("clear; echo un'touched'");
    wait("something on the screen", || screen().contains("untouched"));
    let before = main_do(screen);
    let rows = main_do(|| app().view().grid_size().rows);
    main_do(|| command(H, "h"));
    wait("Command-H opens a line below the terminal", is_ready);
    assert_eq!(main_do(|| app().view().grid_size().rows), rows);
    picture("home-1");
    say("Wie spät ist es?");
    let clock = ("Wie spät ist es?".to_string(), "Es ist 17:54".to_string());
    wait("Home Assistant answers", || {
        turns() == [clock.clone()] && is_ready()
    });
    assert_eq!(main_do(screen), before, "the terminal notices nothing");
    say("pieces");
    wait("an answer in pieces, and the field is back", || {
        turns().len() == 2 && is_ready()
    });
    assert_eq!(main_do(turns)[1].1, "Im Flur ist es an.");
    let heard = server.heard();
    assert!(!heard[0].contains("conversation_id"));
    assert!(heard[1].contains(r#""conversation_id":"conv-1""#));
    picture("home-3");
    press(UP, "\u{f700}");
    press(UP, "\u{f700}");
    assert_eq!(main_do(sentence).as_deref(), Some("Wie spät ist es?"));
    press(DOWN, "\u{f701}");
    press(DOWN, "\u{f701}");
    assert_eq!(main_do(sentence).as_deref(), Some(""));
    say("error");
    wait("a reason instead of an answer", || {
        turns().len() == 3 && is_ready()
    });
    assert_eq!(main_do(turns)[2].1, "Unexpected error");
    assert_eq!(main_do(sentence).as_deref(), Some("error"));
    picture("home-4");
    main_do(|| command(H, "h"));
    assert!(main_do(is_ready), "Command-H does not close a sentence");
    press_command(N, "n");
    wait("Command-N begins a new conversation", || {
        turns().is_empty() && sentence().as_deref() == Some("error") && is_ready()
    });

    let is_waiting = || app().home_line().chat(|c| c.waiting.is_some()) == Some(true);
    main_do(|| command(0, "a"));
    say("slow");
    wait("it takes a while", is_waiting);
    pause(600);
    picture("home-2");
    press(ESCAPE, "\u{1b}");
    wait("Escape stops waiting and gives the sentence back", || {
        !is_waiting() && sentence().as_deref() == Some("slow") && is_ready()
    });
    pause(2500);
    assert!(
        main_do(turns).is_empty(),
        "the late answer shows up nowhere"
    );
    press(RETURN, "\r");
    main_do(|| command(T, "t"));
    wait("a second tab without the line", || {
        tabs() == (1, 2) && home_line().isHidden() && !has_field()
    });
    main_do(|| command(H, "h"));
    wait("it has its own", || is_ready() && turns().is_empty());
    say("slow");
    wait("it waits as well", is_waiting);
    // Closed any earlier, nothing would be sent at all.
    let is_slow = |m: &String| m.contains(r#""slow""#);
    wait("Home Assistant has heard it", || {
        server.heard().into_iter().filter(is_slow).count() == 3
    });
    main_do(|| command(W, "w"));
    wait("back in the first tab", || {
        tabs() == (0, 1) && !home_line().isHidden()
    });
    wait("its answer has come, or comes now", || {
        turns() == [("slow".into(), "That took a while".into())] && is_ready()
    });
    pause(2300);
    assert_eq!(main_do(turns).len(), 1, "nothing from the closed tab");
    assert_eq!(server.finished(), 3, "Home Assistant has done all of it");

    // The keyboard stays where the user has put it, or a command would end up in the line.
    let has_terminal = || {
        let first = main_window().firstResponder().unwrap();
        first.downcast_ref::<NSView>() == Some(&part("CrustTerminalView"))
    };
    for in_line in [false, true] {
        main_do(|| {
            main_window().makeFirstResponder(Some(&part("CrustTerminalView")));
            if in_line {
                command(H, "h");
            }
        });
        let is_kept = || !home_line().isHidden() && has_terminal() != in_line;
        assert!(main_do(is_kept));
        main_do(|| command(T, "t"));
        wait("another tab", || tabs() == (1, 2) && has_terminal());
        run_line("sleep 1; exit");
        main_do(|| command(18, "1"));
        wait("the keyboard is where it was", || {
            tabs() == (0, 2) && is_kept()
        });
        wait("the other tab ends by itself", || tabs() == (0, 1));
        assert!(main_do(is_kept), "and changes nothing");
    }

    let open = || (!ask_line().isHidden(), !home_line().isHidden());
    main_do(|| command(K, "k"));
    wait("Command-K takes the place", || {
        open() == (true, false) && phase() == Some(Phase::Asking) && has_field()
    });
    main_do(|| main_window().makeFirstResponder(Some(&part("CrustTerminalView"))));
    main_do(|| command(T, "t"));
    wait("another tab", || tabs() == (1, 2));
    main_do(|| command(18, "1"));
    wait("the question does not take the keyboard either", || {
        tabs() == (0, 2) && open() == (true, false) && has_terminal()
    });
    main_do(|| command(19, "2"));
    main_do(|| command(W, "w"));
    wait("also not after a tab was closed", || {
        tabs() == (0, 1) && open() == (true, false) && has_terminal()
    });
    main_do(|| command(H, "h"));
    wait("and Command-H takes it back", || {
        open() == (false, true) && phase().is_none() && is_ready()
    });
    press(ESCAPE, "\u{1b}");
    wait("Escape gives the keyboard to the terminal", || {
        let first = main_window().firstResponder().unwrap();
        open() == (false, false)
            && first.downcast_ref::<NSView>() == Some(&part("CrustTerminalView"))
    });
    run_line("clear; sleep 4");
    wait("a program is running", || {
        app().active().unwrap().running().as_deref() == Some("sleep")
    });
    main_do(|| command(H, "h"));
    wait("the conversation is still there", || {
        is_ready() && turns().len() == 1
    });
    say("Wie spät ist es?");
    wait("and goes on while a program runs", || {
        turns().last() == Some(&clock)
            && app().active().unwrap().running().as_deref() == Some("sleep")
    });
    let reached = || (server.heard().len(), server.tokens());
    let (before, other) = (reached(), StandIn::start());
    main_do(|| {
        app().change(|s| {
            s.home_outside = other.address();
            s.home_networks.clear();
        });
    });
    say("Wie spät ist es?");
    wait("from elsewhere a sentence takes the other address", || {
        other.heard().len() == 1 && turns().len() == 3 && is_ready()
    });
    assert_eq!(reached(), before, "nor does the token go there");
    main_do(|| {
        app().set_home_servers("", "");
        app().set_home_token("");
    });
    wait("without a server the line is gone", || {
        home_line().isHidden() && app().home_state() == State::Empty
    });
    assert_eq!(main_do(|| app().vault().read()), None);
    main_do(|| command(H, "h"));
    wait("and Command-H hides Crust again", || ns_app().isHidden());
    show_again();
    wait("shown for the rest", || {
        main_window().isKeyWindow() && main_window().alphaValue() == 1.0
    });
    wait("the program is done", || {
        app().active().unwrap().running().is_none()
    });
}

/// One address for the network at home, and one for all others.
fn two_addresses(folder: &std::path::Path, address: &str) {
    let Some(router) = crust::network::router() else {
        println!("  no network here, so there is nothing to tell apart");
        return;
    };
    let other = StandIn::start();
    let enter = |action: Sel, text: &str| {
        let field: Retained<NSTextField> = control(action);
        field.setStringValue(&NSString::from_str(text));
        unsafe { field.sendAction_to(field.action(), field.target().as_deref()) };
        field.stringValue().to_string()
    };
    let by = |way: Way| app().home_state() == State::Good(way);
    let networks = || app().settings().home_networks.clone();
    // The marks as they can be seen, from top to bottom.
    let marks = || {
        let marks = controls().into_iter().filter(|v| {
            let name = v.identifier().map(|i| i.to_string());
            name.as_deref() == Some("HomeMark")
        });
        let shown = marks.map(|v| match v.isHidden() {
            true => String::new(),
            false => {
                let text = v.downcast_ref::<NSTextField>().unwrap().stringValue();
                text.to_string().trim().to_string()
            }
        });
        shown.collect::<Vec<_>>()
    };
    let asks = || !control::<NSButton>(sel!(homeIsHere:)).isHidden();
    let picture = |name: &str| {
        pause(300);
        main_do(|| {
            let whole = unsafe { settings().unwrap().contentView().unwrap().superview() };
            save(&whole.unwrap(), folder, name);
        });
    };
    assert!(main_do(|| by(Way::Only)));
    // The server on this Mac is as far away from the router as one behind a VPN.
    assert!(main_do(networks).is_empty(), "that it works is not enough");
    assert_eq!(main_do(marks), ["●", ""]);

    let outside = other.address();
    main_do(|| enter(sel!(homeOutsideChanged:), &outside));
    wait("without a word it takes the other one", || {
        by(Way::Elsewhere) && asks() && !app().is_at_home()
    });
    main_do(|| unsafe { control::<NSButton>(sel!(homeIsHere:)).performClick(None) });
    wait("at home it takes the address for that", || by(Way::Inside));
    wait("and both are good", || marks() == ["●", "●"]);
    assert!(!main_do(asks));
    assert_eq!(main_do(networks), std::slice::from_ref(&router));
    picture("home-8");
    let strange = "0:0:0:0:0:1".to_string();
    main_do(|| {
        app().change(|s| s.home_networks = vec![strange.clone()]);
        app().check_home();
    });
    wait("in a strange network it takes the other one", || {
        by(Way::Elsewhere) && asks()
    });
    wait("and leaves the first alone", || marks() == ["○", "●"]);
    picture("home-9");
    main_do(|| unsafe { control::<NSButton>(sel!(homeIsHere:)).performClick(None) });
    wait("unless somebody says that this is home", || {
        by(Way::Inside) && !asks()
    });
    wait("then both are good again", || marks() == ["●", "●"]);
    assert_eq!(main_do(networks), [strange, router]);

    let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let gone = format!("http://{}", nobody.local_addr().unwrap());
    drop(nobody);
    main_do(|| enter(sel!(homeServerChanged:), &gone));
    wait("it helps if nobody answers at home", || by(Way::Outside));
    assert_eq!(main_do(marks), ["✕", "●"]);
    assert!(main_do(|| app().is_at_home()), "also for a sentence");
    picture("home-10");
    // One that listens and says nothing, so that the check takes its time.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    silent.set_nonblocking(true).unwrap();
    let slow = format!("http://{}", silent.local_addr().unwrap());
    main_do(|| enter(sel!(homeServerChanged:), &slow));
    for _ in 0..3 {
        main_do(|| app().check_home());
    }
    wait("and if somebody takes too long", || by(Way::Outside));
    let visits = std::iter::from_fn(|| silent.accept().ok()).count();
    assert_eq!(visits, 1, "one check at a time is enough");
    main_do(|| enter(sel!(homeServerChanged:), &gone));
    wait("nobody again", || by(Way::Outside));
    // macOS may just be asking whether Crust may use the local network.
    main_do(|| app().check_home());
    pause(1500);
    assert!(main_do(|| by(Way::Outside)), "it is tried again here");
    assert_eq!(main_do(marks), ["✕", "●"]);
    let forgotten = main_do(networks).is_empty();
    assert!(forgotten, "the networks belonged to the old address");
    let shown = main_do(|| enter(sel!(homeOutsideChanged:), "ha local"));
    assert_eq!(shown, "ha local", "to be corrected");
    let state = main_do(|| app().home_state());
    assert_eq!(state, State::NoAddress("ha local".into()));
    assert_eq!(main_do(marks), ["", "✕"]);
    assert_eq!(main_do(|| app().settings().home_outside.clone()), outside);
    main_do(|| {
        enter(sel!(homeOutsideChanged:), "");
        enter(sel!(homeServerChanged:), address);
    });
    wait("one is enough", || by(Way::Only) && !app().is_at_home());
    assert_eq!(main_do(marks), ["●", ""]);

    main_do(|| {
        app().change(|s| {
            s.home_server = gone;
            s.home_outside = outside;
        });
        app().set_home_token(TOKEN);
    });
    wait("whoever has just typed the token is at home", || {
        by(Way::Outside) && app().is_at_home()
    });
    main_do(|| {
        enter(sel!(homeOutsideChanged:), "");
        enter(sel!(homeServerChanged:), address);
    });
    wait("one again", || by(Way::Only) && !app().is_at_home());
}

/// Tells about a new version, and installs it if it can.
fn new_version(folder: &std::path::Path) {
    println!("a new version");
    main_do(|| {
        app().change(|s| s.check_updates = true);
        app().set_update(Some(Update {
            version: "9.9.9".into(),
            place: None,
            news: "## 9.9.9 (2099-01-01)\n\n### New\n\n- `vi` can **fly**, and this sentence is long enough to need a second line.\n- See [the page](https://example.org).\n\n## 9.9.8\n\nNothing much.\n".into(),
        }));
        save(&part("CrustTabBar"), folder, "arrow");
    });
    main_do(|| {
        let width = part("CrustTabBar").bounds().size.width;
        click("CrustTabBar", width - 32.0 - 13.0, 14.0);
    });
    wait("the arrow shows what is new", || {
        window("What’s New").is_some_and(|w| w.isKeyWindow())
    });
    pause(300);
    main_do(|| {
        let page = window("What’s New").unwrap().contentView().unwrap();
        save(&page, folder, "news");
    });
    main_do(|| window("What’s New").unwrap().performClose(None));
    wait("the menu still leads there", || {
        let menu = NSApplication::sharedApplication(mtm()).mainMenu().unwrap();
        let menu = menu.itemAtIndex(0).unwrap().submenu().unwrap();
        let item = menu.itemWithTitle(ns_string!("Crust 9.9.9 Is Here…"));
        item.is_some_and(|i| !i.isHidden())
    });

    let button = |action| {
        let views = all_views(&*window("What’s New")?.contentView()?);
        let buttons = views
            .into_iter()
            .filter_map(|v| v.downcast::<NSButton>().ok());
        buttons.into_iter().find(|b| b.action() == Some(action))
    };
    let title = move |action| button(action).map(|b| b.title().to_string());
    let says = |text: &str| {
        let page = window("What’s New").and_then(|w| w.contentView());
        let views = page.map(|p| all_views(&p)).unwrap_or_default();
        let mut labels = views.iter().filter_map(|v| v.downcast_ref::<NSTextField>());
        labels.any(|l| l.stringValue().to_string().contains(text))
    };
    main_do(|| app().show_news());
    wait("without an installed app there is only the browser", || {
        title(sel!(download:)).as_deref() == Some("Download…") && title(sel!(install:)).is_none()
    });
    main_do(|| {
        app().set_update(Some(Update {
            version: "9.9.9".into(),
            // Crust may not write there, so it stops before it asks GitHub.
            place: Some(Installed::new("/no/such/folder/Crust.app".into(), "never")),
            news: "## 9.9.9\n\nNothing much.\n".into(),
        }));
        app().show_news();
    });
    wait("an installed one can do it itself", || {
        title(sel!(install:)).as_deref() == Some("Install and Restart")
    });
    main_do(|| {
        let page = window("What’s New").unwrap().contentView().unwrap();
        save(&page, folder, "news-2");
    });
    main_do(|| unsafe { button(sel!(install:)).unwrap().performClick(None) });
    wait("if that does not work, it says why", || {
        says("may not replace itself") && title(sel!(download:)).as_deref() == Some("Download…")
    });
    main_do(|| {
        let page = window("What’s New").unwrap().contentView().unwrap();
        save(&page, folder, "news-3");
        unsafe { button(sel!(download:)).unwrap().performClick(None) };
    });
    let opened = OPENED.lock().unwrap().last().cloned();
    assert_eq!(opened.as_deref(), Some(crust::updates::LATEST));
    main_do(|| {
        app().set_update(None);
        app().change(|s| s.check_updates = false);
        main_window().makeKeyAndOrderFront(None);
    });
}

/// Command-F, in a tab with a prompt.
fn search(folder: &std::path::Path) {
    println!("search");
    let line = || part("CrustSearchLine");
    let is_open = || !line().isHidden();
    let is_typing = || {
        let first = main_window().firstResponder();
        first.is_some_and(|f| f.downcast_ref::<NSTextView>().is_some())
    };
    let is_at = |at: usize, all: usize| {
        app().search_line().count() == (Count { at: Some(at), all })
            && app().search_line().is_open()
    };
    let selected = || {
        let session = app().active().unwrap();
        let text = session.term.lock().selection_to_string();
        text.unwrap_or_default()
    };
    run_line("clear; seq -f 'row %g.' 400");
    wait("many rows", || {
        screen().trim_end().ends_with("row 400.\n/usr >")
    });
    main_do(|| app().trim_sessions());
    press_command(F, "f");
    wait("Command-F opens the line", || {
        is_open() && is_typing() && app().search_line().count().all == 0
    });
    let count = main_do(|| app().active().unwrap().term.lock().history_size());
    assert!(
        count < 200,
        "nothing is unpacked before there is something to find"
    );
    main_do(|| type_question("row 3"));
    wait("it searches while somebody types", || is_at(1, 111));
    main_do(|| type_question("9"));
    wait("the newest match comes first", || {
        is_at(1, 11) && screen().contains("row 399.") && selected() == "row 39"
    });
    pause(300);
    main_do(|| save(&main_window().contentView().unwrap(), folder, "search"));
    press(RETURN, "\r");
    wait("Return goes up", || is_at(2, 11));
    press(UP, "\u{f700}");
    wait("so does the arrow", || is_at(3, 11));
    press(DOWN, "\u{f701}");
    wait("and the other one down", || is_at(2, 11));
    main_do(|| command(G, "g"));
    wait("Command-G goes up", || is_at(3, 11));
    let shift = NSEventModifierFlags::Shift;
    main_do(|| key(G, "G", NSEventModifierFlags::Command | shift));
    wait("and with Shift down", || is_at(2, 11));
    for _ in 0..2 {
        main_do(|| key(G, "G", NSEventModifierFlags::Command | shift));
    }
    wait("after the newest comes the oldest", || {
        is_at(11, 11) && screen().contains("row 39.") && !screen().contains("row 390.")
    });
    pause(200);
    main_do(|| {
        save(
            &main_window().contentView().unwrap(),
            folder,
            "search-far-up",
        )
    });
    main_do(|| app().active().unwrap().write(&b"echo row 39\r"[..]));
    wait("new output is counted and moves nothing", || {
        is_at(13, 13) && screen().contains("row 39.") && selected() == "row 39"
    });
    main_do(|| command(C, "c"));
    wait("Command-C copies the match", || {
        let board = NSPasteboard::generalPasteboard();
        let text = board.stringForType(unsafe { NSPasteboardTypeString });
        text.is_some_and(|t| t.to_string() == "row 39")
    });
    main_do(|| type_question("x"));
    wait("nothing is like that", || {
        let count = app().search_line().count();
        is_open() && count == Count::default() && selected().is_empty()
    });
    pause(150);
    main_do(|| save(&line(), folder, "search-nothing"));
    main_do(|| command(K, "k"));
    wait("the line that asks takes its place", || {
        !is_open() && phase().is_some() && is_typing()
    });
    press_command(F, "f");
    wait("and the other way round, with the text of before", || {
        is_open() && phase().is_none() && is_typing() && {
            let first = main_window().firstResponder().unwrap();
            let editor = first.downcast::<NSTextView>().unwrap();
            editor.string().to_string() == "row 39x"
                && NSTextInputClient::selectedRange(&*editor).length == 7
        }
    });
    main_do(|| type_question("ROW 1"));
    wait("a capital letter makes it exact", || {
        app().search_line().count() == Count::default()
    });
    press(ESCAPE, "\u{1b}");
    wait("Escape closes it", || !is_open() && has_terminal_focus());

    main_do(|| {
        command(G, "g");
        type_question("row 40");
    });
    wait(
        "Command-G opens it, and it begins at what can be seen",
        || is_at(2, 2) && screen().contains("row 40."),
    );
    let before = tabs_now();
    main_do(|| command(T, "t"));
    wait("a new tab has nothing to do with it", || {
        tabs().1 == before.1 + 1 && !is_open() && has_terminal_focus()
    });
    main_do(|| command(W, "w"));
    wait("back again", || tabs() == before && !is_open());
    assert_eq!(main_do(selected), "row 40", "the match is still selected");
    run_line("clear");
    wait("typing goes on at the prompt", || {
        !screen().contains("row") && selected().is_empty()
    });
}

/// A conversation with Claude Code comes back with its tab.
fn conversation() {
    println!("conversations");
    let before = tabs_now();
    let saved = || {
        let list = NSUserDefaults::standardUserDefaults();
        let list = list.stringArrayForKey(ns_string!("tabConnections"));
        let last = list.and_then(|l| l.lastObject());
        last.map(|l| l.to_string()).unwrap_or_default()
    };
    main_do(|| {
        while app().tab_position().0 + 1 < app().tab_position().1 {
            app().cycle_tab(1);
        }
        command(T, "t");
    });
    wait("a new tab", || {
        tabs() == (before.1, before.1 + 1) && screen().trim_end().ends_with('>')
    });
    run_line("clear; CLAUDE_CONFIG_DIR=$ZDOTDIR/work $ZDOTDIR/claude-code");
    wait("it asks", || screen().contains("what can I do"));
    pause(400);
    assert_eq!(main_do(saved), "", "nothing was said yet");
    run_line("fix it");
    let is_ours = |command: &str| {
        command.starts_with("CLAUDE_CONFIG_DIR=") && command.ends_with(&format!("--resume {TALK}"))
    };
    wait("the conversation is remembered", || is_ours(&saved()));
    main_do(|| app().change(|s| s.confirm_close = false));
    main_do(|| command(W, "w"));
    wait("the tab is closed", || tabs().1 == before.1);
    let flags = NSEventModifierFlags::Command | NSEventModifierFlags::Shift;
    main_do(|| key(T, "T", flags));
    wait("and comes back with the command at the prompt", || {
        let text = screen().replace('\n', "");
        tabs().1 == before.1 + 1
            && text
                .trim_end()
                .ends_with(&format!("claude --resume {TALK}"))
    });
    pause(500);
    assert!(main_do(|| !screen().contains("going on")), "it only waits");
    assert!(is_ours(&main_do(saved)), "also for the next restart");
    press(RETURN, "\r");
    wait("Return goes on with it", || {
        screen().contains(&format!("going on with {TALK}"))
    });
    main_do(|| key(2, "\u{4}", NSEventModifierFlags::Control));
    wait("once it is over, nobody wants it back", || {
        saved().is_empty() && screen().trim_end().ends_with('>')
    });
    main_do(|| command(W, "w"));
    wait("closed", || tabs().1 == before.1);
    main_do(|| {
        app().change(|s| s.confirm_close = true);
        app().select_tab(before.0);
    });
}

/// While a password is typed, no other program can read along on the keyboard.
fn secure_input() {
    println!("secure input");
    let is_on = || app().has_secure_input();
    let before = tabs_now();
    main_do(|| command(T, "t"));
    wait("a new tab", || {
        tabs().1 == before.1 + 1 && screen().trim_end().ends_with('>')
    });
    assert!(!main_do(is_on), "not at the prompt");
    // Says nothing after the password, and goes on for a while.
    run_line("clear; echo first; stty -echo; read -r a; stty echo; sleep 3; echo $a");
    wait("on while nothing of it is shown", is_on);
    main_do(|| command(T, "t"));
    wait("off in another tab", || {
        tabs().1 == before.1 + 2 && !app().has_secure_input()
    });
    main_do(|| command(W, "w"));
    wait("on again after coming back", || {
        tabs().1 == before.1 + 1 && app().has_secure_input()
    });
    main_do(|| command(F, "f"));
    wait("off while another field has the keyboard", || {
        !app().has_secure_input()
    });
    press(ESCAPE, "\u{1b}");
    wait("on when the terminal has it back", is_on);
    main_do(|| command(H, "h"));
    wait("off while Crust is hidden", || !app().has_secure_input());
    show_again();
    wait("on when it is back", is_on);
    // Until then the last output has been dealt with, and only Return is left as a reason.
    pause(500);
    run_line("secret");
    wait("off after Return", || !app().has_secure_input());
    assert!(
        main_do(|| !screen().contains("secret")),
        "it does not wait for the next output"
    );
    wait("the password has arrived", || screen().contains("secret"));
    main_do(|| app().change(|s| s.confirm_close = false));
    main_do(|| command(W, "w"));
    wait("closed", || tabs().1 == before.1);
    main_do(|| {
        app().change(|s| s.confirm_close = true);
        app().select_tab(before.0);
    });
}

fn tabs_now() -> (usize, usize) {
    main_do(tabs)
}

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
