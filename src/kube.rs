//! Everything about Kubernetes: which cluster the next command would reach, which commands are
//! worth repeating after they broke, and what can be done with a pod on the screen.
//!
//! kubectl is not called for any of this. Its configuration is read from the same files, and the
//! rest is text that is on the screen anyway. The list of pods is another matter, see `kubectl`.

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::connection::Ending;
use crate::input::quote;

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
        let negated = |w: &str| ["non", "not", "no", "pre"].iter().any(|n| w.ends_with(n));
        let found = match word.find("prod") {
            // Something like euprod, but not preprod.
            Some(at) if word.ends_with("prod") => !negated(&word[..at]),
            // Something like prodeu, but not a product.
            Some(0) => word.starts_with("production") || !word.starts_with("produ"),
            _ => ["prd", "live"].contains(&word),
        };
        if found && !negated(before) {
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

/// The value of `KUBECONFIG` in a new tab, empty for none. `None` if the shell sets it by itself.
/// Until a program has told what it is, the cluster is unknown, and the usual one could be wrong.
pub fn initial_setting() -> Option<String> {
    let place = |name| std::env::var_os(name).map(PathBuf::from);
    let home = place("HOME").unwrap_or_default();
    let zsh = place("ZDOTDIR").unwrap_or(home.clone());
    let own = std::env::var("KUBECONFIG").unwrap_or_default();
    (!is_set_by_shell(&home, &zsh)).then_some(own)
}

fn is_set_by_shell(home: &Path, zsh: &Path) -> bool {
    let zsh = [".zshenv", ".zprofile", ".zshrc", ".zlogin"].map(|f| zsh.join(f));
    let others = [
        ".bash_profile",
        ".bash_login",
        ".bashrc",
        ".profile",
        ".config/fish/config.fish",
    ];
    let mut files = zsh.into_iter().chain(others.map(|f| home.join(f)));
    files.any(|file| {
        let text = fs::read(file).unwrap_or_default();
        let lines = String::from_utf8_lossy(&text);
        let mut lines = lines.lines().map(str::trim_start);
        lines.any(|l| !l.starts_with('#') && l.contains("KUBECONFIG"))
    })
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
}

/// The current context. If several files have a say, the first one wins, like in kubectl.
fn current(files: &[String]) -> Option<Context> {
    let files: Vec<Config> = files.iter().map(|f| read(f)).collect();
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
/// write it.
fn read(text: &str) -> Config {
    let mut config = Config::default();
    // The key without indentation that everything below belongs to.
    let mut top = "";
    // Where the items of the list begin, the part of the item, and where the keys in it begin.
    let mut list = None;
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
            (part, inner) = ("", None);
        }
        let Some((context, list)) = config.contexts.last_mut().zip(list) else {
            continue;
        };
        let (key, value) = pair(content);
        if inner.is_none_or(|i| indent < i) && part.is_empty() || indent <= list + 2 {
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
    config
}

/// A key and its value, without quotes and comments.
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
    let value = value.split(" #").next().unwrap_or_default();
    (key.trim(), value.trim_end().into())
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

/// The command to type again after it broke. `None` if this one is over when it is over, which is
/// true for everything but the few that last.
pub fn again(arguments: &[String], kubeconfig: Option<&str>) -> Option<String> {
    // Neither on the screen nor in the preferences.
    let secret = |a: &String| a.starts_with("--token") || a.starts_with("--password");
    if arguments.iter().any(secret) {
        return None;
    }
    let mut rest = arguments.iter().skip(1);
    let command = loop {
        let argument = rest.next()?;
        if WITH_VALUE.contains(&argument.as_str()) {
            rest.next();
        } else if !argument.starts_with('-') {
            break argument;
        }
    };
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
    let lasts = match command.as_str() {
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
    above: impl Iterator<Item = String>,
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
        pod.source = read_command(above)?;
    }
    if is_listed && i == 1 {
        pod.source.namespace = Some(word(0));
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

/// The command that has printed the list says where it is from. It is right above, or further up if
/// it has printed several lists. `None` if there is something about it that cannot be read for
/// sure, because the same name may exist in another cluster.
fn read_command(mut above: impl Iterator<Item = String>) -> Option<Source> {
    /// Lines that are searched for a command with several lists.
    const FAR: usize = 2000;
    let is_pod = |l: &String| {
        let line: Vec<char> = l.chars().collect();
        is_row(&line, 0) || is_row(&line, 1)
    };
    let calls = |l: &str| l.split_whitespace().any(|w| w == "get");
    let mut line = above.by_ref().find(|l| !is_pod(l))?;
    if line.starts_with("NAME ") || line.starts_with("NAMESPACE ") {
        line = above.next()?;
        if line.trim().is_empty() {
            line = above.take(FAR).find(|l| calls(l))?;
        }
    }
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
    let is_plain = |v: &String| {
        let plain = |c: char| c.is_alphanumeric() || "_-./:@~+%,".contains(c);
        !v.is_empty() && v.chars().all(plain)
    };
    let mut source = Source::default();
    let mut words = command.split_whitespace();
    while let Some(word) = words.next() {
        let (option, value) = match word.split_once('=') {
            Some((option, value)) => (option, Some(value)),
            None => (word, None),
        };
        let mut value = || value.or_else(|| words.next()).map(String::from);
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
        *known = Some(value().filter(is_plain)?);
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

/// Whether the last command on the screen has its own `KUBECONFIG` that the shell does not keep.
pub fn is_only_for_this(screen: &str) -> bool {
    let line = screen.lines().rev().find(|l| l.contains("KUBECONFIG="));
    line.is_some_and(|l| !l.contains("export ") && !l.contains("KUBECONFIG=;"))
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
        assert!(!is_set_by_shell(&home, &zsh));
        fs::write(
            zsh.join(".zshrc"),
            "# export KUBECONFIG=~/a\nalias k=kubectl\n",
        )
        .unwrap();
        assert!(!is_set_by_shell(&home, &zsh));
        fs::write(home.join(".profile"), "\u{e9}\n  export KUBECONFIG=~/a\n").unwrap();
        assert!(is_set_by_shell(&home, &zsh));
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
        ] {
            assert!(means_production(yes), "{yes}");
        }
        for no in [
            "",
            "staging",
            "non-prod",
            "nonprod",
            "pre-prod",
            "preprod-2",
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
        assert!(is_only_for_this("> KUBECONFIG=/a kubectl get po\nNAME"));
        assert!(!is_only_for_this(
            "> export KUBECONFIG=/a\n> kubectl get po"
        ));
        assert!(!is_only_for_this("> kubectl get po"));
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
}
