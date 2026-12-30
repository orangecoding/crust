//! One shell with its terminal state. Every tab owns one.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::fs::File;
use std::io;
use std::mem;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener, OnResize, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty::{self, EventedPty, EventedReadWrite};
use objc2_foundation::NSLocale;
use polling::{PollMode, Poller};

use crate::activity::Activity;
use crate::archive::{self, Archive};
use crate::click::Program;
use crate::connection::Connection;
use crate::context::{self, Source};
use crate::conversation;
use crate::kube;
use crate::links::{self, Link};
use crate::search::{self, Count, Needle, Step};
use crate::signals::{Requests, Scanner, Signal};
use crate::ssh;
use crate::syntax::nano_title;

/// Lines of scrollback per tab.
const SCROLLBACK: usize = 10_000;

/// Vim runs this instead of a vimrc. Apple leaves the colors for code off, and this switches them
/// on, unless the user has a vimrc after all.
const VIM_COLORS: &str = "let $MYVIMRC=get(filter(map(['~/.vimrc','~/.vim/vimrc','~/.config/vim/vimrc'],'expand(v:val)'),'filereadable(v:val)'),0,'')|if empty($MYVIMRC)|syntax on|else|source $MYVIMRC|endif";

/// Size of the grid, and of a cell in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridSize {
    pub cols: usize,
    pub rows: usize,
    pub cell_width: usize,
    pub cell_height: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

impl From<GridSize> for WindowSize {
    fn from(s: GridSize) -> WindowSize {
        WindowSize {
            num_lines: s.rows as u16,
            num_cols: s.cols as u16,
            cell_width: s.cell_width as u16,
            cell_height: s.cell_height as u16,
        }
    }
}

/// What a session has to say.
#[derive(Debug)]
pub enum News {
    Terminal(Event),
    Program(Signal),
}

type Notify = Arc<dyn Fn(u64, News) + Send + Sync>;

/// Carries events from the reader thread to whoever owns the session.
#[derive(Clone)]
pub struct Proxy {
    id: u64,
    waiting: Arc<AtomicBool>,
    notify: Notify,
}

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
        match event {
            // Programs can print far faster than the screen refreshes. One notice is enough until
            // somebody has looked at the result.
            Event::Wakeup if self.waiting.swap(true, Ordering::AcqRel) => {}
            Event::MouseCursorDirty | Event::CursorBlinkingChange => {}
            event => (self.notify)(self.id, News::Terminal(event)),
        }
    }
}

pub struct Session {
    pub id: u64,
    pub term: Arc<FairMutex<Term<Proxy>>>,
    sender: EventLoopSender,
    waiting: Arc<AtomicBool>,
    pty: File,
    /// Process id of the shell.
    shell: i32,
    /// Where the shell was last. Once it has ended, nobody can ask it any more.
    last_directory: RefCell<Option<PathBuf>>,
    /// The part of the scrollback nobody is looking at.
    archive: RefCell<Archive>,
    /// Title set by the running program, if any.
    pub title: RefCell<Option<String>>,
    /// What the user calls this tab. Goes before everything else.
    pub name: RefCell<Option<String>>,
    /// The server this tab is on, or should be on again.
    pub connection: RefCell<Connection>,
    /// The value of `KUBECONFIG` in this tab, if anybody knows it, and the program that was asked
    /// last.
    kubeconfig: RefCell<Option<String>>,
    asked: Cell<i32>,
    /// The last command Crust has put at the prompt.
    suggested: RefCell<String>,
    /// The line at the prompt when the user pressed Return last. What is below it is the output.
    entered: RefCell<String>,
    /// What the user has typed at the prompt of the shell.
    typed: Cell<Typed>,
    /// Ports on which the programs in this tab wait for connections.
    pub ports: RefCell<Vec<u16>>,
    pub activity: RefCell<Activity>,
    keyboard_requests: Arc<Requests>,
}

impl Session {
    /// Starts the user's login shell. `notify` is called on the reader thread, possibly while the
    /// terminal is locked, so it must not block.
    pub fn spawn(
        id: u64,
        size: GridSize,
        directory: Option<PathBuf>,
        shell: Option<tty::Shell>,
        color_code: bool,
        notify: impl Fn(u64, News) + Send + Sync + 'static,
    ) -> io::Result<Session> {
        let shell = shell.unwrap_or_else(|| tty::Shell::new(login_shell(), vec!["-l".into()]));
        let env = [
            ("TERM", "xterm-256color".to_string()),
            ("COLORTERM", "truecolor".into()),
            ("TERM_PROGRAM", "crust".into()),
            ("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION").into()),
            (
                "LANG",
                std::env::var("LANG").unwrap_or_else(|_| system_language()),
            ),
        ];
        let mut env = HashMap::from(env.map(|(k, v)| (k.to_string(), v)));
        let home = std::env::var_os("HOME").map(PathBuf::from);
        if color_code && home.as_deref().is_some_and(|h| !has_vim_setup(h)) {
            env.insert("VIMINIT".into(), VIM_COLORS.into());
        }
        let options = tty::Options {
            shell: Some(shell),
            working_directory: directory.or(home),
            drain_on_exit: true,
            env,
        };
        let pty = tty::new(&options, size.into(), id)?;
        let pty_handle = pty.file().try_clone()?;
        let shell = pty.child().id() as i32;

        let waiting = Arc::new(AtomicBool::new(false));
        let proxy = Proxy {
            id,
            waiting: waiting.clone(),
            notify: Arc::new(notify),
        };
        let term = Term::new(config(true), &size, proxy.clone());
        let term = Arc::new(FairMutex::new(term));
        let scanner = Scanner::default();
        let keyboard_requests = scanner.requests.clone();
        let pty = SlimPty::new(pty, scanner, proxy.clone())?;
        let event_loop = EventLoop::new(term.clone(), proxy, pty, true, false)?;
        let sender = event_loop.channel();
        event_loop.spawn();
        Ok(Session {
            id,
            term,
            sender,
            waiting,
            pty: pty_handle,
            shell,
            last_directory: RefCell::default(),
            archive: RefCell::new(Archive::new(SCROLLBACK)),
            title: RefCell::new(None),
            name: RefCell::default(),
            connection: RefCell::default(),
            kubeconfig: RefCell::new(kube::initial_setting()),
            asked: Cell::default(),
            suggested: RefCell::default(),
            entered: RefCell::default(),
            typed: Cell::default(),
            ports: RefCell::default(),
            activity: RefCell::default(),
            keyboard_requests,
        })
    }

    /// Announces that the output so far is about to be drawn. Call it before locking the terminal,
    /// otherwise output arriving in between goes unnoticed.
    pub fn acknowledge(&self) {
        self.waiting.store(false, Ordering::Release);
    }

    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let bytes = bytes.into();
        if !bytes.is_empty() {
            let _ = self.sender.send(Msg::Input(bytes));
        }
    }

    /// Sends what the user typed. Jumps back to the prompt and drops the selection first.
    pub fn type_bytes(&self, bytes: Vec<u8>) {
        self.connection.borrow_mut().user_types();
        {
            let mut term = self.term.lock();
            term.selection = None;
            term.scroll_display(Scroll::Bottom);
        }
        // Control-L leaves the line as it is.
        if self.is_shell_alone() && bytes != b"\x0c" {
            // Control-C has a longer name in the newer keyboard protocol.
            let is_dropped = bytes.ends_with(b"\x03") || bytes.ends_with(b"\x1b[99;5u");
            self.typed.set(if is_dropped {
                Typed::Nothing
            } else if bytes.ends_with(b"\r") {
                Typed::Line
            } else {
                Typed::Something
            });
        }
        self.write(bytes);
    }

    pub fn resize(&self, size: GridSize) {
        {
            let term = &mut *self.term.lock();
            // A higher window pulls lines out of the scrollback.
            let more = size.rows.saturating_sub(term.screen_lines());
            let wanted = more + archive::KEEP;
            self.archive.borrow_mut().unpack(term, wanted);
            term.resize(size);
        }
        let _ = self.sender.send(Msg::Resize(size.into()));
    }

    /// Saves memory where nobody is looking. Everything comes back by itself when it is needed.
    pub fn trim(&self) {
        self.archive.borrow_mut().pack(&mut self.term.lock());
    }

    pub fn scroll(&self, scroll: Scroll) {
        let term = &mut *self.term.lock();
        let up = match scroll {
            Scroll::Delta(lines) => lines.max(0) as usize,
            Scroll::PageUp => term.screen_lines(),
            Scroll::Top => usize::MAX / 2,
            Scroll::PageDown | Scroll::Bottom => 0,
        };
        if up > 0 {
            let wanted = term.grid().display_offset() + up;
            self.archive.borrow_mut().unpack(term, wanted);
        }
        term.scroll_display(scroll);
    }

    /// Selects everything, the whole scrollback included.
    pub fn select_all(&self) {
        let term = &mut *self.term.lock();
        self.archive.borrow_mut().unpack(term, usize::MAX);
        let start = Point::new(term.topmost_line(), Column(0));
        let end = Point::new(term.bottommost_line(), term.last_column());
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(end, Side::Right);
        term.selection = Some(selection);
    }

    /// Goes to a match, which is selected then, and counts all there are.
    pub fn find(&self, needle: &mut Needle, step: Step) -> Count {
        let term = &mut *self.term.lock();
        self.archive.borrow_mut().unpack(term, usize::MAX);
        let all = needle.all(term);
        let selected = term.selection.as_ref().and_then(|s| s.to_range(term));
        let at = search::go(&all, selected.map(|s| (s.start, s.end)), step);
        if step != Step::Nowhere {
            term.selection = at.map(|i| {
                let (start, end) = all[i];
                let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
                selection.update(end, Side::Right);
                selection
            });
            if let Some(i) = at {
                bring_into_view(term, all[i].0.line);
            }
        }
        Count {
            at: at.map(|i| all.len() - i),
            all: all.len(),
        }
    }

    /// The pod at a cell. In a long list, the command that has printed it is far up.
    pub fn pod_at(&self, at: Point) -> Option<Link> {
        let term = &mut *self.term.lock();
        let mut archive = self.archive.borrow_mut();
        links::pod(term, at, |term| {
            archive.unpack(term, term.history_size() + 1)
        })
    }

    pub fn clear_scrollback(&self) {
        self.archive.borrow_mut().clear();
        self.term.lock().grid_mut().clear_history();
    }

    pub fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    /// Brings the keyboard back to normal after a program has ended without cleaning up. Shells
    /// would not understand Control-C any more. Some of them ask for the same mode themselves with
    /// every prompt, they keep it.
    pub fn tidy_keyboard(&self) {
        const JUST_NOW: u64 = 1000;
        if self.keyboard_requests.count() > 0 && self.keyboard_requests.age() > JUST_NOW {
            let mut term = self.term.lock();
            // Switching the support off is the only way to make it forget everything.
            term.set_options(config(false));
            term.set_options(config(true));
            self.keyboard_requests.forget();
        }
    }

    /// Tells programs that asked for it whether the terminal has the keyboard.
    pub fn focus_changed(&self, focused: bool) {
        if self.mode().contains(TermMode::FOCUS_IN_OUT) {
            self.write(if focused {
                &b"\x1b[I"[..]
            } else {
                &b"\x1b[O"[..]
            });
        }
    }

    /// Process in the foreground of this terminal.
    fn foreground(&self) -> Option<i32> {
        let pid = unsafe { libc::tcgetpgrp(self.pty.as_raw_fd()) };
        (pid > 0).then_some(pid)
    }

    /// Directory of the running program. Those of other users keep theirs secret, the shell's own
    /// has to do for them.
    pub fn directory(&self) -> Option<PathBuf> {
        self.foreground()
            .and_then(process_directory)
            .or_else(|| self.shell_directory())
    }

    /// Where the user would be once the running program is over.
    pub fn shell_directory(&self) -> Option<PathBuf> {
        if let Some(now) = process_directory(self.shell) {
            self.last_directory.replace(Some(now));
        }
        self.last_directory.borrow().clone()
    }

    /// Process id of the shell.
    pub fn shell(&self) -> i32 {
        self.shell
    }

    /// Whether ssh runs here. What git and others do with it does not count.
    pub fn is_elsewhere(&self) -> bool {
        self.running().as_deref() == Some("ssh")
    }

    /// The command to type again if the connection of the running program breaks.
    fn connected(&self) -> Option<String> {
        let pid = self.foreground()?;
        let name = process_name(pid)?;
        let is_kubectl = kube::PROGRAMS.contains(&name.as_str());
        // Otherwise it is only a part of the command, and nobody knows the rest.
        if !(is_kubectl || name == "ssh") || !uses_terminal(pid) {
            return None;
        }
        let Call {
            arguments,
            kubeconfig,
            ..
        } = process_arguments(pid)?;
        if is_kubectl {
            kube::again(&arguments, kubeconfig.flatten().as_deref())
        } else {
            Some(ssh::command(&arguments))
        }
    }

    /// The command that goes on with the conversation with Claude Code in this tab, if there is one.
    /// `usual` is where it keeps its things unless somebody has told it otherwise.
    fn conversation_in(&self, usual: &Path) -> Option<String> {
        let leader = self.foreground().filter(|pid| *pid != self.shell)?;
        let directory = self.shell_directory()?;
        // Some ways to install it put a program around it that stays.
        process_group(leader).into_iter().find_map(|pid| {
            let program = conversation::Program {
                pid,
                started: process_start(pid)?,
                directory: &directory,
            };
            conversation::again(&program, usual, false).or_else(|| {
                let folder = process_arguments(pid)?.claude_folder?;
                conversation::again(&program, Path::new(&folder), true)
            })
        })
    }

    fn conversation(&self) -> Option<String> {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        self.conversation_in(&home.join(".claude"))
    }

    /// Learns from the running program which clusters kubectl would use here. The shell itself
    /// does not tell what it hands on to programs.
    fn learn_kubeconfig(&self) {
        let Some(pid) = self.foreground().filter(|p| *p != self.shell) else {
            return;
        };
        if self.asked.get() == pid {
            return;
        }
        let known = process_arguments(pid).and_then(|call| call.kubeconfig);
        // Without an answer it may still be the shell that is about to start it.
        self.asked.set(if known.is_some() { pid } else { 0 });
        if let Some(kubeconfig) = known
            && !kube::is_only_for_this(&self.last_lines())
        {
            self.kubeconfig.replace(kubeconfig.or(Some(String::new())));
        }
    }

    /// The value of `KUBECONFIG`, empty for none. `None` if nobody knows it yet.
    pub fn kubeconfig(&self) -> Option<String> {
        self.kubeconfig.borrow().clone()
    }

    /// Whether the shell waits for a command, here or on a server.
    pub fn takes_commands(&self) -> bool {
        self.is_elsewhere() || self.running().is_none() && self.reads_keys()
    }

    /// Whether no program runs, not even one that keeps its name secret or another shell.
    fn is_shell_alone(&self) -> bool {
        self.foreground() == Some(self.shell)
    }

    /// Runs a command at the prompt. Returns false if that is not possible, because a program is
    /// running or somebody has begun to type.
    pub fn run(&self, command: &str) -> bool {
        let is_free = self.is_shell_alone() && self.reads_keys();
        if !is_free || self.typed.get() == Typed::Something || self.connection.borrow().is_waiting()
        {
            return false;
        }
        // Control-U takes away what was typed while the last command was still running. If the
        // shell may be waiting for the rest of a line, only Control-C helps. It costs a prompt.
        let clear = match self.typed.get() {
            Typed::Line => '\x03',
            _ => '\x15',
        };
        // What will be there once the shell has shown it, just as if somebody had typed it.
        let column = self.term.lock().grid().cursor.point.column.0;
        let line = format!("{:<column$}{command}", self.cursor_line());
        let mut connection = self.connection.borrow_mut();
        connection.user_entered(|| line.clone(), Instant::now());
        drop(connection);
        self.entered.replace(line);
        self.type_bytes(format!("{clear}{command}\r").into_bytes());
        true
    }

    /// Puts a command at the prompt, for the user to look at and to run. It takes the place of one
    /// that came the same way and is still there.
    pub fn suggest(&self, command: String) {
        let before = self.suggested.replace(command.clone());
        let mut keys = String::new();
        if !before.is_empty() && self.last_lines().trim_end().ends_with(&before) {
            keys = "\x7f".repeat(before.chars().count());
        }
        self.type_bytes((keys + &command).into_bytes());
    }

    /// Puts a command at the prompt instead of whatever is there.
    pub fn suggest_instead(&self, command: String) {
        self.suggested.replace(command.clone());
        // Control-U empties the line in every shell, and in those that only read whole lines.
        self.type_bytes(format!("\x15{command}").into_bytes());
    }

    /// The command that opens another shell on the server this tab is on.
    pub fn another_connection(&self) -> Option<String> {
        let pid = self.is_elsewhere().then(|| self.foreground())??;
        ssh::another(&process_arguments(pid)?.arguments)
    }

    /// Follows the connection to a server or a pod. `over` says that the last command has just ended.
    pub fn watch_connection(&self, over: bool) {
        let at_prompt = || self.running().is_none() && self.reads_keys();
        let overdue = self.connection.borrow().is_overdue(Instant::now());
        self.learn_kubeconfig();
        // A program only starts once the line is complete.
        if self.typed.get() == Typed::Line && !self.is_shell_alone() {
            self.typed.set(Typed::Nothing);
        }
        if let Some(command) = self.connected().or_else(|| self.conversation()) {
            self.connection.borrow_mut().is_open(command);
        } else if over || overdue && at_prompt() {
            self.connection.borrow_mut().is_over(|| self.last_lines());
        }
        // Typed any earlier, it would show up twice.
        let waits = self.connection.borrow().is_waiting();
        if waits && at_prompt() {
            let prepared = self.connection.borrow_mut().take_prepared();
            if let Some(prepared) = prepared {
                let end = if prepared.run { "\r" } else { "" };
                self.suggested.replace(prepared.command.clone());
                self.typed.set(match prepared.run {
                    true => Typed::Line,
                    false => Typed::Something,
                });
                self.write(format!("{}{end}", prepared.command).into_bytes());
            }
        }
    }

    /// The user presses Return.
    pub fn entered(&self) {
        let mut connection = self.connection.borrow_mut();
        connection.user_entered(|| self.last_lines(), Instant::now());
        drop(connection);
        let line = self.cursor_line();
        // Return alone only makes some room, the output from before is still the last one.
        let nothing = self.entered.borrow().starts_with(&line);
        if !nothing && !self.mode().contains(TermMode::ALT_SCREEN) {
            self.entered.replace(line);
        }
    }

    /// The line with the cursor, for example the prompt with what is typed there.
    pub fn cursor_line(&self) -> String {
        let lines = self.last_lines();
        lines.lines().last().unwrap_or_default().trim_end().into()
    }

    /// Where the shell of this tab is, if that is not on this Mac.
    pub fn far(&self) -> Option<String> {
        let command = self.connected()?;
        if self.is_elsewhere() {
            let server = ssh::server(&command)?;
            return Some(format!("{server} over SSH"));
        }
        command.contains(" exec ").then(|| "inside a pod".into())
    }

    /// Whether what is typed now is a password.
    pub fn asks_for_password(&self) -> bool {
        self.running().is_some()
            && (self.has_no_echo() || context::is_password_prompt(&self.cursor_line()))
    }

    /// Whether nobody should read along: a password, or something else a script keeps off the screen.
    pub fn hides_typing(&self) -> bool {
        self.has_no_echo() || self.asks_for_password()
    }

    /// Whether somebody waits for a whole line that is not shown. The shell shows its line itself.
    fn has_no_echo(&self) -> bool {
        let mut settings: libc::termios = unsafe { mem::zeroed() };
        let known = unsafe { libc::tcgetattr(self.pty.as_raw_fd(), &mut settings) } == 0;
        let lines = settings.c_lflag & libc::ICANON != 0;
        known && lines && settings.c_lflag & libc::ECHO == 0
    }

    /// What a question to the assistant is most likely about: the selection, else the last command
    /// with its output, else what is on the screen.
    pub fn excerpt(&self) -> (Source, String) {
        let at_prompt = {
            let line = self.cursor_line();
            let is_back = !line.is_empty() && self.entered.borrow().starts_with(&line);
            is_back || self.far().is_none() && self.running().is_none()
        };
        let term = &mut *self.term.lock();
        if let Some(text) = term.selection_to_string()
            && !text.trim().is_empty()
        {
            return (Source::Selection, text);
        }
        let up_to_cursor = |term: &Term<Proxy>, top: Line| {
            let cursor = term.grid().cursor.point.line;
            // The prompt that waits for the next command says nothing about the last one.
            let end = if at_prompt { cursor - 1 } else { cursor };
            let (start, end) = (
                Point::new(top, Column(0)),
                Point::new(end, term.last_column()),
            );
            if end.line < top {
                return String::new();
            }
            term.bounds_to_string(start, end)
        };
        if !term.mode().contains(TermMode::ALT_SCREEN) {
            let entered = self.entered.borrow();
            let find = |term: &Term<Proxy>| {
                context::last_output(&up_to_cursor(term, term.topmost_line()), &entered)
            };
            let mut output = find(term);
            if output.is_none() && !entered.is_empty() {
                self.archive.borrow_mut().unpack(term, usize::MAX);
                output = find(term);
            }
            if let Some(output) = output {
                return (Source::Output, output);
            }
            return (Source::Screen, up_to_cursor(term, Line(0)));
        }
        let end = Point::new(term.bottommost_line(), term.last_column());
        let start = Point::new(Line(0), Column(0));
        (Source::Screen, term.bounds_to_string(start, end))
    }

    /// The text up to the line of the cursor, but not all of it.
    fn last_lines(&self) -> String {
        const LINES: i32 = 15;
        let term = self.term.lock();
        let cursor = term.grid().cursor.point.line;
        let top = (cursor - LINES).max(term.topmost_line());
        let start = Point::new(top, Column(0));
        term.bounds_to_string(start, Point::new(cursor, term.last_column()))
    }

    /// The running program, or `None` while the shell waits for input.
    pub fn running(&self) -> Option<String> {
        process_name(self.foreground()?).filter(|n| !is_shell(n))
    }

    /// The program, if a click can move its cursor. Those that ask for the mouse do that themselves.
    pub fn takes_clicks(&self) -> Option<Program> {
        let (mode, nano) = {
            let term = self.term.lock();
            (*term.mode(), nano_title(&term).is_some())
        };
        if mode.intersects(TermMode::MOUSE_MODE) {
            None
        } else if nano {
            Some(Program::Nano)
        } else if mode.contains(TermMode::ALT_SCREEN) {
            // Git and others start it as a part of themselves.
            let vim = |pid| matches!(process_name(pid).as_deref(), Some("vim" | "vi"));
            let group = self.foreground().map(process_group);
            group
                .is_some_and(|g| g.into_iter().any(vim))
                .then_some(Program::Vim)
        } else {
            (self.running().is_none() && self.reads_keys()).then_some(Program::Shell)
        }
    }

    /// Whether the program gets every key at once, like a shell at its prompt, and not only whole
    /// lines.
    fn reads_keys(&self) -> bool {
        let mut settings: libc::termios = unsafe { mem::zeroed() };
        let known = unsafe { libc::tcgetattr(self.pty.as_raw_fd(), &mut settings) } == 0;
        known && settings.c_lflag & libc::ICANON == 0
    }

    /// Text for the tab: what the user calls it, else the program's own title, else its name, else
    /// the directory.
    pub fn label(&self) -> String {
        if let Some(name) = &*self.name.borrow() {
            return name.clone();
        }
        if let Some(title) = self
            .title
            .borrow()
            .as_ref()
            .filter(|t| !t.trim().is_empty())
        {
            return title.trim().to_string();
        }
        if let Some(name) = self.running() {
            return name;
        }
        let home = std::env::var("HOME").unwrap_or_default();
        self.directory()
            .map_or_else(|| "Shell".into(), |d| shorten(&d.to_string_lossy(), &home))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // The reader thread hangs up on the shell and waits for it.
        let _ = self.sender.send(Msg::Shutdown);
    }
}

/// The event loop brings a read buffer of one megabyte per tab and fills all of it with zeros,
/// although a program rarely has more than a few kilobytes to say at a time. This reader hands the
/// memory back to the system. It returns by itself where it is needed.
struct SlimReader {
    file: File,
    scanner: Scanner,
    proxy: Proxy,
    /// Size of the whole buffer, known after the first read.
    whole: usize,
    /// How much of the buffer may hold memory.
    touched: usize,
}

/// Largest piece to read at once. A terminal delivers far less per call.
const PIECE: usize = 0x1_0000;

impl io::Read for SlimReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.whole == 0 {
            (self.whole, self.touched) = (buf.len(), buf.len());
        }
        // A full buffer means that everything read so far has been processed.
        if buf.len() == self.whole && self.touched > PIECE {
            release(&mut buf[PIECE..]);
            self.touched = PIECE;
        }
        self.touched = self.touched.max(self.whole - buf.len() + PIECE);
        let piece = buf.len().min(PIECE);
        let length = self.file.read(&mut buf[..piece])?;
        let Proxy { id, notify, .. } = &self.proxy;
        self.scanner
            .scan(&mut buf[..length], |s| notify(*id, News::Program(s)));
        Ok(length)
    }
}

/// Gives the memory behind a buffer back. Afterwards it contains zeros or what was there before.
fn release(buf: &mut [u8]) {
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    let start = buf.as_mut_ptr();
    let skip = start.align_offset(page);
    let length = buf.len().saturating_sub(skip) / page * page;
    if length > 0 {
        // SAFETY: Only whole pages inside of the buffer, and any byte is a valid value.
        unsafe { libc::madvise(start.add(skip).cast(), length, libc::MADV_FREE_REUSABLE) };
    }
}

struct SlimPty {
    pty: tty::Pty,
    reader: SlimReader,
}

impl SlimPty {
    fn new(pty: tty::Pty, scanner: Scanner, proxy: Proxy) -> io::Result<SlimPty> {
        let reader = SlimReader {
            file: pty.file().try_clone()?,
            scanner,
            proxy,
            whole: 0,
            touched: 0,
        };
        Ok(SlimPty { pty, reader })
    }
}

impl EventedReadWrite for SlimPty {
    type Reader = SlimReader;
    type Writer = File;

    unsafe fn register(
        &mut self,
        poll: &Arc<Poller>,
        interest: polling::Event,
        mode: PollMode,
    ) -> io::Result<()> {
        unsafe { self.pty.register(poll, interest, mode) }
    }

    fn reregister(
        &mut self,
        poll: &Arc<Poller>,
        interest: polling::Event,
        mode: PollMode,
    ) -> io::Result<()> {
        self.pty.reregister(poll, interest, mode)
    }

    fn deregister(&mut self, poll: &Arc<Poller>) -> io::Result<()> {
        self.pty.deregister(poll)
    }

    fn reader(&mut self) -> &mut SlimReader {
        &mut self.reader
    }

    fn writer(&mut self) -> &mut File {
        self.pty.writer()
    }
}

impl EventedPty for SlimPty {
    fn next_child_event(&mut self) -> Option<tty::ChildEvent> {
        self.pty.next_child_event()
    }
}

impl OnResize for SlimPty {
    fn on_resize(&mut self, size: WindowSize) {
        self.pty.on_resize(size);
    }
}

/// Scrolls until a line is in the middle, unless it can be read where it is. The line with the
/// search covers a few rows at the bottom, or pushes as many out at the top.
fn bring_into_view<T: EventListener>(term: &mut Term<T>, line: Line) {
    const COVERED: i32 = 4;
    let rows = term.screen_lines() as i32;
    let offset = term.grid().display_offset() as i32;
    let edge = COVERED.min(rows / 2);
    let below = if offset == 0 { 0 } else { edge };
    if !(edge..rows - below).contains(&(line.0 + offset)) {
        let wanted = (rows / 2 - line.0).clamp(0, term.history_size() as i32);
        term.scroll_display(Scroll::Delta(wanted - offset));
    }
}

fn config(kitty_keyboard: bool) -> Config {
    Config {
        scrolling_history: SCROLLBACK,
        kitty_keyboard,
        ..Config::default()
    }
}

/// Whether somebody has set up Vim, or might use Neovim, which would ignore its own configuration
/// because of `VIM_COLORS`.
fn has_vim_setup(home: &Path) -> bool {
    let files = [
        ".vimrc",
        ".vim/vimrc",
        ".config/vim/vimrc",
        ".exrc",
        ".config/nvim",
        ".local/share/nvim",
        ".local/state/nvim",
        ".local/bin/nvim",
        // An absolute path replaces the one it is joined to.
        "/opt/homebrew/bin/nvim",
        "/usr/local/bin/nvim",
    ];
    let set = |name: &str| std::env::var_os(name).is_some();
    set("VIMINIT") || set("EXINIT") || files.iter().any(|f| home.join(f).exists())
}

fn is_shell(name: &str) -> bool {
    matches!(
        name.trim_start_matches('-'),
        "zsh" | "bash" | "fish" | "sh" | "dash" | "ksh" | "tcsh" | "nu"
    )
}

/// Replaces the home directory by a tilde and keeps the last three parts of long paths.
pub fn shorten(path: &str, home: &str) -> String {
    let path = match path.strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => path.to_string(),
    };
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() > 4 {
        format!("…/{}", parts[parts.len() - 3..].join("/"))
    } else {
        path
    }
}

/// All processes that share the terminal with this one.
fn process_group(leader: i32) -> Vec<i32> {
    const PROC_PGRP_ONLY: u32 = 2;
    let mut pids = [0i32; 64];
    let size = mem::size_of_val(&pids) as i32;
    let out = pids.as_mut_ptr().cast();
    let used = unsafe { libc::proc_listpids(PROC_PGRP_ONLY, leader as u32, out, size) };
    let count = used.max(0) as usize / mem::size_of::<i32>();
    pids[..count.min(pids.len())].to_vec()
}

fn process_name(pid: i32) -> Option<String> {
    let mut buf = [0u8; 256];
    let n = unsafe { libc::proc_name(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
}

/// Whether a program neither reads from nor writes to anything but a terminal.
fn uses_terminal(pid: i32) -> bool {
    // `struct vnode_fdinfowithpath` from `sys/proc_info.h`, and where the path is in it.
    const WITH_PATH: i32 = 2;
    const SIZE: usize = 1200;
    const PATH: usize = 176;
    [0, 1].into_iter().all(|file| {
        let mut info = [0u8; SIZE];
        let out = info.as_mut_ptr().cast();
        let got = unsafe { libc::proc_pidfdinfo(pid, file, WITH_PATH, out, SIZE as i32) };
        got as usize == SIZE && info[PATH..].starts_with(b"/dev/tty")
    })
}

/// How a program was called.
struct Call {
    /// Beginning with its own name.
    arguments: Vec<String>,
    /// The value of `KUBECONFIG`, if it has one. Nothing at all if macOS keeps that secret, which
    /// it does for its own programs.
    kubeconfig: Option<Option<String>>,
    /// The folder of Claude Code, if somebody has chosen one.
    claude_folder: Option<String>,
}

fn process_arguments(pid: i32) -> Option<Call> {
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut ask = |out: *mut c_void, size: &mut usize| {
        let nothing = std::ptr::null_mut();
        unsafe { libc::sysctl(name.as_mut_ptr(), 3, out, size, nothing, 0) == 0 }
    };
    let mut size = 0;
    if !ask(std::ptr::null_mut(), &mut size) {
        return None;
    }
    let mut buf = vec![0u8; size];
    if !ask(buf.as_mut_ptr().cast(), &mut size) {
        return None;
    }
    buf.truncate(size);
    read_arguments(&buf)
}

/// The system answers with the number of arguments, the path of the program, some zeros and then
/// the arguments. Behind them is the environment, of which only two variables are anybody's business.
fn read_arguments(answer: &[u8]) -> Option<Call> {
    let (count, rest) = answer.split_first_chunk()?;
    let count = usize::try_from(i32::from_ne_bytes(*count)).ok()?;
    let path = rest.iter().position(|b| *b == 0)?;
    let start = path + rest[path..].iter().position(|b| *b != 0)?;
    let text = |a: &[u8]| String::from_utf8_lossy(a).into_owned();
    let mut all = rest[start..].split(|b| *b == 0);
    let arguments: Vec<String> = all.by_ref().take(count).map(text).collect();
    let environment: Vec<&[u8]> = all.take_while(|v| !v.is_empty()).collect();
    let value = |name: &str| {
        let mut all = environment.iter().copied();
        let value = all.find_map(|v| v.strip_prefix(name.as_bytes())?.strip_prefix(b"="));
        value.filter(|v| !v.is_empty()).map(text)
    };
    (arguments.len() == count).then(|| Call {
        arguments,
        kubeconfig: (!environment.is_empty()).then(|| value("KUBECONFIG")),
        claude_folder: value(conversation::FOLDER),
    })
}

/// When a program was started, in seconds since 1970.
fn process_start(pid: i32) -> Option<f64> {
    unsafe {
        let mut info: libc::proc_bsdinfo = mem::zeroed();
        let size = mem::size_of_val(&info) as i32;
        let out = (&raw mut info).cast::<c_void>();
        let got = libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, out, size);
        let rest = info.pbi_start_tvusec as f64 / 1_000_000.0;
        (got == size).then_some(info.pbi_start_tvsec as f64 + rest)
    }
}

fn process_directory(pid: i32) -> Option<PathBuf> {
    unsafe {
        let mut info: libc::proc_vnodepathinfo = mem::zeroed();
        let size = mem::size_of_val(&info) as i32;
        let out = (&raw mut info).cast::<c_void>();
        if libc::proc_pidinfo(pid, libc::PROC_PIDVNODEPATHINFO, 0, out, size) < size {
            return None;
        }
        let path = CStr::from_ptr((&raw const info.pvi_cdir.vip_path).cast());
        (!path.is_empty()).then(|| path.to_string_lossy().into_owned().into())
    }
}

/// What stands at the prompt, as far as that can be told from the keys.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Typed {
    #[default]
    Nothing,
    Something,
    /// With Return at its end. The shell may still want the rest, such as after a backslash.
    Line,
}

/// The one every tab starts.
pub fn login_shell() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into())
}

/// Apps started from the Finder have no LANG, and without it umlauts turn into question marks.
pub fn system_language() -> String {
    let locale = NSLocale::currentLocale();
    let country = locale
        .regionCode()
        .map(|c| c.to_string())
        .unwrap_or_default();
    let name = format!("{}_{country}.UTF-8", locale.languageCode());
    let known = std::path::Path::new("/usr/share/locale")
        .join(&name)
        .exists();
    if known { name } else { "en_US.UTF-8".into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::click::{self, Next, Walk};
    use crate::links::Target;
    use alacritty_terminal::vte::ansi::{Color, NamedColor};
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    const SIZE: GridSize = GridSize {
        cols: 40,
        rows: 5,
        cell_width: 10,
        cell_height: 20,
    };

    fn sh(script: &str) -> (Session, Receiver<Event>) {
        let (tx, rx) = channel();
        let shell = tty::Shell::new("/bin/sh".into(), vec!["-c".into(), script.into()]);
        let notify = move |_, news| {
            if let News::Terminal(e) = news {
                let _ = tx.send(e);
            }
        };
        (
            Session::spawn(1, SIZE, Some("/usr".into()), Some(shell), true, notify).unwrap(),
            rx,
        )
    }

    fn screen(s: &Session) -> String {
        let term = &mut *s.term.lock();
        s.archive.borrow_mut().unpack(term, usize::MAX);
        let start = Point::new(term.topmost_line(), Column(0));
        let end = Point::new(term.bottommost_line(), term.last_column());
        term.bounds_to_string(start, end)
    }

    fn wait(what: &str, check: impl Fn() -> bool) {
        let start = Instant::now();
        while !check() {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "timed out: {what}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn talks_to_the_shell() {
        let (s, _rx) = sh("read x; echo \"got $x $TERM $(tput cols)\"; sleep 5");
        s.type_bytes("grün\r".into());
        wait("answer", || {
            screen(&s).contains("got grün xterm-256color 40")
        });
    }

    #[test]
    fn keyboard_protocol_cannot_be_flooded_and_ends_with_the_program() {
        let distinct = |s: &Session| s.mode().contains(TermMode::DISAMBIGUATE_ESC_CODES);
        // Without a limit this many requests would end the whole process.
        let (s, _rx) = sh(
            "i=0; while [ $i -lt 6000 ]; do printf '\\033[>1u'; i=$((i+1)); done; \
             echo alive; sleep 5",
        );
        wait("the end", || screen(&s).contains("alive"));
        assert!(distinct(&s));
        s.tidy_keyboard();
        assert!(distinct(&s), "too early");
        std::thread::sleep(Duration::from_millis(1100));
        s.tidy_keyboard();
        assert!(!distinct(&s));
        assert_eq!(s.keyboard_requests.count(), 0);
    }

    #[test]
    fn passes_on_resizes() {
        let (s, _rx) = sh("read x; stty size; sleep 5");
        s.resize(GridSize {
            cols: 61,
            rows: 17,
            ..SIZE
        });
        s.write(&b"\r"[..]);
        wait("new size", || screen(&s).contains("17 61"));
    }

    #[test]
    fn reports_exit() {
        let (_s, rx) = sh("exit 3");
        let status =
            std::iter::from_fn(|| rx.recv_timeout(Duration::from_secs(5)).ok()).find_map(|e| {
                if let Event::ChildExit(status) = e {
                    Some(status)
                } else {
                    None
                }
            });
        assert_eq!(status.unwrap().code(), Some(3));
    }

    #[test]
    fn announces_output_once_until_acknowledged() {
        let (s, rx) = sh(
            "for i in 1 2 3; do echo $i; sleep 0.05; done; echo done; read x; echo more; sleep 5",
        );
        wait("output", || screen(&s).contains("done"));
        let wakeups = || rx.try_iter().filter(|e| matches!(e, Event::Wakeup)).count();
        assert_eq!(wakeups(), 1);
        s.acknowledge();
        s.write(&b"\r"[..]);
        wait("more", || screen(&s).contains("more"));
        assert_eq!(wakeups(), 1);
    }

    #[test]
    fn knows_directory_and_program() {
        let (s, _rx) = sh("exec sleep 5");
        wait("sleep", || s.running().as_deref() == Some("sleep"));
        assert_eq!(s.directory(), Some("/usr".into()));
        assert_eq!(s.label(), "sleep");
        *s.title.borrow_mut() = Some("root@ubuntu: ~".into());
        assert_eq!(s.label(), "root@ubuntu: ~");
    }

    #[test]
    fn knows_how_a_program_was_called() {
        let mut child = std::process::Command::new("/bin/sleep")
            .args(["5", "0"])
            .env("SECRET", "x")
            .spawn()
            .unwrap();
        let call = process_arguments(child.id() as i32).unwrap();
        // macOS keeps the environment of its own programs secret, but not that of others.
        let own = process_arguments(std::process::id() as i32).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(call.arguments, ["/bin/sleep", "5", "0"]);
        assert_eq!((call.kubeconfig, own.kubeconfig.is_some()), (None, true));
        assert!(process_arguments(-1).is_none());
        let empty = b"\x03\0\0\0/bin/x\0\0\0x\0\0last\0HOME=/\0";
        let call = read_arguments(empty).unwrap();
        assert_eq!(call.arguments, ["x", "", "last"]);
        assert_eq!(call.kubeconfig, Some(None));
        let set = b"\x01\0\0\0/bin/x\0\0x\0A=1\0KUBECONFIG=/a:/b\0B=2\0\0";
        let set = read_arguments(set).unwrap();
        assert_eq!(set.kubeconfig, Some(Some("/a:/b".into())));
        assert_eq!(set.claude_folder, None);
        let both = b"\x01\0\0\0/bin/x\0\0x\0CLAUDE_CONFIG_DIR=/work\0KUBECONFIG=/a\0\0";
        let both = read_arguments(both).unwrap();
        assert_eq!(both.kubeconfig, Some(Some("/a".into())));
        assert_eq!(both.claude_folder, Some("/work".into()));
        assert!(read_arguments(b"\x03\0\0\0/bin/x\0\0x").is_none());
    }

    #[test]
    fn knows_the_conversation_in_the_tab() {
        let folder = std::env::temp_dir().join(format!("crust-talks-{}", std::process::id()));
        let project = folder.join("projects/-usr");
        std::fs::create_dir_all(folder.join("sessions")).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        // Shells with a prompt give every program a process group.
        let (s, _rx) = sh("PS1='> ' ENV= exec sh -i");
        wait("a prompt", || {
            screen(&s).trim_end().ends_with('>') && s.takes_commands()
        });
        assert_eq!(s.conversation_in(&folder), None, "only the shell");
        s.write(&b"sleep 20\r"[..]);
        wait("a program", || s.running().as_deref() == Some("sleep"));
        assert_eq!(s.conversation_in(&folder), None, "without a note");

        let pid = s.foreground().unwrap();
        let started = process_start(pid).unwrap();
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs_f64();
        assert!(
            (0.0..60.0).contains(&(now - started)),
            "{started} is not {now}"
        );
        let id = "85c9b8e3-5fa5-40e3-9c3d-65e7256fdc5a";
        let note = format!(
            r#"{{"sessionId":"{id}","cwd":"/usr","startedAt":{},"kind":"interactive"}}"#,
            started * 1000.0 + 900.0
        );
        std::fs::write(folder.join(format!("sessions/{pid}.json")), note).unwrap();
        std::fs::write(project.join(format!("{id}.jsonl")), "").unwrap();
        let command = s.conversation_in(&folder);
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(command, Some(format!("claude --resume {id}")));
    }

    #[test]
    fn a_name_goes_before_everything_else() {
        let (s, _rx) = sh("sleep 5");
        s.title.replace(Some("root@ubuntu".into()));
        assert_eq!(s.label(), "root@ubuntu");
        s.name.replace(Some("deploy".into()));
        assert_eq!(s.label(), "deploy");
    }

    #[test]
    fn remembers_where_the_shell_was() {
        let (s, _rx) = sh("read x");
        wait("directory", || s.shell_directory().is_some());
        s.type_bytes("\r".into());
        wait("the shell has ended", || {
            process_directory(s.shell).is_none()
        });
        assert_eq!(s.shell_directory(), Some("/usr".into()));
    }

    #[test]
    fn runs_a_command_only_at_an_empty_prompt() {
        let (s, _rx) = sh("PS1='> ' ENV= exec sh -i");
        wait("the prompt", || {
            screen(&s).trim_end().ends_with('>') && s.takes_commands()
        });
        assert!(s.run("echo one$((1+0))"));
        wait("it runs", || {
            screen(&s).contains("one1") && s.takes_commands()
        });
        // Whatever this was meant to be, nothing goes behind it.
        s.type_bytes("echo never ".into());
        assert!(!s.run("echo two"));
        s.type_bytes("\x03".into());
        wait("a new prompt", || {
            screen(&s).matches('>').count() >= 3 && s.takes_commands()
        });
        assert!(s.run("cat"));
        wait("cat", || s.running().as_deref() == Some("cat"));
        assert!(!s.run("echo three"), "that would go to cat");
        s.type_bytes("for cat".into());
        s.type_bytes("\x03".into());
        wait("over", || s.running().is_none() && s.takes_commands());
        assert!(s.run("echo four$((4+0))"), "what cat got does not count");
        wait("it runs as well", || screen(&s).contains("four4"));
        let screen = screen(&s);
        assert!(
            !screen.contains("two") && !screen.contains("three"),
            "{screen}"
        );
    }

    #[test]
    fn runs_nothing_as_a_part_of_an_unfinished_line() {
        for shell in ["PS1='> ' ENV= exec sh -i", "PS1='> ' exec zsh -f"] {
            let (s, _rx) = sh(shell);
            let ready = || s.cursor_line().ends_with('>') && s.takes_commands();
            wait("the prompt", ready);
            for (i, unfinished) in ["echo never \\\r", "for i in never; do\r"]
                .iter()
                .enumerate()
            {
                s.type_bytes((*unfinished).into());
                std::thread::sleep(Duration::from_millis(200));
                wait("the shell wants more", ready);
                assert!(s.run(&format!("echo one$(({i}+0))")));
                let line = format!("one{i}");
                wait("only this one runs", || {
                    screen(&s).lines().any(|l| l == line) && ready()
                });
            }
            s.type_bytes("cat\r".into());
            wait("cat", || s.running().as_deref() == Some("cat"));
            s.watch_connection(false);
            s.type_bytes("\x03".into());
            wait("over", ready);
            let prompts = screen(&s).matches('>').count();
            assert!(s.run("echo two$((2+0))"));
            wait("it runs", || screen(&s).contains("two2") && ready());
            let screen = screen(&s);
            assert_eq!(
                screen.matches('>').count(),
                prompts + 1,
                "no prompt in vain: {screen}"
            );
        }
    }

    #[test]
    fn runs_nothing_in_a_program_of_root() {
        let (s, _rx) = sh("PS1='> ' ENV= exec sh -i");
        wait("the prompt", || {
            s.cursor_line() == ">" && s.takes_commands()
        });
        // It keeps its name secret, and it gets every key at once, like a shell.
        s.type_bytes("top\r".into());
        wait("top", || s.foreground() != Some(s.shell));
        assert_eq!(s.running(), None, "a secret");
        wait("it takes keys", || s.takes_commands());
        assert!(!s.run("echo never"));
        s.type_bytes("q".into());
        wait("over", || {
            s.foreground() == Some(s.shell) && s.cursor_line().ends_with('>')
        });
        s.type_bytes("PS1='$ ' sh -i\r".into());
        wait("another shell", || s.cursor_line() == "$");
        assert!(!s.run("echo never"), "nobody knows its cluster");
    }

    #[test]
    fn puts_a_command_at_the_prompt() {
        let (tx, _rx) = channel();
        let shell = tty::Shell::new("/bin/zsh".into(), vec!["-f".into()]);
        let notify = move |_, _| {
            let _ = tx.send(());
        };
        let s = Session::spawn(1, SIZE, Some("/usr".into()), Some(shell), true, notify).unwrap();
        s.connection.borrow_mut().offer("echo of''fered".into());
        wait("offered", || {
            s.watch_connection(false);
            screen(&s).contains("echo of''fered")
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(!screen(&s).contains("offered"), "it waits for Return");
        s.type_bytes("\r".into());
        wait("accepted", || screen(&s).contains("offered"));
        s.connection.borrow_mut().open("echo op''ened".into());
        wait("runs by itself", || {
            s.watch_connection(false);
            screen(&s).contains("opened")
        });
    }

    #[test]
    fn knows_the_last_output() {
        let (s, _events) = sh("PS1='> ' exec zsh -f");
        wait("prompt", || s.cursor_line() == ">");
        let run = |command: &str| {
            s.write(command.as_bytes().to_vec());
            wait("typed", || s.cursor_line().ends_with(command));
            s.entered();
            s.write(&b"\r"[..]);
            wait("done", || s.takes_commands() && s.cursor_line() == ">");
        };
        run("echo before");
        // More than what is not packed away.
        run("seq 1 3000");
        wait("all of it", || screen(&s).contains("3000"));
        s.trim();
        let (source, text) = s.excerpt();
        assert_eq!(source, Source::Output);
        assert!(text.starts_with("> seq 1 3000\n1\n2\n"), "{text:.60}");
        assert!(text.trim_end().ends_with("\n3000"));

        // Return alone changes nothing, and a command without output makes the screen count.
        s.entered();
        s.write(&b"\r"[..]);
        assert_eq!(s.excerpt().0, Source::Output);
        run("true");
        let (source, text) = s.excerpt();
        assert_eq!(source, Source::Screen);
        assert!(text.contains("3000") && text.trim_end().ends_with("> true"));

        s.select_all();
        assert_eq!(s.excerpt().0, Source::Selection);
    }

    #[test]
    fn knows_when_a_password_is_typed() {
        let (s, _events) =
            sh("echo go; read a; stty -echo; read b; stty echo; printf 'Password: '; read c");
        wait("start", || screen(&s).contains("go"));
        assert!(!s.hides_typing());
        s.write(&b"a\r"[..]);
        // The shell in the test is one, and those do not ask for passwords.
        let hidden = || {
            let mut settings: libc::termios = unsafe { mem::zeroed() };
            unsafe { libc::tcgetattr(s.pty.as_raw_fd(), &mut settings) };
            settings.c_lflag & libc::ECHO == 0
        };
        wait("no echo", hidden);
        assert!(!s.asks_for_password());
        assert!(s.hides_typing(), "but this one does now");
        s.write(&b"b\r"[..]);
        wait("the last question", || screen(&s).contains("Password:"));
        assert!(!s.hides_typing(), "everybody can see it");
        let (s, _events) = sh("exec python3 -c 'import getpass; getpass.getpass()'");
        wait("getpass", || s.asks_for_password() && s.hides_typing());
    }

    #[test]
    fn closing_a_session_ends_its_program() {
        let (s, _rx) = sh("exec sleep 60");
        wait("sleep", || s.running().is_some());
        let pid = s.foreground().unwrap();
        drop(s);
        wait("end of the program", || unsafe { libc::kill(pid, 0) } != 0);
    }

    #[test]
    fn long_output_arrives_complete() {
        let (s, _rx) = sh("seq 1 30000; echo end; sleep 5");
        wait("end", || screen(&s).contains("end"));
        let text = screen(&s);
        let numbers: Vec<u32> = text.lines().filter_map(|l| l.trim().parse().ok()).collect();
        assert!(numbers.len() > 9000, "{} lines", numbers.len());
        assert!(numbers.windows(2).all(|w| w[1] == w[0] + 1));
        assert_eq!(numbers.last(), Some(&30000));
    }

    #[test]
    fn trimming_keeps_the_content() {
        let (s, _rx) = sh("seq 1 300; echo end; read x; seq 301 2000; echo done; sleep 5");
        wait("end", || screen(&s).contains("end"));
        let before = screen(&s);
        s.trim();
        assert!(s.term.lock().history_size() < 300);
        assert_eq!(screen(&s), before);
        s.trim();
        s.write(&b"\r"[..]);
        wait("done", || screen(&s).contains("done"));
        let text = screen(&s);
        let numbers: Vec<u32> = text.lines().filter_map(|l| l.trim().parse().ok()).collect();
        assert_eq!(numbers, (1..=2000).collect::<Vec<_>>());
    }

    #[test]
    fn a_long_list_still_belongs_to_its_command() {
        let row = "seq 1 900 | sed 's/.*/web-&  1\\/1  Running  0  3d/'";
        let script =
            format!("echo '> kubectl get pods -n shop'; echo 'NAME  READY'; {row}; read x");
        let (s, _rx) = sh(&script);
        wait("the list", || screen(&s).contains("web-900 "));
        // This unpacks everything, and the lines keep their numbers when they are packed again.
        let row = screen(&s).lines().position(|l| l.contains("web-890 "));
        let at = Point::new(s.term.lock().topmost_line() + row.unwrap(), Column(2));
        s.trim();
        assert!(s.term.lock().history_size() < 300);
        let link = s.pod_at(at).unwrap();
        let Target::Pod(pod) = link.target else {
            panic!("not a pod")
        };
        assert_eq!(pod.title(), "web-890 in shop");
        assert_eq!(
            (link.start, link.end),
            (
                Point::new(at.line, Column(0)),
                Point::new(at.line, Column(6))
            )
        );
        assert_eq!(s.pod_at(Point::new(at.line, Column(12))), None);
    }

    #[test]
    fn packed_lines_return_for_scrolling_selecting_and_resizing() {
        let (s, _rx) = sh("seq 1 5000; echo end; sleep 5");
        wait("end", || screen(&s).contains("end"));
        let first = |s: &Session| {
            let term = s.term.lock();
            let line = Line(-(term.grid().display_offset() as i32));
            let row = &term.grid()[line][..];
            row.iter()
                .map(|c| c.c)
                .collect::<String>()
                .trim()
                .to_string()
        };
        s.trim();
        s.scroll(Scroll::Delta(3000));
        // Four numbers and an empty prompt line below the first one at the bottom.
        assert_eq!(first(&s), (4998 - 3000).to_string());
        s.scroll(Scroll::PageUp);
        assert_eq!(first(&s), (4998 - 3005).to_string());
        s.scroll(Scroll::Top);
        assert_eq!(first(&s), "1");
        s.scroll(Scroll::Bottom);

        s.trim();
        s.select_all();
        let text = s.term.lock().selection_to_string().unwrap();
        assert!(text.starts_with("1\n2\n3\n") && text.trim_end().ends_with("5000\nend"));
        s.term.lock().selection = None;

        s.trim();
        let bigger = GridSize { rows: 700, ..SIZE };
        s.resize(bigger);
        s.scroll(Scroll::Bottom);
        assert_eq!(first(&s), (5000 + 3 - 700).to_string());

        s.trim();
        s.clear_scrollback();
        s.scroll(Scroll::Top);
        assert_eq!(s.term.lock().history_size(), 0);
    }

    fn found(s: &Session) -> Option<(String, i32)> {
        let term = s.term.lock();
        let range = term.selection.as_ref()?.to_range(&term)?;
        let row = range.start.line.0 + term.grid().display_offset() as i32;
        Some((term.bounds_to_string(range.start, range.end), row))
    }

    #[test]
    fn finds_text_in_packed_lines() {
        let (s, _rx) = sh("seq -f 'line %g.' 3000; exec cat");
        wait("all lines", || screen(&s).contains("line 3000."));
        s.trim();
        assert!(s.term.lock().history_size() < 1500);

        let bottom = Point::new(Line(4), Column(39));
        let mut needle = Needle::new("7.").unwrap();
        let count = |at, all| Count { at: Some(at), all };
        assert_eq!(s.find(&mut needle, Step::From(bottom)), count(1, 300));
        assert_eq!(found(&s), Some(("7.".into(), 2)), "in the middle");

        assert_eq!(s.find(&mut needle, Step::Down), count(300, 300));
        assert_eq!(found(&s), Some(("7.".into(), 2)), "far up as well");
        assert_eq!(s.find(&mut needle, Step::Down), count(299, 300));
        assert_eq!(s.find(&mut needle, Step::Up), count(300, 300));
        assert_eq!(s.find(&mut needle, Step::Up), count(1, 300));
        assert_eq!(s.find(&mut needle, Step::Up), count(2, 300));
    }

    #[test]
    fn a_match_stays_selected_while_output_comes_in() {
        let (s, _rx) = sh("echo needle one; echo needle two; read x; echo needle three; exec cat");
        wait("two of them", || screen(&s).contains("needle two"));
        let mut needle = Needle::new("needle").unwrap();
        let bottom = Point::new(Line(4), Column(39));
        s.find(&mut needle, Step::From(bottom));
        let old = s.find(&mut needle, Step::Up);
        assert_eq!((old.at, old.all), (Some(2), 2));
        s.write(&b"\r"[..]);
        wait("one more", || screen(&s).contains("needle three"));
        let new = s.find(&mut needle, Step::Nowhere);
        assert_eq!((new.at, new.all), (Some(3), 3));
    }

    #[test]
    fn without_a_match_nothing_is_selected() {
        let (s, _rx) = sh("echo some text; exec cat");
        wait("the text", || screen(&s).contains("some text"));
        let bottom = Point::new(Line(4), Column(39));
        s.find(&mut Needle::new("text").unwrap(), Step::From(bottom));
        assert_eq!(found(&s).unwrap().0, "text");
        // Looking at how many there are changes nothing.
        s.find(&mut Needle::new("texts").unwrap(), Step::Nowhere);
        assert!(found(&s).is_some());
        let none = s.find(&mut Needle::new("texts").unwrap(), Step::From(bottom));
        assert_eq!((none, found(&s)), (Count::default(), None));
    }

    #[test]
    fn paths_get_short() {
        assert_eq!(shorten("/Users/x", "/Users/x"), "~");
        assert_eq!(shorten("/Users/x/dev/fredy", "/Users/x"), "~/dev/fredy");
        assert_eq!(shorten("/Users/xy/dev", "/Users/x"), "/Users/xy/dev");
        assert_eq!(shorten("/Users/x/a/b/c/d", "/Users/x"), "…/b/c/d");
        assert_eq!(shorten("/", "/Users/x"), "/");
    }

    #[test]
    fn vi_shows_code_in_color_unless_there_is_a_vimrc() {
        let home = std::env::temp_dir().join(format!("crust-vi-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("init"), VIM_COLORS).unwrap();
        std::fs::write(home.join("a.py"), "import os\n").unwrap();
        let first_color = || {
            let (s, _rx) = sh(&format!(
                "export HOME='{}'; cd; VIMINIT=$(cat init) vi a.py",
                home.display()
            ));
            wait("vi", || {
                screen(&s).contains("import os") && screen(&s).contains("1L")
            });
            std::thread::sleep(Duration::from_millis(200));
            s.term.lock().grid()[Line(0)][Column(0)].fg
        };
        let plain = Color::Named(NamedColor::Foreground);
        assert_ne!(first_color(), plain);
        std::fs::write(home.join(".vimrc"), "").unwrap();
        assert_eq!(first_color(), plain);
        std::fs::remove_dir_all(home).unwrap();
    }

    const TEXT: &str = "one line\n\tif tab\n        eight spaces\n\nshort\na\tb  c\n日本語x\nend\n";

    /// A program with a text of its own. Goes away together with the folder.
    fn editor(command: &str, text: &str) -> (Session, PathBuf) {
        static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let home =
            std::env::temp_dir().join(format!("crust-click-{}-{number}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("a.txt"), text).unwrap();
        let (s, _rx) = sh(&format!(
            "export HOME='{}'; unset VIMINIT; cd; read x; {command}; sleep 5",
            home.display()
        ));
        s.resize(GridSize { rows: 20, ..SIZE });
        s.write(&b"\r"[..]);
        wait("the text", || {
            screen(&s).contains(text.lines().last().unwrap())
        });
        std::thread::sleep(Duration::from_millis(150));
        (s, home)
    }

    /// Clicks and returns where the cursor ends up.
    fn click(s: &Session, line: i32, column: usize) -> (i32, usize) {
        let target = Point::new(Line(line), Column(column));
        let program = s.takes_clicks().expect("takes clicks");
        let walk = Walk::new(&s.term.lock(), program, target);
        if let Some(mut walk) = walk {
            loop {
                let next = walk.next(&s.term.lock());
                match next {
                    Next::Stop => break,
                    Next::Press(keys) => s.write(keys),
                    Next::Wait => (),
                }
                std::thread::sleep(Duration::from_millis(click::PAUSE));
            }
        }
        let cursor = s.term.lock().grid().cursor.point;
        (cursor.line.0, cursor.column.0)
    }

    #[test]
    fn a_click_moves_the_cursor_in_nano() {
        let (s, home) = editor("nano a.txt", TEXT);
        assert_eq!(s.takes_clicks(), Some(Program::Nano));
        assert_eq!(click(&s, 3, 10), (3, 10), "behind a tab");
        assert_eq!(click(&s, 4, 3), (4, 3), "in the middle of spaces");
        assert_eq!(click(&s, 4, 15), (4, 15));
        assert_eq!(click(&s, 7, 8), (7, 8), "behind a tab in the line");
        assert_eq!(click(&s, 6, 30), (6, 5), "the end of a short line");
        assert_eq!(click(&s, 5, 9), (5, 0), "an empty line");
        assert_eq!(click(&s, 8, 3), (8, 2), "the second half of a character");
        assert_eq!(click(&s, 2, 0), (2, 0));
        assert!([0, 8].contains(&click(&s, 3, 4).1), "inside of a tab");
        assert_eq!(click(&s, 15, 0), (10, 0), "below the text");
        assert_eq!(click(&s, 0, 5), (10, 0), "the title");
        assert_eq!(click(&s, 18, 5), (10, 0), "the keys");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_click_moves_the_cursor_in_vi() {
        let long = "x".repeat(90);
        let (s, home) = editor("vi a.txt", &format!("{long}\n{TEXT}"));
        assert_eq!(s.takes_clicks(), Some(Program::Vim));
        assert_eq!(click(&s, 1, 20), (1, 20), "a line over several rows");
        assert_eq!(click(&s, 4, 10), (4, 10));
        assert_eq!(click(&s, 5, 3), (5, 3));
        assert_eq!(click(&s, 7, 30), (7, 4), "on the last letter");
        assert_eq!(click(&s, 8, 8), (8, 8));
        assert_eq!(click(&s, 2, 5), (2, 5));
        assert_eq!(click(&s, 0, 0), (0, 0));
        s.write(&b"i"[..]);
        wait("inserting", || screen(&s).contains("INSERT"));
        assert_eq!(click(&s, 7, 30), (7, 5), "behind it while inserting");
        assert_eq!(click(&s, 4, 9), (4, 9));
        assert_eq!(click(&s, 19, 3), (4, 9), "the line for commands");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_click_moves_the_cursor_at_the_prompt() {
        let (s, _rx) = sh("PS1='> ' exec zsh -f");
        wait("prompt", || {
            screen(&s).contains('>') && s.takes_clicks() == Some(Program::Shell)
        });
        s.type_bytes("echo hello wrld".into());
        wait("text", || screen(&s).contains("wrld"));
        assert_eq!(click(&s, 0, 14), (0, 14));
        s.type_bytes("o\r".into());
        wait("corrected", || {
            screen(&s).lines().any(|l| l == "hello world")
        });
        s.type_bytes(format!("echo {}", "y".repeat(50)).into());
        wait("two rows", || screen(&s).contains(&"y".repeat(50)));
        std::thread::sleep(Duration::from_millis(100));
        let end = s.term.lock().grid().cursor.point;
        assert_eq!(click(&s, end.line.0 - 1, 9), (end.line.0 - 1, 9));
        assert_eq!(click(&s, end.line.0, 35), (end.line.0, end.column.0));
        let cursor = (end.line.0, end.column.0);
        assert_eq!(click(&s, 0, 3), cursor, "never up to earlier commands");
        s.type_bytes("\rsleep 5\r".into());
        wait("a program", || s.running().is_some());
        assert_eq!(s.takes_clicks(), None);
    }

    #[test]
    fn other_programs_get_no_keys_from_a_click() {
        let (s, _rx) = sh("echo ready; read x; sleep 5");
        wait("ready", || screen(&s).contains("ready"));
        assert_eq!(s.takes_clicks(), None, "reads whole lines");
        let (s, _rx) = sh("printf '\\033[?1000hready'; stty raw; sleep 5");
        wait("ready", || screen(&s).contains("ready"));
        assert_eq!(s.takes_clicks(), None, "asks for the mouse itself");
    }

    #[test]
    fn vim_and_neovim_keep_their_own_setup() {
        let home = std::env::temp_dir().join(format!("crust-vim-setup-{}", std::process::id()));
        for name in [".vimrc", ".vim/vimrc", ".config/nvim/init.lua"] {
            let file = home.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
            assert!(has_vim_setup(&home), "{name}");
            std::fs::remove_dir_all(&home).unwrap();
        }
    }

    #[test]
    fn shells_do_not_count_as_running_programs() {
        assert!(is_shell("-zsh") && is_shell("fish") && !is_shell("ssh"));
    }
}
