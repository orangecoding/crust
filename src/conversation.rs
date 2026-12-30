//! Conversations with Claude Code that run in a tab. For each of them it keeps a note with the
//! number of the process, and it can go on with one if it gets the number of the conversation.
//!
//! Nobody promises that these notes stay the way they are. If one looks different, nothing is
//! offered, and that is all.

use std::path::Path;

use crate::input::quote;
use crate::limits::{Assistant, number, parse, text};

/// So long after the start of the program, in seconds, its note says that it has begun. With more
/// between them, the note belongs to another program that had the same number once.
const BEGINS: f64 = 120.0;

/// Those with more than one account give each of them a folder.
pub const FOLDER: &str = "CLAUDE_CONFIG_DIR";

/// A program that may be Claude Code.
pub struct Program<'a> {
    pub pid: i32,
    /// When it was started, in seconds since 1970.
    pub started: f64,
    /// Where the shell is. The conversation can only be found from the folder it belongs to.
    pub directory: &'a Path,
}

/// The command that goes on with the conversation of a program. `folder` is where Claude Code
/// keeps its things, and `is_own` says that this is not the usual place.
pub fn again(program: &Program, folder: &Path, is_own: bool) -> Option<String> {
    let note = folder.join(format!("sessions/{}.json", program.pid));
    let note = parse(&std::fs::read(note).ok()?)?;
    let late = number(&note, "startedAt")? / 1000.0 - program.started;
    let directory = text(&note, "cwd")?;
    let id = text(&note, "sessionId").filter(|id| is_number(id))?;
    if text(&note, "kind")? != "interactive"
        || !(-1.0..BEGINS).contains(&late)
        || Path::new(&directory) != program.directory
    {
        return None;
    }
    // Without a single question there is nothing to go on with, and it would only complain.
    let units = directory
        .encode_utf16()
        .map(|unit| match unit as u8 as char {
            c if unit < 128 && c.is_ascii_alphanumeric() => c,
            _ => '-',
        });
    let project = folder.join("projects").join(units.collect::<String>());
    if !project.join(format!("{id}.jsonl")).is_file() {
        return None;
    }
    // The shell of the new tab may not know this setting.
    let setting = is_own.then(|| format!("{FOLDER}={} ", quote(&folder.to_string_lossy())));
    let arguments = format!("{} {id}", Assistant::Claude.resume());
    Some(setting.unwrap_or_default() + &Assistant::Claude.command("", &arguments))
}

/// Whether a command is one from here.
pub fn is_one(command: &str) -> bool {
    let start = Assistant::Claude.command("", Assistant::Claude.resume());
    let (setting, id) = command.rsplit_once(' ').unwrap_or_default();
    let setting = setting.strip_suffix(&start);
    is_number(id) && setting.is_some_and(|s| s.is_empty() || s.starts_with(FOLDER))
}

/// In the form of `85c9b8e3-5fa5-40e3-9c3d-65e7256fdc5a`.
fn is_number(id: &str) -> bool {
    let is_right = |(i, c): (usize, char)| match i {
        8 | 13 | 18 | 23 => c == '-',
        _ => c.is_ascii_hexdigit(),
    };
    id.len() == 36 && id.chars().enumerate().all(is_right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    const ID: &str = "85c9b8e3-5fa5-40e3-9c3d-65e7256fdc5a";
    const STARTED: f64 = 1_798_618_897.0;

    /// The folder of Claude Code with one note and one conversation. Gone at the end.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let folder = format!("crust-claude-{name}-{}", std::process::id());
            let folder = Folder(std::env::temp_dir().join(folder));
            fs::create_dir_all(folder.0.join("sessions")).unwrap();
            fs::create_dir_all(folder.0.join("projects/-Users-me-my-app")).unwrap();
            folder.note(ID, "interactive", "/Users/me/my app");
            folder.begin(ID);
            folder
        }

        fn note(&self, id: &str, kind: &str, directory: &str) {
            let note = format!(
                r#"{{"pid":77,"sessionId":"{id}","cwd":"{directory}","startedAt":1798618897692,"kind":"{kind}","entrypoint":"cli"}}"#
            );
            fs::write(self.0.join("sessions/77.json"), note).unwrap();
        }

        /// Only now there is something to go on with.
        fn begin(&self, id: &str) {
            let place = self.0.join("projects/-Users-me-my-app");
            fs::write(place.join(format!("{id}.jsonl")), "{}").unwrap();
        }

        fn again(&self, pid: i32, started: f64, directory: &str) -> Option<String> {
            let directory = Path::new(directory);
            let program = Program {
                pid,
                started,
                directory,
            };
            again(&program, &self.0, false)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const HERE: &str = "/Users/me/my app";

    #[test]
    fn goes_on_with_the_conversation_of_a_program() {
        let folder = Folder::new("goes-on");
        let command = format!("claude --resume {ID}");
        assert_eq!(folder.again(77, STARTED, HERE), Some(command));
        assert_eq!(folder.again(78, STARTED, HERE), None, "not Claude Code");
    }

    #[test]
    fn a_note_of_an_earlier_program_does_not_count() {
        let folder = Folder::new("earlier");
        assert_eq!(folder.again(77, STARTED + 3600.0, HERE), None);
        assert_eq!(folder.again(77, STARTED - 3600.0, HERE), None);
    }

    #[test]
    fn it_has_to_be_found_from_where_the_shell_is() {
        let folder = Folder::new("where");
        assert_eq!(folder.again(77, STARTED, "/Users/me"), None);
    }

    #[test]
    fn nothing_was_said_yet() {
        let folder = Folder::new("nothing");
        let other = "11111111-5fa5-40e3-9c3d-65e7256fdc5a";
        folder.note(other, "interactive", HERE);
        assert_eq!(folder.again(77, STARTED, HERE), None);
        folder.begin(other);
        assert!(folder.again(77, STARTED, HERE).unwrap().ends_with(other));
    }

    #[test]
    fn what_looks_different_is_left_alone() {
        let folder = Folder::new("different");
        // Runs on behalf of another program.
        folder.note(ID, "sdk", HERE);
        assert_eq!(folder.again(77, STARTED, HERE), None);
        // This would end up at the prompt.
        for id in ["", "x; rm -rf ~", "../../etc/passwd", "85c9b8e3"] {
            folder.note(id, "interactive", HERE);
            assert_eq!(folder.again(77, STARTED, HERE), None, "{id}");
        }
        fs::write(folder.0.join("sessions/77.json"), "[1, 2").unwrap();
        assert_eq!(folder.again(77, STARTED, HERE), None);
    }

    #[test]
    fn another_folder_goes_into_the_command() {
        let folder = Folder::new("own folder");
        let program = Program {
            pid: 77,
            started: STARTED,
            directory: Path::new(HERE),
        };
        let command = again(&program, &folder.0, true).unwrap();
        let place = quote(&folder.0.to_string_lossy());
        assert_eq!(
            command,
            format!("CLAUDE_CONFIG_DIR={place} claude --resume {ID}")
        );
        assert!(is_one(&command));
    }

    #[test]
    fn knows_its_own_commands() {
        assert!(is_one(&format!("claude --resume {ID}")));
        assert!(!is_one("claude --resume 12"));
        assert!(!is_one("ssh web1"));
        assert!(!is_one(&format!("kubectl logs -f claude --resume {ID}x")));
    }
}
