//! A conversation with the assistant in one tab, from the question to the command that comes out of
//! it. What it looks like is in `askline`.

use std::path::PathBuf;

use crate::agent::{self, Asking, Event};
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
    /// Nothing can be put at a prompt that is not in sight.
    Full,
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

type Answer = Vec<(Block, Vec<Span>)>;

pub struct Talk {
    pub phase: Phase,
    pub context: Context,
    pub parts: Parts,
    pub partner: Partner,
    /// Goes on with the next question.
    pub conversation: Option<String>,
    /// What is in the field. A question without an answer stays in there.
    pub draft: String,
    /// The last one that was sent, as the user has written it.
    pub question: String,
    /// The user has just run a command from the last answer.
    pub after: bool,
    /// There was an answer, so there is something to go on with.
    pub is_begun: bool,
    /// The last answer is one step back.
    pub is_followed: bool,
    pub answer: Answer,
    /// The last question with an answer, while there is none to the one after it.
    before: Option<(String, Answer)>,
    pub reason: String,
    /// Some pay for what goes beyond their limits, and the user wants to ask all the same.
    pub is_paid: bool,
    /// The selected one of the commands in the answer.
    pub chosen: usize,
    /// The one at the prompt.
    pub command: String,
    pub verdict: Verdict,
    /// The user was typing here when another tab was selected.
    pub has_keyboard: bool,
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
            before: None,
            reason: String::new(),
            is_paid: false,
            chosen: 0,
            command: String::new(),
            verdict: Verdict::Unknown,
            has_keyboard: false,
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

    /// Chooses the folder for the next question. The assistant knows its name, so it is only that of
    /// the tab if the first question may tell it. A conversation is gone together with its folder.
    pub fn choose_folder(&mut self) {
        if self.conversation.is_none() || !self.partner.directory.is_dir() {
            let directory = self.context.directory.as_deref();
            self.partner.directory = agent::place(directory.filter(|_| self.parts.place));
            self.conversation = None;
        }
    }

    /// The field opens. What was typed for the last question is still there if it got no answer.
    pub fn open(&mut self, context: Context, draft: &str) {
        let is_open = matches!(self.phase, Phase::Away | Phase::Failed);
        if !is_open || !draft.is_empty() {
            self.draft = draft.into();
        }
        self.bring_back();
        self.is_followed = self.phase == Phase::Answered;
        self.context = context;
    }

    /// The question is on its way. Until there is an answer to it, the last one is kept.
    pub fn submit(&mut self, number: u64) {
        let question = self.wording().into();
        let question = std::mem::replace(&mut self.question, question);
        let answer = std::mem::take(&mut self.answer);
        // At another try there is only a question without an answer to keep.
        if self.is_begun && self.before.is_none() {
            self.before = Some((question, answer));
        }
        (self.phase, self.number, self.user_types) = (Phase::Busy, number, false);
    }

    /// Nothing comes of the last question, so the one before it is the last one again.
    pub fn bring_back(&mut self) {
        if let Some((question, answer)) = self.before.take() {
            (self.question, self.answer) = (question, answer);
        }
    }

    /// The line closes, and what is on its way is called off. Returns whether there is something to
    /// go on with later.
    pub fn put_away(&mut self) -> bool {
        if !matches!(self.phase, Phase::Busy | Phase::Failed) {
            self.draft.clear();
        }
        self.bring_back();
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
    /// everything. Without an answer it is the reason.
    pub fn to_copy(&self) -> String {
        if self.phase == Phase::Failed {
            return self.reason.clone();
        }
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
                self.before = None;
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

    /// What to tell somebody who is not looking, once it is over.
    pub fn news(&self) -> String {
        let name = self.partner.assistant.name();
        match self.phase {
            Phase::Failed => format!("No answer from {name}"),
            _ => format!("{name} has answered"),
        }
    }

    /// The user has pressed Return in the terminal, with this line. `is_command` if the shell was
    /// waiting for one, and not a program for an answer.
    pub fn entered(&mut self, line: &str, is_command: bool) {
        match self.phase {
            Phase::AtPrompt => {
                self.after = is_same(&self.command, line);
                self.put_away();
            }
            // By now it is about something else.
            Phase::Away if is_command => {
                self.after = false;
                self.draft.clear();
            }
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
            Phase::Notice(Notice::Full) => hints.push(close),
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
            Phase::Notice(Notice::Full) => {
                "A program fills the screen there. The command is on the clipboard.".into()
            }
            _ => return None,
        })
    }
}

/// Whether a line from the screen has this command in it. Options and values may be different, since
/// the user can change them before Return. In front of it there can be a prompt.
fn is_same(command: &str, line: &str) -> bool {
    let mut words = command.split_whitespace().skip_while(|w| w.contains('='));
    let Some(program) = words.next() else {
        return false;
    };
    let wanted = plain_words(words);
    let line: Vec<&str> = line.split_whitespace().collect();
    let is_program = |word: &str| {
        let sign = word.strip_suffix(program);
        sign.is_some_and(|s| !s.ends_with(|c: char| c.is_alphanumeric() || "-_./".contains(c)))
    };
    // `git stash` and `git status` are two things, but not `kill 1` and `kill 2`.
    let is_value = |w: &str| !w.chars().all(|c| c.is_ascii_lowercase() || c == '-');
    (0..line.len()).filter(|i| is_program(line[*i])).any(|i| {
        let typed = plain_words(line[i + 1..].iter().copied());
        let mut pairs = wanted.iter().zip(&typed);
        typed.len() >= wanted.len() && pairs.all(|(a, b)| a == b || is_value(a) || is_value(b))
    })
}

/// The words behind a program, up to the first option or the next program. Something in quotes and a
/// word in capitals, which stands for something else, can be longer than that and are the last one.
fn plain_words<'a>(words: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let is_end = |w: &str| w.contains(['|', '&', ';', '<', '>', '(']);
    let mut words = words.take_while(|w| !is_end(w)).peekable();
    // Options can come first, with their values.
    while let Some(option) = words.next_if(|w| w.starts_with('-')) {
        if !option.contains('=') && !option.starts_with("--no-") {
            words.next_if(|w| !w.starts_with('-'));
        }
    }
    let mut plain = Vec::new();
    for word in words.take_while(|w| !w.starts_with('-')) {
        plain.push(word);
        let is_capital = word.contains(char::is_uppercase) && !word.contains(char::is_lowercase);
        if is_capital || word.contains(['"', '\'']) {
            break;
        }
    }
    plain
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

        let mut t = at_prompt();
        t.phase = Phase::Notice(Notice::Full);
        assert!(
            t.line()
                .unwrap()
                .ends_with("The command is on the clipboard.")
        );
        assert_eq!(keys(&t), ["esc"]);
        assert!(t.put_away(), "the conversation is not over");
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

    #[test]
    fn a_question_that_is_called_off_leaves_the_last_answer() {
        let mut t = talk(Phase::Asking);
        let ask = |t: &mut Talk, draft: &str| {
            t.open(t.context.clone(), draft);
            t.phase = Phase::Asking;
            t.submit(1);
        };
        t.submit(1);
        t.hear(Event::Began("5f0c".into()));
        t.hear(Event::Text("So:\n```sh\ngit stash\n```".into()));
        t.hear(Event::Done);
        let last = (WHAT.to_string(), t.answer.clone());

        ask(&mut t, "and then?");
        assert_eq!(t.line().unwrap(), "Reading the last output…");
        t.hear(Event::Text("Then".into()));
        assert_eq!(t.question, "and then?");
        assert!(t.put_away());
        assert_eq!((t.question.clone(), t.answer.clone()), last);
        t.open(t.context.clone(), "");
        assert_eq!(
            (t.draft.as_str(), t.commands()),
            ("and then?", vec!["git stash"])
        );
        // Something else typed in the terminal, and the question is no longer about it.
        t.phase = Phase::Away;
        t.entered("~ > ls", true);
        assert_eq!(t.draft, "");

        // The same if there is no answer, also not to another try.
        ask(&mut t, "why?");
        t.hear(Event::Failed("No conversation found".into()));
        assert!(t.is_forgotten());
        t.conversation = None;
        t.submit(2);
        assert_eq!((t.question.as_str(), t.answer.len()), ("why?", 0));
        t.hear(Event::Failed("The server is down".into()));
        t.submit(3);
        t.hear(Event::Failed("The server is down".into()));
        t.open(t.context.clone(), "");
        assert_eq!((t.draft.as_str(), t.question.as_str()), ("why?", WHAT));
        assert_eq!(t.answer, last.1);

        // An answer replaces it, and what was typed is done with.
        ask(&mut t, "how?");
        t.hear(Event::Text("Like this".into()));
        t.hear(Event::Done);
        assert!(t.put_away());
        assert_eq!(
            (t.question.as_str(), t.to_copy()),
            ("how?", "Like this".into())
        );
        t.open(t.context.clone(), "");
        assert_eq!(t.draft, "");
    }

    #[test]
    fn tells_its_command_from_another_one() {
        let is_same = |command: &str, line: &str| {
            let mut t = talk(Phase::AtPrompt);
            (t.command, t.is_begun) = (command.into(), true);
            t.entered(line, true);
            t.wording() == AFTER
        };
        for (command, line) in [
            ("git stash", "~/dev on main > git stash            12:30"),
            ("git stash", "$ git stash pop"),
            ("kill 4121", "~ > kill 4122"),
            (
                "kubectl logs -n payments web-x2k4p",
                "~ > kubectl logs -n shop api-1",
            ),
            (
                "kubectl -n payments rollout undo deployment/web",
                "% kubectl -n shop rollout undo deployment/api",
            ),
            (
                "kubectl describe pod web-7d9",
                "~ > kubectl describe pod api-5",
            ),
            ("git checkout BRANCH", "~ > git checkout feature/login"),
            (
                "git commit -m \"fix it\"",
                "~ > git commit -m \"fix the login\"",
            ),
            ("echo \"two words\"", "~ > echo hello"),
            ("KUBECONFIG=a kubectl get pods", "~ > kubectl get pods"),
            (
                "systemctl restart nginx",
                "~ > sudo systemctl restart nginx",
            ),
            ("ls -l | grep a", "me@mac:~$ls -la"),
        ] {
            assert!(is_same(command, line), "{command}: {line}");
        }
        for (command, line) in [
            ("git stash", "~ > git status"),
            ("git stash", "~ > git"),
            ("git --no-pager log -5", "~ > git --no-pager diff"),
            ("kubectl get pods", "~ > kubectl get nodes"),
            (
                "kubectl -n payments rollout undo deployment/web",
                "~ > kubectl -n payments get pods",
            ),
            ("aws s3 rm s3://shop/a", "~ > aws s3 ls s3://shop"),
            ("ls", "~ > cat tools"),
            ("make", "~/dev/make > cargo build"),
            ("docker compose up", "~ > docker ps"),
        ] {
            assert!(!is_same(command, line), "{command}: {line}");
        }
    }

    #[test]
    fn a_conversation_knows_only_the_folder_it_may_know() {
        let nowhere = PathBuf::from("/var/empty");
        let here = std::env::temp_dir().join(format!("crust-talk-{}", std::process::id()));
        std::fs::create_dir_all(&here).unwrap();
        let begin = |directory: Option<&PathBuf>, place: bool| {
            let mut t = talk(Phase::Asking);
            (t.context.directory, t.parts.place) = (directory.cloned(), place);
            t.choose_folder();
            t
        };
        assert_eq!(begin(Some(&here), false).partner.directory, nowhere);
        // On a server.
        assert_eq!(begin(None, true).partner.directory, nowhere);

        let mut t = begin(Some(&here), true);
        assert_eq!(t.partner.directory, here);
        // From now on it stays where it is.
        t.conversation = Some("5f0c".into());
        (t.context.directory, t.parts.place) = (Some("/usr".into()), false);
        t.choose_folder();
        assert_eq!(
            (&t.partner.directory, t.conversation.is_some()),
            (&here, true)
        );
        // Until that is gone.
        std::fs::remove_dir(&here).unwrap();
        t.parts.place = true;
        t.choose_folder();
        assert_eq!((t.partner.directory, t.conversation), ("/usr".into(), None));
    }

    #[test]
    fn a_failure_is_no_answer() {
        let mut t = talk(Phase::Busy);
        assert_eq!(t.to_copy(), "", "there is nothing yet");
        t.hear(Event::Text("Half an".into()));
        t.hear(Event::Failed("The server is down".into()));
        assert_eq!(t.to_copy(), "The server is down");
        assert_eq!(t.news(), "No answer from Claude Code");
        t.submit(1);
        t.hear(Event::Text("Because".into()));
        t.hear(Event::Done);
        assert_eq!(
            (t.to_copy(), t.news()),
            ("Because".into(), "Claude Code has answered".into())
        );
    }
}
