//! Everything about Kubernetes: which cluster the next command would reach, which commands are
//! worth repeating after they broke, and what can be done with a pod on the screen.
//!
//! kubectl is not called for any of this. Its configuration is read from the same files, and the
//! rest is text that is on the screen anyway. The list of pods is another matter, see `kubectl`.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::connection::Ending;
use crate::input::{self, quote};
use crate::startfiles::{StartFiles, first_word};

/// Programs that take the arguments of kubectl.
pub const PROGRAMS: [&str; 3] = ["kubectl", "kubecolor", "oc"];

/// Where the next command would go.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Context {
    pub name: String,
    pub cluster: String,
    /// Not everybody has set one.
    pub namespace: Option<String>,
}

impl Context {
    /// Short enough for the status bar. The cloud providers put everything they know into names.
    pub fn label(&self) -> String {
        let name = self.short_name();
        match &self.namespace {
            Some(namespace) => format!("{name} · {namespace}"),
            None => name,
        }
    }

    pub fn short_name(&self) -> String {
        if self.name.starts_with("arn:") {
            self.name.rsplit('/').next().unwrap_or(&self.name).into()
        } else if let Some(rest) = self.name.strip_prefix("gke_") {
            let mut parts = rest.split('_');
            match (parts.next(), parts.next_back()) {
                (Some(project), Some(cluster)) => format!("{project}/{cluster}"),
                _ => rest.into(),
            }
        } else {
            self.name.clone()
        }
    }

    /// Whether people depend on it, going by the names.
    pub fn is_production(&self) -> bool {
        let namespace = self.namespace.as_deref().unwrap_or_default();
        [&self.name, &self.cluster, namespace]
            .into_iter()
            .any(means_production)
    }
}

fn means_production(name: &str) -> bool {
    let name = name.to_lowercase();
    let mut before = "";
    for word in name.split(|c: char| !c.is_alphanumeric()) {
        let word = word.trim_end_matches(|c: char| c.is_ascii_digit());
        let found = match word.find("prod") {
            // Something like euprod, but not preprod. Names such as milano end like a word that
            // means the opposite, so only the whole beginning counts.
            Some(at) if word.ends_with("prod") || word.ends_with("production") => {
                !["non", "not", "no", "pre"].contains(&&word[..at])
            }
            // Something like prodeu, but not a product.
            Some(0) => word.starts_with("production") || !word.starts_with("produ"),
            _ => ["prd", "live"].contains(&word),
        };
        if found && !["non", "not", "no", "pre"].contains(&before) {
            return true;
        }
        before = word;
    }
    false
}

/// The files kubectl would read, for a value of `KUBECONFIG` that may be empty.
fn files(kubeconfig: &str, home: &Path, directory: &Path) -> Vec<PathBuf> {
    let listed = kubeconfig.split(':').filter(|p| !p.is_empty());
    let listed: Vec<PathBuf> = listed.map(|p| directory.join(p)).collect();
    if listed.is_empty() {
        vec![home.join(".kube/config")]
    } else {
        listed
    }
}

/// Keeps an eye on the files and only reads them when they have changed.
#[derive(Default)]
pub struct Watch {
    seen: Vec<(PathBuf, Option<(SystemTime, u64)>)>,
    now: Option<Context>,
}

impl Watch {
    pub fn look(&mut self, kubeconfig: &str, home: &Path, directory: &Path) -> Option<Context> {
        let stamp = |path: PathBuf| {
            let about = fs::metadata(&path).ok();
            let stamp = about.and_then(|a| Some((a.modified().ok()?, a.len())));
            (path, stamp)
        };
        let files = files(kubeconfig, home, directory);
        // Anything else can take forever to read, or would be something of Crust itself. Without it
        // nobody knows what the others are worth.
        let is_odd = |path: &PathBuf| {
            let is_file = fs::metadata(path).is_ok_and(|a| a.is_file());
            path.starts_with("/dev") || !is_file && path.exists()
        };
        if files.iter().any(is_odd) {
            (self.seen, self.now) = Default::default();
            return None;
        }
        let seen: Vec<_> = files.into_iter().map(stamp).collect();
        if seen != self.seen {
            let read = |(path, stamp): &(PathBuf, Option<_>)| {
                stamp.and_then(|_| fs::read_to_string(path).ok())
            };
            let texts: Vec<String> = seen.iter().filter_map(read).collect();
            self.now = current(&texts);
            self.seen = seen;
        }
        self.now.clone()
    }

    /// The same with everything a command needs to get there later.
    fn origin(&mut self, kubeconfig: &str, home: &Path, directory: &Path) -> Option<Origin> {
        let context = self.look(kubeconfig, home, directory)?;
        let files = std::env::join_paths(files(kubeconfig, home, directory)).ok()?;
        Some(Origin {
            files: files.to_string_lossy().into(),
            context: context.name,
            namespace: context.namespace.unwrap_or("default".into()),
        })
    }
}

/// The current context. If several files have a say, the first one wins, like in kubectl.
fn current(files: &[String]) -> Option<Context> {
    let files: Vec<Config> = files.iter().map(|f| read(f)).collect::<Option<_>>()?;
    let name = files.iter().find_map(|f| f.current.clone())?;
    let known = files.iter().flat_map(|f| &f.contexts);
    let known = known.into_iter().find(|c| c.name == name).cloned();
    Some(known.unwrap_or(Context {
        name,
        ..Context::default()
    }))
}

#[derive(Default)]
struct Config {
    current: Option<String>,
    contexts: Vec<Context>,
}

/// Reads the two parts of the file that matter, in the form in which kubectl and all the others
/// write it. `None` if something in there is written in another way, with brackets for example. Half
/// of a context could hide that it is a production one.
fn read(text: &str) -> Option<Config> {
    let mut config = Config::default();
    // The key without indentation that everything below belongs to.
    let mut top = "";
    // Where the items of the list begin, where the keys of the item do, the part of the item, and
    // where the keys in that begin.
    let mut list = None;
    let mut item = None;
    let mut part = "";
    let mut inner = None;
    for line in text.lines() {
        let content = line.trim_start();
        let mut indent = line.len() - content.len();
        if content.is_empty() || content.starts_with('#') || content.starts_with("---") {
            continue;
        }
        if indent == 0 && !content.starts_with('-') {
            let (key, value) = pair(content);
            let is_odd = key == "contexts" && !["", "[]"].contains(&value.as_str());
            if is_odd || key.starts_with(['{', '"', '\'']) {
                return None;
            }
            (top, list) = (key, None);
            if key == "current-context" && !value.is_empty() {
                config.current = Some(value);
            }
            continue;
        }
        if top != "contexts" {
            continue;
        }
        let mut content = content;
        if let Some(rest) = content.strip_prefix('-')
            && *list.get_or_insert(indent) == indent
        {
            config.contexts.push(Context::default());
            indent += 1 + (rest.len() - rest.trim_start().len());
            content = rest.trim_start();
            (item, part, inner) = (None, "", None);
            if content.is_empty() {
                continue;
            }
        }
        let Some(context) = config.contexts.last_mut() else {
            continue;
        };
        let (key, value) = pair(content);
        if indent <= *item.get_or_insert(indent) {
            let is_odd = key == "context" && !["", "{}"].contains(&value.as_str());
            if is_odd || key.starts_with(['{', '"', '\'', '&', '*']) {
                return None;
            }
            part = key;
            inner = None;
            if key == "name" {
                context.name = value;
            }
        } else if part == "context" && *inner.get_or_insert(indent) == indent {
            match key {
                "cluster" => context.cluster = value,
                "namespace" => context.namespace = Some(value).filter(|v| !v.is_empty()),
                _ => {}
            }
        }
    }
    Some(config)
}

/// A key and its value, without quotes and comments. YAML has more than one way to say nothing.
fn pair(line: &str) -> (&str, String) {
    let (key, value) = line.split_once(':').unwrap_or((line, ""));
    let value = value.trim();
    for quote in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(quote)
            && let Some((inside, _)) = rest.split_once(quote)
        {
            return (key.trim(), inside.into());
        }
    }
    let value = value.split(" #").next().unwrap_or_default().trim_end();
    let is_nothing = value.starts_with('#') || ["null", "Null", "NULL", "~"].contains(&value);
    (key.trim(), if is_nothing { "" } else { value }.into())
}

/// Options in front of the actual command that come with a value.
pub const WITH_VALUE: [&str; 18] = [
    "-n",
    "--namespace",
    "--context",
    "--cluster",
    "--kubeconfig",
    "--user",
    "-s",
    "--server",
    "--as",
    "--as-group",
    "--as-uid",
    "--certificate-authority",
    "--client-certificate",
    "--client-key",
    "--request-timeout",
    "--cache-dir",
    "--tls-server-name",
    "-v",
];

/// What kubectl is to do, behind its first options.
fn verb<'a>(words: &mut impl Iterator<Item = &'a str>) -> Option<&'a str> {
    loop {
        let word = words.next()?;
        if WITH_VALUE.contains(&word) {
            words.next();
        } else if !word.starts_with('-') {
            return Some(word);
        }
    }
}

/// The command to type again after it broke. `None` if this one is over when it is over, which is
/// true for everything but the few that last.
pub fn again(arguments: &[String], kubeconfig: Option<&str>) -> Option<String> {
    // Neither on the screen nor in the preferences.
    let secret = |a: &String| a.starts_with("--token") || a.starts_with("--password");
    if arguments.iter().any(secret) {
        return None;
    }
    let mut rest = arguments.iter().skip(1);
    let command = verb(&mut rest.by_ref().map(String::as_str))?;
    let options: Vec<&String> = rest.take_while(|a| *a != "--").collect();
    let has = |long: &str, short: char, valued: &str| {
        options.iter().any(|o| {
            let letters = o.strip_prefix('-').filter(|o| !o.starts_with('-'));
            let mut letters = letters.unwrap_or_default().chars();
            // What follows one of these is its value.
            letters
                .by_ref()
                .take_while(|c| !valued.contains(*c))
                .any(|c| c == short)
                || **o == long
                || o.strip_prefix(long) == Some("=true")
        })
    };
    let lasts = match command {
        "port-forward" => true,
        "logs" => has("--follow", 'f', "clns"),
        // Without a terminal it is a single command, and that may have done its work already.
        "exec" => has("--tty", 't', "cfn"),
        _ => false,
    };
    let words: Vec<String> = arguments.iter().map(|a| quote(a)).collect();
    // The tab may not know this setting, and without it the command would go to another cluster.
    let setting = kubeconfig.map(|k| format!("KUBECONFIG={} ", quote(k)));
    lasts.then(|| setting.unwrap_or_default() + &words.join(" "))
}

/// Whether a command from `again` is a shell in a pod, and not only logs or a port.
pub fn is_shell(command: &str) -> bool {
    let words = input::words(command);
    let is_setting = |w: &&String| w.starts_with("KUBECONFIG=");
    let rest = words.iter().skip_while(is_setting).skip(1);
    verb(&mut rest.map(String::as_str)) == Some("exec")
}

/// Finds out from what a command has printed how it has ended.
pub fn ending(output: &str) -> Ending {
    const LOST: [&str; 3] = [
        "lost connection to pod",
        "command terminated with exit code 137",
        "command terminated with exit code 143",
    ];
    const BROKEN: [&str; 11] = [
        "unexpected EOF",
        "connection reset by peer",
        "broken pipe",
        "operation timed out",
        "i/o timeout",
        "client connection lost",
        "stream error: ",
        "websocket: close ",
        "use of closed network connection",
        "network is unreachable",
        "no route to host",
    ];
    const REFUSED: [&str; 11] = [
        "Unable to connect to the server",
        "The connection to the server ",
        "Error from server: error dialing backend",
        "Error from server (BadRequest): container ",
        "Error from server (InternalError)",
        "Error from server (ServiceUnavailable)",
        "Error from server (Timeout)",
        "error: error upgrading connection",
        "error: unable to upgrade connection",
        "error: unable to forward port because pod is not running",
        "error: timed out waiting for the condition",
    ];
    // More than that is no prompt any more, and then it was only something in a log.
    const PROMPT: usize = 6;
    for line in output.trim_end().lines().rev().take(PROMPT) {
        let line = line.trim_end();
        if line.ends_with("^C") {
            return Ending::Normal;
        } else if REFUSED.iter().any(|r| line.starts_with(r)) {
            return Ending::Refused;
        }
        // The message may come right behind the prompt in the pod.
        let error = line.find("error: ").map(|at| &line[at..]);
        if LOST.iter().any(|l| line.ends_with(l))
            || error.is_some_and(|e| BROKEN.iter().any(|b| e.contains(b)))
        {
            return Ending::Lost;
        }
    }
    Ending::Normal
}

/// A pod whose name is on the screen, and what it takes to reach it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pod {
    pub name: String,
    source: Source,
    /// Where it stands, if that is a list.
    row: Option<Row>,
}

/// A line of a list that kubectl has printed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    /// The line with the command, and what is above it, see `trace`.
    command: String,
    above: u64,
    /// The namespace, in a list of all of them.
    namespace: Option<String>,
}

/// What the command that has listed it said about the place, as it was typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Source {
    /// Whether it was `oc`. Those who use it may not have kubectl.
    is_oc: bool,
    namespace: Option<String>,
    context: Option<String>,
    cluster: Option<String>,
    /// The option, and the setting in front of the command.
    file: Option<String>,
    kubeconfig: Option<String>,
}

/// Finds a pod in a line. `above` gives the lines above, the next one first.
pub fn pod_at(
    line: &[char],
    at: usize,
    mut above: impl Iterator<Item = String>,
) -> Option<(Pod, Range<usize>)> {
    let words = words(line);
    let i = words.iter().position(|w| w.contains(&at))?;
    let word = |i: usize| line[words[i].clone()].iter().collect::<String>();
    // Such as pod/web-1, which is how it is written in all kinds of places.
    let text = word(i);
    let prefixed = ["pod/", "pods/"].iter().find_map(|p| text.strip_prefix(p));
    let is_listed = i <= 1 && is_row(line, i);
    if !is_listed && prefixed.is_none() {
        return None;
    }
    let mut pod = Pod {
        name: prefixed.unwrap_or(&text).into(),
        ..Pod::default()
    };
    if is_listed {
        let command = find_command(&mut above)?;
        pod.source = read_command(&command)?;
        let namespace = (i == 1).then(|| word(0));
        if namespace.is_some() {
            pod.source.namespace = namespace.clone();
        }
        pod.row = Some(Row {
            command,
            above: trace(above),
            namespace,
        });
    }
    // It ends up in a command, so it must not be anything else than a name.
    let namespace = pod.source.namespace.as_ref();
    if !is_name(&pod.name) || namespace.is_some_and(|n| !is_name(n)) {
        return None;
    }
    let end = words[i].end;
    let start = end - pod.name.len();
    Some((pod, start..end))
}

/// Whether a line of a list is about a pod whose name is the word `i`. The columns say so: a name,
/// 1/1, Running, 0. That is easier than looking for the title, which is not always there.
fn is_row(line: &[char], i: usize) -> bool {
    let words = words(line);
    let word = |i: usize| {
        words
            .get(i)
            .map(|w| line[w.clone()].iter().collect::<String>())
    };
    let ready = word(i + 1).is_some_and(|w| {
        let numbers = w.split_once('/').map(|(a, b)| [a, b]);
        numbers.is_some_and(|n| n.iter().all(|n| n.parse::<u16>().is_ok()))
    });
    let status = word(i + 2).is_some_and(|w| w.starts_with(char::is_uppercase));
    let restarts = word(i + 3).is_some_and(|w| w.parse::<u32>().is_ok());
    ready && status && restarts
}

/// Where the words of a line are.
fn words(line: &[char]) -> Vec<Range<usize>> {
    let mut words: Vec<Range<usize>> = Vec::new();
    for (i, _) in line.iter().enumerate().filter(|(_, c)| !c.is_whitespace()) {
        match words.last_mut() {
            Some(word) if word.end == i => word.end = i + 1,
            _ => words.push(i..i + 1),
        }
    }
    words
}

/// Whether something can be the name of a pod or a namespace, and nothing else than that.
pub fn is_name(name: &str) -> bool {
    let inside = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    name.len() <= 253
        && name.starts_with(inside)
        && name.ends_with(inside)
        && name.chars().all(|c| inside(c) || c == '-' || c == '.')
}

/// Whether a part of a line lists something.
fn calls(part: &str) -> bool {
    part.split_whitespace().any(|w| w == "get")
}

/// The command that has printed the list. It is right above, or further up if it has printed several
/// lists.
fn find_command(above: &mut impl Iterator<Item = String>) -> Option<String> {
    /// Lines that are searched for a command with several lists.
    const FAR: usize = 2000;
    let is_pod = |l: &String| {
        let line: Vec<char> = l.chars().collect();
        is_row(&line, 0) || is_row(&line, 1)
    };
    let mut line = above.by_ref().find(|l| !is_pod(l))?;
    if line.starts_with("NAME ") || line.starts_with("NAMESPACE ") {
        line = above.next()?;
        if line.trim().is_empty() {
            line = above.take(FAR).find(|l| calls(l))?;
        }
    }
    Some(line)
}

/// The command says where the list is from. `None` if there is something about it that cannot be read
/// for sure, because the same name may exist in another cluster.
fn read_command(line: &str) -> Option<Source> {
    let parts = line.split([';', '&', '|']).filter(|p| calls(p));
    let mut sources = parts.map(read_source);
    let Some(source) = sources.next() else {
        // Probably an alias.
        let last = line.rsplit([';', '&']).next().unwrap_or_default();
        return read_source(last.split('|').next().unwrap_or_default());
    };
    // Several commands have printed several lists, and this one can be from any of them.
    sources.all(|s| s == source).then_some(source)?
}

fn read_source(command: &str) -> Option<Source> {
    // The shell may make something else out of all others.
    let is_plain = |v: &str| {
        let plain = |c: char| c.is_alphanumeric() || "_-./:@~+%,".contains(c);
        !v.is_empty() && v.chars().all(plain)
    };
    read_words(command.split_whitespace(), |v| {
        is_plain(v).then(|| v.into())
    })
}

/// Goes through the words of a command. `read` makes of a value what can be typed again.
fn read_words<'a>(
    mut words: impl Iterator<Item = &'a str>,
    read: impl Fn(&str) -> Option<String>,
) -> Option<Source> {
    let mut source = Source::default();
    while let Some(word) = words.next() {
        let (option, value) = match word.split_once('=') {
            Some((option, value)) => (option, Some(value)),
            None => (word, None),
        };
        let mut value = || value.or_else(|| words.next());
        let known = match option {
            "KUBECONFIG" => &mut source.kubeconfig,
            "-n" | "--namespace" => &mut source.namespace,
            "--context" => &mut source.context,
            "--cluster" => &mut source.cluster,
            "--kubeconfig" => &mut source.file,
            _ => {
                source.is_oc |= word == "oc";
                if let Some(short) = word.strip_prefix("-n").filter(|n| is_name(n)) {
                    source.namespace = Some(short.into());
                }
                continue;
            }
        };
        *known = Some(read(value()?)?);
    }
    Some(source)
}

impl Pod {
    /// One of the current context.
    pub fn new(name: &str, namespace: &str, context: &str, is_oc: bool) -> Pod {
        Pod {
            name: name.into(),
            source: Source {
                is_oc,
                namespace: Some(quote(namespace)),
                // If the shell has moved on to another cluster, an error is better than the logs of
                // a pod there with the same name.
                context: Some(quote(context)),
                ..Source::default()
            },
            row: None,
        }
    }

    pub fn title(&self) -> String {
        match &self.source.namespace {
            Some(namespace) => format!("{} in {namespace}", self.name),
            None => self.name.clone(),
        }
    }

    /// The command that follows its logs.
    pub fn logs(&self, kubeconfig: Option<&str>) -> String {
        let [(_, logs), ..] = self.commands(kubeconfig);
        logs
    }

    /// What can be done with it, with a name for the menu. `kubeconfig` is for a tab that does not
    /// know the setting of this one.
    pub fn commands(&self, kubeconfig: Option<&str>) -> [(&'static str, String); 3] {
        let from = &self.source;
        let setting = from.kubeconfig.clone().or(kubeconfig.map(quote));
        let setting = setting.map_or(String::new(), |k| format!("KUBECONFIG={k} "));
        let options = [
            ("--kubeconfig", &from.file),
            ("--cluster", &from.cluster),
            ("--context", &from.context),
            ("-n", &from.namespace),
        ];
        let options = options.map(|(option, value)| match value {
            Some(value) => format!("{option} {value} "),
            None => String::new(),
        });
        let options = options.concat();
        let program = if from.is_oc { "oc" } else { "kubectl" };
        let name = &self.name;
        let command =
            |start: &str, end: &str| format!("{setting}{program} {start} {options}{name}{end}");
        [
            ("Follow Logs", command("logs -f --tail=100", "")),
            ("Describe", command("describe pod", "")),
            ("Open Shell", command("exec -it", " -- sh")),
        ]
    }
}

/// What a tab has to say about clusters: which one its next command goes to, and where the last ones
/// went. The shell does not tell, so this comes from the lines at the prompt, from the programs they
/// start, and from the files the shell has read at its start.
pub struct Tab {
    home: PathBuf,
    setting: Setting,
    /// Names for kubectl, with and without a cluster of their own.
    aliases: Vec<(String, String)>,
    /// The last ones, and whether there were more.
    commands: Vec<Command>,
    has_gaps: bool,
    watch: Watch,
}

/// The value of `KUBECONFIG` in a tab, empty for none.
#[derive(Debug, PartialEq, Eq)]
enum Setting {
    /// The shell sets it by itself. The next program knows to what.
    Unknown,
    Known(String),
    /// It was changed, or a program came with another one that may have been for this program alone.
    /// Until somebody confirms one of these, the cluster is unknown.
    Unsure(Vec<Guess>),
}

/// A value of `KUBECONFIG` as somebody has written it. What the shell makes of its beginning is not
/// always clear, but the end says enough to recognize it.
#[derive(Debug, PartialEq, Eq)]
struct Guess {
    end: String,
    is_all: bool,
}

/// A line that was entered at a prompt.
struct Command {
    /// The whole line, and the part in front of the cursor, because what is behind it can be a
    /// suggestion of the shell. Nothing if the shell was busy. Then nobody knows what the line will
    /// look like once it is its turn.
    line: Option<[String; 2]>,
    /// What was above it, see `trace`. Tells apart two that read the same.
    above: u64,
    /// It was entered on a server.
    is_far: bool,
    /// Where it went, if that is known.
    origin: Option<Origin>,
    /// What kubectl was really called with, if it was seen.
    called: Option<Source>,
    /// There was more than one, each with something else.
    is_mixed: bool,
}

/// Where a command went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    /// What to set `KUBECONFIG` to, with whole paths.
    files: String,
    context: String,
    namespace: String,
}

/// What a line does with `KUBECONFIG`.
#[derive(Debug, PartialEq, Eq)]
enum Change<'a> {
    Nothing,
    /// It is only for the command behind it.
    ForCommand,
    /// It stays. With the value as it was written, and the rest of the line.
    ForTab(&'a str, &'a str),
}

impl Tab {
    /// A new one. What the shell has set by itself is unknown, and the usual cluster could be wrong.
    pub fn new() -> Tab {
        let given = |name: &str| std::env::var(name).ok();
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        Tab::starting(&home, &given)
    }

    /// `given` tells the variables the shell starts with.
    pub fn starting(home: &Path, given: &dyn Fn(&str) -> Option<String>) -> Tab {
        let shell = given("SHELL").unwrap_or("/bin/zsh".into());
        let files = StartFiles::read(home, &shell, given);
        let own = given("KUBECONFIG").unwrap_or_default();
        let mentions = files.own.lines().filter(|l| l.contains(SETTING));
        // Others only talk about it, the prompts that show a cluster for example.
        let others = files
            .others
            .lines()
            .filter(|l| l.contains("KUBECONFIG:=") || matches!(change(l), Change::ForTab(..)));
        let mut mentions = mentions.chain(others).peekable();
        let setting = if !files.is_complete {
            Setting::Unknown
        } else if mentions.peek().is_none() {
            Setting::Known(own)
        } else {
            let guesses = mentions.filter_map(|l| match change(l) {
                Change::ForCommand => None,
                Change::ForTab(value, _) => Some(Guess::new(value)),
                Change::Nothing => Some(None),
            });
            let mut guesses: Vec<Option<Guess>> = guesses.collect();
            guesses.push(Some(Guess::exactly(&own)));
            let guesses = guesses.into_iter().collect::<Option<_>>();
            guesses.map_or(Setting::Unknown, Setting::Unsure)
        };
        let mut aliases = files.aliases;
        let all = aliases.clone();
        aliases.retain(|(name, value)| {
            let is_about_it = |v: &str| v.contains(SETTING) || v.split_whitespace().any(is_kubectl);
            let named = value.split_whitespace().next().unwrap_or_default();
            let behind = all
                .iter()
                .find(|(other, _)| other == named && other != name);
            is_about_it(value) || behind.is_some_and(|(_, v)| is_about_it(v))
        });
        Tab {
            home: home.into(),
            setting,
            aliases,
            commands: Vec::new(),
            has_gaps: false,
            watch: Watch::default(),
        }
    }

    /// The value of `KUBECONFIG`, empty for none. `None` if nobody knows it for sure.
    pub fn kubeconfig(&self) -> Option<String> {
        match &self.setting {
            Setting::Known(value) => Some(value.clone()),
            _ => None,
        }
    }

    /// Where the next command goes.
    pub fn origin(&mut self, directory: &Path) -> Option<Origin> {
        let setting = self.kubeconfig()?;
        self.watch.origin(&setting, &self.home, directory)
    }

    /// Somebody has entered a line, see `Command`. `above` are the lines over it, the next one first.
    /// `directory` is where the shell is, and nothing on a server.
    pub fn enter(&mut self, line: [String; 2], above: Vec<String>, directory: Option<&Path>) {
        let origin = directory.and_then(|d| self.origin(d));
        if directory.is_some() {
            self.change(&line);
        }
        self.note(Command {
            line: Some(line).filter(|l| l[0].len() <= LONG),
            above: trace(above.into_iter()),
            is_far: directory.is_none(),
            origin,
            called: None,
            is_mixed: false,
        });
    }

    /// The same for a line whose turn comes later, because a program is running or because several
    /// were pasted. Nobody sees what becomes of it.
    pub fn enter_early(&mut self, line: &str, is_far: bool) {
        if !is_far {
            self.change(&[line.into(), line.into()]);
        }
        if self.commands.last().is_none_or(|c| c.line.is_some()) {
            self.note(Command {
                line: None,
                above: 0,
                is_far,
                origin: None,
                called: None,
                is_mixed: false,
            });
        }
    }

    fn note(&mut self, command: Command) {
        /// The oldest ones are forgotten.
        const MOST: usize = 100;
        if self.commands.len() == MOST {
            self.commands.remove(0);
            self.has_gaps = true;
        }
        self.commands.push(command);
    }

    /// Whatever a line sets `KUBECONFIG` to is unknown until a program confirms it.
    fn change(&mut self, line: &[String; 2]) {
        let set = |line: &String| match change(&self.expand(line)) {
            Change::ForTab(value, _) => Some(Guess::new(value)),
            _ => None,
        };
        let found: Vec<Option<Guess>> = line.iter().filter_map(set).collect();
        let mut words = line[0].split_whitespace();
        if words.any(|w| ["alias", "unalias", "source"].contains(&w)) {
            // From now on they can stand for something else than in the start files.
            self.aliases.clear();
        }
        if found.is_empty() {
            return;
        }
        // Either the rest is only a suggestion, or the cursor was not at the end.
        let before = self.kubeconfig().filter(|_| found.len() == 1);
        let before = before.map(|b| Guess::exactly(&b));
        self.setting = Setting::Unsure(found.into_iter().flatten().chain(before).collect());
    }

    /// Learns from a program that runs in a directory, by what it was called with and its own
    /// `KUBECONFIG`. `screen` is what was printed last, and empty while something else covers it.
    pub fn learn(&mut self, arguments: &[String], seen: &str, screen: &str, directory: &Path) {
        let program = arguments.first().map_or("", String::as_str);
        let mut line = String::new();
        if let Some([whole, typed]) = self.commands.last_mut().and_then(|c| c.line.as_mut()) {
            // By now the shell has put the line there for good. A suggestion is gone, and what was
            // typed too fast has arrived.
            let all = screen.lines().map(str::trim_end);
            let mut all = all.rev().filter(|l| !typed.is_empty() && l.len() <= LONG);
            if let Some(line) = all.find(|l| l.starts_with(typed.as_str())) {
                *whole = line.into();
                *typed = line.into();
            }
            line = whole.clone();
        }
        let line = self.expand(&line);
        self.settle(seen, &line, program);

        // A name in the line can stand for several commands, and only this one prints pods.
        let is_pod = |kind: &str| ["po", "pod", "pods", "all"].contains(&kind);
        let gets = arguments.iter().any(|a| a == "get")
            && arguments.iter().any(|a| a.split(',').any(is_pod));
        if let Some(command) = self.commands.last_mut()
            && gets
            && is_kubectl(program)
            && let Some(called) =
                read_words(arguments.iter().map(String::as_str), |v| Some(quote(v)))
        {
            command.is_mixed |= command.called.as_ref().is_some_and(|c| *c != called);
            let is_clear = !command.is_mixed;
            command.called = is_clear.then_some(called);
            let origin = self.watch.origin(seen, &self.home, directory);
            command.origin = origin.filter(|_| is_clear);
        }
    }

    /// Decides whether the `KUBECONFIG` of a program is that of the tab.
    fn settle(&mut self, seen: &str, line: &str, program: &str) {
        let known = || Setting::Known(seen.into());
        match change(line) {
            Change::ForCommand => return,
            Change::ForTab(value, rest) => {
                // The program may also have been in front of it, or have another one yet.
                let guess = Guess::new(value);
                let is_it = match &guess {
                    Some(guess) => guess.fits(seen),
                    None => change(rest) == Change::Nothing && names(rest, program),
                };
                self.setting = match is_it {
                    true => known(),
                    false => Setting::Unsure(guess.into_iter().collect()),
                };
                return;
            }
            Change::Nothing => {}
        }
        // Behind another name, such as an alias or a function, there can be one for it alone.
        let is_plain = names(line, program);
        match &self.setting {
            Setting::Known(value) if value == seen => {}
            Setting::Known(value) if !is_plain => {
                self.setting = Setting::Unsure(vec![Guess::exactly(value)]);
            }
            Setting::Unsure(guesses) if !is_plain && !guesses.iter().any(|g| g.fits(seen)) => {}
            _ => self.setting = known(),
        }
    }

    /// Puts in what the aliases in a line stand for, as far as the start files tell.
    fn expand(&self, line: &str) -> String {
        /// Aliases that stand for others.
        const DEEP: usize = 3;
        let mut line = line.to_string();
        let mut used: Vec<&str> = Vec::new();
        for _ in 0..DEEP {
            let mut next = String::new();
            for part in line.split_inclusive([';', '&', '|']) {
                // In front of it is the prompt, and behind it are only arguments.
                let end = |w: &str| w.trim_end_matches([';', '&', '|']).len();
                let words = part.split_whitespace().map(|w| &w[..end(w)]);
                let alias = |w: &str| {
                    let alias = self.aliases.iter().find(|(name, _)| name == w);
                    alias.filter(|(name, _)| !used.contains(&name.as_str()))
                };
                let mut words = words.map(|w| (w, alias(w)));
                let first = words.find(|(w, alias)| alias.is_some() || is_kubectl(w));
                if let Some((word, Some((name, value)))) = first {
                    let at = word.as_ptr() as usize - part.as_ptr() as usize;
                    next.extend([&part[..at], value, &part[at + word.len()..]]);
                    used.push(name);
                } else {
                    next.push_str(part);
                }
            }
            line = next;
        }
        line
    }

    /// Completes a pod in a list with what its command does not say: where that went. `now` is where
    /// the next one goes, `is_far` says that it goes to a server, and `is_here` that it does not need
    /// a new tab. `None` if the list can be from another cluster than the command for the pod would
    /// reach.
    pub fn locate(
        &self,
        pod: Pod,
        now: Option<&Origin>,
        is_far: bool,
        is_here: bool,
    ) -> Option<Pod> {
        let Some(row) = &pod.row else {
            return Some(pod);
        };
        let line = self.expand(&row.command);
        let mut source = read_command(&line)?;
        if !source.is_told() {
            let at = self.find(row)?;
            let command = &self.commands[at];
            if command.is_far != is_far {
                return None;
            }
            // It calls kubectl again and again, each time wherever that goes by now.
            if is_watch(&line) && command.origin.as_ref() != now {
                return None;
            }
            // Any other name can have a cluster of its own.
            let is_plain = line.split_whitespace().any(is_kubectl);
            match &command.called {
                Some(called) if !is_plain || called.is_told() => source = called.clone(),
                None if !is_plain => return None,
                _ => {}
            }
            // Something in front of it may have switched to another cluster.
            let is_certain = command.called.is_some() || is_first(&line);
            match command.origin.as_ref().filter(|_| is_certain) {
                _ if source.is_told() => {}
                Some(origin) => source.complete(origin, now),
                None if is_here && self.is_still_there(at) => {}
                None => return None,
            }
        }
        if row.namespace.is_some() {
            source.namespace = row.namespace.clone();
        }
        Some(Pod { source, ..pod })
    }

    /// The command that has printed a list. If several read the same and went to different places,
    /// what was above it has to decide.
    fn find(&self, row: &Row) -> Option<usize> {
        if is_watch(&row.command) {
            let last = self.commands.len().checked_sub(1)?;
            let [line, _] = self.commands[last].line.as_ref()?;
            let is_it = line.split_whitespace().any(|w| w == "watch");
            return (is_it && change(line) == Change::Nothing).then_some(last);
        }
        // Some shells make the prompt shorter once it is not needed any more.
        let line = row.command.trim_end();
        let (_, short) = line.split_once(' ').unwrap_or_default();
        let is_it = |l: &String| {
            let before = l.strip_suffix(short).filter(|_| !short.trim().is_empty());
            l == line || before.is_some_and(|b| b.ends_with(' '))
        };
        let is_there = |c: &Command| c.line.is_some() && c.above == row.above;
        // Return can come before the shell has shown everything that was typed.
        let is_start = |l: &String| !l.trim().is_empty() && line.starts_with(l.as_str());
        let fits = |c: &Command| {
            let fits = |l: &[String; 2]| l.iter().any(is_it) || is_there(c) && is_start(&l[1]);
            c.line.as_ref().is_none_or(fits)
        };
        let is_sure = |all: &[usize]| {
            let all: Vec<&Command> = all.iter().map(|i| &self.commands[*i]).collect();
            let is_same = |c: &&Command| {
                let first = all[0];
                c.origin.is_some() && (&c.origin, &c.called) == (&first.origin, &first.called)
            };
            match all[..] {
                [] => false,
                [one] => one.line.is_some(),
                _ => all.iter().all(is_same),
            }
        };
        let mut all: Vec<usize> = (0..self.commands.len()).collect();
        all.retain(|i| fits(&self.commands[*i]));
        if self.has_gaps || !is_sure(&all) {
            all.retain(|i| is_there(&self.commands[*i]));
        }
        all.last().copied().filter(|_| is_sure(&all))
    }

    /// Whether everything since a command has only looked at the cluster, so that the next one goes
    /// wherever that one went.
    fn is_still_there(&self, at: usize) -> bool {
        const LOOKS: [&str; 8] = [
            "get",
            "logs",
            "describe",
            "exec",
            "port-forward",
            "top",
            "events",
            "explain",
        ];
        self.commands[at..].iter().enumerate().all(|(i, command)| {
            let Some([line, _]) = &command.line else {
                return false;
            };
            let line = self.expand(line);
            let parts = parts(&line);
            // Nothing may have come behind the list either.
            if i == 0 {
                return parts.len() == 1 || parts.last().is_some_and(|p| calls(p));
            }
            let mut words = line.split_whitespace().skip_while(|w| !is_kubectl(w));
            let verb = verb(&mut words.by_ref().skip(1));
            let is_alone = parts.len() == 1 && !line.contains('`') && !line.contains("$(");
            is_alone && verb.is_some_and(|v| LOOKS.contains(&v))
        })
    }
}

impl Default for Tab {
    fn default() -> Tab {
        Tab::new()
    }
}

impl Guess {
    /// `None` if nothing of it can be read.
    fn new(value: &str) -> Option<Guess> {
        let value: String = value.chars().filter(|c| !"\"'\\".contains(*c)).collect();
        let behind = |c: char| value.rfind(c).map_or(0, |i| i + 1);
        let mut start = [')', '}', '`', '~']
            .map(behind)
            .into_iter()
            .max()
            .unwrap_or(0);
        if let Some(name) = value.rfind('$') {
            let is_letter = |c: char| c.is_ascii_alphanumeric() || c == '_';
            let rest = value[name + 1..].trim_start_matches(is_letter);
            start = start.max(value.len() - rest.len());
        }
        let (is_all, end) = (start == 0, value[start..].to_string());
        (is_all || !end.is_empty()).then_some(Guess { end, is_all })
    }

    fn exactly(value: &str) -> Guess {
        Guess {
            end: value.into(),
            is_all: true,
        }
    }

    fn fits(&self, value: &str) -> bool {
        value == self.end || !self.is_all && value.ends_with(&self.end)
    }
}

impl Source {
    /// Whether the command itself says which cluster it means.
    fn is_told(&self) -> bool {
        self.context.is_some() || self.file.is_some() || self.kubeconfig.is_some()
    }

    fn complete(&mut self, origin: &Origin, now: Option<&Origin>) {
        self.context = Some(quote(&origin.context));
        self.namespace.get_or_insert(quote(&origin.namespace));
        // Clusters in different files often have the same name.
        if now.is_none_or(|n| n.files != origin.files) {
            self.kubeconfig = Some(quote(&origin.files));
        }
    }
}

const SETTING: &str = "KUBECONFIG";

/// Nobody types more than that. It is something that was pasted.
const LONG: usize = 1000;

fn change(line: &str) -> Change<'_> {
    const KEEPS: [&str; 7] = [
        "export", "typeset", "declare", "readonly", "setenv", "set", "unset",
    ];
    let mut change = Change::Nothing;
    for (at, _) in line
        .match_indices(SETTING)
        .filter(|_| line.len() <= 2 * LONG)
    {
        let (before, behind) = (&line[..at], &line[at + SETTING.len()..]);
        let is_part = |c: char| c.is_alphanumeric() || "_${".contains(c);
        if before.ends_with(is_part) || behind.starts_with(|c| is_part(c) && c != '{') {
            continue;
        }
        let part = before.rsplit([';', '&', '|']).next().unwrap_or_default();
        let keeps = part.split_whitespace().find(|w| KEEPS.contains(w));
        // That is another shell, and it ends right there.
        let opened = before.matches('(').count() > before.matches(')').count();
        let is_inside = opened || before.contains(" -c ");
        if let Some(behind) = behind.strip_prefix('=') {
            let value = first_word(behind);
            let rest = &behind[value.len()..];
            let mut next = rest.trim_start();
            while let Some((name, other)) = next.split_once('=')
                && !name.is_empty()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                next = other[first_word(other).len()..].trim_start();
            }
            let is_end = next.is_empty() || next.starts_with([';', '&', '|', ')', '}', '#']);
            if is_inside || keeps.is_none() && !is_end && !next.starts_with("exec ") {
                // What stays counts for more.
                if change == Change::Nothing {
                    change = Change::ForCommand;
                }
            } else {
                change = Change::ForTab(value, rest);
            }
        } else if let Some(keeps) = keeps.filter(|_| !is_inside) {
            // The shell called fish has no equals sign. To export it alone is to keep what it was.
            let value = first_word(behind.trim_start());
            let end = value.as_ptr() as usize + value.len() - behind.as_ptr() as usize;
            change = match keeps {
                "unset" => Change::ForTab("", behind),
                _ if value.is_empty() => Change::ForTab("$", behind),
                _ => Change::ForTab(value, &behind[end..]),
            };
        }
    }
    change
}

/// Whether a line calls a program by its name or its path.
fn names(line: &str, program: &str) -> bool {
    let name = program.rsplit('/').next().unwrap_or_default();
    let is_it = |word: &str| {
        // The folder in the prompt can have the same name, so a path needs one on both sides.
        let is_path = word.contains('/') && program.contains('/');
        let last = word.rsplit('/').next().unwrap_or_default();
        let word = if is_path { last } else { word };
        word == name || is_kubectl(name) && PROGRAMS.contains(&word)
    };
    let between = |c: char| c.is_whitespace() || ";&|()`\"'".contains(c);
    !name.is_empty() && line.split(between).any(is_it)
}

fn is_kubectl(word: &str) -> bool {
    let name = word.rsplit('/').next().unwrap_or_default();
    PROGRAMS.contains(&name)
}

/// Whether this is the title of `watch`, which repeats a command on a screen of its own.
fn is_watch(line: &str) -> bool {
    line.starts_with("Every ")
}

/// The commands in a line that come one after the other.
fn parts(line: &str) -> Vec<&str> {
    let parts = line.split([';', '&']);
    parts.filter(|p| !p.trim().is_empty()).collect()
}

/// Whether nothing else happens before the last list of a line. Clearing the screen is fine.
fn is_first(line: &str) -> bool {
    let parts = parts(line);
    let last = parts.iter().rposition(|p| calls(p));
    let last = last.unwrap_or(parts.len().saturating_sub(1));
    let is_harmless = |p: &&str| calls(p) || p.split_whitespace().next_back() == Some("clear");
    parts[..last].iter().all(is_harmless)
}

/// Boils the lines above a command down to a number. A few of them are enough to tell it from
/// another one that reads the same.
fn trace(above: impl Iterator<Item = String>) -> u64 {
    const FAR: usize = 40;
    const LINES: usize = 4;
    let mut hasher = DefaultHasher::new();
    let lines = above.take(FAR).filter(|l| !l.trim().is_empty());
    for line in lines.take(LINES) {
        let letters = line.chars().filter(|c| !c.is_whitespace());
        letters.for_each(|c| c.hash(&mut hasher));
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "apiVersion: v1
clusters:
- cluster:
    certificate-authority-data: LS0t
    server: https://10.0.0.1:6443
  name: main
contexts:
- context:
    cluster: main
    extensions:
    - extension:
        provider: minikube.sigs.k8s.io
      name: context_info
    namespace: shop
    user: me
  name: staging
- context:
    cluster: \"eu-prod\"
    user: me
  name: 'eu'  # careful
current-context: staging
kind: Config
users:
- name: me
  user:
    token: secret
";

    fn context(files: &[&str]) -> Option<Context> {
        current(&files.iter().map(|f| f.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn reads_the_current_context() {
        let staging = context(&[CONFIG]).unwrap();
        assert_eq!(staging.label(), "staging · shop");
        assert_eq!(staging.cluster, "main");
        assert!(!staging.is_production());
        let eu = CONFIG.replace("current-context: staging", "current-context: eu");
        let eu = context(&[&eu]).unwrap();
        assert_eq!((eu.label().as_str(), eu.namespace.as_ref()), ("eu", None));
        assert!(eu.is_production(), "the cluster says so");

        // The way others write it.
        let other = "current-context: \"a\"\ncontexts:\n  - name: b\n    context:\n      cluster: x\n      namespace: wrong\n  - name: a\n    context:\n      user: u\n      namespace: right\n";
        assert_eq!(context(&[other]).unwrap().label(), "a · right");
        // Several files: the first one that says something counts.
        let first = "contexts:\n- context:\n    cluster: c\n    namespace: mine\n  name: eu\ncurrent-context: \"\"\n";
        let second = CONFIG.replace("current-context: staging", "current-context: eu");
        assert_eq!(context(&[first, &second]).unwrap().label(), "eu · mine");
        assert_eq!(context(&[first, CONFIG]).unwrap().label(), "staging · shop");
        for nothing in [
            "",
            "current-context: \"\"\n",
            "{\"kind\": \"Config\"}",
            "- a\n- b",
        ] {
            assert_eq!(context(&[nothing]), None, "{nothing}");
        }
        assert_eq!(
            context(&["current-context: gone\n"]).unwrap().label(),
            "gone"
        );
    }

    #[test]
    fn looks_again_when_a_file_changes() {
        let home = std::env::temp_dir().join(format!("crust-kube-{}", std::process::id()));
        fs::create_dir_all(home.join(".kube")).unwrap();
        let mut watch = Watch::default();
        let mut look = |setting: &str| watch.look(setting, &home, &home).map(|c| c.label());
        assert_eq!(look(""), None);
        fs::write(home.join(".kube/config"), CONFIG).unwrap();
        assert_eq!(look("").as_deref(), Some("staging · shop"));
        fs::write(home.join("other"), "current-context: other-one\n").unwrap();
        assert_eq!(look("other:").as_deref(), Some("other-one"));
        let both = format!("{}:/no/such/file", home.join(".kube/config").display());
        assert_eq!(look(&both).as_deref(), Some("staging · shop"));
        let eu = CONFIG.replace("current-context: staging", "current-context: eu");
        fs::write(home.join(".kube/config"), eu).unwrap();
        assert_eq!(look("").as_deref(), Some("eu"));
        fs::remove_dir_all(&home).unwrap();
        assert_eq!(look(""), None);
    }

    #[test]
    fn notices_a_setting_of_the_shell() {
        let home = std::env::temp_dir().join(format!("crust-shell-{}", std::process::id()));
        let zsh = home.join("zsh");
        fs::create_dir_all(&zsh).unwrap();
        let folder = zsh.to_str().unwrap();
        let given = |name: &str| match name {
            "SHELL" => Some("/bin/zsh".into()),
            "ZDOTDIR" => Some(folder.into()),
            "KUBECONFIG" => Some("/given".into()),
            _ => None,
        };
        let known = || Tab::starting(&home, &given).kubeconfig();
        assert_eq!(known().as_deref(), Some("/given"));
        let write = |text: &str| fs::write(zsh.join(".zshrc"), text).unwrap();
        write("# export KUBECONFIG=~/a\nalias k=kubectl\nsource ~/more\n");
        assert_eq!(known().as_deref(), Some("/given"));
        // Files of others only talk about it. Somebody has to set it.
        fs::write(home.join("more"), "PROMPT=\"${KUBECONFIG:-none}\"\n").unwrap();
        assert_eq!(known().as_deref(), Some("/given"));
        fs::write(home.join("more"), "export KUBECONFIG=~/a\n").unwrap();
        assert_eq!(known(), None);
        fs::remove_file(home.join("more")).unwrap();
        // Nobody knows what is in there.
        write("source $UNKNOWN/file\n");
        assert_eq!(known(), None);
        write("");
        fs::write(home.join(".profile"), "\u{e9}\n  export KUBECONFIG=~/a\n").unwrap();
        assert_eq!(known(), None);
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn names_of_the_clouds_are_shortened() {
        let label = |name: &str| {
            let name = name.into();
            Context {
                name,
                ..Context::default()
            }
            .label()
        };
        assert_eq!(
            label("arn:aws:eks:eu-central-1:123:cluster/shop-prod"),
            "shop-prod"
        );
        assert_eq!(label("gke_acme-live_europe-west1_main"), "acme-live/main");
        assert_eq!(
            label("shop/api-acme-com:6443/me"),
            "shop/api-acme-com:6443/me"
        );
    }

    #[test]
    fn knows_production() {
        for yes in [
            "prod",
            "Production",
            "eu-prod-1",
            "prod2",
            "shop_prd",
            "live",
            "euprod",
            "prodeu",
            "arn:aws:eks:eu-central-1:123:cluster/prod",
            "gke_acme-live_europe-west1_main",
            "milano-prod",
            "casino-prod",
            "volcano-prod-eu",
            "knot-live",
            "milanoprod",
            "shopproduction",
            "productioneu",
        ] {
            assert!(means_production(yes), "{yes}");
        }
        for no in [
            "",
            "staging",
            "non-prod",
            "nonprod",
            "noprod",
            "pre-prod",
            "preprod-2",
            "not-prod",
            "no_live",
            "nonproduction",
            "pre-production",
            "products",
            "producer",
            "reproduce",
            "delivery",
            "olive",
            "dev",
        ] {
            assert!(!means_production(no), "{no}");
        }
    }

    fn again(line: &str) -> Option<String> {
        let arguments: Vec<String> = line.split(' ').map(String::from).collect();
        super::again(&arguments, None)
    }

    #[test]
    fn only_what_lasts_is_worth_repeating() {
        for line in [
            "kubectl port-forward svc/web 8080:80",
            "kubectl -n logs --context eu port-forward web-1 8080",
            "kubectl logs -f web-1",
            "kubectl logs web-1 --follow=true",
            "kubectl logs -pf deploy/web -c app",
            "oc exec -it web-1 -- bash",
            "kubectl exec -ti web-1 -c app -- psql -f x",
            "kubectl exec --stdin --tty web-1 -- sh",
        ] {
            assert_eq!(again(line).as_deref(), Some(line));
        }
        for line in [
            "kubectl",
            "kubectl get pods -w",
            "kubectl -n port-forward get pods",
            "kubectl logs web-1",
            "kubectl logs web-1 -cf",
            "kubectl exec web-1 -- rm -rt /tmp/x",
            "kubectl exec -i web-1 -- psql",
            "kubectl delete -f web.yaml",
            "kubectl --token=abc port-forward web-1 8080",
        ] {
            assert_eq!(again(line), None, "{line}");
        }
        let line = ["kubectl", "logs", "-f", "web-1"].map(String::from);
        assert_eq!(
            super::again(&line, Some("/a b:/c")).unwrap(),
            "KUBECONFIG=/a\\ b:/c kubectl logs -f web-1"
        );
    }

    #[test]
    fn tells_a_broken_command_from_one_that_is_done() {
        const PROMPT: &str = "\n\n~/dev on main\n> ";
        for (output, expected) in [
            (
                "Handling connection for 8080\nerror: lost connection to pod",
                Ending::Lost,
            ),
            ("GET /\nerror: unexpected EOF", Ending::Lost),
            (
                "half a line error: http2: client connection lost",
                Ending::Lost,
            ),
            (
                "root@web-1:/# command terminated with exit code 137",
                Ending::Lost,
            ),
            (
                "root@web-1:/# error: read tcp 10.0.0.2:51234->10.0.0.1:6443: read: operation timed out",
                Ending::Lost,
            ),
            (
                "Unable to connect to the server: dial tcp: lookup eu: no such host",
                Ending::Refused,
            ),
            (
                "The connection to the server 10.0.0.1:6443 was refused - did you specify the right host or port?",
                Ending::Refused,
            ),
            (
                "error: unable to forward port because pod is not running. Current status=Pending",
                Ending::Refused,
            ),
            (
                "Error from server (NotFound): pods \"web-1\" not found",
                Ending::Normal,
            ),
            (
                "error: unable to listen on any of the requested ports: [{8080 80}]",
                Ending::Normal,
            ),
            (
                "root@web-1:/# exit\ncommand terminated with exit code 130",
                Ending::Normal,
            ),
            ("GET /\nerror: unexpected EOF\n^C", Ending::Normal),
            (
                "error: unexpected EOF\nGET /1\nGET /2\nGET /3\nGET /4",
                Ending::Normal,
            ),
            ("", Ending::Normal),
        ] {
            assert_eq!(ending(&format!("{output}{PROMPT}")), expected, "{output}");
        }
    }

    /// The pod at the `|` in the last line that has one. It is not part of the text.
    fn pod(screen: &str) -> Option<(String, Pod)> {
        let lines: Vec<&str> = screen.lines().collect();
        let row = lines.iter().rposition(|l| l.contains('|')).unwrap();
        let at = lines[row].chars().position(|c| c == '|').unwrap();
        let line: Vec<char> = lines[row].replace('|', "").chars().collect();
        let above = lines[..row].iter().rev().map(|l| l.to_string());
        let (pod, range) = pod_at(&line, at, above)?;
        Some((line[range].iter().collect(), pod))
    }

    fn logs(screen: &str) -> Option<String> {
        let (text, pod) = pod(screen)?;
        assert_eq!(text, pod.name);
        Some(pod.commands(None)[0].1.clone())
    }

    #[test]
    fn finds_pods_in_lists() {
        let list = "NAME        READY   STATUS             RESTARTS      AGE
web-7d9f8   1/1     Running            0             3d
we|b-x2k    0/1     CrashLoopBackOff   12 (3m ago)   3d";
        let expect = |rest: &str| Some(format!("kubectl logs -f --tail=100 {rest}"));
        for (command, rest) in [
            ("~ > kubectl get pods", "web-x2k"),
            ("~ > k get po -n shop", "-n shop web-x2k"),
            ("~ > kgp -nshop", "-n shop web-x2k"),
            (
                "~ > kubectl --context=eu get po --namespace shop -o wide",
                "--context eu -n shop web-x2k",
            ),
            (
                "Every 2.0s: kubectl get pods -n shop    vm: Mon Dec 28\n",
                "-n shop web-x2k",
            ),
            (
                "> k get svc,po -n shop\nNAME   TYPE\nsvc/a  ClusterIP\n",
                "-n shop web-x2k",
            ),
            (
                "~ > export KUBECONFIG=$HOME/a; k get po -n shop | grep -n web",
                "-n shop web-x2k",
            ),
            ("~ > clear && kgp -n shop | grep web", "-n shop web-x2k"),
            ("~ > k get po -n shop; k get svc -n shop", "-n shop web-x2k"),
        ] {
            assert_eq!(
                logs(&format!("{command}\n{list}")),
                expect(rest),
                "{command}"
            );
        }
        let expected = "oc logs -f --tail=100 -n shop web-x2k";
        let line = format!("> oc get pods -n shop\n{list}");
        assert_eq!(logs(&line).as_deref(), Some(expected));
        // Better nothing than the pod of the same name somewhere else.
        for command in [
            "> k get po -n 'x;y'",
            "> k get po -n $NS",
            "> k get po --context \"my cluster\"",
            "> KUBECONFIG=$A k get po",
            "> k get po -n shop; k get po -n db",
        ] {
            assert_eq!(logs(&format!("{command}\n{list}")), None, "{command}");
        }
        let line = format!("> KUBECONFIG=~/a kubectl get po\n{list}");
        let expected = "KUBECONFIG=~/a kubectl logs -f --tail=100 web-x2k";
        assert_eq!(logs(&line).as_deref(), Some(expected));
        // With all namespaces, and without a title.
        assert_eq!(
            logs("> kgp -A\nshop  w|eb-1  1/1  Running  0  3d"),
            expect("-n shop web-1")
        );
        assert_eq!(logs("> kgp\nwe|b-1  0/2  Init:0/1  0  3d"), expect("web-1"));
        // With its kind, in a list or anywhere else.
        assert_eq!(
            logs("> kgp\npo|d/web-1  1/1  Running  0  3d"),
            expect("web-1")
        );
        assert_eq!(logs("Created pod/we|b-1 just now"), expect("web-1"));
        // An older list has nothing to do with it.
        let older = format!("> k get po -n shop\n{}\n\n", list.replace('|', ""));
        assert_eq!(logs(&format!("{older}Created pod/we|b-1")), expect("web-1"));
        let bare =
            "> k get po -n db --no-headers\ndb-0  1/1  Running  0  3d\nd|b-1  1/1  Running  0  3d";
        assert_eq!(logs(&format!("{older}{bare}")), expect("-n db db-1"));
        let alias = "> kgp -ndb | grep db\nd|b-1  1/1  Running  0  3d";
        assert_eq!(logs(&format!("{older}{alias}")), expect("-n db db-1"));
    }

    #[test]
    fn other_lists_have_no_pods() {
        for line in [
            "w|eb    3/3     3            3           12d",
            "d|b     1/1     5d",
            "migr|ate   Complete   1/1   5s   3d",
            "sh|op  web-1  1/1  Running  0  3d",
            "web-1  1/1  Runn|ing  0  3d",
            "a;r|m  1/1  Running  0  3d",
            "-r|m  1/1  Running  0  3d",
            "pod/$(r|m)",
            "| ",
        ] {
            assert_eq!(pod(&format!("> kgp\n{line}")), None, "{line}");
        }
        // The command is gone, and nobody knows where it is from.
        assert_eq!(pod("web|-1  1/1  Running  0  3d"), None);
    }

    #[test]
    fn offers_three_commands() {
        let (_, pod) = pod("> kgp -A\nshop  w|eb-1  1/1  Running  0  3d").unwrap();
        assert_eq!(pod.title(), "web-1 in shop");
        let commands = pod.commands(Some("/a")).map(|c| c.1);
        assert_eq!(
            commands,
            [
                "KUBECONFIG=/a kubectl logs -f --tail=100 -n shop web-1",
                "KUBECONFIG=/a kubectl describe pod -n shop web-1",
                "KUBECONFIG=/a kubectl exec -it -n shop web-1 -- sh",
            ]
        );
    }

    #[test]
    fn a_setting_for_one_command_is_not_for_the_tab() {
        for line in [
            "> KUBECONFIG=/a kubectl get po",
            "> clear; KUBECONFIG=\"$HOME/a b\" LANG=C k9s",
            "> (export KUBECONFIG=/a; kubectl get po)",
            "> sh -c 'export KUBECONFIG=/a; kubectl get po'",
        ] {
            assert_eq!(change(line), Change::ForCommand, "{line}");
        }
        for (line, value) in [
            ("> KUBECONFIG=/a", "/a"),
            ("> KUBECONFIG=~/a && kubectl get po", "~/a"),
            ("> A=1 KUBECONFIG=$(pick one) B=2", "$(pick one)"),
            ("> export KUBECONFIG=\"/a b\"", "\"/a b\""),
            ("> typeset -x KUBECONFIG=/a", "/a"),
            ("> export A=1 KUBECONFIG=/a  # for now", "/a"),
            ("> set -gx KUBECONFIG /a", "/a"),
            ("> unset KUBECONFIG", ""),
            ("> KUBECONFIG=/a kubectl get po; export KUBECONFIG=/b", "/b"),
            ("> KUBECONFIG=/a exec zsh", "/a"),
        ] {
            let Change::ForTab(found, _) = change(line) else {
                panic!("{line}")
            };
            assert_eq!(found, value, "{line}");
        }
        for line in [
            "> kubectl get po",
            "> env | grep KUBECONFIG",
            "> echo $KUBECONFIG ${KUBECONFIG}",
            "> export MY_KUBECONFIG=/a",
        ] {
            assert_eq!(change(line), Change::Nothing, "{line}");
        }
    }

    #[test]
    fn a_pod_from_the_list_of_crust() {
        let logs = |pod: Pod, kubeconfig| pod.logs(kubeconfig);
        assert_eq!(
            logs(Pod::new("web-1", "shop", "eu-prod", false), None),
            "kubectl logs -f --tail=100 --context eu-prod -n shop web-1"
        );
        assert_eq!(
            logs(
                Pod::new("web-1", "$(reboot)", "a b", true),
                Some("my configs/eu")
            ),
            r"KUBECONFIG=my\ configs/eu oc logs -f --tail=100 --context a\ b -n \$\(reboot\) web-1"
        );
    }

    #[test]
    fn only_a_shell_is_inside_of_a_pod() {
        for (arguments, kubeconfig, wanted) in [
            (&["oc", "exec", "-it", "web-1", "--", "sh"][..], None, true),
            (
                &["/a b/kubectl", "-n", "logs", "exec", "-it", "web-1"],
                Some("/a b/c exec d"),
                true,
            ),
            (
                &["kubectl", "-n", "exec", "logs", "-f", "web-1"],
                None,
                false,
            ),
            (&["kubectl", "logs", "-f", "exec", "-c", "app"], None, false),
        ] {
            let arguments: Vec<String> = arguments.iter().map(|a| a.to_string()).collect();
            let command = super::again(&arguments, kubeconfig).unwrap();
            assert_eq!(is_shell(&command), wanted, "{command}");
        }
    }

    #[test]
    fn reads_what_people_write_by_hand() {
        let label = |text: &str| context(&[text]).map(|c| c.label());
        let wide = "current-context: a\ncontexts:\n-   context:\n        cluster: eu-prod\n        namespace: shop\n    name: a\n-\n    name: b\n    context:\n        cluster: c\n";
        let found = context(&[wide]).unwrap();
        assert_eq!(found.label(), "a \u{b7} shop");
        assert!(found.is_production());
        let b = wide.replace("current-context: a", "current-context: b");
        assert_eq!(context(&[&b]).unwrap().cluster, "c");
        // All of these say nothing.
        for nothing in ["", "# none", "null", "~", "\"\""] {
            let text = wide.replace("shop", nothing);
            assert_eq!(label(&text).as_deref(), Some("a"), "{nothing}");
            let text = wide.replace("context: a", &format!("context: {nothing}"));
            assert_eq!(label(&text), None, "{nothing}");
        }
        // Half of a context could look harmless.
        for odd in [
            "contexts: [{name: a, context: {cluster: eu-prod}}]",
            "contexts:\n- {name: a, context: {cluster: eu-prod}}",
            "contexts:\n- name: a\n  context: {cluster: eu-prod}",
            "contexts:\n- name: a\n  context: *shared",
            "contexts: &all\n- name: a",
        ] {
            assert_eq!(
                label(&format!("current-context: a\n{odd}\n")),
                None,
                "{odd}"
            );
        }
        let empty = "current-context: a\ncontexts: []\n";
        assert_eq!(label(empty).as_deref(), Some("a"));
    }

    #[test]
    fn reads_only_real_files() {
        let home = std::env::temp_dir().join(format!("crust-pipe-{}", std::process::id()));
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("file"), "current-context: a\n").unwrap();
        std::os::unix::fs::symlink("file", home.join("link")).unwrap();
        let pipe = std::ffi::CString::new(home.join("pipe").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let folder = home.clone();
        // Reading the pipe would never end, because nobody writes into it.
        std::thread::spawn(move || {
            let mut watch = Watch::default();
            for setting in ["link", "pipe", "file:pipe", "/dev/fd/0", "link"] {
                let found = watch.look(setting, &folder, &folder);
                let _ = tx.send(found.map(|c| c.name));
            }
        });
        let wait = std::time::Duration::from_secs(5);
        let found: Vec<_> = (0..5).map(|_| rx.recv_timeout(wait).unwrap()).collect();
        let a = || Some("a".to_string());
        assert_eq!(found, [a(), None, None, None, a()]);
        fs::remove_dir_all(&home).unwrap();
    }

    /// A tab at a prompt that says `> `, and a home with a few clusters.
    struct Desk {
        home: PathBuf,
        tab: Tab,
        screen: Vec<String>,
    }

    impl Desk {
        fn new(name: &str) -> Desk {
            let home = std::env::temp_dir().join(format!("crust-{name}-{}", std::process::id()));
            fs::create_dir_all(home.join(".kube")).unwrap();
            for file in [".kube/config", "dev", "prod"] {
                let name = file.replace(".kube/config", "main");
                let text = format!(
                    "current-context: {name}\ncontexts:\n- context:\n    namespace: shop\n  name: {name}\n"
                );
                fs::write(home.join(file), text).unwrap();
            }
            let aliases = "alias k=kubectl\nalias kgp='k get pods'\n\
                 alias kdev='KUBECONFIG=~/dev kubectl'\nalias toprod='export KUBECONFIG=~/prod'\n";
            fs::write(home.join("aliases"), aliases).unwrap();
            fs::write(home.join(".zshrc"), "source ~/aliases\n").unwrap();
            // That counts as set by the shell, and this is about what comes later.
            let mut tab = Tab::starting(&home, &|_| None);
            tab.setting = Setting::Known(String::new());
            let screen = Vec::new();
            Desk { home, tab, screen }
        }

        /// The whole path of a file, for the value a program would have.
        fn at(&self, file: &str) -> String {
            self.home.join(file).to_str().unwrap().into()
        }

        fn enter(&mut self, line: &str) {
            let above = self.screen.iter().rev().cloned().collect();
            let line = format!("> {line}");
            let home = self.home.clone();
            self.tab
                .enter([line.clone(), line.clone()], above, Some(&home));
            self.screen.push(line);
        }

        /// Enters a line that starts a program, which has one of the files as its setting.
        fn run(&mut self, line: &str, program: &str, file: &str) {
            self.enter(line);
            self.sees(program, file);
        }

        fn sees(&mut self, program: &str, file: &str) {
            let arguments: Vec<String> = program.split(' ').map(String::from).collect();
            let seen = if file.is_empty() {
                String::new()
            } else {
                self.at(file)
            };
            let screen = self.screen.join("\n");
            self.tab.learn(&arguments, &seen, &screen, &self.home);
        }

        /// The file the tab is on, as far as anybody knows.
        fn file(&self) -> Option<String> {
            let value = self.tab.kubeconfig()?;
            let name = value.rsplit('/').next().unwrap_or_default();
            Some(name.into())
        }

        /// Prints a list and returns the number of its line.
        fn list(&mut self) -> usize {
            self.screen.push("NAME READY".into());
            self.screen.push("web-1  1/1  Running  0  3d".into());
            self.screen.len() - 1
        }

        /// The command that follows the logs of a pod in a list, without what is the same in all.
        fn logs(&mut self, list: usize) -> Option<String> {
            let line: Vec<char> = self.screen[list].chars().collect();
            let above = self.screen[..list].iter().rev().cloned();
            let (pod, _) = pod_at(&line, 0, above)?;
            let now = self.tab.origin(&self.home.clone());
            let pod = self.tab.locate(pod, now.as_ref(), false, true)?;
            let home = self.home.to_str().unwrap();
            let logs = pod.logs(None).replace(home, "~");
            Some(logs.replace("kubectl logs -f --tail=100 ", ""))
        }
    }

    impl Drop for Desk {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.home);
        }
    }

    #[test]
    fn a_new_cluster_has_to_be_confirmed() {
        for line in [
            "KUBECONFIG=~/prod",
            "typeset -x KUBECONFIG=~/prod",
            "toprod",
        ] {
            let mut desk = Desk::new("confirm");
            desk.enter(line);
            assert_eq!(desk.file(), None, "{line}");
            // Programs of others have the new value as well.
            desk.run("./my-script", "/bin/thing", "prod");
            assert_eq!(desk.file().as_deref(), Some("prod"), "{line}");
        }
        let mut desk = Desk::new("confirm");
        desk.enter("echo $KUBECONFIG; env | grep KUBE");
        assert_eq!(desk.file().as_deref(), Some(""));
        // The shell may have made something else of it, and the last program says what.
        desk.enter("export KUBECONFIG=$(pick)");
        assert_eq!(desk.file(), None);
        desk.run("k9s", "k9s", "prod");
        assert_eq!(desk.file().as_deref(), Some("prod"));
        desk.run("unset KUBECONFIG; kubectl get svc", "kubectl get svc", "");
        assert_eq!(desk.file().as_deref(), Some(""));
        // What was only suggested may not have been meant.
        let line = ["> export KUBECONFIG=~/prod".into(), "> ex".into()];
        desk.tab.enter(line, Vec::new(), None);
        assert_eq!(desk.file().as_deref(), Some(""), "on a server");
        let line = ["> export KUBECONFIG=~/prod".into(), "> ex".into()];
        desk.tab.enter(line, Vec::new(), Some(Path::new("/")));
        assert_eq!(desk.file(), None);
        desk.sees("some", "");
        assert_eq!(desk.file(), None, "it was entered after all");
        desk.tab.enter_early("export KUBECONFIG=~/dev", false);
        desk.sees("thing", "dev");
        assert_eq!(desk.file().as_deref(), Some("dev"));
    }

    #[test]
    fn a_cluster_for_one_command_stays_with_it() {
        let mut desk = Desk::new("one");
        // A program that fills the screen hides the line.
        desk.enter("KUBECONFIG=~/dev k9s");
        desk.screen.clear();
        desk.sees("k9s", "dev");
        assert_eq!(desk.file().as_deref(), Some(""));
        desk.run("kdev get svc", "kubectl get svc", "dev");
        assert_eq!(desk.file().as_deref(), Some(""));
        // A function in a file that nobody has read.
        for _ in 0..2 {
            desk.run("mykube get svc", "kubectl get svc", "dev");
            assert_eq!(desk.file(), None);
        }
        desk.run("other", "other", "");
        assert_eq!(
            desk.file().as_deref(),
            Some(""),
            "it was for that one alone"
        );
        desk.run("mykube get svc", "kubectl get svc", "dev");
        desk.run(
            "/opt/bin/kubectl get svc",
            "/opt/bin/kubectl get svc",
            "dev",
        );
        assert_eq!(desk.file().as_deref(), Some("dev"));
    }

    #[test]
    fn an_old_list_keeps_its_cluster() {
        let mut desk = Desk::new("lists");
        desk.enter("kubectl get pods");
        let main = desk.list();
        desk.enter("kgp -n db");
        let alias = desk.list();
        let expect = |rest: &str| Some(format!("{rest} web-1"));
        assert_eq!(desk.logs(main), expect("--context main -n shop"));
        desk.enter("export KUBECONFIG=~/prod");
        let elsewhere = |rest: &str| Some(format!("KUBECONFIG=~/.kube/config {rest} web-1"));
        assert_eq!(desk.logs(main), elsewhere("--context main -n shop"));
        assert_eq!(desk.logs(alias), elsewhere("--context main -n db"));
        // The same line again, in another cluster.
        desk.run("kubectl get pods", "kubectl get pods", "prod");
        let prod = desk.list();
        assert_eq!(desk.logs(prod), expect("--context prod -n shop"));
        assert_eq!(desk.logs(main), elsewhere("--context main -n shop"));
        // Another context in the same file.
        let text = fs::read_to_string(desk.home.join("prod")).unwrap();
        let text = text.replace("current-context: prod", "current-context: two");
        fs::write(desk.home.join("prod"), text).unwrap();
        desk.enter("kubectl get pods");
        let two = desk.list();
        assert_eq!(desk.logs(two), expect("--context two -n default"));
        assert_eq!(desk.logs(prod), expect("--context prod -n shop"));
        // These say themselves where they are from.
        for (line, rest) in [
            ("kubectl get pods --context eu", "--context eu"),
            ("kubectl get pods --kubeconfig a", "--kubeconfig a"),
            ("KUBECONFIG=~/dev kubectl get pods", "KUBECONFIG=~/dev"),
            ("kdev get pods", "KUBECONFIG=~/dev"),
        ] {
            desk.enter(line);
            let list = desk.list();
            desk.enter("toprod");
            let found = desk.logs(list).unwrap();
            assert_eq!(found.trim_end_matches(" web-1"), rest, "{line}");
        }
    }

    #[test]
    fn a_list_without_a_known_cluster_has_no_commands() {
        let mut desk = Desk::new("unknown");
        // A switch in the same line, unless kubectl was seen.
        desk.enter("./switch && kubectl get pods");
        let unseen = desk.list();
        desk.run("./switch; kubectl get pods", "kubectl get pods", "dev");
        let seen = desk.list();
        assert_eq!(desk.logs(unseen), None);
        desk.tab.setting = Setting::Known(String::new());
        let dev = "KUBECONFIG=~/dev --context dev -n shop web-1";
        assert_eq!(desk.logs(seen).as_deref(), Some(dev));
        // A name can stand for anything, unless kubectl was seen.
        desk.enter("pods");
        let list = desk.list();
        assert_eq!(desk.logs(list), None);
        desk.run("services", "kubectl get svc --context dev", "");
        let list = desk.list();
        assert_eq!(desk.logs(list), None);
        desk.run("eu", "kubectl get po --context eu", "");
        let list = desk.list();
        assert_eq!(desk.logs(list).as_deref(), Some("--context eu web-1"));
        desk.enter("kgp");
        let list = desk.list();
        let main = "--context main -n shop web-1";
        assert_eq!(desk.logs(list).as_deref(), Some(main));
        desk.enter("alias kgp=something");
        assert_eq!(desk.logs(list), None);
        desk.enter("export KUBECONFIG=~/prod");
        // The next one goes there, too, as long as nobody has switched.
        desk.enter("kubectl get pods -n db");
        let list = desk.list();
        desk.enter("kubectl logs web-1");
        assert_eq!(desk.logs(list).as_deref(), Some("-n db web-1"));
        desk.enter("kubectl config use-context main");
        assert_eq!(desk.logs(list), None);
        for line in ["./switch; kubectl logs web-1", "./switch"] {
            desk.enter("kubectl get pods -n db");
            let list = desk.list();
            desk.enter(line);
            assert_eq!(desk.logs(list), None, "{line}");
        }
        desk.enter("kubectl get pods -n db; ./switch");
        let list = desk.list();
        assert_eq!(desk.logs(list), None);
        // Nobody has seen anybody enter this.
        desk.screen.push("> kubectl get pods -n none".into());
        let list = desk.list();
        assert_eq!(desk.logs(list), None);
        // Return was faster than the shell, so only the prompt was there.
        let above = desk.screen.iter().rev().cloned().collect();
        let home = desk.home.clone();
        desk.tab.setting = Setting::Known(String::new());
        desk.tab
            .enter([">".into(), "> ".into()], above, Some(&home));
        desk.screen.push("> kubectl get pods -n fast".into());
        let list = desk.list();
        let fast = "--context main -n fast web-1";
        assert_eq!(desk.logs(list).as_deref(), Some(fast));
        // The same line as before, but it was entered too early to know where it went.
        desk.tab.setting = Setting::Known(String::new());
        desk.enter("kubectl get pods -n early");
        desk.list();
        desk.tab.enter_early("kubectl get pods -n early", false);
        desk.screen.push("> kubectl get pods -n early".into());
        let list = desk.list();
        assert_eq!(desk.logs(list), None);
    }

    #[test]
    fn forgets_the_oldest_lines() {
        let mut desk = Desk::new("many");
        desk.enter("kubectl get pods");
        let first = desk.list();
        desk.enter("toprod");
        for i in 0..200 {
            desk.enter(&format!("echo {i}"));
        }
        desk.enter("kubectl get pods");
        let last = desk.list();
        assert_eq!(desk.tab.commands.len(), 100);
        assert_eq!(desk.logs(first), None);
        assert_eq!(desk.logs(last).as_deref(), Some("web-1"));
        desk.enter(&"x".repeat(LONG));
        assert!(desk.tab.commands.last().unwrap().line.is_none());
    }

    #[test]
    fn a_command_that_repeats_itself_moves_on() {
        let mut desk = Desk::new("watch");
        desk.enter("watch kubectl get pods");
        let title = "Every 2.0s: kubectl get pods    mac: Mon Dec 28";
        desk.screen.extend([title.to_string(), String::new()]);
        let list = desk.list();
        let logs = desk.logs(list);
        assert_eq!(logs.as_deref(), Some("--context main -n shop web-1"));
        let other = fs::read_to_string(desk.home.join("prod")).unwrap();
        fs::write(desk.home.join(".kube/config"), other).unwrap();
        assert_eq!(desk.logs(list), None, "nobody knows which one this is from");
    }
}
