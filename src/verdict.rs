//! Tells whether a command only reads, before the user runs it.
//!
//! The assistant has no say in this. What counts is a fixed list, and whatever is not on it may
//! change something: unknown programs, unknown options of dangerous ones, and everything the shell
//! would have to run or fill in first.

use crate::kube;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    Reads,
    /// Nobody knows.
    Unknown,
    ChangesFiles,
    /// With the name of the cluster, if that is known.
    ChangesCluster(Option<String>),
    DeletesFiles,
}

impl Verdict {
    /// `cluster` is where kubectl would go without being told.
    pub fn of(command: &str, cluster: Option<&str>) -> Verdict {
        let Some(parts) = parts(command) else {
            return Verdict::Unknown;
        };
        let judge = |part: &Part| {
            let verdict = judge(&part.words, cluster);
            if part.writes {
                verdict.max(Verdict::ChangesFiles)
            } else {
                verdict
            }
        };
        parts.iter().map(judge).max().unwrap_or(Verdict::Unknown)
    }

    pub fn only_reads(&self) -> bool {
        *self == Verdict::Reads
    }

    pub fn text(&self) -> String {
        match self {
            Verdict::Reads => "only reads".into(),
            Verdict::Unknown => "may change something".into(),
            Verdict::ChangesFiles => "changes files".into(),
            Verdict::ChangesCluster(Some(name)) => format!("changes {name}"),
            Verdict::ChangesCluster(None) => "changes the cluster".into(),
            Verdict::DeletesFiles => "deletes files".into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Word {
    text: String,
    /// The shell fills in something nobody knows yet.
    is_open: bool,
}

/// One of several commands in a line.
#[derive(Debug, Default)]
struct Part {
    words: Vec<Word>,
    /// Its output goes to a file.
    writes: bool,
}

/// Takes a line apart like a shell. `None` if there is anything in it that runs or means more than
/// it says.
fn parts(line: &str) -> Option<Vec<Part>> {
    let mut parts = Vec::new();
    let mut part = Part::default();
    let mut word: Option<Word> = None;
    // The next word is where the output goes.
    let mut target = false;
    let mut chars = line.trim().chars().peekable();
    let finish = |word: &mut Option<Word>, part: &mut Part, target: &mut bool| {
        let Some(word) = word.take() else { return };
        if std::mem::take(target) {
            part.writes |= word.is_open || word.text != "/dev/null";
        } else {
            part.words.push(word);
        }
    };
    while let Some(c) = chars.next() {
        let next = chars.peek().copied();
        match c {
            '\'' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.text.push(c),
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '`' | '!' => return None,
                        '\\' => word.text.push(chars.next()?),
                        '$' => variable(&mut chars, word)?,
                        c => word.text.push(c),
                    }
                }
            }
            '\\' => word.get_or_insert_default().text.push(chars.next()?),
            '$' => variable(&mut chars, word.get_or_insert_default())?,
            // The shell runs these itself, or replaces them.
            '`' | '(' | ')' | '\n' => return None,
            '!' if word.is_none() || next.is_none_or(|c| !c.is_whitespace() && c != '=') => {
                return None;
            }
            '#' if word.is_none() => return None,
            '{' if next == Some('}') => {
                chars.next();
                word.get_or_insert_default().text.push_str("{}");
            }
            '{' => {
                let word = word.get_or_insert_default();
                word.text.push(c);
                word.is_open = true;
            }
            ' ' | '\t' => finish(&mut word, &mut part, &mut target),
            '>' => {
                // The number of an output, not an argument.
                let number = |w: &Word| w.text.chars().all(|c| c.is_ascii_digit());
                if word.as_ref().is_some_and(number) {
                    word = None;
                }
                finish(&mut word, &mut part, &mut target);
                if next == Some('>') {
                    chars.next();
                }
                match chars.peek() {
                    Some('&') => {
                        chars.next();
                        let to: String = std::iter::from_fn(|| {
                            chars.next_if(|c| !c.is_whitespace() && !";|&<>".contains(*c))
                        })
                        .collect();
                        part.writes |= !matches!(to.as_str(), "1" | "2" | "-");
                    }
                    Some('(' | '!' | '|') => return None,
                    _ => target = true,
                }
            }
            '<' => {
                finish(&mut word, &mut part, &mut target);
                if matches!(next, Some('<' | '(' | '&' | '>')) {
                    return None;
                }
            }
            ';' | '|' | '&' => {
                finish(&mut word, &mut part, &mut target);
                if c == '&' && next == Some('>') {
                    // `&> file`
                    continue;
                }
                if c != ';' && (next == Some(c) || c == '|' && next == Some('&')) {
                    chars.next();
                }
                if target || part.words.is_empty() {
                    return None;
                }
                parts.push(std::mem::take(&mut part));
            }
            c if c.is_control() => return None,
            c => word.get_or_insert_default().text.push(c),
        }
    }
    finish(&mut word, &mut part, &mut target);
    if target {
        return None;
    }
    if !part.words.is_empty() || part.writes {
        parts.push(part);
    }
    Some(parts)
}

/// Behind a dollar sign.
fn variable(chars: &mut std::iter::Peekable<std::str::Chars>, word: &mut Word) -> Option<()> {
    let is_name = |c: &char| c.is_ascii_alphanumeric() || *c == '_';
    match chars.peek() {
        Some('(' | '\'' | '"' | '[') => return None,
        Some('{') => {
            chars.next();
            while chars.next_if(is_name).is_some() {}
            if chars.next() != Some('}') {
                return None;
            }
        }
        Some(c) if is_name(c) || "?$!#*@-".contains(*c) => {
            chars.next();
            while chars.next_if(is_name).is_some() {}
        }
        // The end of a line in a pattern.
        _ => {
            word.text.push('$');
            return Some(());
        }
    }
    word.is_open = true;
    Some(())
}

/// These only read, whatever their arguments are.
const READERS: [&str; 73] = [
    "[",
    "arch",
    "basename",
    "cat",
    "cd",
    "cksum",
    "cmp",
    "column",
    "comm",
    "cut",
    "df",
    "diff",
    "dig",
    "dirname",
    "du",
    "echo",
    "egrep",
    "expand",
    "false",
    "fgrep",
    "fold",
    "free",
    "grep",
    "groups",
    "head",
    "history",
    "host",
    "id",
    "iostat",
    "join",
    "jobs",
    "jq",
    "last",
    "ls",
    "lsblk",
    "lscpu",
    "lsof",
    "man",
    "md5",
    "md5sum",
    "mdfind",
    "netstat",
    "nl",
    "nslookup",
    "od",
    "paste",
    "pgrep",
    "ping",
    "printenv",
    "printf",
    "ps",
    "pwd",
    "readlink",
    "realpath",
    "rev",
    "seq",
    "sha1sum",
    "sha256sum",
    "shasum",
    "sleep",
    "stat",
    "strings",
    "sw_vers",
    "tac",
    "tail",
    "test",
    "tr",
    "true",
    "uname",
    "uptime",
    "vm_stat",
    "wc",
    "whoami",
];
const MORE_READERS: [&str; 8] = [
    "less", "more", "type", "vmstat", "w", "whence", "which", "who",
];

/// Whatever their arguments are.
const WRITERS: [&str; 30] = [
    "cargo", "chgrp", "chmod", "chown", "code", "cp", "dd", "ed", "ex", "gunzip", "gzip",
    "install", "ln", "make", "mkdir", "mv", "nano", "patch", "pico", "rsync", "tar", "tee",
    "touch", "truncate", "unzip", "vi", "vim", "nvim", "xattr", "zip",
];
const DELETERS: [&str; 6] = ["rm", "rmdir", "shred", "srm", "trash", "unlink"];

/// Settings in front of a command that do not make another program run.
const SETTINGS: [&str; 9] = [
    "AWS_PROFILE",
    "AWS_REGION",
    "COLUMNS",
    "KUBECONFIG",
    "LANG",
    "LC_ALL",
    "NO_COLOR",
    "TERM",
    "TZ",
];

fn judge(words: &[Word], cluster: Option<&str>) -> Verdict {
    use Verdict::*;
    let is_setting = |w: &&Word| {
        let name = w.text.split_once('=').map(|(name, _)| name);
        name.is_some_and(|n| SETTINGS.contains(&n))
    };
    let settings = words.iter().take_while(is_setting).count();
    let words = &words[settings..];
    let Some((program, arguments)) = words.split_first() else {
        return Unknown;
    };
    if program.is_open {
        return Unknown;
    }
    let system = [
        "/bin/",
        "/usr/bin/",
        "/sbin/",
        "/usr/sbin/",
        "/usr/local/bin/",
        "/opt/homebrew/bin/",
    ];
    let name = system.iter().find_map(|s| program.text.strip_prefix(s));
    let name = name.unwrap_or(&program.text);
    if name.contains('/') {
        return Unknown;
    }
    if ["sudo", "time", "nohup"].contains(&name) {
        // With options of their own nobody knows where the command begins.
        let plain = arguments.first().is_some_and(|a| !a.text.starts_with('-'));
        return if plain {
            judge(arguments, cluster)
        } else {
            Unknown
        };
    }
    if DELETERS.contains(&name) {
        return DeletesFiles;
    }
    if WRITERS.contains(&name) {
        return match (name, arguments) {
            ("cargo", [a, ..]) if ["tree", "metadata", "--version"].contains(&&*a.text) => Reads,
            ("tar", [a, ..]) if ["tf", "tzf", "tvf", "-tf", "-tzf", "-tvf"].contains(&&*a.text) => {
                Reads
            }
            _ => ChangesFiles,
        };
    }
    if READERS.contains(&name) || MORE_READERS.contains(&name) {
        return Reads;
    }
    if kube::PROGRAMS.contains(&name) {
        return judge_kubectl(arguments, cluster);
    }
    // From here on an unknown argument can be a dangerous one.
    if arguments.iter().any(|a| a.is_open) {
        return Unknown;
    }
    let args: Vec<&str> = arguments.iter().map(|a| a.text.as_str()).collect();
    let has = |bad: &[&str]| args.iter().any(|a| bad.iter().any(|b| a.starts_with(b)));
    let first = args.first().copied().unwrap_or_default();
    let operands = args.iter().filter(|a| !a.starts_with('-')).count();
    let reads = match name {
        "git" => return judge_git(&args),
        "find" => {
            if has(&["-delete"]) {
                return DeletesFiles;
            }
            !has(&["-exec", "-ok", "-fprint", "-fls"])
        }
        "xargs" => return judge_xargs(&args),
        "sed" => is_harmless_sed(&args),
        "awk" | "gawk" | "mawk" => is_harmless_awk(&args),
        "sort" => !has(&["-o", "--o", "--c", "-T"]) && !args.iter().any(|a| has_letter(a, 'o')),
        // The second one is a file to write to.
        "uniq" => operands <= 1,
        "rg" => !has(&["--pre", "--hostname-bin"]),
        "tree" => !has(&["-o", "-R"]) && !args.iter().any(|a| has_letter(a, 'o')),
        "file" => !has(&["-C", "--c"]),
        "date" => args.iter().all(|a| a.starts_with('+') || *a == "-u"),
        "hostname" | "env" | "top" | "htop" | "ifconfig" => operands == 0 && !has(&["-S", "-F"]),
        "dmesg" => args.iter().all(|a| ["-T", "-H", "-w", "-x"].contains(a)),
        "ss" => !has(&["-K", "--kill"]) && !args.iter().any(|a| has_letter(a, 'K')),
        "ip" => {
            let words: Vec<_> = args.iter().filter(|a| !a.starts_with('-')).collect();
            let shows = |w: &&&str| ["show", "list", "ls", "get"].contains(&**w);
            words.len() == 1 || words.get(1).is_some_and(shows)
        }
        "curl" => is_harmless_curl(&args),
        "systemctl" => {
            let command = args.iter().find(|a| !a.starts_with('-'));
            let reads = [
                "status",
                "show",
                "cat",
                "is-active",
                "is-enabled",
                "is-failed",
            ];
            command.is_none_or(|c| reads.contains(c) || c.starts_with("list-"))
        }
        "journalctl" => !has(&[
            "--vac", "--rot", "--flu", "--set", "--upd", "--sy", "--rel", "--sm", "--cu",
        ]),
        "docker" | "podman" => is_harmless_docker(&args),
        "helm" => [
            "list", "ls", "status", "history", "get", "show", "search", "version",
        ]
        .contains(&first),
        "npm" | "pnpm" | "yarn" => [
            "ls",
            "list",
            "view",
            "info",
            "outdated",
            "why",
            "explain",
            "-v",
            "--version",
        ]
        .contains(&first),
        "node" | "python" | "python3" | "ruby" | "java" | "go" | "rustc" | "php" => {
            args.len() == 1 && ["-v", "-V", "--version", "-version", "version"].contains(&first)
        }
        "brew" => [
            "list",
            "ls",
            "info",
            "outdated",
            "search",
            "deps",
            "uses",
            "--version",
        ]
        .contains(&first),
        "aws" => {
            let words: Vec<_> = args.iter().filter(|a| !a.starts_with('-')).collect();
            match words[..] {
                [_, action, ..]
                    if action.starts_with("describe-") || action.starts_with("list-") =>
                {
                    true
                }
                [service, action, ..] => [
                    ("s3", "ls"),
                    ("sts", "get-caller-identity"),
                    ("logs", "tail"),
                ]
                .contains(&(*service, *action)),
                _ => false,
            }
        }
        "terraform" | "tofu" => {
            ["show", "output", "version", "validate", "providers"].contains(&first)
                || first == "state" && args.get(1).is_some_and(|a| ["list", "show"].contains(a))
        }
        _ => false,
    };
    match (reads, name) {
        (true, _) => Reads,
        (false, "sed" | "npm" | "pnpm" | "yarn" | "brew" | "sort" | "uniq" | "tree") => {
            ChangesFiles
        }
        _ => Unknown,
    }
}

/// Whether a letter is among the short options written together, such as `-nro`.
fn has_letter(argument: &str, letter: char) -> bool {
    let letters = argument.strip_prefix('-').filter(|a| !a.starts_with('-'));
    letters.is_some_and(|l| l.contains(letter))
}

fn judge_kubectl(arguments: &[Word], cluster: Option<&str>) -> Verdict {
    let mut context = cluster.map(String::from);
    let mut commands = Vec::new();
    let mut words = arguments.iter();
    while let Some(word) = words.next() {
        let (option, value) = match word.text.split_once('=') {
            Some((option, value)) => (option, Some(value)),
            None => (word.text.as_str(), None),
        };
        if option == "--" {
            break;
        } else if option == "--context" {
            context = value
                .or_else(|| words.next().map(|w| &*w.text))
                .map(String::from);
        } else if kube::WITH_VALUE.contains(&option) {
            if value.is_none() {
                words.next();
            }
        } else if option.starts_with('-') || word.is_open && commands.is_empty() {
            // Puts the answer into files.
            if word.is_open || ["--output-directory", "--profile"].contains(&option) {
                return Verdict::ChangesCluster(context);
            }
        } else {
            commands.push(word.text.as_str());
        }
    }
    let first = commands.first().copied().unwrap_or("help");
    let second = commands.get(1).copied().unwrap_or_default();
    let reads = match first {
        "get" | "describe" | "logs" | "top" | "version" | "api-resources" | "api-versions"
        | "explain" | "events" | "wait" | "help" | "cluster-info" | "status" | "whoami"
        | "projects" => true,
        "rollout" => ["status", "history"].contains(&second),
        "auth" => ["can-i", "whoami"].contains(&second),
        "config" => ["view", "current-context", "get-contexts", "get-clusters"].contains(&second),
        _ => false,
    };
    if reads {
        Verdict::Reads
    } else {
        Verdict::ChangesCluster(context)
    }
}

fn judge_git(args: &[&str]) -> Verdict {
    use Verdict::*;
    let mut args = args;
    loop {
        args = match args {
            ["-C", _, rest @ ..] | ["--no-pager" | "-P", rest @ ..] => rest,
            _ => break,
        };
    }
    let Some((command, args)) = args.split_first() else {
        return Reads;
    };
    // With other settings than usual it can run any program.
    if command.starts_with('-') && *command != "--version" {
        return Unknown;
    }
    let has = |bad: &[&str]| args.iter().any(|a| bad.iter().any(|b| a.starts_with(b)));
    // They write to a file or run other programs. Git also takes the beginning of an option.
    if has(&["--ou", "--ext", "--textc", "--op", "--up", "--rec", "--exe"]) {
        return Unknown;
    }
    let first = args.first().copied().unwrap_or_default();
    let only = |known: &[&str]| args.iter().all(|a| known.contains(a));
    let reads = match *command {
        "status" | "log" | "diff" | "show" | "blame" | "shortlog" | "describe" | "rev-parse"
        | "rev-list" | "ls-files" | "ls-tree" | "ls-remote" | "cat-file" | "merge-base"
        | "name-rev" | "show-ref" | "count-objects" | "whatchanged" | "version" | "--version"
        | "help" => true,
        "grep" => !has(&["-O"]),
        "reflog" => args.is_empty() || first == "show" || first.starts_with('-'),
        "branch" => {
            let shows = [
                "-a",
                "-r",
                "-v",
                "-vv",
                "-l",
                "--list",
                "--all",
                "--remotes",
                "--show-current",
            ];
            let asks = ["--contains", "--merged", "--no-merged", "--list"];
            only(&shows) || asks.contains(&first) && !has(&["-d", "-D", "-m", "-M", "-f", "--d"])
        }
        "tag" => args.is_empty() || ["-l", "--list", "-n", "--contains"].contains(&first),
        "remote" => args.is_empty() || ["-v", "show", "get-url"].contains(&first),
        "stash" => ["list", "show"].contains(&first),
        "config" => ["--get", "--get-all", "--list", "-l", "get", "list"].contains(&first),
        "worktree" | "submodule" => ["list", "status"].contains(&first),
        "clean" if has(&["-n", "--dry"]) => true,
        "clean" | "rm" => return DeletesFiles,
        _ => false,
    };
    if reads { Reads } else { ChangesFiles }
}

/// It adds arguments nobody knows yet, so only the harmless programs remain.
fn judge_xargs(args: &[&str]) -> Verdict {
    let mut args = args;
    loop {
        args = match args {
            ["-n" | "-P" | "-I" | "-L" | "-d", _, rest @ ..] => rest,
            ["-0" | "-r" | "-t" | "-n1" | "-I{}" | "-0n1", rest @ ..] => rest,
            _ => break,
        };
    }
    match args.first() {
        Some(name) if READERS.contains(name) => Verdict::Reads,
        Some(name) if DELETERS.contains(name) => Verdict::DeletesFiles,
        Some(name) if WRITERS.contains(name) => Verdict::ChangesFiles,
        _ => Verdict::Unknown,
    }
}

/// Only what prints lines or replaces text in the output.
fn is_harmless_sed(args: &[&str]) -> bool {
    let options = ["-n", "-E", "-r", "-u", "-nE", "-En", "--quiet", "-e"];
    let mut script = None;
    let mut rest = args.iter();
    while let Some(a) = rest.next() {
        if *a == "-e" {
            if script.is_some() {
                return false;
            }
            script = rest.next();
        } else if a.starts_with('-') {
            if !options.contains(a) {
                return false;
            }
        } else if script.is_none() {
            script = Some(a);
        }
    }
    let Some(script) = script else { return false };
    let prints = script.strip_suffix(['p', 'd', 'q']).is_some_and(|s| {
        let pattern = s.strip_prefix('/').and_then(|s| s.strip_suffix('/'));
        let is_place = !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || ",$".contains(c));
        is_place || pattern.is_some_and(|p| !p.contains(['/', ';', '\n']))
    });
    let replaces = || {
        let mut script = script.chars();
        let sign = (script.next() == Some('s'))
            .then(|| script.next())
            .flatten()?;
        if sign.is_alphanumeric() || sign.is_whitespace() || sign == '\\' {
            return None;
        }
        let rest: String = script.collect();
        let parts: Vec<&str> = rest.split(sign).collect();
        let [_, _, flags] = parts[..] else {
            return None;
        };
        let known = |c: char| "gpI".contains(c) || c.is_ascii_digit();
        flags.chars().all(known).then_some(())
    };
    prints || replaces().is_some()
}

/// It is a whole language, in which programs can be started and files be written.
fn is_harmless_awk(args: &[&str]) -> bool {
    let mut args = args;
    loop {
        args = match args {
            ["-F" | "-v", _, rest @ ..] => rest,
            [a, rest @ ..] if a.starts_with("-F") || a.starts_with("-v") => rest,
            _ => break,
        };
    }
    let Some(script) = args.first().filter(|s| !s.starts_with('-')) else {
        return false;
    };
    let bad = ["system", "getline", "close", "@", "ENVIRON"];
    if bad.iter().any(|b| script.contains(b)) || script.replace("||", "").contains('|') {
        return false;
    }
    // Outside of the braces it compares, inside it may lead to a file.
    let mut depth = 0;
    script.chars().all(|c| {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        c != '>' || depth == 0
    })
}

fn is_harmless_curl(args: &[&str]) -> bool {
    let mut rest = args.iter();
    while let Some(a) = rest.next() {
        let letters = a.strip_prefix('-').filter(|a| !a.starts_with('-'));
        if ["-H", "-m", "--max-time", "--connect-timeout", "-A"].contains(a) {
            rest.next();
        } else if letters.is_some_and(|l| l.chars().all(|c| "sSiIvLkfg46".contains(c)))
            || !a.starts_with('-')
        {
            continue;
        } else if ![
            "--head",
            "--silent",
            "--include",
            "--location",
            "--fail",
            "--compressed",
        ]
        .contains(a)
        {
            return false;
        }
    }
    true
}

fn is_harmless_docker(args: &[&str]) -> bool {
    let reads = [
        "ps", "images", "logs", "inspect", "stats", "top", "version", "info", "port", "diff",
        "history", "events", "search",
    ];
    match args {
        [
            "container" | "image" | "network" | "volume" | "context" | "system",
            what,
            ..,
        ] => [
            "ls", "list", "inspect", "logs", "stats", "top", "df", "history", "ps", "show",
        ]
        .contains(what),
        ["compose", what, ..] => ["ps", "logs", "images", "ls", "top"].contains(what),
        [first, ..] => reads.contains(first),
        [] => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(command: &str) -> String {
        Verdict::of(command, Some("eu-prod")).text()
    }

    #[test]
    fn these_only_read() {
        for command in [
            "ls -lhS",
            "kubectl logs --previous -n payments web-5c6b4d9f7-x2k4p",
            "KUBECONFIG=~/staging kubectl -n shop get pods -o wide",
            "awk '$9 == 502 {print $7}' access.log | sort | uniq -c | sort -rn | head",
            "awk -F: '$3 >= 500 || $3 == 0 {print $1}' /etc/passwd",
            "git log --oneline -20 -- src/pass.rs",
            "git -C ../other branch -vv",
            "git branch --contains c92a509",
            "git stash list",
            "git clean -nd",
            "lsof -iTCP:8080 -sTCP:LISTEN",
            "find . -name '*.rs' -newer Cargo.toml | xargs grep -n TODO",
            "find . -type f 2>/dev/null | wc -l",
            "cat $FILE; echo \"$HOME is home\"",
            "sudo journalctl -u nginx --since today 2>&1 | tail -50",
            "sed -n '10,20p' src/main.rs",
            "sed 's/a/b/g' file",
            "curl -sSI https://example.com",
            "curl -s -H 'Accept: text/plain' https://example.com",
            "docker compose logs web",
            "systemctl status nginx",
            "ps aux | grep -v grep | grep node",
            "du -sh * | sort -h",
            "grep 'end$' file",
            "/usr/bin/tail -f /var/log/system.log",
            "cd src && ls",
            "kubectl rollout history deployment/web",
            "tar tzf a.tgz",
            "node --version",
        ] {
            assert_eq!(text(command), "only reads", "{command}");
        }
    }

    #[test]
    fn these_change_something() {
        for (command, wanted) in [
            ("rm -rf target", "deletes files"),
            ("git clean -fd", "deletes files"),
            ("find . -name '*.log' -delete", "deletes files"),
            ("ls | xargs rm", "deletes files"),
            ("cd /tmp && rm a", "deletes files"),
            ("git stash", "changes files"),
            ("git commit -am \"wip\"", "changes files"),
            ("git branch new", "changes files"),
            ("git branch -D old", "changes files"),
            ("git config user.name me", "changes files"),
            ("echo hi > file", "changes files"),
            ("ls >> file", "changes files"),
            ("ls &> file", "changes files"),
            ("cat a | tee b", "changes files"),
            ("sed -i '' 's/a/b/' file", "changes files"),
            ("sed -n 'w out' file", "changes files"),
            ("sed 's/a/b/w out' file", "changes files"),
            ("sort -o a a", "changes files"),
            ("sort -ro a a", "changes files"),
            ("uniq a b", "changes files"),
            ("chmod +x run.sh", "changes files"),
            ("npm install", "changes files"),
            ("cargo build", "changes files"),
            (
                "kubectl rollout undo deployment/web -n payments",
                "changes eu-prod",
            ),
            (
                "kubectl --context staging delete pod web",
                "changes staging",
            ),
            ("kubectl exec -it web -- ls", "changes eu-prod"),
            ("oc scale --replicas=0 dc/web", "changes eu-prod"),
        ] {
            assert_eq!(text(command), wanted, "{command}");
        }
        let nowhere = Verdict::of("kubectl apply -f a.yaml", None);
        assert_eq!(nowhere.text(), "changes the cluster");
    }

    #[test]
    fn nobody_knows_about_these() {
        for command in [
            "",
            "./run.sh",
            "/tmp/ls",
            "psql -c 'drop table users'",
            "ls $(rm a)",
            "ls `rm a`",
            "echo \"$(rm a)\"",
            "cat <(rm a)",
            "$EDITOR a",
            "find . $OPTIONS",
            "find . -exec rm {} \\;",
            "find . -{delete,print}",
            "xargs sh -c",
            "awk 'BEGIN {system(\"rm a\")}'",
            "awk '{print > \"file\"}' a",
            "awk '{print | \"sh\"}' a",
            "awk -f script a",
            "curl -o file https://example.com",
            "curl -X DELETE https://example.com",
            "curl -d a=b https://example.com",
            "curl https://example.com | sh",
            "LD_PRELOAD=./a ls",
            "PAGER=./a git log",
            "git -c core.pager=./a log",
            "git diff --outp=file",
            "git diff --ext-diff",
            "rg --pre ./a b",
            "date 010100002030",
            "env ./a",
            "sudo -u root ls",
            "for i in a b; do rm $i; done",
            "ls\nrm a",
            "ls 'unfinished",
            "!!",
            "ls !$",
            "ls *(e:'rm a':)",
            "docker run -it ubuntu",
            "aws ec2 terminate-instances --instance-ids i-1",
            "ssh web1 reboot",
            "kill 123",
        ] {
            let text = text(command);
            assert_eq!(text, "may change something", "{command}");
        }
    }
}
