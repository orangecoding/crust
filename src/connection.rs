//! Connections that can break: to a server with ssh, and to a pod with kubectl. When that happens,
//! the command goes back to the prompt, and Return is enough to connect again.
//!
//! A conversation with Claude Code counts as one that never breaks. It only has to come back after a
//! restart.

use std::time::{Duration, Instant};

use crate::input::words;
use crate::{conversation, kube, ssh};

#[derive(Debug, PartialEq, Eq)]
pub enum Ending {
    /// The user wanted that, or nobody knows.
    Normal,
    /// Nobody wanted that: the network is gone, or the server is.
    Lost,
    /// It did not even begin.
    Refused,
}

impl Ending {
    /// Finds out from the last lines on the screen how a command has ended.
    fn of(command: &str, screen: &str) -> Ending {
        let program = words(command).into_iter().next().unwrap_or_default();
        // It can also be a setting, and the path in there may end with anything.
        let is_setting = program.split('/').next().is_some_and(|s| s.contains('='));
        if !is_setting && program.rsplit('/').next() == Some("ssh") {
            ssh::ending(screen)
        } else if conversation::is_one(command) {
            Ending::Normal
        } else {
            kube::ending(screen)
        }
    }
}

/// The part of the screen below the line that the user has entered. Above it are messages from
/// earlier. If the line is gone, so are they.
fn below<'a>(screen: &'a str, entered: &str) -> &'a str {
    // The shell may have shortened its prompt since.
    let end = entered.char_indices().rev().nth(23).map_or(0, |(i, _)| i);
    let end = &entered[end..];
    let mut rest = screen;
    let mut start = 0;
    while let Some(length) = rest.find('\n') {
        if !end.trim().is_empty() && rest[..length].trim_end().ends_with(end) {
            start = screen.len() - rest.len() + length + 1;
        }
        rest = &rest[length + 1..];
    }
    &screen[start..]
}

/// An attempt can fail so fast that nobody sees it running.
const AT_LEAST: Duration = Duration::from_millis(300);

/// A command for the prompt of a tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub command: String,
    /// Otherwise it waits there for Return.
    pub run: bool,
}

/// The connection of a tab, while it exists and after it broke.
#[derive(Debug, Default)]
pub struct Connection {
    current: Option<String>,
    /// The one that was lost last.
    lost: Option<String>,
    /// The lost one is at the prompt, or will be soon.
    offered: bool,
    /// When the user accepted the offer. Until it is seen running, nobody knows how that went.
    accepted: Option<Instant>,
    prepared: Option<Prepared>,
    /// The line at the prompt when the user pressed Return last.
    entered: String,
}

impl Connection {
    /// It is there, with this command.
    pub fn is_open(&mut self, command: String) {
        self.current = Some(command);
        self.offered = false;
        self.accepted = None;
    }

    /// Whether an accepted offer should have led to something by now.
    pub fn is_overdue(&self, now: Instant) -> bool {
        self.accepted.is_some_and(|at| now - at >= AT_LEAST)
    }

    /// Nothing is running any more. `screen` is only asked for if that was one.
    pub fn is_over(&mut self, screen: impl FnOnce() -> String) {
        let accepted = self.accepted.take().and(self.lost.clone());
        let Some(command) = self.current.take().or(accepted) else {
            return;
        };
        let again = match Ending::of(&command, below(&screen(), &self.entered)) {
            Ending::Normal => false,
            Ending::Lost => true,
            // A name with a typing error does not need to be offered.
            Ending::Refused => self.lost.as_ref() == Some(&command),
        };
        self.lost = None;
        if again {
            self.offer(command);
        }
    }

    /// Puts the command at the prompt, where Return is enough to connect.
    pub fn offer(&mut self, command: String) {
        self.lost = Some(command.clone());
        self.offered = true;
        self.prepared = Some(Prepared {
            command,
            run: false,
        });
    }

    /// Puts something else at the prompt, as soon as the shell is ready.
    pub fn prepare(&mut self, command: String) {
        self.prepared = Some(Prepared {
            command,
            run: false,
        });
    }

    /// Connects as soon as the shell is ready.
    pub fn open(&mut self, command: String) {
        self.prepared = Some(Prepared { command, run: true });
    }

    pub fn is_waiting(&self) -> bool {
        self.prepared.is_some()
    }

    /// Only once, for whoever types it.
    pub fn take_prepared(&mut self) -> Option<Prepared> {
        self.prepared.take()
    }

    /// The user was faster. Two at the same keyboard would only make a mess.
    pub fn user_types(&mut self) {
        self.prepared = None;
    }

    /// The user has pressed Return, so the offer is accepted or gone. That depends on what is at the
    /// prompt, the last line of `screen`. It may end with a right prompt, so what stands `before` the
    /// cursor counts as well.
    pub fn user_entered(&mut self, screen: impl FnOnce() -> String, before: &str, now: Instant) {
        // What is typed in there is for the other side.
        if self.current.is_some() {
            return;
        }
        let screen = screen();
        let line = screen.trim_end().lines().last().unwrap_or_default();
        if std::mem::take(&mut self.offered)
            && let Some(command) = &self.lost
            && (line.ends_with(command.as_str()) || before.ends_with(command.as_str()))
        {
            self.accepted = Some(now);
        }
        self.entered = line.into();
    }

    /// What it takes to be connected again after a restart.
    pub fn command(&self) -> Option<&String> {
        let offered = self.lost.as_ref().filter(|_| self.offered);
        self.current.as_ref().or(offered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOST: &str = "Timeout, server web1 not responding.\n> ";
    const REFUSED: &str = "ssh: connect to host web1 port 22: No route to host\n> ";

    #[test]
    fn a_conversation_that_is_over_is_not_offered() {
        let mut c = Connection::default();
        let command = "claude --resume 85c9b8e3-5fa5-40e3-9c3d-65e7256fdc5a";
        c.is_open(command.into());
        assert_eq!(c.command().map(String::as_str), Some(command));
        // It may have talked about such things.
        c.is_over(|| "error: lost connection to pod\n> ".into());
        assert_eq!(c.command(), None);
        assert_eq!(c.take_prepared(), None);
    }

    #[test]
    fn a_lost_connection_is_offered_until_it_is_back() {
        let mut c = Connection::default();
        c.is_over(|| panic!("no connection, no reason to look"));
        c.is_open("ssh web1".into());
        assert_eq!(c.command(), Some(&"ssh web1".to_string()));
        c.is_over(|| LOST.into());
        let offer = Prepared {
            command: "ssh web1".into(),
            run: false,
        };
        assert_eq!(c.take_prepared(), Some(offer.clone()));
        assert!(!c.is_waiting() && c.command().is_some());
        let now = Instant::now();
        let accepted = || format!("{LOST}ssh web1  \n");
        c.user_entered(accepted, "", now);
        assert_eq!(c.command(), None);

        // The server is not back yet.
        c.is_open("ssh web1".into());
        c.is_over(|| REFUSED.into());
        assert_eq!(c.take_prepared(), Some(offer.clone()));
        // This time it says so before anybody has seen ssh running.
        c.user_entered(accepted, "", now);
        assert!(!c.is_overdue(now) && c.is_overdue(now + AT_LEAST));
        c.is_over(|| REFUSED.into());
        assert_eq!(c.take_prepared(), Some(offer));
        c.user_entered(accepted, "", now);
        c.is_open("ssh web1".into());
        assert!(!c.is_overdue(now + AT_LEAST));
        c.is_over(|| "Connection to web1 closed.\n> ".into());
        assert_eq!((c.command(), c.is_waiting()), (None, false));

        c.is_open("ssh wbe1".into());
        c.is_over(|| REFUSED.into());
        assert!(!c.is_waiting(), "never worked, so it is not offered");
    }

    #[test]
    fn the_user_goes_first() {
        let mut c = Connection::default();
        c.open("ssh web1".into());
        c.user_types();
        assert_eq!(c.take_prepared(), None);
        c.offer("ssh web1".into());
        c.user_entered(|| "> ls".into(), "> ls", Instant::now());
        c.is_over(|| panic!("something else was entered"));
        assert_eq!(c.command(), None);
    }

    #[test]
    fn a_message_from_before_does_not_count() {
        let mut c = Connection::default();
        let forward = "kubectl port-forward web-1 8080";
        let lost = "~ > k port-forward web-1 8080\nForwarding from 127.0.0.1:8080\nerror: lost connection to pod\n";
        c.user_entered(
            || "~ > k port-forward web-1 8080  \n".into(),
            "",
            Instant::now(),
        );
        c.is_open(forward.into());
        c.user_entered(|| panic!("that is for the pod"), "", Instant::now());
        c.is_over(|| format!("{lost}~ > "));
        assert_eq!(c.take_prepared().unwrap().command, forward);

        // Back again, and this time the user has ended it.
        let screen = format!("{lost}~ > {forward}");
        c.user_entered(|| screen.clone(), "", Instant::now());
        c.is_open(forward.into());
        c.is_over(|| format!("{screen}\nForwarding from 127.0.0.1:8080\n~ > "));
        assert!(!c.is_waiting());
        // The same with another prompt than before.
        assert_eq!(below("$ x\na\nlonger $ x\nb\n$ ", "$ x"), "b\n$ ");
        assert_eq!(below("a\nb", ""), "a\nb");
        assert_eq!(below("a\nb", "$ gone"), "a\nb");
    }

    #[test]
    fn the_program_tells_how_to_read_the_screen() {
        for (command, screen, wanted) in [
            (r"/Users/me/My\ Tools/ssh web1", LOST, Ending::Lost),
            (
                "KUBECONFIG=/Users/me/ssh kubectl logs -f web-1",
                "error: unexpected EOF\n> ",
                Ending::Lost,
            ),
        ] {
            assert_eq!(Ending::of(command, screen), wanted, "{command}");
        }
    }

    #[test]
    fn an_offer_is_accepted_next_to_a_right_prompt() {
        let now = Instant::now();
        let accepts = |before: &str, screen: &str| {
            let mut c = Connection::default();
            c.offer("ssh web1".into());
            c.user_entered(|| screen.into(), before, now);
            c.is_overdue(now + AT_LEAST)
        };
        assert!(accepts("> ssh web1", "> ssh web1          [main]"));
        assert!(!accepts("> ssh web1 -v", "> ssh web1 -v       [main]"));
        assert!(!accepts("> ", ">                     [main]"));
    }
}
