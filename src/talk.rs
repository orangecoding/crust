//! A conversation with the assistant in one tab, from the question to the command that comes out of
//! it. What it looks like is in `askline`.

use std::path::PathBuf;

use crate::agent::{Asking, Event};
use crate::context::{Context, Parts};
use crate::limits::Assistant;
use crate::markdown::{Block, Span, blocks};
use crate::verdict::Verdict;

/// What an empty line asks.
pub const WHAT: &str = "What is going on here?";
/// The same, once the user has run a command that came from the assistant.
pub const AFTER: &str = "I ran it. What does that tell us, and what comes next?";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The field waits for a question.
    Asking,
    /// Shows what would be sent.
    Preview,
    /// The answer is on its way, and may be there in part.
    Busy,
    Answered,
    /// There is no answer, but a reason.
    Failed,
    /// A command waits at the prompt for the user.
    AtPrompt,
    /// The line is closed. The conversation waits for Command-K.
    Away,
    /// Asking is not possible.
    Notice(Notice),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    Password,
    UsedUp,
    NotFound,
}

/// What a key or a click does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Send,
    Close,
    Back,
    Suggest,
    GoOn,
    Copy,
    Choose,
    /// Forgets the conversation and begins a new one.
    New,
    ShowSettings,
    Preview,
}

/// Who gets the questions, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Partner {
    pub assistant: Assistant,
    pub program: PathBuf,
    pub directory: PathBuf,
}

pub struct Talk {
    pub phase: Phase,
    pub context: Context,
    pub parts: Parts,
    pub partner: Partner,
    /// Goes on with the next question.
    pub conversation: Option<String>,
    /// What is in the field.
    pub draft: String,
    /// The last one that was sent, as the user has written it.
    pub question: String,
    /// The user has just run a command from the last answer.
    pub after: bool,
    /// There was an answer, so there is something to go on with.
    pub is_begun: bool,
    /// The last answer is one step back.
    pub is_followed: bool,
    pub answer: Vec<(Block, Vec<Span>)>,
    pub reason: String,
    /// Some pay for what goes beyond their limits, and the user wants to ask all the same.
    pub is_paid: bool,
    /// The selected one of the commands in the answer.
    pub chosen: usize,
    /// The one at the prompt.
    pub command: String,
    pub verdict: Verdict,
    /// The user does something else in the terminal, which must keep the keyboard.
    pub user_types: bool,
    /// Of the question on its way. Answers to an earlier one do not count.
    pub number: u64,
    pub asking: Option<Asking>,
}

impl Talk {
    pub fn new(phase: Phase, context: Context, partner: Partner) -> Talk {
        Talk {
            phase,
            context,
            parts: Parts::default(),
            partner,
            conversation: None,
            draft: String::new(),
            question: String::new(),
            after: false,
            is_begun: false,
            is_followed: false,
            answer: Vec::new(),
            reason: String::new(),
            is_paid: false,
            chosen: 0,
            command: String::new(),
            verdict: Verdict::Unknown,
            user_types: false,
            number: 0,
            asking: None,
        }
    }

    /// The question to send now.
    pub fn wording(&self) -> &str {
        match self.draft.trim() {
            "" if self.after => AFTER,
            "" => WHAT,
            draft => draft,
        }
    }

    /// Another assistant knows nothing about what this one was told. The folder of a conversation
    /// stays the same, because the assistant finds it only there.
    pub fn set_partner(&mut self, partner: Partner) {
        let is_same = (self.partner.assistant, &self.partner.program)
            == (partner.assistant, &partner.program);
        if !is_same || self.conversation.is_none() {
            self.partner = partner;
            self.conversation = None;
        }
    }

    /// The line closes, and what is on its way is called off. Returns whether there is something to
    /// go on with later.
    pub fn put_away(&mut self) -> bool {
        self.asking = None;
        self.phase = Phase::Away;
        self.is_begun
    }

    pub fn commands(&self) -> Vec<&str> {
        let commands = self.answer.iter().filter(|(b, _)| *b == Block::Command);
        commands.map(|(_, spans)| spans[0].text.as_str()).collect()
    }

    /// Moves the selection by one.
    pub fn choose(&mut self, down: bool) {
        let last = self.commands().len().saturating_sub(1);
        self.chosen = if down {
            (self.chosen + 1).min(last)
        } else {
            self.chosen.saturating_sub(1)
        };
    }

    /// What the user most likely wants to take along: the selected command, else the code, else
    /// everything.
    pub fn to_copy(&self) -> String {
        if let Some(command) = self.commands().get(self.chosen) {
            return command.to_string();
        }
        let text = |(_, spans): &(Block, Vec<Span>)| {
            spans.iter().map(|s| s.text.as_str()).collect::<String>()
        };
        let code: Vec<String> = self
            .answer
            .iter()
            .filter(|(b, _)| *b == Block::Code)
            .map(text)
            .collect();
        if code.is_empty() {
            let all: Vec<String> = self.answer.iter().map(text).collect();
            all.join("\n\n")
        } else {
            code.join("\n\n")
        }
    }

    /// Takes in news from the assistant. Returns whether the answer is complete, or will never be.
    pub fn hear(&mut self, event: Event) -> bool {
        match event {
            Event::Began(conversation) => self.conversation = Some(conversation),
            Event::Text(text) => self.answer = blocks(&text),
            Event::Done => {
                self.phase = Phase::Answered;
                (self.chosen, self.asking) = (0, None);
                (self.is_begun, self.after) = (true, false);
                return true;
            }
            Event::Failed(reason) => {
                self.phase = Phase::Failed;
                (self.reason, self.asking) = (reason, None);
                return true;
            }
        }
        false
    }

    /// Whether the conversation is gone, which happens after a while, or in another folder.
    pub fn is_forgotten(&self) -> bool {
        self.phase == Phase::Failed
            && self.conversation.is_some()
            && self.reason.to_lowercase().contains("no conversation found")
    }

    /// The user has pressed Return in the terminal, with this line. `is_command` if the shell was
    /// waiting for one, and not a program for an answer.
    pub fn entered(&mut self, line: &str, is_command: bool) {
        match self.phase {
            Phase::AtPrompt => {
                let program = self.command.split(' ').next().unwrap_or_default();
                self.after = !program.is_empty() && line.contains(program);
                self.put_away();
            }
            // By now it is about something else.
            Phase::Away if is_command => self.after = false,
            _ => {}
        }
    }

    /// What an empty field says.
    pub fn hint(&self) -> &'static str {
        match self.after {
            true => "Ask more, or just press Return: what does the output tell us?",
            false => "Ask, or just press Return: what is going on here?",
        }
    }

    /// The keys that do something now, and what they do.
    pub fn hints(&self) -> Vec<(&'static str, String, Act)> {
        let name = self.partner.assistant.name();
        let hint = |key, text: &str, act| (key, text.to_string(), act);
        let close = hint("esc", "close", Act::Close);
        let new = self.is_begun.then(|| hint("⌘N", "new chat", Act::New));
        let mut hints = Vec::new();
        match self.phase {
            Phase::Asking => {
                hints.push(hint("⏎", "ask", Act::Send));
                hints.extend(new);
                hints.push(match self.is_followed {
                    true => hint("esc", "back", Act::Back),
                    false => close,
                });
            }
            Phase::Preview => {
                hints.push(hint("⏎", "ask", Act::Send));
                hints.push(hint("esc", "back", Act::Back));
            }
            Phase::Busy => hints.push(hint("esc", "cancel", Act::Close)),
            Phase::Answered => {
                let commands = self.commands().len();
                if commands > 1 {
                    hints.push(hint("↑↓", "choose", Act::Choose));
                }
                let has_code = self.answer.iter().any(|(b, _)| *b == Block::Code);
                let mut go_on = format!("go on in {name}");
                if commands > 0 {
                    hints.push(hint("⏎", "put at the prompt", Act::Suggest));
                } else if has_code {
                    hints.push(hint("⌘C", "copy", Act::Copy));
                    go_on = format!("let {name} change it");
                }
                if self.conversation.is_some() {
                    hints.push(("⌘⏎", go_on, Act::GoOn));
                }
                hints.extend(new);
                hints.push(close);
            }
            Phase::Failed => {
                hints.push(hint("⏎", "try again", Act::Send));
                hints.extend(new);
                hints.push(close);
            }
            Phase::AtPrompt => {
                hints.push(hint("⌘K", "ask more", Act::Send));
                hints.push(close);
            }
            Phase::Away | Phase::Notice(Notice::Password) => {}
            Phase::Notice(Notice::NotFound) => {
                hints.push(hint("⌘,", "settings", Act::ShowSettings));
                hints.push(close);
            }
            Phase::Notice(Notice::UsedUp) => {
                hints.push(hint("⏎", "ask all the same", Act::Send));
                hints.push(close);
            }
        }
        hints
    }

    /// The only line, in the phases that have no more to say.
    pub fn line(&self) -> Option<String> {
        let name = self.partner.assistant.name();
        Some(match self.phase {
            Phase::Busy if self.answer.is_empty() => {
                use crate::context::Source::*;
                match self.context.source {
                    _ if !self.parts.output => "Thinking…".into(),
                    Selection => "Reading the selection…".into(),
                    Output => "Reading the last output…".into(),
                    Screen => "Reading the screen…".into(),
                }
            }
            Phase::AtPrompt if self.verdict.only_reads() => {
                "The command is at the prompt. Press Return to run it.".into()
            }
            Phase::AtPrompt => format!(
                "This {}. It is at the prompt, press Return to run it.",
                self.verdict.text()
            ),
            Phase::Notice(Notice::Password) => {
                "A program asks for a password. Nothing from this tab is read now.".into()
            }
            Phase::Notice(Notice::NotFound) => format!("{name} was not found on this Mac."),
            Phase::Notice(Notice::UsedUp) => self.reason.clone(),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::Source;

    fn talk(phase: Phase) -> Talk {
        let partner = Partner {
            assistant: Assistant::Claude,
            program: "/bin/claude".into(),
            directory: "/usr".into(),
        };
        Talk::new(phase, Context::new(Source::Output, "$ a\nb"), partner)
    }

    fn keys(talk: &Talk) -> Vec<&'static str> {
        talk.hints().into_iter().map(|h| h.0).collect()
    }

    #[test]
    fn an_answer_with_commands() {
        let mut t = talk(Phase::Busy);
        assert_eq!(t.line().unwrap(), "Reading the last output…");
        assert!(!t.hear(Event::Began("5f0c".into())));
        assert!(!t.hear(Event::Text("So:\n```sh\ngit stash\n```\n```sh\nls".into())));
        assert_eq!((t.commands(), t.line()), (vec!["git stash"], None));
        let answer = "So:\n```sh\ngit stash\n```\n```sh\nls\n```\n```rust\na\n```";
        t.hear(Event::Text(answer.into()));
        assert!(t.hear(Event::Done));
        assert_eq!(keys(&t), ["↑↓", "⏎", "⌘⏎", "⌘N", "esc"]);
        t.choose(false);
        assert_eq!(t.to_copy(), "git stash");
        t.choose(true);
        t.choose(true);
        assert_eq!(t.to_copy(), "ls");

        t.hear(Event::Text("So:\n\n```rust\na\n```\nand `b`".into()));
        assert_eq!(
            (t.to_copy(), keys(&t)),
            ("a".into(), vec!["⌘C", "⌘⏎", "⌘N", "esc"])
        );
        assert_eq!(t.hints()[1].1, "let Claude Code change it");
        t.hear(Event::Text("Fine, `a` **b**\n- c".into()));
        assert_eq!(
            (t.to_copy(), keys(&t)),
            ("Fine, a b\n\nc".into(), vec!["⌘⏎", "⌘N", "esc"])
        );
    }

    #[test]
    fn a_command_at_the_prompt() {
        let at_prompt = || {
            let mut t = talk(Phase::AtPrompt);
            t.command = "kubectl get pods".into();
            t.is_begun = true;
            t
        };
        let mut t = at_prompt();
        t.verdict = Verdict::Reads;
        let line = "The command is at the prompt. Press Return to run it.";
        assert_eq!(
            (t.line().as_deref(), keys(&t)),
            (Some(line), vec!["⌘K", "esc"])
        );
        t.verdict = Verdict::ChangesCluster(Some("eu-prod".into()));
        let line = "This changes eu-prod. It is at the prompt, press Return to run it.";
        assert_eq!(t.line().as_deref(), Some(line));

        t.entered("~ > kubectl get pods -n shop", true);
        assert_eq!((t.phase, t.wording()), (Phase::Away, AFTER));
        assert!(t.hint().contains("the output"));
        // An answer to the program, and then another command.
        t.entered("Really? y", false);
        assert_eq!(t.wording(), AFTER);
        t.entered("~ > ls", true);
        assert_eq!(t.wording(), WHAT);

        let mut t = at_prompt();
        t.entered("~ > rm -rf target", true);
        assert_eq!(
            (t.phase, t.wording()),
            (Phase::Away, WHAT),
            "the user's own"
        );
    }

    #[test]
    fn a_conversation_goes_on() {
        let mut t = talk(Phase::Busy);
        t.hear(Event::Began("5f0c".into()));
        assert!(!t.put_away(), "called off before there was an answer");
        t.phase = Phase::Busy;
        t.hear(Event::Text("Because".into()));
        t.hear(Event::Done);
        assert_eq!(keys(&t), ["⌘⏎", "⌘N", "esc"]);
        assert!(t.put_away() && t.phase == Phase::Away && keys(&t).is_empty());
        t.phase = Phase::Asking;
        assert_eq!(keys(&t), ["⏎", "⌘N", "esc"]);
        assert_eq!(t.hints()[2].1, "close");
        t.is_followed = true;
        assert_eq!(t.hints()[2].1, "back");

        let mut partner = t.partner.clone();
        partner.directory = "/tmp".into();
        t.set_partner(partner);
        assert!(t.conversation.is_some(), "the user has changed the folder");
        assert_eq!(t.partner.directory, PathBuf::from("/usr"));
    }

    #[test]
    fn questions() {
        let mut t = talk(Phase::Asking);
        assert_eq!((t.wording(), keys(&t)), (WHAT, vec!["⏎", "esc"]));
        t.draft = "  why? ".into();
        assert_eq!(t.wording(), "why?");
        (t.draft, t.after) = (String::new(), true);
        assert_eq!(t.wording(), AFTER);

        t.conversation = Some("5f0c".into());
        t.set_partner(t.partner.clone());
        assert!(t.conversation.is_some());
        t.hear(Event::Failed(
            "No conversation found with session ID: 5f0c".into(),
        ));
        assert!(t.is_forgotten() && keys(&t) == ["⏎", "esc"]);
        t.set_partner(Partner {
            assistant: Assistant::Codex,
            ..t.partner.clone()
        });
        assert!(t.conversation.is_none() && !t.is_forgotten());
    }
}
