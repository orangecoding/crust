//! What git knows about the directory of a tab: the branch and how much has changed.
//!
//! This happens by itself in every directory somebody enters, also in one that was just downloaded.
//! A repository can name programs git has to run, so all of those are switched off here.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::limits;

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
        if let Some(text) = read(&data) {
            data = top.join(text.strip_prefix("gitdir:")?.trim());
        }
        let top = top.to_path_buf();
        data.join("HEAD")
            .is_file()
            .then_some(Repository { top, data })
    })
}

/// The text of a file that belongs to a repository, all of which are short. Anything else of that
/// name, such as a pipe, could keep whoever reads it waiting forever.
fn read(path: &Path) -> Option<String> {
    const LONG: u64 = 0x10000;
    let about = fs::metadata(path).ok()?;
    let is_short = about.is_file() && about.len() < LONG;
    is_short.then(|| fs::read_to_string(path).ok())?
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// The repository all of this is about.
    pub top: PathBuf,
    /// Name of the branch, or the beginning of the commit if there is none.
    pub branch: String,
    /// What was begun and not finished yet, such as a rebase.
    pub action: Option<&'static str>,
    /// Git could not say what has changed, so the numbers mean nothing.
    pub is_unknown: bool,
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
                // The files know better which branch will get the result.
                "branch.oid" | "branch.head" if self.action == Some("rebase") => {}
                "branch.oid" => self.branch = next().chars().take(7).collect(),
                // Comes after the commit, and replaces it if there is a branch.
                "branch.head" => match next() {
                    "(detached)" => {}
                    name => self.branch = name.into(),
                },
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
        !self.is_unknown && self.conflicts + self.staged + self.changed + self.untracked == 0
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
        let counts = counts.iter().filter(|(_, n)| *n > 0 && !self.is_unknown);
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
    let (branch, _) = head(&find(directory)?.data)?;
    (!branch.is_empty()).then_some(branch)
}

/// Collects everything about the repository around a directory. Takes a few milliseconds, or
/// seconds in a huge repository. Git is ended when the patience is over.
pub fn summarize(directory: &Path, patience: Duration) -> Option<Summary> {
    let until = Instant::now() + patience;
    let repository = find(directory)?;
    // These come from the files themselves, so they are there without git as well.
    let (branch, action) = head(&repository.data)?;
    let mut summary = Summary {
        branch,
        action,
        is_unknown: true,
        ..Summary::default()
    };
    if let Some(answer) = program().and_then(|git| status(git, &repository.top, until)) {
        summary.is_unknown = false;
        for line in answer.split(|b| *b == b'\n') {
            summary.read(&String::from_utf8_lossy(line));
        }
    }
    summary.top = repository.top;
    (!summary.branch.is_empty()).then_some(summary)
}

/// What git says about the files, or `None` if it cannot or must not be asked.
fn status(git: &Path, top: &Path, until: Instant) -> Option<Vec<u8>> {
    let names = foreign_programs(git, top, until)?;
    let mut command = quiet(git, top);
    switch_off(&mut command, &names, settings_around());
    command.args([
        "status",
        "--porcelain=v2",
        "--branch",
        "--show-stash",
        "--no-renames",
        // Looking into submodules would follow their settings, too.
        "--ignore-submodules=dirty",
    ]);
    limits::output(&mut command, until)
}

fn quiet(git: &Path, top: &Path) -> Command {
    let mut command = Command::new(git);
    command
        .arg("-C")
        .arg(top)
        .args(["-c", "core.fsmonitor=false"])
        .env("PATH", path(&env::var_os("PATH").unwrap_or_default()))
        // Never write, a command in the tab may be doing that right now.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// Where git finds the filters of the user, such as Git LFS. An app does not get to see the PATH of
/// the shell, so the usual places come behind its own. A relative one would lead into the repository.
fn path(own: &OsStr) -> OsString {
    let usual = ["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from);
    let own = env::split_paths(own).filter(|place| place.is_absolute());
    env::join_paths(own.chain(usual)).unwrap_or_default()
}

/// How many settings there are in the environment Crust was started with.
fn settings_around() -> usize {
    let count = env::var("GIT_CONFIG_COUNT").ok();
    count.and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// Empties settings. They go through the environment, because on the command line a name ends at
/// the first `=`. Those that are there already keep their places.
fn switch_off(command: &mut Command, names: &[Vec<u8>], around: usize) {
    for (i, name) in names.iter().enumerate() {
        let i = around + i;
        command.env(format!("GIT_CONFIG_KEY_{i}"), OsStr::from_bytes(name));
        command.env(format!("GIT_CONFIG_VALUE_{i}"), "");
    }
    let count = around + names.len();
    command.env("GIT_CONFIG_COUNT", count.to_string());
}

/// What `git lfs install --local` writes into the settings of a repository. Nothing else that looks
/// similar is harmless, since a shell runs it.
const LFS: [(&[u8], &[u8]); 6] = [
    (b"filter.lfs.clean", b"git-lfs clean -- %f"),
    (b"filter.lfs.smudge", b"git-lfs smudge -- %f"),
    (b"filter.lfs.smudge", b"git-lfs smudge --skip -- %f"),
    (b"filter.lfs.process", b"git-lfs filter-process"),
    (b"filter.lfs.process", b"git-lfs filter-process --skip"),
    (b"filter.lfs.required", b"true"),
];

/// Names of the settings by which the repository itself asks for programs to run over its files.
/// Those from the user's own configuration are fine. `None` if nobody can say what there is, or if
/// it cannot be switched off.
fn foreign_programs(git: &Path, top: &Path, until: Instant) -> Option<Vec<Vec<u8>>> {
    // Before 2.31, git did not look for settings in the environment. This one tells.
    const PROBE: &[u8] = b"crust.probe";
    let mut command = quiet(git, top);
    switch_off(&mut command, &[PROBE.to_vec()], settings_around());
    command.args(["config", "--null", "--show-scope", "--list"]);
    let out = limits::output(&mut command, until)?;
    let mut parts = out.split(|b| *b == 0);
    let mut names = Vec::new();
    let mut is_heard = false;
    while let (Some(scope), Some(setting)) = (parts.next(), parts.next()) {
        if matches!(scope, b"system" | b"global" | b"command") {
            is_heard |= scope == b"command" && setting.starts_with(PROBE);
            continue;
        }
        let mut lines = setting.split(|b| *b == b'\n');
        let name = lines.next().unwrap_or_default();
        let value = setting.get(name.len() + 1..).unwrap_or_default();
        // Git LFS reads the settings line by line, so one of them can hide in the value of another.
        let is_lfs = |line: &[u8]| line.to_ascii_lowercase().starts_with(b"lfs.");
        if lines.skip(1).any(is_lfs) {
            return None;
        }
        // Such as `lfs.extension.<name>.clean`, which Git LFS runs. Not every version of it cares
        // about upper and lower case there, but all of them about the number of parts.
        let has_parts = name.iter().filter(|b| **b == b'.').count() > 2;
        let is_filter = name.starts_with(b"filter.") && !LFS.contains(&(name, value));
        if is_filter || is_lfs(name) && has_parts {
            names.push(name.to_vec());
        }
    }
    (names.is_empty() || is_heard).then_some(names)
}

/// The branch, and what is going on with it. The name is empty if only git itself can tell.
fn head(data: &Path) -> Option<(String, Option<&'static str>)> {
    let read = |name: &str| read(&data.join(name));
    let short = |text: &str| {
        let text = text.trim();
        let name = text.trim_start_matches("ref: ");
        match name.strip_prefix("refs/heads/") {
            // A stand-in for programs that do not know the format with tables instead of files.
            Some(".invalid") => String::new(),
            Some(branch) => branch.to_string(),
            None => name.chars().take(7).collect(),
        }
    };
    let head = short(&read("HEAD")?);
    // The branch itself only moves at the end of a rebase.
    for begun in ["rebase-merge", "rebase-apply"] {
        if let Some(name) = read(&format!("{begun}/head-name")) {
            // Without a branch there are only words in it, but the commit is known.
            let start = match name.starts_with("refs/heads/") {
                true => Some(name),
                false => read(&format!("{begun}/orig-head")),
            };
            let start = start.map_or(head, |start| short(&start));
            return Some((start, Some("rebase")));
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

/// Decides when to ask git again, and keeps what it has said.
#[derive(Default)]
pub struct Watch {
    /// The one of the last question.
    directory: Option<PathBuf>,
    /// Something happened in the tab since the last answer.
    stale: bool,
    /// The question that is not answered yet, and since when.
    asked: Option<(PathBuf, Instant)>,
    /// Directories where a question never came back, for example on a network drive that is gone.
    lost: Vec<PathBuf>,
    /// The latest answers, newest first.
    known: Vec<Known>,
    /// A directory nothing is known about, and since when it is shown.
    new: Option<(PathBuf, Instant)>,
}

#[derive(Clone)]
struct Known {
    directory: PathBuf,
    summary: Option<Summary>,
    answered: Instant,
    cost: Duration,
}

/// Shortest time between two questions, and the longest while the window is in use.
const PAUSE: Duration = Duration::from_secs(1);
const REFRESH: Duration = Duration::from_secs(10);
/// By then nobody is waiting for the answer any more.
pub const PATIENCE: Duration = Duration::from_secs(20);
/// Most answers are there by then.
pub const MOMENT: Duration = Duration::from_millis(300);
/// So many directories are remembered.
const DIRECTORIES: usize = 50;

impl Watch {
    pub fn touch(&mut self) {
        self.stale = true;
    }

    /// What there is to show for a directory right now: what git said the last time, or nothing.
    /// `None` during the first moment in a new one. The answer is about to come, and going blank
    /// until then would only flicker.
    pub fn last(&mut self, directory: Option<&Path>) -> Option<Option<Summary>> {
        let Some(directory) = directory else {
            return Some(None);
        };
        if let Some(known) = self.about(directory) {
            return Some(known.summary.clone());
        }
        match &self.new {
            Some((new, since)) if new == directory => (since.elapsed() >= MOMENT).then_some(None),
            _ => {
                self.new = Some((directory.to_path_buf(), Instant::now()));
                let known = self.around(directory)?;
                let summary = known.summary.clone();
                self.known.insert(0, known);
                Some(summary)
            }
        }
    }

    fn about(&self, directory: &Path) -> Option<&Known> {
        self.known.iter().find(|k| k.directory == directory)
    }

    /// What is known about the repository around a directory, from another one in it.
    fn around(&self, directory: &Path) -> Option<Known> {
        let tops = self.known.iter().filter_map(|k| {
            let top = &k.summary.as_ref()?.top;
            directory.starts_with(top).then_some((k, top))
        });
        let (known, _) = tops.max_by_key(|(_, top)| top.as_os_str().len())?;
        // There may be one of its own in between. Git is about to tell, and looking for it here could
        // take forever on a network drive that is gone.
        Some(Known {
            directory: directory.to_path_buf(),
            ..known.clone()
        })
    }

    /// Returns true if it is time to ask. Then somebody has to call `answered` later. `in_use` says
    /// whether somebody works with the window, and may be changing files in another one.
    pub fn ask(&mut self, directory: &Path, in_use: bool) -> bool {
        self.give_up();
        if self.asked.is_some() || self.lost.iter().any(|lost| lost == directory) {
            return false;
        }
        let known = self.about(directory);
        let waited = known.map_or(Duration::MAX, |k| k.answered.elapsed());
        let cost = known.map_or(Duration::ZERO, |k| k.cost);
        let due = match (self.stale, in_use) {
            (true, _) => PAUSE,
            (false, true) => REFRESH,
            (false, false) => Duration::MAX,
        };
        // A large repository gets a break in proportion. Another tab or directory does not have to
        // wait, unless git came to no end there.
        let due = match self.directory.as_deref() == Some(directory) {
            true => due.max(cost * 10),
            false if cost >= PATIENCE => cost * 10,
            false => Duration::ZERO,
        };
        if waited < due {
            return false;
        }
        self.directory = Some(directory.to_path_buf());
        self.stale = false;
        self.asked = Some((directory.to_path_buf(), Instant::now()));
        true
    }

    /// Makes room for other questions if one does not come back. Git itself is ended before that, so
    /// its thread hangs in a file, and another one would only do the same.
    fn give_up(&mut self) {
        let is_over = |asked: &mut (PathBuf, Instant)| asked.1.elapsed() > PATIENCE + PAUSE;
        if let Some((directory, since)) = self.asked.take_if(is_over) {
            let last = self.about(&directory).and_then(|k| k.summary.clone());
            let unknown = last.map(|summary| Summary {
                is_unknown: true,
                ..summary
            });
            self.lost.push(directory.clone());
            self.learn(directory, unknown, since.elapsed());
        }
    }

    /// An answer that comes too late does not count.
    pub fn answered(&mut self, directory: &Path, summary: Option<Summary>) {
        self.lost.retain(|lost| lost != directory);
        if let Some((directory, since)) = self.asked.take_if(|(asked, _)| asked == directory) {
            self.learn(directory, summary, since.elapsed());
        }
    }

    fn learn(&mut self, directory: PathBuf, summary: Option<Summary>, cost: Duration) {
        self.known.retain(|k| k.directory != directory);
        // The other directories of a repository are on the same branch.
        if let Some(summary) = &summary {
            let others = self.known.iter_mut().filter_map(|k| k.summary.as_mut());
            for other in others.filter(|other| other.top == summary.top) {
                *other = summary.clone();
            }
        }
        let known = Known {
            directory,
            summary,
            answered: Instant::now(),
            cost,
        };
        self.known.insert(0, known);
        self.known.truncate(DIRECTORIES);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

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

        fn write_program(&self, name: &str, script: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        }

        /// Something that keeps everybody waiting who reads it.
        fn write_pipe(&self, name: &str) {
            let path = self.0.join(name);
            let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o644) }, 0);
        }

        fn summary(&self) -> Summary {
            summarize(&self.0, PATIENCE).unwrap()
        }

        /// The beginning of a commit, as git itself writes it.
        fn commit(&self, name: &str) -> String {
            let mut command = quiet(program().unwrap(), &self.0);
            command.args(["rev-parse", "--short=7", name]);
            let out = command.output().unwrap().stdout;
            String::from_utf8(out).unwrap().trim().into()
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
        assert_eq!(s.branch, "main");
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
        assert!(summarize(&f.0, PATIENCE).is_none());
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
        let below = summarize(&f.0.join("deep/down"), PATIENCE);
        assert_eq!(below.unwrap().branch, "feature/one");
        assert_eq!(find(&f.0.join("deep")).unwrap().top, f.0);

        f.git("checkout --detach");
        assert_eq!(f.summary().branch, f.commit("HEAD"));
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
        f.git("rebase --abort");
        // Without a branch it is the commit it began with.
        f.git("checkout --detach side");
        for kind in ["--merge", "--apply"] {
            f.git(&format!("rebase {kind} main"));
            let s = f.summary();
            assert_eq!(s.numbers(), "rebase ~1", "{kind}");
            assert_eq!(s.branch, f.commit("side"), "{kind}");
            f.git("rebase --abort");
        }
    }

    #[test]
    fn additional_worktrees_count_as_well() {
        let f = Folder::new("worktree");
        f.git("init -b main");
        f.git("commit --allow-empty -m one");
        f.git("worktree add -b other sub");
        let s = summarize(&f.0.join("sub"), PATIENCE).unwrap();
        assert_eq!(s.branch, "other");
    }

    #[test]
    fn a_repository_cannot_run_programs() {
        let f = Folder::new("evil");
        f.git("init -b main");
        f.write("a.txt", "1\n");
        f.git("add a.txt");
        f.git("commit -m one");
        // As long as before, so that git has to look inside.
        f.write("a.txt", "2\n");
        let mark = f.0.join("mark");
        let trap = f.write_program("trap.sh", &format!("echo x >> '{}'\ncat", mark.display()));
        let (trap, mark) = (trap.to_str().unwrap(), mark.as_path());
        let usual = fs::read(f.0.join(".git/config")).unwrap();
        let filter = |name: &[u8], setting: &str| {
            let setting = setting.replace("TRAP", trap);
            let setting = setting.replace("MARK", mark.to_str().unwrap());
            let config = [b"[filter \"", name, b"\"]\n", setting.as_bytes(), b"\n"].concat();
            (config, [b"*.txt filter=", name, b"\n"].concat())
        };
        for (config, attributes) in [
            (format!("[core]\nfsmonitor = {trap}\n").into(), Vec::new()),
            filter(b"evil", "clean = TRAP\nrequired = true"),
            filter(b"evil", "process = TRAP"),
            filter(b"e=vil", "clean = TRAP"),
            filter(b"e\xffvil", "clean = TRAP"),
            filter(b"lfs", r#"clean = "git-lfs clean -- %f; TRAP""#),
            filter(b"lfs", r#"clean = "git-lfs clean -- %f\nTRAP""#),
            filter(b"lfs", r#"clean = "git-lfs clean -- %f > MARK""#),
        ] {
            fs::write(f.0.join(".git/config"), [&usual[..], &config].concat()).unwrap();
            fs::write(f.0.join(".gitattributes"), attributes).unwrap();
            let config = String::from_utf8_lossy(&config);
            let s = f.summary();
            assert!(!mark.exists(), "the repository started a program: {config}");
            assert_eq!((s.changed, s.is_unknown), (1, false), "{config}");
            // The same without the precautions, to be sure that the trap works.
            f.git("status");
            assert!(mark.exists(), "{config}");
            fs::remove_file(mark).unwrap();
        }

        // If nobody knows what would run, nothing does.
        let (config, attributes) = filter(b"evil", "clean = TRAP");
        fs::write(f.0.join(".git/config"), [&usual[..], &config].concat()).unwrap();
        fs::write(f.0.join(".gitattributes"), attributes).unwrap();
        let real = program().unwrap().display();
        let silent = format!("case \"$*\" in *' config '*) exit 1 ;; esac\nexec '{real}' \"$@\"");
        let old = format!("unset GIT_CONFIG_COUNT\nexec '{real}' \"$@\"");
        for (name, script) in [("silent", silent), ("old", old)] {
            let git = f.write_program(name, &script);
            let until = Instant::now() + PATIENCE;
            assert_eq!(status(&git, &f.0, until), None, "{name}");
            assert!(!mark.exists(), "{name}");
            quiet(&git, &f.0).arg("status").output().unwrap();
            assert!(mark.exists(), "{name}");
            fs::remove_file(mark).unwrap();
        }
    }

    #[test]
    fn git_lfs_works_without_programs_of_the_repository() {
        let f = Folder::new("lfs");
        f.git("init -b main");
        f.write("a.txt", "1\n");
        f.git("add a.txt");
        f.git("commit -m one");
        f.write("a.txt", "2\n");
        f.write(".gitattributes", "*.txt filter=lfs\n");
        let [mark, used] = ["mark", "used"].map(|name| f.0.join(name));
        let trap = f.write_program("trap", &format!("echo x >> '{}'", mark.display()));
        // Takes the settings apart line by line, and runs what the last one says, like the real one.
        let lfs = r#"echo x >> 'USED'
git config --list | {
    while IFS='=' read -r name program; do
        case $name in lfs.extension.*.clean) last=$program ;; esac
    done
    $last </dev/null
}
cat"#;
        f.write_program("bin/git-lfs", &lfs.replace("USED", used.to_str().unwrap()));
        let git = format!(
            "export GIT_CONFIG_GLOBAL='{0}/user' PATH=\"{0}/bin:$PATH\"\nexec '{1}' \"$@\"",
            f.0.display(),
            program().unwrap().display()
        );
        let git = f.write_program("bin/git", &git);
        let installed = "[filter \"lfs\"]\nclean = git-lfs clean -- %f\nrequired = true\n";
        let usual = fs::read_to_string(f.0.join(".git/config")).unwrap();
        let trap = trap.display();
        let extension = format!("[lfs \"extension.evil\"]\nclean = {trap}\n");
        let hidden = format!("[a]\nb = \"c\\nlfs.extension.evil.clean={trap}\"\n");
        // For the user or only for this repository.
        for (user, here) in [(installed, ""), ("", installed)] {
            f.write("user", user);
            for (evil, is_asked) in [("", true), (&extension, true), (&hidden, false)] {
                f.write(".git/config", &format!("{usual}{here}{evil}"));
                let answer = status(&git, &f.0, Instant::now() + PATIENCE);
                let changed = answer.map(|a| String::from_utf8(a).unwrap().contains("1 .M "));
                assert_eq!(changed, is_asked.then_some(true), "{here}{evil}");
                assert_eq!(used.exists(), is_asked, "{here}{evil}");
                assert!(!mark.exists(), "the repository started a program: {evil}");
                let _ = fs::remove_file(&used);
                if !evil.is_empty() {
                    quiet(&git, &f.0).arg("status").output().unwrap();
                    assert!(mark.exists(), "{evil}");
                    fs::remove_file(&mark).unwrap();
                    fs::remove_file(&used).unwrap();
                }
            }
        }
    }

    #[test]
    fn settings_from_outside_stay() {
        let f = Folder::new("outside");
        let mut command = quiet(program().unwrap(), &f.0);
        command.env("GIT_CONFIG_KEY_0", "user.name");
        command.env("GIT_CONFIG_VALUE_0", "Me");
        switch_off(&mut command, &[b"filter.a=b.clean".to_vec()], 1);
        let out = command.args(["config", "--list"]).output().unwrap().stdout;
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("user.name=Me\n"), "{out}");
        assert!(out.contains("filter.a=b.clean=\n"), "{out}");
        assert_eq!(
            path(OsStr::new("/usr/bin:bin::/bin")),
            "/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin"
        );
    }

    #[test]
    fn a_git_that_fails_is_not_clean() {
        let f = Folder::new("fails");
        f.git("init -b main");
        f.git("commit --allow-empty -m one");
        assert!(f.summary().is_clean());
        f.write("new", "1\n");
        f.write(".git/index", "nonsense");
        let s = f.summary();
        assert!(s.is_unknown && !s.is_clean());
        assert_eq!((s.branch.as_str(), s.numbers().as_str()), ("main", ""));
        fs::remove_file(f.0.join(".git/index")).unwrap();
        assert_eq!(f.summary().numbers(), "?1");
        // It waits for a file without an end.
        f.git("config include.path pipe");
        f.write_pipe(".git/pipe");
        let started = Instant::now();
        let s = summarize(&f.0, Duration::from_millis(200)).unwrap();
        assert!(s.is_unknown && s.branch == "main");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn reads_only_files() {
        let f = Folder::new("pipe");
        f.git("init -b main");
        fs::create_dir_all(f.0.join("sub")).unwrap();
        f.write_pipe("sub/.git");
        fs::create_dir_all(f.0.join(".git/rebase-merge")).unwrap();
        f.write_pipe(".git/rebase-merge/head-name");
        let (tell, heard) = std::sync::mpsc::channel();
        let sub = f.0.join("sub");
        std::thread::spawn(move || tell.send(branch(&sub)));
        let answer = heard.recv_timeout(Duration::from_secs(10));
        assert_eq!(answer.expect("it waits").as_deref(), Some("main"));
    }

    #[test]
    fn git_knows_the_branch_if_the_files_do_not() {
        let f = Folder::new("tables");
        f.git("init --ref-format=reftable -b main");
        if !f.0.join(".git/reftable").exists() {
            return; // Only since 2.45.
        }
        assert_eq!(branch(&f.0), None);
        assert_eq!(f.summary().branch, "main");
        f.write("a", "1\n");
        f.git("add a");
        f.git("commit -m one");
        f.git("checkout -b feature/one");
        assert_eq!(f.summary().branch, "feature/one");
        f.write("a", "2\n");
        f.git("commit -am two");
        f.git("checkout main");
        f.write("a", "3\n");
        f.git("commit -am three");
        f.git("checkout --detach");
        assert_eq!(f.summary().branch, f.commit("main"));
        f.git("checkout feature/one");
        f.git("rebase main");
        let s = f.summary();
        assert_eq!(
            (s.branch.as_str(), s.action),
            ("feature/one", Some("rebase"))
        );
        // Without an answer there is not even a name.
        f.write(".git/index", "nonsense");
        fs::remove_dir_all(f.0.join(".git/rebase-merge")).unwrap();
        assert_eq!(summarize(&f.0, PATIENCE), None);
    }

    fn on(branch: &str, top: &str) -> Option<Summary> {
        Some(Summary {
            branch: branch.into(),
            top: top.into(),
            ..Summary::default()
        })
    }

    #[test]
    fn asks_no_more_often_than_useful() {
        let mut w = Watch::default();
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        assert!(w.ask(a, true));
        assert!(!w.ask(b, true), "still busy");
        w.answered(a, None);
        assert!(!w.ask(a, true), "nothing happened");
        w.touch();
        assert!(!w.ask(a, true), "too soon");
        assert!(w.ask(b, true), "another directory");
        w.answered(b, None);
        w.known[0].answered -= Duration::from_secs(2);
        w.touch();
        w.known[0].cost = Duration::from_secs(1);
        assert!(!w.ask(b, true), "expensive");
        w.known[0].cost = Duration::ZERO;
        assert!(w.ask(b, true));
    }

    #[test]
    fn a_question_that_hangs_does_not_stop_the_others() {
        let mut w = Watch::default();
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        assert!(w.ask(a, true));
        w.answered(a, on("main", "/a"));
        w.touch();
        w.known[0].answered -= Duration::from_secs(2);
        assert!(w.ask(a, true));
        w.asked.as_mut().unwrap().1 -= Duration::from_secs(15);
        assert!(!w.ask(b, true), "it may still come");
        w.asked.as_mut().unwrap().1 -= Duration::from_secs(15);
        assert!(w.ask(b, true));
        let last = w.last(Some(a)).unwrap().unwrap();
        assert!(last.is_unknown && last.branch == "main");

        // Too late, and not the answer to the question that waits now.
        w.answered(a, on("late", "/a"));
        assert_eq!(w.last(Some(a)), Some(Some(last)));
        assert!(!w.ask(a, true), "still busy with the other one");
        w.answered(b, None);
        assert!(!w.ask(a, true), "it needs a rest after that");
        w.known[1].answered -= Duration::from_secs(400);
        assert!(w.ask(a, true));

        // As long as its thread hangs, it does not get another one.
        w.asked.as_mut().unwrap().1 -= Duration::from_secs(30);
        assert!(w.ask(b, true));
        w.answered(b, None);
        w.known[1].answered -= Duration::from_secs(4000);
        assert!(!w.ask(a, true));
        w.answered(a, None);
        assert!(w.ask(a, true));
    }

    #[test]
    fn shows_what_is_known_about_a_directory() {
        let f = Folder::new("shows");
        let top = f.0.to_str().unwrap();
        for folder in ["deep/down", "own/src"] {
            fs::create_dir_all(f.0.join(folder)).unwrap();
        }
        let mut w = Watch::default();
        let answer = |w: &mut Watch, directory: &Path, summary: Option<Summary>| {
            assert!(w.ask(directory, true));
            w.answered(directory, summary);
        };
        assert_eq!(w.last(None), Some(None), "on a server, for example");
        assert_eq!(w.last(Some(&f.0)), None, "wait for the answer");
        answer(&mut w, &f.0, on("main", top));
        assert_eq!(w.last(Some(&f.0)), Some(on("main", top)));

        // The same repository has the same branch, in every directory.
        let down = f.0.join("deep/down");
        assert_eq!(w.last(Some(&down)), Some(on("main", top)));
        answer(&mut w, &down, on("side", top));
        assert_eq!(w.last(Some(&f.0)), Some(on("side", top)));

        // Nobody has been here before.
        let new = Path::new("/new");
        assert_eq!(w.last(Some(new)), None);
        w.new.as_mut().unwrap().1 -= MOMENT;
        assert_eq!(w.last(Some(new)), Some(None), "it takes too long");

        // This is another one, which only git can tell. Until then it looks like the one around it.
        let own = f.0.join("own/src");
        assert_eq!(w.last(Some(&own)), Some(on("side", top)));
        let inside = on("own", f.0.join("own").to_str().unwrap());
        answer(&mut w, &own, inside.clone());
        assert_eq!(w.last(Some(&own)), Some(inside));
        assert_eq!(w.last(Some(&f.0)), Some(on("side", top)));

        for i in 0..2 * DIRECTORIES {
            answer(&mut w, Path::new(&format!("/{i}")), None);
        }
        assert_eq!(w.known.len(), DIRECTORIES);
    }
}
