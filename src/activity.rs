//! What goes on in a tab, and when that is a reason to call the user.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::signals::{Kind, State, Status};

/// Commands that took less time are no news. Nobody has gone away in the meantime.
const LONG: Duration = Duration::from_secs(10);

/// Between two commands of one line the shell is in front for a moment.
pub const PAUSE: Duration = Duration::from_millis(400);

/// Parts of a program that are kept apart. The status protocol asks for 64 at least.
const PARTS: usize = 256;

/// One tab may not call more often than this.
const REST: Duration = Duration::from_secs(3);

#[derive(Debug)]
struct Command {
    name: String,
    since: Instant,
    /// Since when the shell is back.
    over: Option<Instant>,
    /// It has already said itself that it is done.
    has_told: bool,
}

#[derive(Debug, PartialEq)]
pub enum Change {
    None,
    /// Ask again after a pause.
    Unsure,
    /// The command is over. With the message, if it is worth one.
    Over(Option<Call>),
}

/// Something the user should know.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub title: String,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct Activity {
    command: Option<Command>,
    states: HashMap<String, State>,
    last_call: Option<Instant>,
    /// Something has happened that the user has not looked at yet.
    pub unseen: bool,
}

impl Activity {
    /// Takes note of the program in front, `None` for the shell itself.
    pub fn watch(&mut self, running: Option<String>, now: Instant) -> Change {
        match (&mut self.command, running) {
            (None, None) => Change::None,
            (None, Some(name)) => {
                self.command = Some(Command {
                    name,
                    since: now,
                    over: None,
                    has_told: false,
                });
                Change::None
            }
            (Some(command), Some(name)) => {
                command.name = name;
                command.over = None;
                Change::None
            }
            (Some(command), None) => {
                let over = *command.over.get_or_insert(now);
                if now - over < PAUSE {
                    return Change::Unsure;
                }
                let took = over - command.since;
                let call = (took >= LONG && !command.has_told).then(|| Call {
                    title: command.name.clone(),
                    text: format!("Finished after {}", duration(took)),
                });
                self.command = None;
                // Whatever waited for the user is gone.
                self.states.clear();
                Change::Over(call)
            }
        }
    }

    /// Takes note of what a program says about itself. Returns what the user should know about it.
    pub fn report(&mut self, status: Status) -> Option<Call> {
        let Status {
            state,
            id,
            kind,
            app,
            text,
        } = status;
        if state == State::Clear {
            let below = format!("{id}/");
            self.states
                .retain(|k, _| !id.is_empty() && *k != id && !k.starts_with(&below));
            return None;
        }
        if self.states.len() >= PARTS && !self.states.contains_key(&id) {
            self.states.clear();
        }
        // Programs may repeat themselves, for example with every bit of progress.
        let before = self.states.insert(id, state);
        let ended = matches!(state, State::Done | State::Error);
        if ended && let Some(command) = &mut self.command {
            command.has_told = true;
        }
        if before == Some(state) {
            return None;
        }
        let with = |what: &str| match &text {
            Some(text) => format!("{what}: {text}"),
            None => what.into(),
        };
        let text = match (state, kind) {
            (State::Blocked, Some(Kind::Permission)) => with("Needs your permission"),
            (State::Blocked, Some(Kind::Question)) => with("Has a question"),
            (State::Blocked, Some(Kind::Login)) => with("Needs you to log in"),
            (State::Blocked, None) => with("Waits for you"),
            (State::Done, _) => with("Finished"),
            (State::Error, _) => with("Stopped with an error"),
            (State::Idle | State::Working | State::Clear, _) => return None,
        };
        let title = app.map(|a| spoken(&a));
        let title = title.or_else(|| self.command.as_ref().map(|c| c.name.clone()));
        Some(Call {
            title: title.unwrap_or_else(|| "Crust".into()),
            text,
        })
    }

    /// Whether it is fine to disturb the user once more.
    pub fn may_call(&mut self, now: Instant) -> bool {
        let fine = self.last_call.is_none_or(|last| now - last >= REST);
        if fine {
            self.last_call = Some(now);
        }
        fine
    }
}

/// `claude-code` is how the program calls itself, "Claude Code" is what people call it.
fn spoken(app: &str) -> String {
    let word = |w: &str| {
        let mut letters = w.chars();
        let first = letters.next().map(|c| c.to_ascii_uppercase());
        first.into_iter().chain(letters).collect::<String>()
    };
    let words = app.split(['-', '_']).filter(|w| !w.is_empty());
    words.map(word).collect::<Vec<_>>().join(" ")
}

fn duration(d: Duration) -> String {
    let s = d.as_secs();
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, s) => format!("{s} s"),
        (0, m, 0) => format!("{m} min"),
        (0, m, s) => format!("{m} min {s} s"),
        (h, m, _) => format!("{h} h {m} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(state: State, id: &str) -> Status {
        Status {
            state,
            id: id.into(),
            kind: None,
            app: Some("claude-code".into()),
            text: None,
        }
    }

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    #[test]
    fn long_commands_are_news() {
        let (mut a, start) = (Activity::default(), Instant::now());
        assert_eq!(a.watch(None, start), Change::None);
        assert_eq!(a.watch(Some("cargo".into()), start), Change::None);
        assert_eq!(a.watch(None, start + secs(192.0)), Change::Unsure);
        let Change::Over(Some(call)) = a.watch(None, start + secs(192.5)) else {
            panic!("no call");
        };
        assert_eq!(call.title, "cargo");
        assert_eq!(call.text, "Finished after 3 min 12 s");
        assert_eq!(a.watch(None, start + secs(193.0)), Change::None);
    }

    #[test]
    fn short_commands_are_not() {
        let (mut a, start) = (Activity::default(), Instant::now());
        a.watch(Some("ls".into()), start);
        a.watch(None, start + secs(9.9));
        assert_eq!(a.watch(None, start + secs(20.0)), Change::Over(None));
    }

    #[test]
    fn several_commands_in_a_row_count_as_one() {
        let (mut a, start) = (Activity::default(), Instant::now());
        a.watch(Some("make".into()), start);
        assert_eq!(a.watch(None, start + secs(8.0)), Change::Unsure);
        assert_eq!(
            a.watch(Some("test".into()), start + secs(8.1)),
            Change::None
        );
        a.watch(None, start + secs(16.0));
        let Change::Over(Some(call)) = a.watch(None, start + secs(17.0)) else {
            panic!("no call");
        };
        assert_eq!((&*call.title, &*call.text), ("test", "Finished after 16 s"));
    }

    #[test]
    fn programs_call_when_they_change_their_state() {
        let mut a = Activity::default();
        assert_eq!(a.report(status(State::Idle, "")), None);
        assert_eq!(a.report(status(State::Working, "")), None);
        let blocked = Status {
            kind: Some(Kind::Permission),
            text: Some("approve Bash: ls".into()),
            ..status(State::Blocked, "")
        };
        let call = a.report(blocked.clone()).unwrap();
        assert_eq!(call.title, "Claude Code");
        assert_eq!(call.text, "Needs your permission: approve Bash: ls");
        assert_eq!(a.report(blocked.clone()), None, "says the same again");
        assert_eq!(a.report(status(State::Working, "")), None);
        assert!(a.report(blocked).is_some());
        assert_eq!(a.report(status(State::Done, "")).unwrap().text, "Finished");
        assert!(a.report(status(State::Error, "build")).is_some());
        a.report(status(State::Clear, "build"));
        assert_eq!(a.states.len(), 1);
        a.report(status(State::Clear, ""));
        assert!(a.states.is_empty());
    }

    #[test]
    fn nothing_is_told_twice() {
        let (mut a, start) = (Activity::default(), Instant::now());
        a.watch(Some("claude".into()), start);
        assert!(a.report(status(State::Done, "")).is_some());
        a.watch(None, start + secs(60.0));
        assert_eq!(a.watch(None, start + secs(61.0)), Change::Over(None));
    }

    #[test]
    fn calls_keep_a_distance() {
        let (mut a, start) = (Activity::default(), Instant::now());
        assert!(a.may_call(start));
        assert!(!a.may_call(start + secs(1.0)));
        assert!(a.may_call(start + secs(3.5)));
    }

    #[test]
    fn durations_are_easy_to_read() {
        let d = |s| duration(Duration::from_secs(s));
        assert_eq!([d(12), d(60), d(3725)], ["12 s", "1 min", "1 h 2 min"]);
        assert_eq!(spoken("claude-code"), "Claude Code");
    }
}
