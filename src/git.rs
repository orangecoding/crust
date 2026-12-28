//! What git knows about the directory of a tab: the branch and how much has changed.
//!
//! This happens by itself in every directory somebody enters, also in one that was just downloaded.
//! A repository can name programs git has to run, so all of those are switched off here.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub struct Repository {
    /// The directory all file names count from.
    pub top: PathBuf,
    /// Where git keeps its data.
    data: PathBuf,
}

/// Finds the repository a directory belongs to.
pub fn find(directory: &Path) -> Option<Repository> {
    directory.ancestors().find_map(|top| {
        let mut data = top.join(".git");
        // Submodules and additional worktrees have a file there that says where to look.
        if let Ok(text) = fs::read_to_string(&data) {
            data = top.join(text.strip_prefix("gitdir:")?.trim());
        }
        let top = top.to_path_buf();
        data.join("HEAD")
            .is_file()
            .then_some(Repository { top, data })
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// Name of the branch, or the beginning of the commit if there is none.
    pub branch: String,
    /// What was begun and not finished yet, such as a rebase.
    pub action: Option<&'static str>,
    /// Commits that are not at the server yet, and those that are only there.
    pub ahead: usize,
    pub behind: usize,
    pub conflicts: usize,
    pub staged: usize,
    pub changed: usize,
    pub untracked: usize,
    pub stashed: usize,
}

impl Summary {
    /// Counts one line of `git status --porcelain=v2`.
    fn read(&mut self, line: &str) {
        let mut parts = line.split(' ');
        let kind = parts.next().unwrap_or_default();
        let mut next = || parts.next().unwrap_or_default();
        match kind {
            "#" => match next() {
                "branch.ab" => {
                    let count = |s: &str| s.get(1..).and_then(|n| n.parse().ok()).unwrap_or(0);
                    (self.ahead, self.behind) = (count(next()), count(next()));
                }
                "stash" => self.stashed = next().parse().unwrap_or(0),
                _ => {}
            },
            "1" | "2" => {
                let state = next().as_bytes();
                self.staged += state.first().is_some_and(|c| *c != b'.') as usize;
                self.changed += state.get(1).is_some_and(|c| *c != b'.') as usize;
            }
            "u" => self.conflicts += 1,
            "?" => self.untracked += 1,
            _ => {}
        }
    }

    pub fn is_clean(&self) -> bool {
        self.conflicts + self.staged + self.changed + self.untracked == 0
    }

    /// The numbers behind the branch, in the notation many shell prompts use.
    pub fn numbers(&self) -> String {
        let counts = [
            ("↓", self.behind),
            ("↑", self.ahead),
            ("*", self.stashed),
            ("~", self.conflicts),
            ("+", self.staged),
            ("!", self.changed),
            ("?", self.untracked),
        ];
        let counts = counts.iter().filter(|(_, n)| *n > 0);
        let counts = counts.map(|(sign, n)| format!("{sign}{n}"));
        let action = self.action.map(String::from);
        action
            .into_iter()
            .chain(counts)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Only the branch, which takes no time.
pub fn branch(directory: &Path) -> Option<String> {
    Some(head(&find(directory)?.data)?.0)
}

/// Collects everything about the repository around a directory. Takes a few milliseconds, or
/// seconds in a huge repository. While git runs, its process id is in `pid`.
pub fn summarize(directory: &Path, pid: &AtomicI32) -> Option<Summary> {
    let repository = find(directory)?;
    // These come from the files themselves, so they are there without git as well.
    let (branch, action) = head(&repository.data)?;
    let mut summary = Summary {
        branch,
        action,
        ..Summary::default()
    };
    let Some(git) = program() else {
        return Some(summary);
    };
    let mut command = quiet(git, &repository.top);
    for name in foreign_filters(git, &repository.top) {
        command.arg("-c").arg(format!("{name}="));
    }
    command.args([
        "status",
        "--porcelain=v2",
        "--branch",
        "--show-stash",
        "--no-renames",
        // Looking into submodules would follow their settings, too.
        "--ignore-submodules=dirty",
    ]);
    let Ok(mut child) = command.stdout(Stdio::piped()).spawn() else {
        return Some(summary);
    };
    pid.store(child.id() as i32, Ordering::Release);
    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).split(b'\n').map_while(Result::ok) {
            summary.read(&String::from_utf8_lossy(&line));
        }
    }
    pid.store(0, Ordering::Release);
    let _ = child.wait();
    Some(summary)
}

fn quiet(git: &Path, top: &Path) -> Command {
    let mut command = Command::new(git);
    command
        .arg("-C")
        .arg(top)
        .args(["-c", "core.fsmonitor=false"])
        // Never write, a command in the tab may be doing that right now.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// Names of the settings by which the repository itself asks for programs to run over its files.
/// Those from the user's own configuration are fine.
fn foreign_filters(git: &Path, top: &Path) -> Vec<String> {
    let mut command = quiet(git, top);
    command.args([
        "config",
        "--null",
        "--show-scope",
        "--get-regexp",
        "^filter\\.",
    ]);
    let Ok(out) = command.output() else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split('\0');
    let mut names = Vec::new();
    while let (Some(scope), Some(setting)) = (parts.next(), parts.next()) {
        let (name, value) = setting.split_once('\n').unwrap_or((setting, ""));
        let known = value.starts_with("git-lfs ") && !value.contains([';', '&', '|', '$', '`']);
        if matches!(scope, "local" | "worktree") && !known {
            names.push(name.to_string());
        }
    }
    names
}

/// The branch, and what is going on with it.
fn head(data: &Path) -> Option<(String, Option<&'static str>)> {
    let read = |name: &str| fs::read_to_string(data.join(name)).ok();
    let short = |text: &str| {
        let text = text.trim();
        let name = text.trim_start_matches("ref: ");
        match name.strip_prefix("refs/heads/") {
            Some(branch) => branch.to_string(),
            None => name.chars().take(7).collect(),
        }
    };
    let head = short(&read("HEAD")?);
    // The branch itself only moves at the end of a rebase.
    for name in ["rebase-merge/head-name", "rebase-apply/head-name"] {
        if let Some(branch) = read(name) {
            return Some((short(&branch), Some("rebase")));
        }
    }
    let actions = [
        ("rebase-apply", "am"),
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("BISECT_LOG", "bisect"),
    ];
    let begun = actions.iter().find(|(name, _)| data.join(name).exists());
    Some((head, begun.map(|(_, action)| *action)))
}

/// The git that is installed. Without one, `/usr/bin/git` opens a window that offers to install it,
/// so that is not among the places to look.
fn program() -> Option<&'static Path> {
    static PROGRAM: OnceLock<Option<PathBuf>> = OnceLock::new();
    let places = [
        "/opt/homebrew/bin/git",
        "/usr/local/bin/git",
        "/var/db/xcode_select_link/usr/bin/git",
        "/Library/Developer/CommandLineTools/usr/bin/git",
        "/Applications/Xcode.app/Contents/Developer/usr/bin/git",
    ];
    let find = || places.iter().map(PathBuf::from).find(|p| p.is_file());
    PROGRAM.get_or_init(find).as_deref()
}

/// Decides when to ask git again.
#[derive(Default)]
pub struct Watch {
    directory: Option<PathBuf>,
    /// Something happened in the tab since the last answer.
    stale: bool,
    /// The question that is not answered yet: since when, and the process working on it.
    asked: Option<(Instant, Arc<AtomicI32>)>,
    answered: Option<Instant>,
    cost: Duration,
}

/// Shortest time between two questions, and the longest while the window is in use.
const PAUSE: Duration = Duration::from_secs(1);
const REFRESH: Duration = Duration::from_secs(10);
/// By then nobody is waiting for the answer any more.
const PATIENCE: Duration = Duration::from_secs(20);

impl Watch {
    pub fn touch(&mut self) {
        self.stale = true;
    }

    /// Returns where to put the process id if it is time to ask. `in_use` says whether somebody
    /// works with the window, and may be changing files in another one.
    pub fn ask(&mut self, directory: Option<PathBuf>, in_use: bool) -> Option<Arc<AtomicI32>> {
        if let Some((since, pid)) = &self.asked {
            let pid = pid.load(Ordering::Acquire);
            if since.elapsed() > PATIENCE && pid > 0 {
                // SAFETY: Plain system call. The process is a child nobody has waited for yet.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            return None;
        }
        let waited = self.answered.map_or(Duration::MAX, |a| a.elapsed());
        let due = match (self.stale, in_use) {
            (true, _) => PAUSE,
            (false, true) => REFRESH,
            (false, false) => Duration::MAX,
        };
        // A large repository gets a break in proportion.
        if directory == self.directory && waited < due.max(self.cost * 10) {
            return None;
        }
        self.directory = directory;
        self.stale = false;
        let pid = Arc::new(AtomicI32::new(0));
        self.asked = Some((Instant::now(), pid.clone()));
        Some(pid)
    }

    pub fn answered(&mut self) {
        if let Some((since, _)) = self.asked.take() {
            self.cost = since.elapsed();
        }
        self.answered = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let name = format!("crust-git-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Folder(path)
        }

        fn git(&self, args: &str) {
            let mut command = Command::new(program().unwrap());
            command.arg("-C").arg(&self.0).args(args.split(' '));
            for who in ["AUTHOR", "COMMITTER"] {
                command.env(format!("GIT_{who}_NAME"), "Test");
                command.env(format!("GIT_{who}_EMAIL"), "test@example.com");
            }
            command.env("GIT_CONFIG_GLOBAL", "/dev/null");
            command.output().unwrap();
        }

        fn write(&self, name: &str, text: &str) {
            fs::write(self.0.join(name), text).unwrap();
        }

        fn summary(&self) -> Summary {
            summarize(&self.0, &AtomicI32::new(0)).unwrap()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn counts_what_status_reports() {
        let mut s = Summary::default();
        for line in "# branch.oid 1234\n# branch.head main\n# branch.ab +2 -31\n# stash 4\n\
            1 M. N... a\n1 .M N... b\n1 MM N... c\n2 R. N... d\nu UU N... e\n? f\n? g"
            .lines()
        {
            s.read(line);
        }
        assert_eq!(s.numbers(), "↓31 ↑2 *4 ~1 +3 !2 ?2");
        assert!(!s.is_clean());
        s = Summary {
            action: Some("merge"),
            ahead: 1,
            ..Summary::default()
        };
        assert_eq!(s.numbers(), "merge ↑1");
        assert!(s.is_clean());
    }

    #[test]
    fn follows_a_repository() {
        let f = Folder::new("follow");
        assert!(summarize(&f.0, &AtomicI32::new(0)).is_none());
        f.git("init -b feature/one");
        assert_eq!(f.summary().branch, "feature/one");
        f.write("a", "1\n");
        f.write("b", "1\n");
        assert_eq!(f.summary().numbers(), "?2");
        f.git("add a");
        assert_eq!(f.summary().numbers(), "+1 ?1");
        f.git("add b");
        f.git("commit -m first");
        assert!(f.summary().is_clean());
        f.write("a", "23\n");
        assert_eq!(f.summary().numbers(), "!1");
        f.git("stash");
        assert_eq!(f.summary().numbers(), "*1");

        fs::create_dir_all(f.0.join("deep/down")).unwrap();
        let below = summarize(&f.0.join("deep/down"), &AtomicI32::new(0));
        assert_eq!(below.unwrap().branch, "feature/one");
        assert_eq!(find(&f.0.join("deep")).unwrap().top, f.0);

        f.git("checkout --detach");
        assert_eq!(f.summary().branch.len(), 7);
    }

    #[test]
    fn unfinished_work_shows() {
        let f = Folder::new("merge");
        f.git("init -b main");
        f.write("a", "1\n");
        f.git("add a");
        f.git("commit -m one");
        f.git("checkout -b side");
        f.write("a", "2\n");
        f.git("commit -am two");
        f.git("checkout main");
        f.write("a", "3\n");
        f.git("commit -am three");
        f.git("merge side");
        assert_eq!(f.summary().numbers(), "merge ~1");
        f.git("merge --abort");
        f.git("checkout side");
        f.git("rebase main");
        let s = f.summary();
        assert_eq!((s.branch.as_str(), s.action), ("side", Some("rebase")));
    }

    #[test]
    fn additional_worktrees_count_as_well() {
        let f = Folder::new("worktree");
        f.git("init -b main");
        f.git("commit --allow-empty -m one");
        f.git("worktree add -b other sub");
        let s = summarize(&f.0.join("sub"), &AtomicI32::new(0)).unwrap();
        assert_eq!(s.branch, "other");
    }

    #[test]
    fn a_repository_cannot_run_programs() {
        let f = Folder::new("evil");
        f.git("init -b main");
        f.write("a.txt", "1\n");
        f.git("add a.txt");
        f.git("commit -m one");
        let trap = f.0.join("trap.sh");
        let mark = f.0.join("mark");
        let script = format!("#!/bin/sh\necho x >> '{}'\ncat\n", mark.display());
        f.write("trap.sh", &script);
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&trap, fs::Permissions::from_mode(0o755)).unwrap();
        let trap = trap.display();
        f.git(&format!("config core.fsmonitor {trap}"));
        f.git(&format!("config filter.evil.clean {trap}"));
        f.git("config filter.evil.required true");
        f.write(".gitattributes", "*.txt filter=evil\n");
        // As long as before, so that git has to look inside.
        f.write("a.txt", "2\n");

        assert_eq!(f.summary().changed, 1);
        assert!(!mark.exists(), "the repository started a program");
        // The same without the precautions, to be sure that the trap works.
        f.git("status");
        assert!(mark.exists());
    }

    #[test]
    fn asks_no_more_often_than_useful() {
        let mut w = Watch::default();
        let (a, b) = (Some(PathBuf::from("/a")), Some(PathBuf::from("/b")));
        assert!(w.ask(a.clone(), true).is_some());
        assert!(w.ask(b.clone(), true).is_none(), "still busy");
        w.answered();
        assert!(w.ask(a.clone(), true).is_none(), "nothing happened");
        w.touch();
        assert!(w.ask(a.clone(), true).is_none(), "too soon");
        assert!(w.ask(b, true).is_some(), "another directory");
        w.answered();
        w.answered = Some(Instant::now() - Duration::from_secs(2));
        w.touch();
        let b = w.directory.clone();
        w.cost = Duration::from_secs(1);
        assert!(w.ask(b.clone(), true).is_none(), "expensive");
        w.cost = Duration::ZERO;
        assert!(w.ask(b, true).is_some());
    }
}
