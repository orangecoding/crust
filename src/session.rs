//! One shell with its terminal state. Every tab owns one.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::fs::File;
use std::io;
use std::mem;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use alacritty_terminal::event::{Event, EventListener, OnResize, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty::{self, EventedPty, EventedReadWrite};
use objc2_foundation::NSLocale;
use polling::{PollMode, Poller};

use crate::activity::Activity;
use crate::archive::{self, Archive};
use crate::signals::{Requests, Scanner, Signal};

/// Lines of scrollback per tab.
const SCROLLBACK: usize = 10_000;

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
    /// The part of the scrollback nobody is looking at.
    archive: RefCell<Archive>,
    /// Title set by the running program, if any.
    pub title: RefCell<Option<String>>,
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
        notify: impl Fn(u64, News) + Send + Sync + 'static,
    ) -> io::Result<Session> {
        let shell = shell.unwrap_or_else(|| {
            let path = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
            tty::Shell::new(path, vec!["-l".into()])
        });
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
        let options = tty::Options {
            shell: Some(shell),
            working_directory: directory.or_else(|| std::env::var_os("HOME").map(PathBuf::from)),
            drain_on_exit: true,
            env: HashMap::from(env.map(|(k, v)| (k.to_string(), v))),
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
            archive: RefCell::new(Archive::new(SCROLLBACK)),
            title: RefCell::new(None),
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
        {
            let mut term = self.term.lock();
            term.selection = None;
            term.scroll_display(Scroll::Bottom);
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
        process_directory(self.shell)
    }

    /// The running program, or `None` while the shell waits for input.
    pub fn running(&self) -> Option<String> {
        process_name(self.foreground()?).filter(|n| !is_shell(n))
    }

    /// Text for the tab: the program's own title, else its name, else the directory.
    pub fn label(&self) -> String {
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

fn config(kitty_keyboard: bool) -> Config {
    Config {
        scrolling_history: SCROLLBACK,
        kitty_keyboard,
        ..Config::default()
    }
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

fn process_name(pid: i32) -> Option<String> {
    let mut buf = [0u8; 256];
    let n = unsafe { libc::proc_name(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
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

/// Apps started from the Finder have no LANG, and without it umlauts turn into question marks.
fn system_language() -> String {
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
    use alacritty_terminal::index::Line;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::{Duration, Instant};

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
            Session::spawn(1, SIZE, Some("/usr".into()), Some(shell), notify).unwrap(),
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

    #[test]
    fn paths_get_short() {
        assert_eq!(shorten("/Users/x", "/Users/x"), "~");
        assert_eq!(shorten("/Users/x/dev/fredy", "/Users/x"), "~/dev/fredy");
        assert_eq!(shorten("/Users/xy/dev", "/Users/x"), "/Users/xy/dev");
        assert_eq!(shorten("/Users/x/a/b/c/d", "/Users/x"), "…/b/c/d");
        assert_eq!(shorten("/", "/Users/x"), "/");
    }

    #[test]
    fn shells_do_not_count_as_running_programs() {
        assert!(is_shell("-zsh") && is_shell("fish") && !is_shell("ssh"));
    }
}
