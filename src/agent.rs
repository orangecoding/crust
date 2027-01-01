//! Asks an assistant and hands on its answer while it is being written.
//!
//! The assistant runs without any tools: it knows what is in the question and nothing else, and it
//! cannot do anything. The conversation is kept, so it can go on in the program itself.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2_foundation::*;

use crate::limits::{self, Assistant, member, text};

/// After that many seconds something is wrong.
const PATIENCE: u32 = 300;
/// So long a program that is called off may take to end by itself.
const MERCY: Duration = Duration::from_millis(500);
/// A folder that is empty on every Mac, and whose name tells nobody anything.
const NOWHERE: &str = "/var/empty";

#[derive(Clone, Debug)]
pub struct Question {
    pub assistant: Assistant,
    pub program: PathBuf,
    /// Conversations belong to a folder.
    pub directory: PathBuf,
    /// The one to go on with.
    pub conversation: Option<String>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// With the name of the conversation.
    Began(String),
    /// Everything of the answer that is there so far.
    Text(String),
    Done,
    /// With the reason.
    Failed(String),
}

/// A question on its way. Dropping it calls it off.
pub struct Asking {
    /// The group of the program, while it runs.
    running: Arc<Mutex<Option<i32>>>,
    is_over: Arc<AtomicBool>,
}

impl Asking {
    /// `tell` is called on another thread, and not any more once this is dropped.
    pub fn new(question: Question, tell: impl Fn(Event) + Send + 'static) -> Asking {
        let asking = Asking {
            running: Arc::default(),
            is_over: Arc::default(),
        };
        let (running, is_over) = (asking.running.clone(), asking.is_over.clone());
        std::thread::spawn(move || {
            let tell = |event| {
                if !is_over.load(Ordering::Acquire) {
                    tell(event);
                }
            };
            let answered = ask(&question, true, &running, &is_over, &tell).or_else(|e| {
                // Versions before that do not have it, and it only saves a little.
                if e.contains("unknown option") {
                    ask(&question, false, &running, &is_over, &tell)
                } else {
                    Err(e)
                }
            });
            tell(match answered {
                Ok(()) => Event::Done,
                Err(reason) => Event::Failed(reason),
            });
        });
        asking
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        self.is_over.store(true, Ordering::Release);
        if !stop(&self.running, libc::SIGTERM) {
            return;
        }
        // A process that is just being started misses the signal, and would then hold on to the
        // output until it ends by itself.
        let running = self.running.clone();
        std::thread::spawn(move || {
            for _ in 0..10 {
                std::thread::sleep(MERCY);
                if !stop(&running, libc::SIGKILL) {
                    break;
                }
            }
        });
    }
}

/// Sends a signal to the program and everything it has started. Returns whether it still runs.
pub fn stop(running: &Mutex<Option<i32>>, signal: i32) -> bool {
    // As long as its number is there and locked, it cannot belong to somebody else.
    let running = running.lock().unwrap();
    if let Some(group) = *running {
        // SAFETY: Its own group, see `command`.
        unsafe { libc::kill(-group, signal) };
    }
    running.is_some()
}

/// `slim` leaves out what would only be of use for a longer conversation.
fn command(question: &Question, slim: bool) -> Command {
    let mut command = limits::call(&question.program);
    match question.assistant {
        Assistant::Claude => {
            command
                .args(["-p", "--tools", "", "--strict-mcp-config"])
                .args(["--settings", r#"{"disableAllHooks":true}"#])
                .args(["--output-format", "stream-json", "--verbose"])
                .arg("--include-partial-messages")
                // Nothing the folder brings along has a say in this.
                .env("CLAUDE_CODE_SAFE_MODE", "1")
                // It would add the branch, the changed files and the last commits.
                .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "1")
                .env("DISABLE_AUTOUPDATER", "1")
                // Otherwise it would think that it runs inside of another one.
                .env_remove("CLAUDECODE");
            if slim {
                command.args(["--system-prompt-snapshot", "off"]);
            }
            if let Some(conversation) = &question.conversation {
                command.args(["--resume", conversation]);
            }
        }
        Assistant::Codex => {
            command
                .args(["exec", "--json", "--sandbox", "read-only"])
                .args(["--skip-git-repo-check", "--ignore-user-config"])
                .args(["-c", "features.shell_tool=false"])
                .args(["-c", r#"web_search="disabled""#]);
            if let Some(conversation) = &question.conversation {
                command.args(["resume", conversation]);
            }
            command.arg("-");
        }
    }
    command
        .current_dir(&question.directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    // SAFETY: Only a system call that is allowed between fork and exec. The alarm outlives exec
    // and ends a program that hangs.
    unsafe {
        command.pre_exec(|| {
            libc::alarm(PATIENCE);
            Ok(())
        });
    }
    command
}

fn ask(
    question: &Question,
    slim: bool,
    running: &Mutex<Option<i32>>,
    is_over: &AtomicBool,
    tell: &dyn Fn(Event),
) -> Result<(), String> {
    let mut child = {
        let mut running = running.lock().unwrap();
        // Called off before it began.
        if is_over.load(Ordering::Acquire) {
            return Ok(());
        }
        let child = command(question, slim).spawn();
        let child = child.map_err(|e| format!("It could not be started: {e}"))?;
        *running = Some(child.id() as i32);
        child
    };
    let answered = talk(&mut child, question, tell);
    // From here on its number may soon belong to somebody else.
    *running.lock().unwrap() = None;
    limits::end(child);
    answered
}

fn talk(child: &mut Child, question: &Question, tell: &dyn Fn(Event)) -> Result<(), String> {
    let (mut input, output, mut errors) = child
        .stdin
        .take()
        .zip(child.stdout.take())
        .zip(child.stderr.take())
        .map(|((i, o), e)| (i, o, e))
        .ok_or("It could not be started")?;
    let words = question.text.clone();
    // A program that does not read all of it before it answers must not block both sides.
    let writer = std::thread::spawn(move || input.write_all(words.as_bytes()));
    let complaints = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = errors.by_ref().take(0x1_0000).read_to_end(&mut text);
        // The rest has to go somewhere, or the program would wait.
        let _ = std::io::copy(&mut errors, &mut std::io::sink());
        String::from_utf8_lossy(&text).into_owned()
    });
    let mut reader = Reader::default();
    let lines = BufReader::new(output).split(b'\n');
    for line in lines.map_while(Result::ok) {
        let events = autoreleasepool(|_| match limits::parse(&line) {
            Some(line) => reader.read(question.assistant, &line),
            None => Vec::new(),
        });
        events.into_iter().for_each(tell);
        if reader.is_over() {
            break;
        }
    }
    if let Some(reason) = reader.failed {
        return Err(reason);
    }
    if reader.done {
        return Ok(());
    }
    let _ = writer.join();
    let complaints = complaints.join().unwrap_or_default();
    let last = complaints.lines().rev().find(|l| !l.trim().is_empty());
    Err(last.unwrap_or("It ended without an answer").trim().into())
}

#[derive(Debug, Default)]
struct Reader {
    conversation: Option<String>,
    answer: String,
    done: bool,
    failed: Option<String>,
}

impl Reader {
    fn is_over(&self) -> bool {
        self.done || self.failed.is_some()
    }

    fn read(&mut self, assistant: Assistant, line: &AnyObject) -> Vec<Event> {
        match assistant {
            Assistant::Claude => self.read_claude(line),
            Assistant::Codex => self.read_codex(line),
        }
    }

    fn began(&mut self, conversation: Option<String>) -> Option<Event> {
        // Only the first time. It ends up in a command, so it has to look like one of theirs.
        let is_plain =
            |c: &String| c.len() < 100 && c.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        let conversation = conversation.filter(|c| is_plain(c) && !c.starts_with('-'))?;
        let is_new = self.conversation.is_none();
        self.conversation = Some(conversation.clone());
        is_new.then_some(Event::Began(conversation))
    }

    fn read_claude(&mut self, line: &AnyObject) -> Vec<Event> {
        let mut events = Vec::new();
        events.extend(self.began(text(line, "session_id")));
        match text(line, "type").as_deref() {
            Some("stream_event") => {
                let piece = member(line, "event")
                    .and_then(|event| member(&event, "delta"))
                    .and_then(|delta| text(&delta, "text"));
                if let Some(piece) = piece {
                    self.answer += &piece;
                    events.push(Event::Text(self.answer.clone()));
                }
            }
            Some("result") => {
                let result = text(line, "result").filter(|r| !r.is_empty());
                let failed = member(line, "is_error").and_then(|e| e.downcast::<NSNumber>().ok());
                let failed = failed.is_some_and(|f| f.boolValue());
                if let Some(result) = result.clone().filter(|_| !failed) {
                    self.done = true;
                    events.push(Event::Text(result));
                } else {
                    let kind = text(line, "subtype").unwrap_or_default();
                    let reason = result.or_else(|| first_error(line));
                    self.failed = Some(reason.unwrap_or(format!("No answer ({kind})")));
                }
            }
            _ => {}
        }
        events
    }

    fn read_codex(&mut self, line: &AnyObject) -> Vec<Event> {
        let mut events = Vec::new();
        match text(line, "type").as_deref() {
            Some("thread.started") => events.extend(self.began(text(line, "thread_id"))),
            Some("item.completed") => {
                let item = member(line, "item");
                let is_answer =
                    |i: &Retained<AnyObject>| text(i, "type").as_deref() == Some("agent_message");
                if let Some(answer) = item.filter(is_answer).and_then(|i| text(&i, "text")) {
                    self.answer = answer;
                    events.push(Event::Text(self.answer.clone()));
                }
            }
            Some("turn.completed") if self.answer.is_empty() => {
                self.failed = Some("No answer".into());
            }
            Some("turn.completed") => self.done = true,
            Some("turn.failed") => {
                let reason = member(line, "error").and_then(|e| text(&e, "message"));
                self.failed = Some(reason.unwrap_or("No answer".into()));
            }
            _ => {}
        }
        events
    }
}

/// Why Claude Code has not even begun, for example because the conversation is gone. That comes
/// without a text.
fn first_error(line: &AnyObject) -> Option<String> {
    let errors = member(line, "errors")?.downcast::<NSArray>().ok()?;
    let first = errors.firstObject()?.downcast::<NSString>().ok()?;
    Some(first.to_string())
}

/// Where a conversation is kept: in the folder of the tab, as long as that exists. The assistant
/// tells the name of the folder by itself, so without one that may be known it gets another.
pub fn place(directory: Option<&Path>) -> PathBuf {
    let directory = directory.filter(|d| d.is_dir());
    directory.unwrap_or(Path::new(NOWHERE)).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc::{Receiver, channel};

    fn question(name: &str, assistant: Assistant, script: &str) -> Question {
        let folder =
            std::env::temp_dir().join(format!("crust-agent-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let program = folder.join(assistant.program());
        std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&program, PermissionsExt::from_mode(0o755)).unwrap();
        Question {
            assistant,
            program,
            directory: folder,
            conversation: None,
            text: "why?".into(),
        }
    }

    fn start(question: Question) -> (Asking, Receiver<Event>) {
        // The first one in a process to ask for the time zone prepares something that a fork on
        // another thread must not find half done. In the app that has long happened.
        unsafe { libc::tzset() };
        let (sender, events) = channel();
        let asking = Asking::new(question, move |e| {
            let _ = sender.send(e);
        });
        (asking, events)
    }

    fn all(question: Question) -> Vec<Event> {
        let directory = question.directory.clone();
        let (_asking, events) = start(question);
        let mut all = Vec::new();
        while !matches!(all.last(), Some(Event::Done | Event::Failed(_))) {
            all.push(events.recv_timeout(Duration::from_secs(20)).unwrap());
        }
        let _ = std::fs::remove_dir_all(directory);
        all
    }

    #[test]
    fn claude_answers_piece_by_piece() {
        let script = r#"asked=$(cat)
echo '{"type":"system","subtype":"init","session_id":"5f0c-1"}'
echo '{"type":"stream_event","session_id":"5f0c-1","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Beca"}}}'
echo '{"type":"stream_event","session_id":"5f0c-1","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"use"}}}'
echo "$asked $PWD $* $CLAUDE_CODE_SAFE_MODE $CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS" > "$0.called"
echo '{"type":"result","subtype":"success","is_error":false,"result":"Because."}'"#;
        let mut q = question("claude", Assistant::Claude, script);
        q.conversation = Some("5f0c-1".into());
        let place = q.directory.canonicalize().unwrap();
        let called = place.join("claude.called");
        let (_asking, events) = start(q);
        let next = || events.recv_timeout(Duration::from_secs(20)).unwrap();
        let text = |t: &str| Event::Text(t.into());
        let began = Event::Began("5f0c-1".into());
        for wanted in [
            began,
            text("Beca"),
            text("Because"),
            text("Because."),
            Event::Done,
        ] {
            assert_eq!(next(), wanted);
        }
        let called = std::fs::read_to_string(called).unwrap();
        let start = format!("why? {} -p --tools  --strict", place.display());
        assert!(called.starts_with(&start), "{called}");
        assert!(called.ends_with("--resume 5f0c-1 1 1\n"), "{called}");
        let _ = std::fs::remove_dir_all(place);
    }

    #[test]
    fn codex_answers_at_once() {
        let script = r#"cat > /dev/null
echo '{"type":"thread.started","thread_id":"0199-a"}'
echo '{"type":"item.completed","item":{"type":"reasoning","text":"hm"}}'
echo '{"type":"item.completed","item":{"type":"agent_message","text":"Because"}}'
echo '{"type":"turn.completed","usage":{}}'
sleep 60"#;
        let events = all(question("codex", Assistant::Codex, script));
        let wanted = [
            Event::Began("0199-a".into()),
            Event::Text("Because".into()),
            Event::Done,
        ];
        assert_eq!(events, wanted);
        let failed = r#"echo '{"type":"error","message":"trying again"}'
echo '{"type":"turn.failed","error":{"message":"limit reached"}}'"#;
        let events = all(question("codex-limit", Assistant::Codex, failed));
        assert_eq!(events, [Event::Failed("limit reached".into())]);
    }

    #[test]
    fn says_why_there_is_no_answer() {
        let reason = |name: &str, script: &str| {
            let events = all(question(name, Assistant::Claude, script));
            match events.last() {
                Some(Event::Failed(reason)) => reason.clone(),
                other => panic!("{other:?}"),
            }
        };
        let gone = "echo 'No conversation found with session ID: 1' >&2; exit 1";
        assert!(reason("gone", gone).starts_with("No conversation found"));
        assert_eq!(reason("silent", "exit 0"), "It ended without an answer");
        let login = r#"echo '{"type":"result","is_error":true,"result":"Please run /login","session_id":"$(rm a)"}'"#;
        assert_eq!(reason("login", login), "Please run /login");
        let errors = r#"echo '{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"1","errors":["No conversation found with session ID: 1","more"]}'"#;
        let wanted = "No conversation found with session ID: 1";
        assert_eq!(reason("errors", errors), wanted);
        let silent = r#"echo '{"type":"result","subtype":"error_max_turns","errors":[]}'"#;
        assert_eq!(reason("no-errors", silent), "No answer (error_max_turns)");
        let mut nowhere = question("nowhere", Assistant::Claude, "");
        nowhere.program = "/no/such/program".into();
        let events = all(nowhere);
        assert!(
            matches!(&events[..], [Event::Failed(r)] if r.starts_with("It could not be started"))
        );
    }

    #[test]
    fn works_with_older_versions() {
        let script = r#"case "$*" in
*snapshot*) echo "error: unknown option '--system-prompt-snapshot'" >&2; exit 1;;
esac
echo '{"type":"result","is_error":false,"result":"Because"}'"#;
        let events = all(question("old", Assistant::Claude, script));
        assert_eq!(events, [Event::Text("Because".into()), Event::Done]);
    }

    #[test]
    fn can_be_called_off() {
        let script = "echo $$ > pid; echo '{\"session_id\":\"a\"}'; sleep 60 & wait";
        let q = question("off", Assistant::Claude, script);
        let directory = q.directory.clone();
        let (asking, events) = start(q);
        let first = events.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(first, Event::Began("a".into()));
        let pid = std::fs::read_to_string(directory.join("pid")).unwrap();
        let pid: i32 = pid.trim().parse().unwrap();
        drop(asking);
        let is_there = || unsafe { libc::kill(pid, 0) } == 0;
        for _ in 0..100 {
            if !is_there() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!is_there());
        assert!(events.recv_timeout(Duration::from_secs(5)).is_err());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn only_folders_that_exist_are_told() {
        assert_eq!(place(Some(Path::new("/usr"))), Path::new("/usr"));
        for nowhere in [place(None), place(Some(Path::new("/no/such/folder")))] {
            assert_eq!(nowhere, Path::new("/var/empty"));
            assert_eq!(std::fs::read_dir(nowhere).unwrap().count(), 0);
        }
    }
}
