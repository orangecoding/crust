//! How much of the limits of Claude Code is used up.
//!
//! Only Claude Code itself is asked. It answers `/usage` without a model and without using up
//! anything, and keeps its login to itself. The report is described in the documentation of the
//! Agent SDK as `SDKUsageReport`, where it is still called experimental.

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::*;

/// Of one limit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Used {
    /// 0 to 100.
    pub percent: f64,
    /// When it starts over, in seconds since 1970.
    pub resets: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Limits {
    pub five_hours: Option<Used>,
    pub week: Option<Used>,
}

impl Limits {
    /// Those that are known, with a short and a long name.
    pub fn each(&self) -> impl Iterator<Item = (&'static str, &'static str, Used)> {
        let both = [
            ("5h", "5-hour limit", self.five_hours),
            ("7d", "Weekly limit", self.week),
        ];
        both.into_iter()
            .filter_map(|(short, long, used)| Some((short, long, used?)))
    }

    /// Without those that have started over since, because nobody knows yet how it went on.
    pub fn at(self, now: f64) -> Limits {
        let valid = |used: &Used| used.resets.is_none_or(|at| at > now);
        Limits {
            five_hours: self.five_hours.filter(valid),
            week: self.week.filter(valid),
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

impl Answer {
    /// For the settings.
    pub fn explain(self) -> &'static str {
        match self {
            Answer::NotInstalled => "Claude Code was not found.",
            Answer::NoProgram => "No program at this path. Scripts need chmod +x.",
            Answer::NoPlan => "Claude Code is not signed in to a Claude plan.",
            Answer::Failed => "Claude Code did not tell the limits.",
            Answer::NotAsked | Answer::Known(_) => "5 hours and 7 days, asked from Claude Code.",
        }
    }
}

/// Finds Claude Code. An app does not get to see the PATH of the shell, so these are the places
/// where the usual ways of installing it put it. `chosen` is what the user has set, or empty.
fn find(chosen: &str, home: &Path) -> Option<PathBuf> {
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
    let mut programs = places.into_iter().map(|place| place.join("claude"));
    programs.find(is_program)
}

/// Calls the Claude Code of another machine, as an example for the settings. A shell over there
/// takes the arguments apart once more, and `(q)` protects them from it.
pub const SSH_SCRIPT: &str = r"#!/bin/zsh
exec ssh -o BatchMode=yes me@my-vm \
  '~/.local/bin/claude' ${(q)@}
";

/// Signs in over there. SSH does not get to see a login in the keychain of another Mac, and Claude
/// Code keeps this one in a file instead.
pub const SSH_LOGIN: &str = "ssh -t me@my-vm '~/.local/bin/claude auth login'";

/// After that many seconds nobody is waiting for the answer any more.
const PATIENCE: u32 = 30;

/// Asks for the limits. Takes about half a second. For `chosen` see `find`.
pub fn ask(chosen: &str, home: &Path) -> Answer {
    match find(chosen, home) {
        Some(program) => ask_program(&program),
        None if chosen.is_empty() => Answer::NotInstalled,
        None => Answer::NoProgram,
    }
}

fn ask_program(program: &Path) -> Answer {
    let mut path = OsString::from(program.parent().unwrap_or(Path::new("/")));
    path.push(":/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin");
    let mut command = Command::new(program);
    command
        .args(["-p", "/usage"])
        .args(["--output-format", "stream-json", "--verbose"])
        // Nothing of what the user has set up for real sessions is needed here.
        .args(["--no-session-persistence", "--strict-mcp-config"])
        .args(["--settings", r#"{"disableAllHooks":true}"#])
        .env("PATH", path)
        .env("DISABLE_AUTOUPDATER", "1")
        // A folder without settings of its own.
        .current_dir("/var/empty")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: Only a system call that is allowed between fork and exec. The alarm outlives exec
    // and ends a program that hangs.
    unsafe {
        command.pre_exec(|| {
            libc::alarm(PATIENCE);
            Ok(())
        });
    }
    match command.output() {
        Ok(out) if out.status.success() => read(&out.stdout),
        _ => Answer::Failed,
    }
}

/// Reads the answer, which is one JSON object per line.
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
        let percent = member(&row, "percent").and_then(|p| p.downcast::<NSNumber>().ok());
        let Some(percent) = percent.map(|p| p.doubleValue()) else {
            continue;
        };
        let used = Some(Used {
            percent: percent.clamp(0.0, 100.0),
            resets: text("resets_at").and_then(|t| seconds(&t)),
        });
        // Others are for a single model.
        match text("kind").as_deref() {
            Some("session") => limits.five_hours = used,
            Some("weekly_all") => limits.week = used,
            _ => {}
        }
    }
    Answer::Known(limits)
}

fn parse(line: &[u8]) -> Option<Retained<AnyObject>> {
    if line.is_empty() {
        return None;
    }
    let data = NSData::with_bytes(line);
    let options = NSJSONReadingOptions::empty();
    NSJSONSerialization::JSONObjectWithData_options_error(&data, options).ok()
}

/// A member of a JSON object, unless it is null.
fn member(object: &AnyObject, name: &str) -> Option<Retained<AnyObject>> {
    let object = object.downcast_ref::<NSDictionary>()?;
    let value = object.objectForKey(&NSString::from_str(name))?;
    value.downcast_ref::<NSNull>().is_none().then_some(value)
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

/// Between two questions, if Claude Code has just been at work, and if not.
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
            five_hours: Some(Used {
                percent: 42.0,
                resets: Some(1_798_452_175.875946),
            }),
            week: Some(Used {
                percent: 71.5,
                resets: None,
            }),
        };
        assert_eq!(read(report().as_bytes()), Answer::Known(known));
        let over = known.at(1_798_452_176.0);
        assert_eq!((over.five_hours, over.week), (None, known.week));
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
        assert_eq!(ask("~/claude", &home), Answer::NoProgram);
        let program = home.join(".local/bin/claude");
        write_program(&program, &claude());
        assert_eq!(find("", &home), Some(program.clone()));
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
        assert!(matches!(ask("~/claude-vm.sh", &home), Answer::Known(_)));
        std::fs::remove_dir_all(&home).unwrap();
        for example in [SSH_SCRIPT, SSH_LOGIN] {
            assert!(include_str!("../README.md").contains(example), "{example}");
        }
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
}
