//! How much of the limits of Claude Code or Codex is used up.
//!
//! Only the programs themselves are asked. They answer without a model and without using up
//! anything, and keep their login to themselves. For Claude Code that is `/usage`. The report is
//! described in the documentation of the Agent SDK as `SDKUsageReport`, where it is still called
//! experimental. Codex has a server for editors and the like, which is asked for
//! `account/rateLimits/read`.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::*;

use crate::input::quote;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Assistant {
    #[default]
    Claude,
    Codex,
}

impl Assistant {
    pub const ALL: [Assistant; 2] = [Assistant::Claude, Assistant::Codex];

    /// For the menu and for the saved settings.
    pub fn name(self) -> &'static str {
        match self {
            Assistant::Claude => "Claude Code",
            Assistant::Codex => "Codex",
        }
    }

    /// For the status bar, where room is scarce.
    pub fn short_name(self) -> &'static str {
        match self {
            Assistant::Claude => "Claude",
            Assistant::Codex => "Codex",
        }
    }

    pub fn program(self) -> &'static str {
        match self {
            Assistant::Claude => "claude",
            Assistant::Codex => "codex",
        }
    }

    /// The arguments that sign in.
    pub fn login(self) -> &'static str {
        match self {
            Assistant::Claude => "auth login",
            Assistant::Codex => "login",
        }
    }

    /// The arguments that go on with a conversation.
    pub fn resume(self) -> &'static str {
        match self {
            Assistant::Claude => "--resume",
            Assistant::Codex => "resume",
        }
    }

    /// A command for the prompt. The shell finds the program itself, unless the user has chosen one.
    pub fn command(self, chosen: &str, arguments: &str) -> String {
        let program = match chosen.strip_prefix("~/") {
            Some(rest) => format!("~/{}", quote(rest)),
            None if chosen.is_empty() => self.program().into(),
            None => quote(chosen),
        };
        format!("{program} {arguments}")
    }

    /// Whether a program that reports its status by this name is the one.
    pub fn is_called(self, app: &str) -> bool {
        match self {
            Assistant::Claude => app == "claude-code",
            Assistant::Codex => app == "codex",
        }
    }

    pub fn from_name(name: &str) -> Option<Assistant> {
        Self::ALL.into_iter().find(|a| a.name() == name)
    }
}

/// Of one limit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Used {
    /// 0 to 100.
    pub percent: f64,
    /// When it starts over, in seconds since 1970.
    pub resets: Option<f64>,
    /// How much time it is for.
    pub minutes: u32,
}

const HOUR: u32 = 60;
const DAY: u32 = 24 * HOUR;

impl Used {
    /// Such as 5h.
    pub fn label(&self) -> String {
        match self.minutes {
            m if m % DAY == 0 => format!("{}d", m / DAY),
            m if m % HOUR == 0 => format!("{}h", m / HOUR),
            m => format!("{m}m"),
        }
    }

    pub fn name(&self) -> String {
        match self.minutes {
            m if m == 7 * DAY => "Weekly limit".into(),
            m if m % DAY == 0 => format!("{}-day limit", m / DAY),
            m if m % HOUR == 0 => format!("{}-hour limit", m / HOUR),
            m => format!("{m}-minute limit"),
        }
    }
}

/// Usually one for some hours and one for the week.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Limits {
    pub short: Option<Used>,
    pub long: Option<Used>,
}

impl Limits {
    /// Those that are known.
    pub fn each(&self) -> impl DoubleEndedIterator<Item = Used> {
        [self.short, self.long].into_iter().flatten()
    }

    /// The one that is used up, if there is one.
    pub fn used_up(&self) -> Option<Used> {
        let mut full = self.each().filter(|used| used.percent >= 100.0);
        full.next_back()
    }

    /// Without those that have started over since, because nobody knows yet how it went on.
    pub fn at(self, now: f64) -> Limits {
        let valid = |used: &Used| used.resets.is_none_or(|at| at > now);
        Limits {
            short: self.short.filter(valid),
            long: self.long.filter(valid),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Answer {
    #[default]
    NotAsked,
    NotInstalled,
    /// Nothing that can be run at the path the user has chosen.
    NoProgram,
    /// Not signed in, or with something that has no such limits, such as an API key.
    NoPlan,
    /// No connection, for example. What was known before still applies.
    Failed,
    Known(Limits),
}

/// How good the connection to an assistant is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Light {
    Off,
    Good,
    /// There is something left to do.
    Almost,
    Bad,
}

impl Answer {
    /// What is known after the next answer. If that one has failed, the last numbers still count.
    /// Limits that have started over are gone in any case, or somebody would ask for them without
    /// end.
    pub fn followed_by(self, next: Answer, now: f64) -> Answer {
        match (self, next) {
            (Answer::Known(limits), Answer::Failed) | (_, Answer::Known(limits)) => {
                Answer::Known(limits.at(now))
            }
            _ => next,
        }
    }

    /// For the settings.
    pub fn explain(self, assistant: Assistant) -> (Light, String) {
        let name = assistant.name();
        let plan = match assistant {
            Assistant::Claude => "Claude",
            Assistant::Codex => "ChatGPT",
        };
        match self {
            Answer::NotAsked => (Light::Off, format!("Looking for {name}…")),
            Answer::NotInstalled => (
                Light::Bad,
                "Not found on this Mac. Install it or choose where it is.".into(),
            ),
            Answer::NoProgram => (
                Light::Bad,
                "No program at this path. Scripts need chmod +x.".into(),
            ),
            Answer::NoPlan => (
                Light::Almost,
                format!("Found, but not signed in to a {plan} plan"),
            ),
            Answer::Failed => (Light::Almost, format!("{name} does not answer")),
            Answer::Known(_) => (
                Light::Good,
                format!("Connected, signed in to your {plan} plan"),
            ),
        }
    }
}

/// Finds an assistant. An app does not get to see the PATH of the shell, so these are the places
/// where the usual ways of installing it put it. `chosen` is what the user has set, or empty.
pub fn find(assistant: Assistant, chosen: &str, home: &Path) -> Option<PathBuf> {
    let is_program = |path: &PathBuf| {
        let file = std::fs::metadata(path);
        file.is_ok_and(|f| f.is_file() && f.permissions().mode() & 0o111 != 0)
    };
    if !chosen.is_empty() {
        let below_home = chosen.strip_prefix("~/").map(|rest| home.join(rest));
        return Some(below_home.unwrap_or(chosen.into())).filter(is_program);
    }
    let mut places: Vec<PathBuf> = [
        ".local/bin",
        ".claude/local",
        ".npm-global/bin",
        ".bun/bin",
        ".volta/bin",
    ]
    .iter()
    .map(|place| home.join(place))
    .collect();
    places.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    if let Ok(versions) = std::fs::read_dir(home.join(".nvm/versions/node")) {
        places.extend(versions.flatten().map(|v| v.path().join("bin")));
    }
    let mut programs = places
        .into_iter()
        .map(|place| place.join(assistant.program()));
    programs.find(is_program)
}

/// Calls the Claude Code of another machine, as an example for the settings. A shell over there
/// takes the arguments apart once more, and `(q)` protects them from it. With `-t` a conversation
/// can go on in a tab.
const SSH_SCRIPT: &str = r"#!/bin/zsh
[[ -t 0 ]] && tty=-t
exec ssh $tty -o BatchMode=yes me@my-vm \
  '~/.local/bin/claude' ${(q)@}
";

/// The same for either of them.
pub fn ssh_script(assistant: Assistant) -> String {
    SSH_SCRIPT.replace(Assistant::Claude.program(), assistant.program())
}

/// Signs in over there. SSH does not get to see a login in the keychain of another Mac, and Claude
/// Code keeps this one in a file instead. Codex always does, but wants to open a browser.
pub fn ssh_login(assistant: Assistant) -> &'static str {
    match assistant {
        Assistant::Claude => "ssh -t me@my-vm '~/.local/bin/claude auth login'",
        Assistant::Codex => "ssh -t me@my-vm \\\n  '~/.local/bin/codex login --device-auth'",
    }
}

/// After that many seconds nobody is waiting for the answer any more.
const PATIENCE: u32 = 30;

/// Asks for the limits. Takes about half a second. For `chosen` see `find`.
pub fn ask(assistant: Assistant, chosen: &str, home: &Path) -> Answer {
    match (find(assistant, chosen, home), assistant) {
        (Some(program), Assistant::Claude) => ask_claude(&program, PATIENCE),
        (Some(program), Assistant::Codex) => ask_codex(&program),
        (None, _) if chosen.is_empty() => Answer::NotInstalled,
        (None, _) => Answer::NoProgram,
    }
}

pub fn call(program: &Path) -> Command {
    let mut path = OsString::from(program.parent().unwrap_or(Path::new("/")));
    path.push(":/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin");
    let mut command = Command::new(program);
    command
        .env("PATH", path)
        // A folder without settings of its own.
        .current_dir("/var/empty")
        .stderr(Stdio::null());
    command
}

fn ask_claude(program: &Path, patience: u32) -> Answer {
    let mut command = call(program);
    command
        .args(["-p", "/usage"])
        .args(["--output-format", "stream-json", "--verbose"])
        // Nothing of what the user has set up for real sessions is needed here.
        .args(["--no-session-persistence", "--strict-mcp-config"])
        .args(["--settings", r#"{"disableAllHooks":true}"#])
        .env("DISABLE_AUTOUPDATER", "1")
        .stdin(Stdio::null());
    // SAFETY: Only a system call that is allowed between fork and exec. The alarm outlives exec
    // and ends a program that hangs, even if Crust is gone by then.
    unsafe {
        command.pre_exec(move || {
            libc::alarm(patience);
            Ok(())
        });
    }
    let until = Instant::now() + Duration::from_secs(patience.into());
    match output(&mut command, until) {
        Some(out) => read(&out),
        None => Answer::Failed,
    }
}

/// What a program prints, if it ends well and in time. If not, everything it has started is ended
/// as well, because that could hold on to its output.
pub fn output(command: &mut Command, until: Instant) -> Option<Vec<u8>> {
    command.stdout(Stdio::piped()).process_group(0);
    let mut child = command.spawn().ok()?;
    let mut replies = Replies {
        output: child.stdout.take()?,
        read: Vec::new(),
        until,
    };
    let is_all = loop {
        match replies.more() {
            Some(0) => break true,
            Some(_) => {}
            None => break false,
        }
    };
    while is_all && Instant::now() < until {
        match child.try_wait() {
            Ok(None) => std::thread::sleep(Duration::from_millis(1)),
            ended => {
                let is_fine = ended.is_ok_and(|status| status.is_some_and(|s| s.success()));
                return is_fine.then_some(replies.read);
            }
        }
    }
    // SAFETY: Its own group. It still exists, since nobody has waited for it.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    let _ = child.wait();
    None
}

fn ask_codex(program: &Path) -> Answer {
    let mut command = call(program);
    command
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // From npm it comes as two programs, one inside the other. This way both can be ended.
        .process_group(0);
    let Ok(mut child) = command.spawn() else {
        return Answer::Failed;
    };
    let ends = child.stdin.take().zip(child.stdout.take());
    let answer = ends.and_then(|(input, output)| talk_to_codex(input, output));
    end(child);
    answer.unwrap_or(Answer::Failed)
}

/// One JSON object per line, in both directions. The server ends when nobody talks to it any more,
/// so `input` has to stay open until the answer is there.
fn talk_to_codex(mut input: ChildStdin, output: ChildStdout) -> Option<Answer> {
    let mut replies = Replies {
        output,
        read: Vec::new(),
        until: Instant::now() + Duration::from_secs(PATIENCE.into()),
    };
    let version = env!("CARGO_PKG_VERSION");
    let hello = format!(
        r#"{{"id":0,"method":"initialize","params":{{"clientInfo":{{"name":"crust","title":"Crust","version":"{version}"}}}}}}"#
    );
    input.write_all(format!("{hello}\n").as_bytes()).ok()?;
    replies.to(0)?;
    let question =
        "{\"method\":\"initialized\"}\n{\"id\":1,\"method\":\"account/rateLimits/read\"}\n";
    input.write_all(question.as_bytes()).ok()?;
    replies.to(1).map(|reply| read_codex(&reply))
}

/// What a server writes, as long as somebody has the patience.
struct Replies {
    output: ChildStdout,
    read: Vec<u8>,
    until: Instant,
}

impl Replies {
    /// The reply to a request. It may talk about other things in between.
    fn to(&mut self, request: i32) -> Option<Retained<AnyObject>> {
        loop {
            while let Some(end) = self.read.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.read.drain(..=end).collect();
                let message = parse(&line);
                let is_reply = |m: &Retained<AnyObject>| {
                    number(m, "id") == Some(request.into()) && member(m, "method").is_none()
                };
                if let Some(message) = message.filter(is_reply) {
                    return Some(message);
                }
            }
            self.more().filter(|n| *n > 0)?;
        }
    }

    /// Waits for the next piece and tells how long it is. At the end that is 0.
    fn more(&mut self) -> Option<usize> {
        loop {
            let left = self.until.saturating_duration_since(Instant::now());
            let mut file = libc::pollfd {
                fd: self.output.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: One file that is open for as long as `self`.
            match unsafe { libc::poll(&mut file, 1, left.as_millis() as i32) } {
                1.. => break,
                0 => return None,
                // Some other program has ended, for example, and a signal says so.
                _ if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
                _ => return None,
            }
        }
        let mut piece = [0; 4096];
        let n = self.output.read(&mut piece).ok()?;
        self.read.extend_from_slice(&piece[..n]);
        Some(n)
    }
}

/// Waits for a program that has nothing left to do, but not for long.
pub fn end(mut child: Child) {
    for _ in 0..40 {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // SAFETY: Its own group, see `ask_codex`. It still exists, since nobody has waited for it.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    let _ = child.wait();
}

/// Reads what Codex says about the limits.
fn read_codex(reply: &AnyObject) -> Answer {
    if let Some(error) = member(reply, "error") {
        let message = member(&error, "message").and_then(|m| m.downcast::<NSString>().ok());
        let signed_out = message.is_some_and(|m| m.to_string().contains("authentication required"));
        return if signed_out {
            Answer::NoPlan
        } else {
            Answer::Failed
        };
    }
    let all = member(reply, "result").and_then(|r| member(&r, "rateLimits"));
    let Some(all) = all else {
        return Answer::Failed;
    };
    let mut limits = Limits::default();
    for name in ["primary", "secondary"] {
        let Some(limit) = member(&all, name) else {
            continue;
        };
        let minutes = number(&limit, "windowDurationMins").filter(|m| *m >= 1.0);
        let Some((percent, minutes)) = number(&limit, "usedPercent").zip(minutes) else {
            continue;
        };
        let used = Some(Used {
            percent: percent.clamp(0.0, 100.0),
            resets: number(&limit, "resetsAt"),
            minutes: minutes as u32,
        });
        // Not every plan has both, and then the only one is not always the short one.
        if minutes <= DAY.into() {
            limits.short = used;
        } else {
            limits.long = used;
        }
    }
    if limits == Limits::default() {
        return Answer::Failed;
    }
    Answer::Known(limits)
}

/// Reads the answer of Claude Code, which is one JSON object per line.
fn read(out: &[u8]) -> Answer {
    let messages = out.split(|b| *b == b'\n').filter_map(parse);
    let mut answers = messages.filter(|m| {
        let kind = member(m, "type").and_then(|t| t.downcast::<NSString>().ok());
        kind.is_some_and(|k| k.to_string() == "assistant")
    });
    let Some(message) = answers.next() else {
        return Answer::Failed;
    };
    let Some(report) = member(&message, "usage_report") else {
        return Answer::NoPlan;
    };
    let rows = member(&report, "rate_limits")
        .and_then(|limits| member(&limits, "limits"))
        .and_then(|rows| rows.downcast::<NSArray>().ok());
    let Some(rows) = rows else {
        return Answer::Failed;
    };
    let mut limits = Limits::default();
    for row in rows.iter() {
        let text = |name| {
            let value = member(&row, name)?.downcast::<NSString>().ok()?;
            Some(value.to_string())
        };
        let Some(percent) = number(&row, "percent") else {
            continue;
        };
        let used = |minutes| {
            Some(Used {
                percent: percent.clamp(0.0, 100.0),
                resets: text("resets_at").and_then(|t| seconds(&t)),
                minutes,
            })
        };
        // Others are for a single model.
        match text("kind").as_deref() {
            Some("session") => limits.short = used(5 * HOUR),
            Some("weekly_all") => limits.long = used(7 * DAY),
            _ => {}
        }
    }
    Answer::Known(limits)
}

pub fn parse(line: &[u8]) -> Option<Retained<AnyObject>> {
    if line.is_empty() {
        return None;
    }
    let data = NSData::with_bytes(line);
    let options = NSJSONReadingOptions::empty();
    NSJSONSerialization::JSONObjectWithData_options_error(&data, options).ok()
}

/// A member of a JSON object, unless it is null.
pub fn member(object: &AnyObject, name: &str) -> Option<Retained<AnyObject>> {
    let object = object.downcast_ref::<NSDictionary>()?;
    let value = object.objectForKey(&NSString::from_str(name))?;
    value.downcast_ref::<NSNull>().is_none().then_some(value)
}

pub fn text(object: &AnyObject, name: &str) -> Option<String> {
    let text = member(object, name)?.downcast::<NSString>().ok()?;
    Some(text.to_string())
}

pub fn number(object: &AnyObject, name: &str) -> Option<f64> {
    let number = member(object, name)?.downcast::<NSNumber>().ok()?;
    Some(number.doubleValue())
}

/// Seconds since 1970 for a time such as `2026-12-28T10:02:55.875946+00:00`.
fn seconds(time: &str) -> Option<f64> {
    let (date, clock) = time.split_once('T')?;
    let mut date = date.splitn(3, '-').map(|n| n.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let (clock, zone) = match clock.find(['Z', '+', '-']) {
        Some(at) => clock.split_at(at),
        None => (clock, "Z"),
    };
    let sum = |clock: &str| {
        let mut parts = clock.splitn(3, ':').map(|n| n.parse::<f64>().ok());
        let mut next = || parts.next().unwrap_or(Some(0.0));
        Some(next()? * 3600.0 + next()? * 60.0 + next()?)
    };
    let offset = match zone.split_at_checked(1)? {
        ("+", rest) => sum(rest)?,
        ("-", rest) => -sum(rest)?,
        _ => 0.0,
    };
    // Days since 1970 with years that begin in March, so that the leap day is the last one.
    let year = if month <= 2 { year - 1 } else { year };
    let month = (month + 9) % 12;
    let days = 365 * year + year / 4 - year / 100 + year / 400 + (153 * month + 2) / 5 + day;
    Some((days - 719_469) as f64 * 86_400.0 + sum(clock)? - offset)
}

/// Decides when it is time to ask.
#[derive(Default)]
pub struct Watch {
    asking: bool,
    asked: Option<Instant>,
    stale: bool,
}

/// Between two questions, if the assistant has just been at work, and if not.
const PAUSE: Duration = Duration::from_secs(30);
const REFRESH: Duration = Duration::from_secs(300);

impl Watch {
    /// The numbers have probably changed.
    pub fn touch(&mut self) {
        self.stale = true;
    }

    /// Returns true if it is time. Then somebody has to call `answered` later.
    pub fn is_due(&mut self, now: Instant) -> bool {
        let due = if self.stale { PAUSE } else { REFRESH };
        if self.asking || self.asked.is_some_and(|asked| now - asked < due) {
            return false;
        }
        *self = Watch {
            asking: true,
            asked: Some(now),
            stale: false,
        };
        true
    }

    pub fn answered(&mut self) {
        self.asking = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = r#"{"type":"system","subtype":"init"}
{"type":"assistant","message":{"content":[]},"usage_report":{"session":{},"rate_limits":{"limits":[
{"kind":"session","group":"session","percent":42,"resets_at":"2026-12-28T10:02:55.875946+00:00","scope":null},
{"kind":"weekly_all","group":"weekly","percent":71.5,"resets_at":null,"scope":null},
{"kind":"weekly_scoped","group":"weekly","percent":99,"resets_at":null,"scope":{"model":{"display_name":"X"}}}
],"extra_usage":null}}}
{"type":"result","subtype":"success"}"#;

    fn report() -> String {
        REPORT
            .replace(":[\n", ":[")
            .replace(",\n", ",")
            .replace("\n]", "]")
    }

    #[test]
    fn reads_what_claude_code_reports() {
        let known = Limits {
            short: Some(Used {
                percent: 42.0,
                resets: Some(1_798_452_175.875946),
                minutes: 300,
            }),
            long: Some(Used {
                percent: 71.5,
                resets: None,
                minutes: 10_080,
            }),
        };
        assert_eq!(read(report().as_bytes()), Answer::Known(known));
        let over = known.at(1_798_452_176.0);
        assert_eq!((over.short, over.long), (None, known.long));
        assert_eq!(known.at(1_798_452_175.0), known);
    }

    #[test]
    fn says_why_there_is_nothing_to_show() {
        let answer = |line: &str| read(line.as_bytes());
        assert_eq!(answer(r#"{"type":"assistant"}"#), Answer::NoPlan);
        let offline = r#"{"type":"assistant","usage_report":{"rate_limits":null}}"#;
        assert_eq!(answer(offline), Answer::Failed);
        for nonsense in ["", "error", "[1]", "{\"type\":3}", "{\"type\":\"result\"}"] {
            assert_eq!(answer(nonsense), Answer::Failed, "{nonsense}");
        }
    }

    #[test]
    fn times_are_read_in_every_notation() {
        assert_eq!(seconds("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(seconds("2024-02-29T12:00:00Z"), Some(1_709_208_000.0));
        assert_eq!(seconds("2024-03-01T01:00:00+01:00"), Some(1_709_251_200.0));
        assert_eq!(seconds("2024-02-29T19:00:00-05:00"), Some(1_709_251_200.0));
        assert_eq!(seconds("2000-12-31T23:59:59.5Z"), Some(978_307_199.5));
        for wrong in ["", "tomorrow", "2024-02-29", "2024-xx-01T00:00:00Z"] {
            assert_eq!(seconds(wrong), None, "{wrong}");
        }
    }

    fn write_program(path: &Path, script: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, script).unwrap();
        std::fs::set_permissions(path, PermissionsExt::from_mode(0o755)).unwrap();
    }

    /// Answers only if every argument arrives in one piece.
    fn claude() -> String {
        format!(
            r#"#!/bin/sh
[ "$1 $2" = '-p /usage' ] && [ $# = 9 ] && [ "$9" = '{{"disableAllHooks":true}}' ] || exit 1
cat <<'END'
{}
END
"#,
            report()
        )
    }

    #[test]
    fn asks_the_installed_program() {
        let home = std::env::temp_dir().join(format!("crust-limits-{}", std::process::id()));
        let ask = |chosen: &str, home: &Path| ask(Assistant::Claude, chosen, home);
        assert_eq!(ask("~/claude", &home), Answer::NoProgram);
        let program = home.join(".local/bin/claude");
        write_program(&program, &claude());
        assert_eq!(find(Assistant::Claude, "", &home), Some(program.clone()));
        assert_eq!(find(Assistant::Codex, "", &home), None);
        for chosen in ["", "~/.local/bin/claude", program.to_str().unwrap()] {
            assert!(matches!(ask(chosen, &home), Answer::Known(_)), "{chosen}");
        }
        for wrong in ["~/.local/bin", "~/elsewhere", "claude"] {
            assert_eq!(ask(wrong, &home), Answer::NoProgram, "{wrong}");
        }
        std::fs::set_permissions(&program, PermissionsExt::from_mode(0o644)).unwrap();
        assert_eq!(ask("~/.local/bin/claude", &home), Answer::NoProgram);
        write_program(&program, "#!/bin/sh\nexit 1\n");
        assert_eq!(ask("", &home), Answer::Failed);
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn the_example_reaches_another_machine() {
        let home = std::env::temp_dir().join(format!("crust-ssh-{}", std::process::id()));
        write_program(&home.join("vm/.local/bin/claude"), &claude());
        // Like the real one it joins the arguments and leaves them to a shell over there.
        let ssh = format!(
            "#!/bin/sh\n[ \"$1 $2 $3\" = '-o BatchMode=yes me@my-vm' ] || exit 1\nshift 3\nHOME='{}' exec sh -c \"$*\"\n",
            home.join("vm").display()
        );
        // Found first, because it is next to the script.
        write_program(&home.join("ssh"), &ssh);
        write_program(&home.join("claude-vm.sh"), SSH_SCRIPT);
        let answer = ask(Assistant::Claude, "~/claude-vm.sh", &home);
        assert!(matches!(answer, Answer::Known(_)));
        std::fs::remove_dir_all(&home).unwrap();
        for example in [SSH_SCRIPT, ssh_login(Assistant::Claude)] {
            assert!(include_str!("../README.md").contains(example), "{example}");
        }
        assert!(ssh_script(Assistant::Codex).contains("'~/.local/bin/codex' ${(q)@}"));
    }

    /// Insists on the order of the messages, like the real one, and stays until nobody is left.
    fn codex(reply: &str) -> String {
        format!(
            r#"#!/bin/sh
[ "$*" = app-server ] || exit 1
read -r hello
case $hello in *'"id":0,"method":"initialize","params":{{"clientInfo":{{"name":"crust"'*) ;; *) exit 1 ;; esac
echo '{{"method":"remoteControl/status/changed","params":{{}}}}'
echo '{{"id":0,"result":{{"userAgent":"x"}}}}'
read -r initialized
[ "$initialized" = '{{"method":"initialized"}}' ] || exit 1
read -r question
[ "$question" = '{{"id":1,"method":"account/rateLimits/read"}}' ] || exit 1
echo '{reply}'
cat
"#
        )
    }

    #[test]
    fn asks_codex() {
        let home = std::env::temp_dir().join(format!("crust-codex-{}", std::process::id()));
        let program = home.join(".local/bin/codex");
        let ask = |reply: &str| {
            write_program(&program, &codex(reply));
            ask(Assistant::Codex, "", &home)
        };
        let known = r#"{"id":1,"result":{"rateLimits":{"limitId":"codex","primary":{"usedPercent":12,"windowDurationMins":300,"resetsAt":1798452175},"secondary":{"usedPercent":80,"windowDurationMins":10080,"resetsAt":null},"planType":"plus"},"rateLimitsByLimitId":null}}"#;
        let started = Instant::now();
        let Answer::Known(limits) = ask(known) else {
            panic!("nothing known");
        };
        assert!(started.elapsed() < Duration::from_secs(2), "ends by itself");
        let (short, long) = (limits.short.unwrap(), limits.long.unwrap());
        assert_eq!((short.percent, short.resets), (12.0, Some(1_798_452_175.0)));
        assert_eq!((long.percent, long.resets), (80.0, None));
        assert_eq!([short.label(), long.label()], ["5h", "7d"]);

        let only_long = r#"{"id":1,"result":{"rateLimits":{"primary":{"usedPercent":3,"windowDurationMins":43200},"secondary":null}}}"#;
        let Answer::Known(limits) = ask(only_long) else {
            panic!("nothing known");
        };
        assert_eq!((limits.short, limits.each().count()), (None, 1));
        assert_eq!(limits.long.unwrap().name(), "30-day limit");

        let error =
            |text: &str| format!(r#"{{"id":1,"error":{{"code":-32600,"message":"{text}"}}}}"#);
        let key = error("chatgpt authentication required to read rate limits");
        assert_eq!(ask(&key), Answer::NoPlan);
        assert_eq!(ask(&error("offline")), Answer::Failed);
        assert_eq!(
            ask(r#"{"id":1,"result":{"rateLimits":{}}}"#),
            Answer::Failed
        );
        write_program(&program, "#!/bin/sh\necho nonsense\n");
        assert_eq!(super::ask(Assistant::Codex, "", &home), Answer::Failed);
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn asks_rarely() {
        let start = Instant::now();
        let after = |s| start + Duration::from_secs(s);
        let mut watch = Watch::default();
        assert!(watch.is_due(start));
        assert!(!watch.is_due(after(1000)), "still waiting for the answer");
        watch.answered();
        assert!(!watch.is_due(after(299)));
        watch.touch();
        assert!(!watch.is_due(after(29)));
        assert!(watch.is_due(after(30)));
        watch.answered();
        assert!(!watch.is_due(after(329)));
        assert!(watch.is_due(after(330)));
    }

    #[test]
    fn nobody_waits_for_what_a_script_has_started() {
        let home = std::env::temp_dir().join(format!("crust-wrapper-{}", std::process::id()));
        let program = home.join("claude");
        write_program(&program, "#!/bin/sh\nsleep 20\necho done\n");
        let started = Instant::now();
        assert_eq!(ask_claude(&program, 1), Answer::Failed);
        assert!(started.elapsed() < Duration::from_secs(10));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_failed_answer_keeps_what_still_counts() {
        let used = |resets| {
            Some(Used {
                percent: 10.0,
                resets: Some(resets),
                minutes: 300,
            })
        };
        let known = |short, long| Answer::Known(Limits { short, long });
        let before = known(used(100.0), used(900.0));
        assert_eq!(before.followed_by(Answer::Failed, 50.0), before);
        // Otherwise the one that is over would be asked for again right away.
        let after = before.followed_by(Answer::Failed, 200.0);
        assert_eq!(after, known(None, used(900.0)));
        assert_eq!(after.followed_by(before, 200.0), after);
        assert_eq!(after.followed_by(Answer::NoPlan, 200.0), Answer::NoPlan);
        assert_eq!(
            Answer::NotAsked.followed_by(Answer::Failed, 200.0),
            Answer::Failed
        );
    }
}
