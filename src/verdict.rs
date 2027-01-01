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
        // Whoever mentions the folder of its settings may be about to change them.
        let cluster = cluster.filter(|_| !command.contains(".kube"));
        let verdicts = judge_all(&parts, cluster.map(String::from));
        let worst = verdicts.iter().max().cloned().unwrap_or(Verdict::Unknown);
        let is_other = |v: &Verdict| matches!(v, Verdict::ChangesCluster(_)) && *v != worst;
        match worst {
            // The name of one of them would hide the other.
            Verdict::ChangesCluster(_) if verdicts.iter().any(is_other) => {
                Verdict::ChangesCluster(None)
            }
            worst => worst,
        }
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

impl Word {
    /// What it says, if that is known.
    fn known(&self) -> Option<String> {
        let is_known = !self.is_open && !self.text.is_empty();
        is_known.then(|| self.text.clone())
    }
}

/// What the next word of a line is.
#[derive(Default, PartialEq)]
enum Next {
    #[default]
    Argument,
    /// Where the output goes.
    Output,
    /// Where the input comes from.
    Input,
}

/// What stands behind a command.
#[derive(Debug, Default)]
enum End {
    /// `&&`, so the next one only runs if this one has worked.
    And,
    Pipe,
    #[default]
    Other,
}

/// One of several commands in a line.
#[derive(Debug, Default)]
struct Part {
    words: Vec<Word>,
    /// Its output goes to a file.
    writes: bool,
    end: End,
}

/// Takes a line apart like a shell. `None` if there is anything in it that runs or means more than
/// it says.
fn parts(line: &str) -> Option<Vec<Part>> {
    let mut parts = Vec::new();
    let mut part = Part::default();
    let mut word: Option<Word> = None;
    let mut next_word = Next::Argument;
    let mut chars = line.trim().chars().peekable();
    let finish = |word: &mut Option<Word>, part: &mut Part, next: &mut Next| {
        let Some(word) = word.take() else { return };
        match std::mem::take(next) {
            Next::Argument => part.words.push(word),
            Next::Output => part.writes |= word.is_open || word.text != "/dev/null",
            Next::Input => {}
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
                        '\\' => word.text.extend(escaped(&mut chars)?),
                        '$' => variable(&mut chars, word)?,
                        c => word.text.push(c),
                    }
                }
            }
            '\\' => {
                if let Some(c) = escaped(&mut chars)? {
                    word.get_or_insert_default().text.push(c);
                }
            }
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
            ' ' | '\t' => finish(&mut word, &mut part, &mut next_word),
            '>' => {
                // The number of an output, not an argument.
                let number = |w: &Word| w.text.chars().all(|c| c.is_ascii_digit());
                if word.as_ref().is_some_and(number) {
                    word = None;
                }
                finish(&mut word, &mut part, &mut next_word);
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
                    _ => next_word = Next::Output,
                }
            }
            '<' => {
                finish(&mut word, &mut part, &mut next_word);
                if matches!(next, Some('<' | '(' | '&' | '>')) {
                    return None;
                }
                next_word = Next::Input;
            }
            ';' | '|' | '&' => {
                finish(&mut word, &mut part, &mut next_word);
                if c == '&' && next == Some('>') {
                    // `&> file`
                    continue;
                }
                if c != ';' && (next == Some(c) || c == '|' && next == Some('&')) {
                    chars.next();
                }
                if next_word != Next::Argument || part.words.is_empty() {
                    return None;
                }
                part.end = match (c, next) {
                    ('&', Some('&')) => End::And,
                    ('|', Some('|')) => End::Other,
                    ('|', _) => End::Pipe,
                    _ => End::Other,
                };
                parts.push(std::mem::take(&mut part));
            }
            c if c.is_control() => return None,
            c => word.get_or_insert_default().text.push(c),
        }
    }
    finish(&mut word, &mut part, &mut next_word);
    if next_word != Next::Argument {
        return None;
    }
    if !part.words.is_empty() || part.writes {
        parts.push(part);
    }
    Some(parts)
}

/// Behind a backslash. At the end of a line it only says that the command goes on.
fn escaped(chars: &mut std::iter::Peekable<std::str::Chars>) -> Option<Option<char>> {
    chars.next().map(|c| Some(c).filter(|c| *c != '\n'))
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
        // The last three are from zsh, which splits `$=a` into words.
        Some(c) if is_name(c) || "?$!#*@-=~^".contains(*c) => {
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
const READERS: [&str; 66] = [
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
    "host",
    "id",
    "iostat",
    "join",
    "jq",
    "last",
    "ls",
    "lsblk",
    "lscpu",
    "lsof",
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
    "tr",
    "true",
    "uname",
    "uptime",
    "vm_stat",
    "wc",
    "whoami",
];
const MORE_READERS: [&str; 6] = ["type", "vmstat", "w", "whence", "which", "who"];

/// Whatever their arguments are.
const WRITERS: [&str; 30] = [
    "cargo", "chgrp", "chmod", "chown", "code", "cp", "dd", "ed", "ex", "gunzip", "gzip",
    "install", "ln", "make", "mkdir", "mv", "nano", "patch", "pico", "rsync", "tar", "tee",
    "touch", "truncate", "unzip", "vi", "vim", "nvim", "xattr", "zip",
];
const DELETERS: [&str; 6] = ["rm", "rmdir", "shred", "srm", "trash", "unlink"];

/// Options of arch in front of a command.
const PROCESSORS: [&str; 7] = [
    "-32", "-64", "-arm64", "-arm64e", "-i386", "-x86_64", "-x86_64h",
];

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

/// Nobody knows what these do, but they do not send kubectl to another cluster.
const STAYS: [&str; 5] = ["curl", "docker", "git", "helm", "podman"];

/// What each command of a line does. Any of them may send the ones behind it to another cluster.
fn judge_all(parts: &[Part], cluster: Option<String>) -> Vec<Verdict> {
    // Where the current one goes, and where the ones behind it will go.
    let (mut here, mut next, mut has_moved) = (cluster.clone(), cluster, false);
    let judge = |part: &Part| {
        let mut after = here.clone();
        let verdict = judge(&part.words, &mut after);
        let program = part.words.first().map_or("", |w| w.text.as_str());
        if verdict == Verdict::Unknown && !STAYS.contains(&program) || program == "make" {
            after = None;
        }
        if after != here {
            // Only `&&` makes sure that this one has worked before the next one runs.
            next = after.filter(|_| matches!(part.end, End::And));
            has_moved = true;
        }
        match part.end {
            // The commands of a pipe run at the same time.
            End::Pipe => {}
            End::And => here = next.clone(),
            End::Other => {
                next = next.take().filter(|_| !has_moved);
                here = next.clone();
            }
        }
        if part.writes {
            verdict.max(Verdict::ChangesFiles)
        } else {
            verdict
        }
    };
    parts.iter().map(judge).collect()
}

/// `cluster` is where kubectl goes, and afterwards where the next one goes.
fn judge(words: &[Word], cluster: &mut Option<String>) -> Verdict {
    use Verdict::*;
    let is_setting = |w: &&Word| {
        let name = w.text.split_once('=').map(|(name, _)| name);
        name.is_some_and(|n| SETTINGS.contains(&n))
    };
    let settings = words.iter().take_while(is_setting).count();
    let (settings, words) = words.split_at(settings);
    let Some((program, arguments)) = words.split_first() else {
        return Unknown;
    };
    if settings.iter().any(|w| w.text.starts_with("KUBECONFIG=")) {
        // Only for this command, and the name of the file says nothing about the cluster.
        return judge(words, &mut None);
    }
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
    if name == "arch" && arguments.is_empty() {
        return Reads;
    }
    if ["arch", "nohup", "sudo", "time"].contains(&name) {
        let is_processor = |a: &&Word| name == "arch" && PROCESSORS.contains(&&*a.text);
        let own = arguments.iter().take_while(is_processor).count();
        let command = &arguments[own..];
        // With other options nobody knows where the command begins.
        let plain = command.first().is_some_and(|a| !a.text.starts_with('-'));
        return match name {
            _ if !plain => Unknown,
            // It keeps the output in nohup.out.
            "nohup" => judge(command, cluster).max(ChangesFiles),
            // Root has settings of its own.
            "sudo" => judge(command, &mut None),
            _ => judge(command, cluster),
        };
    }
    if DELETERS.contains(&name) {
        return DeletesFiles;
    }
    if WRITERS.contains(&name) {
        let first = arguments.first().map_or("", |a| a.text.as_str());
        let rest = arguments.get(1..).unwrap_or_default();
        let reads = match (name, first) {
            ("cargo", "--version") => true,
            // Otherwise it writes Cargo.lock if that is missing or does not fit any more.
            ("cargo", "tree" | "metadata") => rest
                .iter()
                .any(|a| ["--locked", "--frozen", "--no-deps"].contains(&&*a.text)),
            // Behind the archive there can be options that run programs.
            ("tar", "tf" | "tzf" | "tvf" | "-tf" | "-tzf" | "-tvf") => {
                let harmless = ["-C", "-j", "-J", "-v", "-z"];
                let is_harmless =
                    |a: &Word| !a.text.starts_with('-') || harmless.contains(&&*a.text);
                rest.iter().skip(1).all(|a| !a.is_open && is_harmless(a))
            }
            _ => return ChangesFiles,
        };
        return if reads { Reads } else { Unknown };
    }
    if READERS.contains(&name) || MORE_READERS.contains(&name) {
        return Reads;
    }
    if kube::PROGRAMS.contains(&name) {
        return judge_kubectl(arguments, cluster);
    }
    if ["[", "printf", "test"].contains(&name) {
        // zsh calculates with what it gets, and runs the command in `a[$(rm b)]` for that. The
        // pattern of printf is only a text.
        let pattern = usize::from(name == "printf").min(arguments.len());
        let sets = name == "printf" && arguments.iter().any(|a| a.text.starts_with("-v"));
        let runs = |a: &Word| a.text.contains(['[', '`']);
        let may_run = arguments[pattern..].iter().any(runs);
        return if sets || may_run { Unknown } else { Reads };
    }
    // From here on an unknown argument can be a dangerous one. But with a slash behind it, it is a
    // folder, and these two are made for files.
    let is_file = |a: &Word| ["less", "more"].contains(&name) && a.text.starts_with('/');
    if arguments.iter().any(|a| a.is_open && !is_file(a)) {
        return Unknown;
    }
    let args: Vec<&str> = arguments.iter().map(|a| a.text.as_str()).collect();
    let has = |bad: &[&str]| args.iter().any(|a| bad.iter().any(|b| a.starts_with(b)));
    let first = args.first().copied().unwrap_or_default();
    let operands = args.iter().filter(|a| !a.starts_with('-') || **a == "-");
    let operands = operands.count();
    let reads = match name {
        "git" => return judge_git(&args),
        "kubectx" => {
            if let [context] = args[..]
                && !context.starts_with('-')
                && !context.contains('=')
            {
                *cluster = Some(context.into());
                return ChangesFiles;
            }
            args == ["-c"]
        }
        "history" => args.iter().all(|a| a.parse::<i32>().is_ok()),
        "jobs" => args
            .iter()
            .all(|a| a.starts_with('%') || has_only(a, "dlnprs")),
        "less" | "more" => args.iter().all(|a| only_shows(a)),
        "man" => {
            let known = ["-a", "-f", "-k", "-w"];
            args.iter()
                .all(|a| !a.starts_with('-') || known.contains(a))
        }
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
        "file" => !has(&["--c"]) && !args.iter().any(|a| has_letter(a, 'C')),
        "date" => args.iter().all(|a| a.starts_with('+') || *a == "-u"),
        "env" => args.iter().all(|a| ["-0", "--null", "-i"].contains(a)),
        "hostname" => {
            let long = ["--all-ip-addresses", "--fqdn", "--ip-address", "--short"];
            args.iter()
                .all(|a| has_only(a, "AIdfis") || long.contains(a))
        }
        "top" | "htop" | "ifconfig" => operands == 0,
        "dmesg" => args.iter().all(|a| ["-T", "-H", "-w", "-x"].contains(a)),
        // It can end connections, and write to a file.
        "ss" => {
            let bad = |a: &&str| has_letter(a, 'K') || has_letter(a, 'D');
            !has(&["--k", "--di"]) && !args.iter().any(bad)
        }
        "ip" => {
            let words: Vec<_> = args.iter().filter(|a| !a.starts_with('-')).collect();
            let shows = |w: &&&str| ["show", "list", "ls", "get"].contains(&**w);
            // Others run what is in a file, or have a value that could look like the command.
            let alone = [
                "-4", "-6", "-a", "-br", "-brief", "-c", "-color", "-d", "-details", "-h",
                "-human", "-j", "-json", "-o", "-oneline", "-p", "-pretty", "-r", "-resolve", "-s",
                "-stats",
            ];
            let mut own = args.iter().filter(|a| a.starts_with('-'));
            (words.len() == 1 || words.get(1).is_some_and(shows)) && own.all(|a| alone.contains(a))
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
            // The value of any other option could look like the command.
            let alone = [
                "--all",
                "--failed",
                "--full",
                "--no-legend",
                "--no-pager",
                "--plain",
                "--quiet",
                "--system",
                "--user",
                "-a",
                "-l",
                "-q",
            ];
            let mut own = args.iter().take_while(|a| a.starts_with('-'));
            own.all(|a| a.contains('=') || alone.contains(a))
                && command.is_none_or(|c| reads.contains(c) || c.starts_with("list-"))
        }
        "journalctl" => !has(&[
            "--vac", "--rot", "--fl", "--se", "--up", "--sy", "--rel", "--sm", "--cu",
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
            // To the others this is the name of a program to run.
            args == ["version"] && name == "go"
                || args.len() == 1 && ["-v", "-V", "--version", "-version"].contains(&first)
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
            // The value of an option can look like an action.
            let with_value = [
                "--profile",
                "--region",
                "--output",
                "--query",
                "--endpoint-url",
            ];
            let alone = [
                "--no-cli-pager",
                "--no-paginate",
                "--no-sign-request",
                "--debug",
            ];
            let (mut words, mut rest) = (Vec::new(), args.iter());
            while let Some(a) = rest.next().filter(|_| words.len() < 2) {
                if with_value.contains(a) {
                    rest.next();
                } else if !a.starts_with('-') {
                    words.push(a);
                } else if !a.contains('=') && !alone.contains(a) {
                    return Unknown;
                }
            }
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
            ["show", "output", "version", "validate"].contains(&first)
                || args == ["providers"]
                || args.starts_with(&["providers", "schema"])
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

/// Whether an argument consists of these short options and nothing else.
fn has_only(argument: &str, letters: &str) -> bool {
    let own = argument.strip_prefix('-').filter(|a| !a.is_empty());
    own.is_some_and(|l| l.chars().all(|c| letters.contains(c)))
}

/// Whether an argument of less only says how to show a file, or where. Others write to a file, and
/// a plus sign can begin with any command, which includes `!`.
fn only_shows(argument: &str) -> bool {
    match argument.strip_prefix('+') {
        Some("F" | "G") => true,
        Some(place) => {
            let is_search = place.starts_with('/') && !place.contains(char::is_control);
            is_search || place.chars().all(|c| c.is_ascii_digit())
        }
        None => {
            let options = "BEFGIJKLMNQRSUVWXacdefgimnqrsuw";
            !argument.starts_with('-') || argument == "-" || has_only(argument, options)
        }
    }
}

/// Options of kubectl in front of the command that have no value.
const ALONE: [&str; 3] = ["-h", "--help", "--insecure-skip-tls-verify"];

fn judge_kubectl(arguments: &[Word], cluster: &mut Option<String>) -> Verdict {
    // What the command says about the place, as opposed to what the shell and the files say.
    let mut context = None;
    let (mut has_file, mut is_elsewhere) = (false, false);
    // It may say anything, or puts the answer into files.
    let mut is_unsure = false;
    let mut commands = Vec::new();
    let mut words = arguments.iter();
    while let Some(word) = words.next() {
        let (option, value) = match word.text.split_once('=') {
            Some((option, value)) => (option, Some(value)),
            None => (word.text.as_str(), None),
        };
        if option == "--" {
            break;
        }
        has_file |= option == "--kubeconfig";
        // `-s` can have its value right behind it.
        is_elsewhere |= ["--cluster", "--server"].contains(&option) || option.starts_with("-s");
        if kube::WITH_VALUE.contains(&option) {
            let value = match value {
                Some(value) => Some(Word {
                    text: value.into(),
                    is_open: word.is_open,
                }),
                None => words.next().cloned(),
            };
            if option == "--context" {
                context = Some(value.and_then(|w| w.known()));
            }
        } else if option.starts_with('-') || word.is_open && commands.is_empty() {
            is_elsewhere |= word.is_open && commands.is_empty();
            is_unsure |= word.is_open || ["--output-directory", "--profile"].contains(&option);
            // In front of the command, the next word can be the value of an option like `-l`. Some
            // commands are two words.
            let is_half = |w: &&Word| ["auth", "config", "rollout"].contains(&&*w.text);
            let length = 1 + usize::from(commands.first().is_some_and(is_half));
            is_unsure |= commands.len() < length && value.is_none() && !ALONE.contains(&option);
        } else {
            commands.push(word);
        }
    }
    let place = match context {
        _ if is_elsewhere => None,
        Some(name) => name,
        None => cluster.clone().filter(|_| !has_file),
    };
    let first = commands.first().map_or("help", |w| &w.text);
    let second = commands.get(1).map_or("", |w| &w.text);
    let reads = match first {
        "get" | "describe" | "logs" | "top" | "version" | "api-resources" | "api-versions"
        | "explain" | "events" | "wait" | "help" | "cluster-info" | "status" | "whoami"
        | "projects" => true,
        "rollout" => ["status", "history"].contains(&second),
        "auth" => ["can-i", "whoami"].contains(&second),
        "config" => {
            ["view", "current-context"].contains(&second)
                || ["get-contexts", "get-clusters", "get-users"].contains(&second)
        }
        "project" => commands.len() == 1,
        _ => false,
    };
    if reads && !is_unsure {
        return Verdict::Reads;
    }
    if !["config", "ctx", "login", "logout", "project"].contains(&first) {
        return Verdict::ChangesCluster(place);
    }
    // These change the file that says where the next one goes.
    match second {
        "use-context" | "use" if !has_file => {
            *cluster = commands.get(2).and_then(|w| w.known());
        }
        "set-context" if !is_elsewhere => {}
        _ => *cluster = None,
    }
    Verdict::ChangesFiles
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
    let runs = match *command {
        // Shows the files in a program. Behind the other two letters comes a pattern or a file.
        "grep" => args.iter().any(|a| {
            let letters = a.split(['e', 'f']).next().unwrap_or_default();
            has_letter(letters, 'O')
        }),
        "ls-remote" => args.iter().any(|a| {
            let long = [
                "--branches",
                "--exit-code",
                "--get-url",
                "--heads",
                "--quiet",
            ];
            let more = ["--refs", "--symref", "--tags"];
            let is_known = has_only(a, "bhqt") || long.contains(a) || more.contains(a);
            a.starts_with('-') && !is_known && !a.starts_with("--sort=")
        }),
        _ => false,
    };
    // They write to a file or run other programs. Git also takes the beginning of an option.
    if runs || has(&["--ou", "--ext", "--textc", "--op", "--up", "--rec", "--exe"]) {
        return Unknown;
    }
    let first = args.first().copied().unwrap_or_default();
    let only = |known: &[&str]| args.iter().all(|a| known.contains(a));
    let reads = match *command {
        "status" | "log" | "diff" | "show" | "blame" | "shortlog" | "describe" | "rev-parse"
        | "rev-list" | "ls-files" | "ls-tree" | "ls-remote" | "cat-file" | "merge-base"
        | "name-rev" | "show-ref" | "count-objects" | "whatchanged" | "version" | "--version"
        | "help" | "grep" => true,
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
        "remote" => {
            let command = args.iter().find(|a| !["-v", "--verbose"].contains(a));
            command.is_none_or(|c| ["show", "get-url"].contains(c))
        }
        "stash" => ["list", "show"].contains(&first),
        "config" => ["--get", "--get-all", "--list", "-l", "get", "list"].contains(&first),
        "worktree" | "submodule" => ["list", "status"].contains(&first),
        // Behind other options there can be a value that only looks like one of these.
        "clean"
            if args
                .iter()
                .all(|a| !a.starts_with('-') || *a == "--dry-run" || has_only(a, "dfnqxX"))
                && args.iter().any(|a| *a == "--dry-run" || has_letter(a, 'n')) =>
        {
            true
        }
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
    !bad.iter().any(|b| script.contains(b))
        && !script.replace("||", "").contains('|')
        && !prints_to_file(script)
}

/// A `>` leads to a file if it belongs to a `print` in front of it, otherwise it compares.
fn prints_to_file(script: &str) -> bool {
    let script = script.replace("\\\\", "").replace("\\\"", "");
    // Without patterns and comments every second piece between the quotes is a text.
    let script = match script.contains(['/', '#']) {
        true => script,
        false => script.split('"').step_by(2).collect(),
    };
    script.match_indices('>').any(|(at, _)| {
        let Some(from) = script[..at].rfind("print") else {
            return false;
        };
        // One of these ends the `print`, but not in the middle of a text or a pattern.
        let between = &script[from..at];
        let is_over = between.contains([';', '}']) && !between.contains(['"', '/']);
        !is_over || script.contains('#')
    })
}

fn is_harmless_curl(args: &[&str]) -> bool {
    let mut rest = args.iter();
    while let Some(a) = rest.next() {
        let letters = a.strip_prefix('-').filter(|a| !a.starts_with('-'));
        if ["-H", "-m", "--max-time", "--connect-timeout", "-A"].contains(a) {
            // With this sign it sends what is in a file.
            if rest.next().is_some_and(|value| value.starts_with('@')) {
                return false;
            }
        } else if letters.is_some_and(|l| l.chars().all(|c| "sSiIvLkfg46".contains(c)))
            || !a.starts_with('-') && is_web(a)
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

/// With other schemes curl can send commands to all kinds of servers. Without one it takes http.
fn is_web(address: &str) -> bool {
    let start = address.split('/').next().unwrap_or_default();
    let start = start.to_ascii_lowercase();
    // curl itself makes several addresses out of brackets.
    ["http:", "https:"].contains(&&*start) || !start.ends_with(':') && !start.contains(['{', '['])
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
            "git clean -fdn build",
            "git clean --dry-run",
            "ip -4 -br addr show",
            "systemctl --user --no-pager status nginx",
            "systemctl --type=service list-units",
            "kubectl rollout status deployment/web -l a=b",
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
            "arch",
            "arch -arm64 sw_vers",
            "history",
            "history 20 | grep ssh",
            "jobs -l",
            "less +F app.log",
            "less +G -SR app.log",
            "less +/error app.log",
            "less $HOME/.zshrc",
            "ps aux | less -S",
            "man 5 crontab",
            "printf '[%s]\\n' a \"$HOME\"",
            "[ -f a ] && test -n \"$HOME\"",
            "time ls",
            "sort < names.txt",
            "wc -l <names.txt",
            "find . \\\n  -name '*.rs'",
            "git remote -v",
            "git remote -v show origin",
            "git grep -n -e TODO",
            "git grep -eTODO",
            "git ls-remote --heads --sort=-version:refname origin",
            "awk 'NR == 1 {print} $3 > 100 {print $1}' a",
            "awk '/error/ {print $1} $3 > 5 {print}' a",
            "awk '{n += $1} END {if (n > 5) print \"more > than\", n}' a",
            "awk '{print \"}\" $1; if ($3 > 5) print \"b\"}' a",
            "sort a | uniq -",
            "tar -tf a.tgz -C /tmp src",
            "curl -s https://example.com/a.tgz | tar -tzf -",
            "env",
            "hostname -f",
            "file -b a.out",
            "go version",
            "terraform providers",
            "journalctl --follow -u nginx",
            "ss -tlnp",
            "ip -br a",
            "ip addr show eth0",
            "curl -s localhost:3000/health",
            "curl https://example.com/?next=ftp://a",
            "cargo tree --locked",
            "cargo metadata --no-deps",
            "brew outdated",
            "kubectl config get-contexts",
            "kubectl --context $PROD get pods",
            "kubectx -c",
            "oc project",
        ] {
            assert_eq!(text(command), "only reads", "{command}");
        }
    }

    #[test]
    fn these_change_something() {
        for (command, wanted) in [
            ("rm -rf target", "deletes files"),
            ("git clean -fd", "deletes files"),
            ("git clean -fd -e -n", "deletes files"),
            ("git clean -f -n --no-dry-run", "deletes files"),
            ("git clean -fd -- -n .", "deletes files"),
            (
                "kubectl rollout -l status undo deployment",
                "changes eu-prod",
            ),
            (
                "kubectl rollout --selector status restart deployment",
                "changes eu-prod",
            ),
            ("kubectl auth -f whoami reconcile", "changes eu-prod"),
            (
                "kubectl config --token view delete-context x",
                "changes files",
            ),
            ("find . -name '*.log' -delete", "deletes files"),
            ("ls | xargs rm", "deletes files"),
            ("cd /tmp && rm a", "deletes files"),
            ("kubectl -l get delete pods", "changes eu-prod"),
            ("kubectl --token get delete pod x", "changes eu-prod"),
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
            ("arch -x86_64 rm -rf build", "deletes files"),
            ("arch -arm64 brew install ffmpeg", "changes files"),
            ("</bin/cat rm -rf build", "deletes files"),
            ("sudo < a rm -rf build", "deletes files"),
            ("TZ=UTC <a rm -rf build", "deletes files"),
            ("find . \\\n-delete", "deletes files"),
            ("nohup ls", "changes files"),
            ("sort a | uniq - b", "changes files"),
            ("sort names.txt \\\n-o names.txt", "changes files"),
            ("git remote -v remove origin", "changes files"),
            ("git remote -v update", "changes files"),
            ("kubectl config use-context prod", "changes files"),
            (
                "kubectl config set-context --current -n shop",
                "changes files",
            ),
            ("kubectx prod", "changes files"),
            ("oc login https://prod:6443", "changes files"),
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
            "find . $=OPTIONS",
            "aws ec2 --profile list-x terminate-instances",
            "aws ec2 --unknown list-x terminate-instances",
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
            "arch -arm64",
            "arch -e PAGER=./a man ls",
            "history -c",
            "history -d 512",
            "history -w",
            "jobs -x rm a",
            "less -O file a",
            "less $OPTIONS a",
            "ls | less -oout",
            "less '+!rm a' b",
            "more '+!rm a' b",
            "less \"+/a\n!rm a\" b",
            "man -P 'rm a' ls",
            "printf %d 'path[$(rm a)]'",
            "printf '%*d' 'path[`rm a`]' 1",
            "printf -v PATH a",
            "[ -v 'path[$(rm a)]' ]",
            "test -t 'path[$(rm a)]'",
            "sudo man -P 'rm a' ls",
            "time less -O file a",
            "ls | xargs man -P 'rm a'",
            "ls | xargs arch -arm64 rm",
            "ls | xargs less",
            "<a",
            "ls <",
            "git grep -nO'rm a' b",
            "git grep -O b",
            "git ls-remote --u='rm a' .",
            "awk '/}/ {print > \"out\"}' a",
            "awk '{print \"}\" > \"out\"}' a",
            "awk '{print \"a\\\"}\" > \"out\"}' a",
            "awk '{print $1,\n$2 > \"out\"}' a",
            "awk '{print $1, # print }\n$2 > \"out\"}' a",
            "awk '/\"/ {print > \"out\"} /\"/' a",
            "tar -tf a.tgz --use-compress-program 'rm a'",
            "tar tf a.tgz -I 'rm a'",
            "env -vS'rm a'",
            "env --split-string='rm a'",
            "file -bC -m magic",
            "python3 version",
            "terraform providers lock",
            "terraform providers mirror out",
            "journalctl --fl",
            "hostname --file=a",
            "hostname -F a",
            "ip -b a",
            "ip -n show link delete eth0",
            "ip -f inet -n show link delete eth0",
            "systemctl -o cat restart nginx",
            "systemctl -t status stop nginx",
            "systemctl -p show restart x",
            "ip -batch a",
            "ss --kil dst 10.0.0.1",
            "ss -tD a",
            "curl gopher://localhost:6379/_FLUSHALL",
            "curl GOPHER:/localhost:6379/_FLUSHALL",
            "curl '{gopher:,gopher:}//localhost:6379/_FLUSHALL'",
            "curl -H @a https://example.com",
            "cargo tree",
            "cargo metadata --offline",
            "kubectx",
        ] {
            let text = text(command);
            assert_eq!(text, "may change something", "{command}");
        }
    }

    #[test]
    fn only_names_the_cluster_a_command_goes_to() {
        for (command, wanted) in [
            ("kubectl delete ns shop", Some("eu-prod")),
            ("kubectl -n shop delete pod $POD", Some("eu-prod")),
            ("KUBECONFIG=~/.kube/prod kubectl delete ns shop", None),
            ("KUBECONFIG=prod.yaml kubectl delete ns shop", None),
            ("kubectl --kubeconfig prod.yaml delete ns shop", None),
            ("kubectl --kubeconfig=prod.yaml delete ns shop", None),
            ("kubectl --cluster prod delete ns shop", None),
            ("kubectl delete ns shop --server=https://prod:6443", None),
            ("kubectl -s https://prod:6443 delete ns shop", None),
            ("kubectl -shttps://prod:6443 delete ns shop", None),
            ("kubectl --context prod delete ns shop", Some("prod")),
            ("kubectl --context a --cluster b delete ns shop", None),
            (
                "KUBECONFIG=prod.yaml kubectl --context prod delete ns shop",
                Some("prod"),
            ),
            ("kubectl --context $PROD delete ns shop", None),
            ("kubectl --context=\"eu-$PROD\" delete ns shop", None),
            ("kubectl --context= delete ns shop", None),
            ("kubectl $OPTIONS delete ns shop", None),
            ("sudo kubectl delete ns shop", None),
            // What the commands in front of it have changed.
            (
                "kubectl config use-context prod && kubectl delete ns shop",
                Some("prod"),
            ),
            (
                "kubectl config use-context prod && kubectl get ns && kubectl delete ns shop",
                Some("prod"),
            ),
            ("kubectx prod && kubectl delete ns shop", Some("prod")),
            ("kubectx - && kubectl delete ns shop", None),
            (
                "kubectl config use-context $PROD && kubectl delete ns shop",
                None,
            ),
            // It may not have worked.
            (
                "kubectl config use-context prod; kubectl delete ns shop",
                None,
            ),
            (
                "kubectl config use-context prod && echo; kubectl delete ns shop",
                None,
            ),
            (
                "kubectl config use-context prod || kubectl delete ns shop",
                None,
            ),
            ("oc login https://prod:6443 && oc delete project shop", None),
            (
                "export KUBECONFIG=prod.yaml && kubectl delete ns shop",
                None,
            ),
            ("KUBECONFIG=prod.yaml; kubectl delete ns shop", None),
            (
                "aws eks update-kubeconfig --name prod && kubectl delete ns shop",
                None,
            ),
            ("cp prod ~/.kube/config && kubectl delete ns shop", None),
            // These do not change that.
            (
                "KUBECONFIG=a kubectl config use-context b && kubectl delete ns shop",
                Some("eu-prod"),
            ),
            (
                "kubectl config set-context --current -n shop && kubectl delete pod web",
                Some("eu-prod"),
            ),
            (
                "docker push shop && kubectl rollout restart deployment/web",
                Some("eu-prod"),
            ),
            ("kustomize build . | kubectl apply -f -", Some("eu-prod")),
            // Two of them.
            (
                "kubectl --context a delete ns shop; kubectl --context b delete ns shop",
                None,
            ),
            (
                "kubectl --context a get deploy web -o yaml | kubectl apply -f -",
                Some("eu-prod"),
            ),
            (
                "kubectl delete pod web; kubectl delete pod db",
                Some("eu-prod"),
            ),
        ] {
            let wanted = Verdict::ChangesCluster(wanted.map(String::from));
            assert_eq!(Verdict::of(command, Some("eu-prod")), wanted, "{command}");
        }
    }
}
