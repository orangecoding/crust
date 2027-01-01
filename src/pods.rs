//! The pods of a namespace: how kubectl lists them, and what the list above the status bar makes
//! of that.

use std::path::PathBuf;

use std::time::Duration;

use crate::kube::is_name;

/// Where the pods are, and what it takes to ask for them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
    /// For people, the name in the status bar.
    pub cluster: String,
    pub namespace: String,
    pub is_production: bool,
    /// For kubectl: the whole name, the value of `KUBECONFIG` or nothing, and the folder that paths
    /// in there begin at.
    pub context: String,
    pub kubeconfig: String,
    pub directory: PathBuf,
}

impl Place {
    /// Whether kubectl would do the same in both. The folder only matters if a path begins there.
    pub fn is_same(&self, other: &Place) -> bool {
        let mut files = self.kubeconfig.split(':').filter(|f| !f.is_empty());
        let is_relative = files.any(|f| !f.starts_with('/'));
        let here = if is_relative { self } else { other };
        *other
            == Place {
                directory: here.directory.clone(),
                ..self.clone()
            }
    }
}

/// The worst comes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Health {
    Broken,
    /// It may still get there by itself.
    Waiting,
    Good,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pod {
    pub name: String,
    pub status: String,
    pub ready: String,
    pub restarts: String,
    pub age: String,
    pub health: Health,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// There is no kubectl.
    Missing,
    /// These come with what kubectl said.
    Unreachable(String),
    SignedOut(String),
    Forbidden(String),
    Other(String),
}

/// What a click or a key can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Only explains the arrow keys.
    Choose,
    Logs,
    Config,
    Copy,
    Back,
    Retry,
    Close,
}

/// The color of a piece of YAML.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ink {
    Plain,
    Key,
    Text,
    Number,
}

/// The config of a pod, once it is there, or why it is not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub pod: Pod,
    pub text: Option<Result<String, String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    Asking,
    Known,
    Failed(Failure),
}

/// Everything the list shows.
#[derive(Clone, Debug)]
pub struct PodList {
    pub place: Place,
    pods: Vec<Pod>,
    finished: usize,
    state: State,
    /// Why the last look did not work, while an older list is still there.
    outdated: Option<Failure>,
    query: String,
    /// By name, because the rows change while somebody reads them. The number is for when it is gone.
    chosen: (String, usize),
    config: Option<Config>,
}

impl Pod {
    /// The part of the name somebody has chosen, and what Kubernetes has put behind it.
    pub fn parts(&self) -> (&str, &str) {
        let name = self.name.as_str();
        let is_number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        // It leaves out whatever could make a word: vowels, and digits that look like them.
        let is_random = |part: &str| {
            part.bytes()
                .all(|b| b"bcdfghjklmnpqrstvwxz2456789".contains(&b))
        };
        let Some((before, last)) = name.rsplit_once('-') else {
            return (name, "");
        };
        let mut end = name.len();
        if is_number(last) {
            end = before.len();
        } else if last.len() == 5 && is_random(last) {
            end = before.len();
            if let Some((first, middle)) = before.rsplit_once('-') {
                // The version of a deployment, or the time of a job.
                let is_version = (6..=10).contains(&middle.len())
                    && is_random(middle)
                    && middle.bytes().any(|b| b.is_ascii_digit());
                if is_version || middle.len() >= 8 && is_number(middle) {
                    end = first.len();
                }
            }
        }
        name.split_at(end)
    }

    /// Whether it has done its work once it has ended. What belongs to a deployment or has a fixed
    /// number starts again, and so does whatever has done that before.
    fn is_job(&self) -> bool {
        let is_number = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
        let parts: Vec<&str> = self.parts().1.split('-').skip(1).collect();
        match parts[..] {
            [middle, _] => is_number(middle),
            [last] if is_number(last) && last.len() <= 3 => false,
            _ => self.restarts == "0",
        }
    }
}

/// Reads the table that kubectl prints: the pods, those with a problem first, and how many have
/// done their work and ended. `None` if this is something else.
pub fn read(table: &str) -> Option<(Vec<Pod>, usize)> {
    const COLUMNS: [&str; 5] = ["NAME", "READY", "STATUS", "RESTARTS", "AGE"];
    if table.trim().is_empty() || table.starts_with("No resources found") {
        return Some((Vec::new(), 0));
    }
    let mut lines = table.lines();
    let title: Vec<char> = lines.next().unwrap_or_default().chars().collect();
    // Where the columns begin. The settings of kubectl can add others.
    let begins = |i: &usize| title[*i] != ' ' && (*i == 0 || title[i - 1] == ' ');
    let starts: Vec<usize> = (0..title.len()).filter(begins).collect();
    let column = |name: &str| {
        let is_it = |i: &usize| {
            let word = title[starts[*i]..].iter().take_while(|c| **c != ' ');
            word.copied().eq(name.chars())
        };
        let i = (0..starts.len()).find(is_it)?;
        Some((starts[i], starts.get(i + 1).copied().unwrap_or(usize::MAX)))
    };
    let columns = COLUMNS.iter().map(|c| column(c));
    let columns: Vec<_> = columns.collect::<Option<_>>()?;
    let (mut pods, mut finished, mut strange) = (Vec::new(), 0, 0);
    for line in lines.filter(|l| !l.trim().is_empty()) {
        let line: Vec<char> = line.chars().collect();
        let cell = |i: usize| {
            let (start, end) = columns[i];
            let (start, end) = (start.min(line.len()), end.min(line.len()));
            String::from_iter(&line[start..end]).trim().to_string()
        };
        let (status, ready) = (cell(2), cell(1));
        // It ends up in commands, so it must not be anything else than a name.
        let Some(name) = Some(cell(0)).filter(|n| is_name(n)) else {
            strange += 1;
            continue;
        };
        let pod = Pod {
            name,
            restarts: cell(3).replace(" (", " · ").replace(')', ""),
            age: cell(4),
            health: health(&status, &ready),
            status,
            ready,
        };
        if pod.status == "Completed" && pod.is_job() {
            finished += 1;
        } else {
            pods.push(pod);
        }
    }
    pods.sort_by(|a, b| (a.health, &a.name).cmp(&(b.health, &b.name)));
    let is_strange = pods.is_empty() && finished == 0 && strange > 0;
    (!is_strange).then_some((pods, finished))
}

fn health(status: &str, ready: &str) -> Health {
    let is_ready = ready.split_once('/').is_some_and(|(a, b)| a == b);
    // While the containers that prepare everything are running, it says how many are done.
    let step = status.strip_prefix("Init:").unwrap_or_default();
    match status {
        "Running" if is_ready => Health::Good,
        "Running" | "Pending" | "ContainerCreating" | "PodInitializing" | "Terminating"
        | "NotReady" | "SchedulingGated" | "Completed" => Health::Waiting,
        _ if step.starts_with(|c: char| c.is_ascii_digit()) => Health::Waiting,
        _ => Health::Broken,
    }
}

impl Failure {
    /// What kubectl said, or what to type if there is none.
    pub fn words(&self) -> &str {
        match self {
            Failure::Missing => "brew install kubectl",
            Failure::Unreachable(text)
            | Failure::SignedOut(text)
            | Failure::Forbidden(text)
            | Failure::Other(text) => text,
        }
    }

    /// Finds out from the messages of kubectl what is wrong. The last one counts, but below it there
    /// can be advice from the program that signs in.
    pub fn of(complaint: &str) -> Failure {
        const ERRORS: [&str; 4] = [
            "error: ",
            "Error from server",
            "Unable to connect to the server",
            "The connection to the server",
        ];
        let is_error = |l: &&str| ERRORS.iter().any(|e| l.starts_with(e));
        let mut lines = complaint.lines().rev().map(str::trim);
        let last = lines.clone().find(is_error);
        let Some(line) = last.or_else(|| lines.find(|l| !l.is_empty())) else {
            return Failure::Other("It ended without an answer".into());
        };
        // Something like "E1229 19:00:01.000000 812 memcache.go:265] ".
        let is_log = line.starts_with(['E', 'W', 'I', 'F'])
            && line[1..].starts_with(|c: char| c.is_ascii_digit());
        let line = match line.split_once("] ") {
            Some((_, rest)) if is_log => rest,
            _ => line,
        };
        let has = |parts: &[&str]| parts.iter().any(|p| line.contains(p));
        let rest = line.strip_prefix("error: ").unwrap_or(line);
        let text = match rest.strip_prefix("Error from server (") {
            Some(rest) => rest.split_once("): ").map_or(line, |(_, rest)| rest),
            None => rest,
        };
        let text = text.to_string();
        if has(&["(Forbidden)", " is forbidden: "]) {
            Failure::Forbidden(text)
        } else if has(&[
            "Unauthorized",
            "must be logged in",
            "getting credentials",
            "provide credentials",
        ]) {
            Failure::SignedOut(text)
        } else if has(&[
            "Unable to connect to the server",
            "The connection to the server",
            "i/o timeout",
            "handshake timeout",
            "no such host",
            "connection refused",
            "no route to host",
            "network is unreachable",
            "deadline exceeded",
            "Client.Timeout",
            "(Timeout)",
            "(ServiceUnavailable)",
        ]) && !has(&["x509"])
        {
            Failure::Unreachable(text)
        } else {
            Failure::Other(text)
        }
    }
}

impl PodList {
    pub fn new(place: Place) -> PodList {
        PodList {
            place,
            pods: Vec::new(),
            finished: 0,
            state: State::Asking,
            outdated: None,
            query: String::new(),
            chosen: Default::default(),
            config: None,
        }
    }

    /// The cluster has answered, or not.
    pub fn hear(&mut self, heard: Result<(Vec<Pod>, usize), Failure>) {
        match heard {
            Ok((pods, finished)) => {
                (self.pods, self.finished) = (pods, finished);
                (self.state, self.outdated) = (State::Known, None);
                let at = self.at();
                self.choose(at);
            }
            Err(failure) if self.state == State::Known => self.outdated = Some(failure),
            Err(failure) => self.state = State::Failed(failure),
        }
    }

    /// Those that fit what was typed.
    pub fn found(&self) -> Vec<&Pod> {
        let query = self.query.trim().to_lowercase();
        let fits = |p: &&Pod| p.name.contains(&query) || p.status.to_lowercase().contains(&query);
        self.pods.iter().filter(fits).collect()
    }

    pub fn title(&self) -> String {
        let Place {
            cluster, namespace, ..
        } = &self.place;
        match &self.state {
            State::Failed(Failure::Missing) => "kubectl is missing".into(),
            State::Failed(Failure::Unreachable(_)) => format!("{cluster} does not answer"),
            State::Failed(Failure::SignedOut(_)) => format!("You are not signed in to {cluster}"),
            State::Failed(Failure::Forbidden(_)) => {
                format!("You may not see the pods in {namespace}")
            }
            State::Failed(Failure::Other(_)) => format!("No pods from {namespace}"),
            _ => namespace.clone(),
        }
    }

    /// Stands behind the title.
    pub fn note(&self) -> String {
        let cluster = &self.place.cluster;
        let about = match &self.state {
            State::Asking => "asking the cluster…".into(),
            State::Known => self.count(),
            State::Failed(Failure::Missing) => {
                return "Crust uses it to ask the cluster. You can get it with:".into();
            }
            State::Failed(Failure::Unreachable(_)) => return "Maybe the VPN is off.".into(),
            State::Failed(Failure::SignedOut(_)) => {
                return "Sign in the way you usually do, then try again.".into();
            }
            State::Failed(Failure::Forbidden(_)) => {
                return format!("Your account on {cluster} is missing the right to list them.");
            }
            State::Failed(Failure::Other(_)) => return "This is what kubectl says:".into(),
        };
        format!("on {cluster} · {about}")
    }

    fn count(&self) -> String {
        let all = match self.pods.len() {
            0 if self.finished > 0 => "nothing is running".into(),
            0 => "no pods in this namespace".into(),
            1 => "1 pod".into(),
            n => format!("{n} pods"),
        };
        match &self.outdated {
            None => {}
            Some(Failure::Unreachable(_)) => {
                return format!("{all}, but it does not answer any more");
            }
            Some(Failure::SignedOut(_)) => {
                return format!("{all}, but you are not signed in any more");
            }
            Some(_) => return format!("{all}, but kubectl does not work any more"),
        }
        let waiting = self.pods.iter().filter(|p| p.health != Health::Good);
        match (waiting.count(), self.pods.len()) {
            (0, _) => all,
            (_, 1) => format!("{all}, not ready"),
            (1, _) => format!("{all}, 1 is not ready"),
            (n, _) => format!("{all}, {n} are not ready"),
        }
    }

    /// Stands below the rows.
    pub fn footnote(&self) -> String {
        match self.finished {
            0 => String::new(),
            1 => "1 finished job is left out".into(),
            n => format!("{n} finished jobs are left out"),
        }
    }

    /// The words of kubectl, or what to type.
    pub fn details(&self) -> Option<&str> {
        match &self.state {
            State::Failed(failure) => Some(failure.words()),
            _ => None,
        }
    }

    /// Whether this is about the first answer, and there is none yet.
    pub fn is_asking(&self) -> bool {
        self.state == State::Asking
    }

    pub fn has_failed(&self) -> bool {
        matches!(self.state, State::Failed(_))
    }

    pub fn has_rows(&self) -> bool {
        !self.pods.is_empty()
    }

    /// How many the list has room for. It keeps that while somebody filters.
    pub fn rows(&self) -> usize {
        self.pods.len()
    }

    /// When to look again. After some failures that would only be a nuisance.
    pub fn refreshes(&self) -> Option<Duration> {
        let seconds = match self.outdated {
            _ if self.state != State::Known => return None,
            None | Some(Failure::Unreachable(_)) => 5,
            // Clusters have their moments.
            Some(Failure::Other(_)) => 30,
            Some(_) => return None,
        };
        Some(Duration::from_secs(seconds))
    }

    /// Whether the last answer was none.
    pub fn can_retry(&self) -> bool {
        self.has_failed() || self.outdated.is_some()
    }

    pub fn ask_again(&mut self) {
        if self.outdated.take().is_none() {
            self.state = State::Asking;
        }
    }

    /// The one that keys and buttons are for.
    pub fn chosen(&self) -> Option<&Pod> {
        match &self.config {
            Some(config) => Some(&config.pod),
            None => self.found().get(self.at()).copied(),
        }
    }

    /// Its row.
    pub fn at(&self) -> usize {
        let (name, row) = &self.chosen;
        let found = self.found();
        let now = found.iter().position(|p| p.name == *name);
        now.unwrap_or(*row).min(found.len().saturating_sub(1))
    }

    pub fn step(&mut self, by: isize) {
        self.choose(self.at().saturating_add_signed(by));
    }

    pub fn choose(&mut self, row: usize) {
        let found = self.found();
        let row = row.min(found.len().saturating_sub(1));
        if let Some(pod) = found.get(row) {
            self.chosen = (pod.name.clone(), row);
        }
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn filter(&mut self, query: &str) {
        self.query = query.into();
        self.chosen = Default::default();
        self.choose(0);
    }

    /// The keys that do something now.
    pub fn hints(&self) -> Vec<(&'static str, &'static str, Act)> {
        let mut hints = Vec::new();
        if let Some(config) = &self.config {
            if matches!(config.text, Some(Ok(_))) {
                hints.push(("⌘C", "copy", Act::Copy));
            }
            hints.push(("↩", "show logs", Act::Logs));
            hints.push(("esc", "back to the list", Act::Back));
            return hints;
        }
        if self.chosen().is_some() {
            hints.push(("↑↓", "choose", Act::Choose));
            hints.push(("↩", "show logs", Act::Logs));
            hints.push(("⌘↩", "show config", Act::Config));
        }
        hints.push(("esc", "close", Act::Close));
        hints
    }

    /// Opens the config of the chosen pod and returns whose it is.
    pub fn show_config(&mut self) -> Option<String> {
        let pod = self.chosen()?.clone();
        let name = pod.name.clone();
        self.config = Some(Config { pod, text: None });
        Some(name)
    }

    pub fn hear_config(&mut self, name: &str, heard: Result<String, String>) {
        if let Some(config) = &mut self.config
            && config.pod.name == name
        {
            config.text = Some(heard);
        }
    }

    pub fn config(&self) -> Option<&Config> {
        self.config.as_ref()
    }

    pub fn back(&mut self) {
        self.config = None;
    }
}

/// Takes YAML apart into pieces with their colors, in the form in which kubectl writes it.
pub fn inks(yaml: &str) -> Vec<(&str, Ink)> {
    let mut pieces = Vec::new();
    // Below a line that ends in "|", everything further in is text.
    let mut block: Option<usize> = None;
    for line in yaml.split_inclusive('\n') {
        let content = line.trim_start_matches(' ');
        let mut indent = line.len() - content.len();
        if block.is_some_and(|b| indent > b || content.trim().is_empty()) {
            pieces.push((line, Ink::Text));
            continue;
        }
        block = None;
        while line[indent..].starts_with("- ") {
            indent += 2;
        }
        let (start, rest) = line.split_at(indent);
        pieces.push((start, Ink::Plain));
        let bare = rest.trim_end();
        let end = rest
            .find(": ")
            .or_else(|| bare.strip_suffix(':').map(str::len));
        let is_key = |key: &str| !key.is_empty() && !key.contains([' ', '"', '\'', '{', '[']);
        let Some(end) = end.filter(|end| is_key(&rest[..*end])) else {
            pieces.push((rest, ink("", bare)));
            continue;
        };
        let (key, value) = rest.split_at(end);
        pieces.push((key, Ink::Key));
        let (colon, value) = value.split_at(1);
        pieces.push((colon, Ink::Plain));
        if value.trim_start().starts_with(['|', '>']) {
            block = Some(indent);
        }
        pieces.push((value, ink(key, value.trim())));
    }
    pieces.retain(|(text, _)| !text.is_empty());
    pieces
}

/// Names stay as they are, there are too many of them to stand out.
fn ink(key: &str, value: &str) -> Ink {
    let is_name = ["apiVersion", "kind", "name", "namespace", "key"].contains(&key)
        || key.ends_with("Name")
        || key.ends_with("Policy");
    if value.is_empty() || is_name {
        Ink::Plain
    } else if value.parse::<f64>().is_ok() || ["true", "false", "null"].contains(&value) {
        Ink::Number
    } else {
        Ink::Text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(table: &str) -> (Vec<Pod>, usize) {
        super::read(table).unwrap()
    }

    const TABLE: &str = "\
NAME                        READY   STATUS             RESTARTS       AGE
backup-28371920-zk2vx       0/1     Completed          0              9h
checkout-5f6c8b7d9-t4wlj    2/2     Running            1 (3d ago)     9d
redis-0                     1/1     Running            0              41d
search-6f7d5c9b4-n8q2s      0/1     Running            0              9s
web-7d9f8c6b5-x2k4p         0/1     CrashLoopBackOff   12 (2m ago)    1h
worker-6c7b9d4f88-q9zrt     0/1     Pending            0              4m
";

    fn list() -> PodList {
        let mut list = PodList::new(Place {
            cluster: "eu-prod".into(),
            namespace: "shop".into(),
            ..Place::default()
        });
        list.hear(Ok(read(TABLE)));
        list
    }

    fn names(list: &PodList) -> Vec<&str> {
        list.found().iter().map(|p| p.name.as_str()).collect()
    }

    #[test]
    fn reads_what_kubectl_prints() {
        let (pods, finished) = read(TABLE);
        assert_eq!((pods.len(), finished), (5, 1));
        let web = &pods[0];
        assert_eq!(web.name, "web-7d9f8c6b5-x2k4p");
        assert_eq!((&*web.ready, &*web.status), ("0/1", "CrashLoopBackOff"));
        assert_eq!((&*web.restarts, &*web.age), ("12 · 2m ago", "1h"));
        let order: Vec<_> = pods.iter().map(|p| (p.health, p.parts().0)).collect();
        assert_eq!(
            order,
            [
                (Health::Broken, "web"),
                (Health::Waiting, "search"),
                (Health::Waiting, "worker"),
                (Health::Good, "checkout"),
                (Health::Good, "redis"),
            ],
            "whatever needs help comes first"
        );
        // The settings of kubectl can add columns.
        let wide = "NAME    READY   STATUS    RESTARTS   AGE   IP          NODE\nredis-0   1/1     Running   0          4d    10.0.0.9    node-3\n";
        let wide = wide.replace("NAME    ", "NAME      ");
        let (pods, _) = read(&wide);
        assert_eq!((&*pods[0].age, &*pods[0].name), ("4d", "redis-0"));
        // The name ends up in a command that runs right away.
        let evil = wide.replace("redis-0 ", "a;reboot");
        assert_eq!(super::read(&evil), None, "this is no list of pods");
        let title = wide.lines().next().unwrap();
        for nothing in ["", "\n", "No resources found", title] {
            assert_eq!(super::read(nothing), Some((vec![], 0)), "{nothing:?}");
        }
        let done = wide.replace("Running  ", "Completed");
        let done = done.replace("redis-0  ", "migration");
        assert_eq!(super::read(&done), Some((vec![], 1)));
        for other in ["NAME READY\n", "pod/redis-0\n", "Welcome!\n"] {
            assert_eq!(super::read(other), None, "{other:?}");
        }
    }

    #[test]
    fn tells_trouble_from_patience() {
        let health = |status, ready| health(status, ready);
        assert_eq!(health("Running", "2/2"), Health::Good);
        for (status, ready) in [
            ("Running", "1/2"),
            ("Pending", "0/1"),
            ("ContainerCreating", "0/1"),
            ("PodInitializing", "0/1"),
            ("Init:0/2", "0/1"),
            ("Terminating", "1/1"),
            ("SchedulingGated", "0/1"),
        ] {
            assert_eq!(health(status, ready), Health::Waiting, "{status}");
        }
        for status in [
            "Error",
            "ImagePullBackOff",
            "OOMKilled",
            "Evicted",
            "Init:Error",
            "Init:CrashLoopBackOff",
            "CreateContainerConfigError",
            "Unknown",
        ] {
            assert_eq!(health(status, "0/1"), Health::Broken, "{status}");
        }
    }

    #[test]
    fn finds_the_part_somebody_has_chosen() {
        for (name, chosen) in [
            ("web-7d9f8c6b5-x2k4p", "web"),
            ("api-v2-84d5f7c6b-zk2vx", "api-v2"),
            ("fluentd-q9zrt", "fluentd"),
            ("backup-28371920-zk2vx", "backup"),
            ("redis-0", "redis"),
            ("my-proxy", "my-proxy"),
            ("node-exporter", "node-exporter"),
            ("web", "web"),
            ("0", "0"),
        ] {
            let pod = Pod {
                name: name.into(),
                ..read(TABLE).0[0].clone()
            };
            let (first, rest) = pod.parts();
            assert_eq!((first, format!("{first}{rest}").as_str()), (chosen, name));
        }
    }

    #[test]
    fn says_what_is_there() {
        let mut list = list();
        assert_eq!(list.title(), "shop");
        assert_eq!(list.note(), "on eu-prod · 5 pods, 3 are not ready");
        assert_eq!(list.footnote(), "1 finished job is left out");
        let some = |n: usize| (read(TABLE).0.split_off(5 - n), 0);
        for (heard, note) in [
            (some(3), "on eu-prod · 3 pods, 1 is not ready"),
            (some(2), "on eu-prod · 2 pods"),
            (some(1), "on eu-prod · 1 pod"),
            (
                (read(TABLE).0[..1].to_vec(), 0),
                "on eu-prod · 1 pod, not ready",
            ),
            ((vec![], 0), "on eu-prod · no pods in this namespace"),
            ((vec![], 3), "on eu-prod · nothing is running"),
        ] {
            list.hear(Ok(heard));
            assert_eq!(list.note(), note);
        }
        assert_eq!(list.footnote(), "3 finished jobs are left out");
        let new = PodList::new(list.place.clone());
        assert_eq!(new.note(), "on eu-prod · asking the cluster…");
        assert_eq!((new.has_rows(), new.footnote().as_str()), (false, ""));
    }

    #[test]
    fn the_choice_stays_with_its_pod() {
        let mut list = list();
        assert_eq!(list.chosen().unwrap().parts().0, "web");
        list.step(3);
        assert_eq!(list.chosen().unwrap().parts().0, "checkout");
        // Two have recovered, and everything has moved.
        let better = TABLE
            .replace("0/1     CrashLoopBackOff", "1/1     Running         ")
            .replace(
                "search-6f7d5c9b4-n8q2s      0/1",
                "search-6f7d5c9b4-n8q2s      1/1",
            );
        list.hear(Ok(read(&better)));
        assert_eq!(
            (list.at(), list.chosen().unwrap().parts().0),
            (1, "checkout")
        );
        // Its pod is gone, so the one in its place is next.
        let gone: String = better
            .lines()
            .filter(|l| !l.starts_with("checkout"))
            .map(|l| format!("{l}\n"))
            .collect();
        list.hear(Ok(read(&gone)));
        assert_eq!((list.at(), list.chosen().unwrap().parts().0), (1, "redis"));
        list.step(99);
        assert_eq!(list.at(), 3);
        list.step(-99);
        assert_eq!(list.at(), 0);
        list.choose(2);
        assert_eq!(list.at(), 2);
        list.choose(99);
        assert_eq!(list.at(), 3, "there is no such row");
    }

    #[test]
    fn the_filter_knows_names_and_states() {
        let mut list = list();
        list.step(4);
        list.filter(" WEB ");
        assert_eq!(names(&list), ["web-7d9f8c6b5-x2k4p"]);
        assert_eq!(list.at(), 0);
        list.filter("run");
        assert_eq!(list.found().len(), 3);
        list.filter("nothing like that");
        assert_eq!((list.found().len(), list.chosen()), (0, None));
        assert_eq!(list.hints().len(), 1, "only Escape does something then");
        assert_eq!(list.rows(), 5, "the list keeps its height");
        list.filter("");
        assert_eq!(list.hints().len(), 4);
    }

    #[test]
    fn a_failure_says_what_to_do() {
        let of = |complaint: &str| Failure::of(complaint);
        let timeout = "Unable to connect to the server: dial tcp 10.20.0.1:6443: i/o timeout";
        assert_eq!(of(timeout), Failure::Unreachable(timeout.into()));
        let log = format!(
            "E1229 19:00:01.000000   812 memcache.go:265] couldn't get current server API group list: x\n{timeout}\n\n"
        );
        assert_eq!(of(&log), Failure::Unreachable(timeout.into()));
        let refused = "The connection to the server 127.0.0.1:6443 was refused - did you specify the right host or port?";
        assert_eq!(of(refused), Failure::Unreachable(refused.into()));
        let only_log = "E1229 19:00:01.000000   812 memcache.go:265] couldn't get current server API group list: Get \"https://10.20.0.1:6443/api\": dial tcp: i/o timeout";
        assert_eq!(
            of(only_log),
            Failure::Unreachable("couldn't get current server API group list: Get \"https://10.20.0.1:6443/api\": dial tcp: i/o timeout".into())
        );
        let forbidden = "pods is forbidden: User \"dev\" cannot list resource \"pods\" in API group \"\" in the namespace \"shop\"";
        assert_eq!(
            of(&format!("Error from server (Forbidden): {forbidden}")),
            Failure::Forbidden(forbidden.into())
        );
        for signed_out in [
            "error: You must be logged in to the server (Unauthorized)",
            "Unable to connect to the server: getting credentials: exec: executable aws failed with exit code 255",
            "error: You must be logged in to the server (the server has asked for the client to provide credentials)",
        ] {
            let failure = of(signed_out);
            assert!(matches!(failure, Failure::SignedOut(_)), "{signed_out}");
        }
        assert_eq!(
            of("error: context \"gone\" does not exist"),
            Failure::Other("context \"gone\" does not exist".into())
        );
        assert_eq!(
            of(" \n"),
            Failure::Other("It ended without an answer".into())
        );

        let place = list().place;
        let mut list = PodList::new(place);
        list.hear(Err(of(timeout)));
        assert_eq!(list.title(), "eu-prod does not answer");
        assert_eq!(list.note(), "Maybe the VPN is off.");
        assert_eq!(list.details(), Some(timeout));
        assert!(!list.has_rows() && list.refreshes().is_none() && list.can_retry());
        list.hear(Err(of(&format!(
            "Error from server (Forbidden): {forbidden}"
        ))));
        assert_eq!(list.title(), "You may not see the pods in shop");
        list.hear(Err(Failure::Missing));
        assert_eq!(list.title(), "kubectl is missing");
        assert_eq!(list.details(), Some("brew install kubectl"));
        list.ask_again();
        assert_eq!(list.note(), "on eu-prod · asking the cluster…");
        assert_eq!(list.details(), None);
    }

    #[test]
    fn an_older_list_is_better_than_none() {
        let mut list = list();
        let soon = list.refreshes().unwrap();
        assert!(!list.can_retry(), "it does that by itself");
        list.hear(Err(Failure::Unreachable("i/o timeout".into())));
        assert!(list.has_rows() && list.can_retry());
        assert_eq!(list.refreshes(), Some(soon));
        assert_eq!(
            list.note(),
            "on eu-prod · 5 pods, but it does not answer any more"
        );
        // Asking for a password every few seconds would be no help.
        list.hear(Err(Failure::SignedOut("Unauthorized".into())));
        assert!(list.has_rows() && list.can_retry());
        assert_eq!(list.refreshes(), None);
        assert_eq!(
            list.note(),
            "on eu-prod · 5 pods, but you are not signed in any more"
        );
        // Signed in again, the user wants to go on where they were.
        list.ask_again();
        assert!(list.has_rows() && !list.can_retry());
        list.hear(Err(Failure::Other("etcdserver: leader changed".into())));
        assert!(list.has_rows() && list.can_retry());
        assert!(list.refreshes().unwrap() > soon, "it may be over soon");
        list.hear(Ok(read(TABLE)));
        assert_eq!(list.note(), "on eu-prod · 5 pods, 3 are not ready");
        assert!(list.refreshes() == Some(soon) && !list.can_retry());
    }

    #[test]
    fn the_config_belongs_to_one_pod() {
        let mut list = list();
        let web = list.show_config().unwrap();
        assert_eq!(web, "web-7d9f8c6b5-x2k4p");
        assert_eq!(list.config().unwrap().text, None);
        let copies = |list: &PodList| list.hints().iter().any(|(.., act)| *act == Act::Copy);
        assert!(!copies(&list), "there is nothing to copy yet");
        list.hear_config("redis-0", Ok("late".into()));
        assert_eq!(
            list.config().unwrap().text,
            None,
            "nobody asked for that any more"
        );
        list.hear_config(&web, Ok("kind: Pod\n".into()));
        assert!(copies(&list));
        assert_eq!(list.config().unwrap().text, Some(Ok("kind: Pod\n".into())));
        let keys: Vec<&str> = list.hints().iter().map(|h| h.0).collect();
        assert_eq!(keys, ["⌘C", "↩", "esc"]);
        // The rows go on below it, but its logs are still those of the pod on the screen.
        list.hear(Ok((read(TABLE).0.split_off(3), 0)));
        assert_eq!(list.chosen().unwrap().name, web);
        list.back();
        assert_eq!(list.config(), None);
        assert_eq!(list.hints().len(), 4);
        list.filter("none of them");
        assert_eq!(list.show_config(), None);
    }

    #[test]
    fn yaml_gets_colors() {
        let yaml = "kind: Pod\nspec:\n  - name: web\n    image: \"a/web:2\"\n    port: 8080\n    ok: true\n  args:\n  - --url=http://x\n  note: |\n    a: b\n  end: 5m\n";
        let pieces = inks(yaml);
        let whole: String = pieces.iter().map(|(text, _)| *text).collect();
        assert_eq!(whole, yaml, "nothing gets lost");
        let of = |ink| -> Vec<&str> {
            let pieces = pieces.iter().filter(|(_, i)| *i == ink);
            pieces.map(|(text, _)| text.trim()).collect()
        };
        assert_eq!(
            of(Ink::Key),
            [
                "kind", "spec", "name", "image", "port", "ok", "args", "note", "end"
            ]
        );
        assert_eq!(of(Ink::Number), ["8080", "true"]);
        assert_eq!(
            of(Ink::Text),
            ["\"a/web:2\"", "--url=http://x", "|", "a: b", "5m"]
        );
        let plain: String = of(Ink::Plain).concat();
        assert!(plain.contains("Pod") && plain.contains("web"), "{plain}");
    }

    #[test]
    fn only_jobs_are_ever_finished() {
        let read = |name: &str, restarts: &str| {
            let title = "NAME                       READY   STATUS      RESTARTS      AGE";
            let row = format!("{name:<26} 0/1     Completed   {restarts:<13} 9h");
            super::read(&format!("{title}\n{row}\n")).unwrap()
        };
        for (name, restarts) in [
            ("backup-28371920-zk2vx", "0"),
            // Only digits that could be in a version as well, and it took two attempts.
            ("backup-28472952-zk2vx", "1 (2m ago)"),
            ("migration-q9zrt", "0"),
            ("migration", "0"),
            ("migration-2024", "0"),
        ] {
            assert_eq!(read(name, restarts), (vec![], 1), "{name}");
        }
        for (name, restarts) in [
            ("web-7d9f8c6b5-x2k4p", "0"),
            ("web-7d9f8c6b5-x2k4p", "4 (20s ago)"),
            ("redis-0", "0"),
            ("fluentd-q9zrt", "2 (1m ago)"),
        ] {
            let (pods, finished) = read(name, restarts);
            assert_eq!((pods.len(), finished), (1, 0), "{name}");
            assert_eq!(
                pods[0].health,
                Health::Waiting,
                "it is about to start again"
            );
        }
        // The selection stays, and so Return does not show the logs of another one.
        let mut list = list();
        list.step(3);
        let again = TABLE.replace(
            "2/2     Running            1 ",
            "0/2     Completed          2 ",
        );
        list.hear(Ok(super::read(&again).unwrap()));
        assert_eq!(list.chosen().unwrap().parts().0, "checkout");
    }

    #[test]
    fn advice_is_not_the_error() {
        let error = "getting credentials: exec: executable gke-gcloud-auth-plugin not found";
        let complaint = format!(
            "E1229 19:00:01.0 8 memcache.go:265] couldn't get current server API group list: x\n\
             Unable to connect to the server: {error}\n\n\
             It looks like you are trying to use a client-go credential plugin that is not installed.\n\n\
             To learn more about this feature, consult the documentation available at:\n      \
             https://kubernetes.io/docs/reference/access-authn-authz/authentication/#client-go-credential-plugins\n"
        );
        let expected = format!("Unable to connect to the server: {error}");
        assert_eq!(Failure::of(&complaint), Failure::SignedOut(expected));
        let other = "The config is broken\nhttps://example.com/help";
        assert_eq!(
            Failure::of(other),
            Failure::Other("https://example.com/help".into())
        );
    }

    #[test]
    fn an_empty_list_can_be_outdated_too() {
        for (finished, note) in [(0, "no pods in this namespace"), (2, "nothing is running")] {
            let mut list = list();
            list.hear(Ok((vec![], finished)));
            assert_eq!(list.note(), format!("on eu-prod \u{b7} {note}"));
            list.hear(Err(Failure::Unreachable("i/o timeout".into())));
            let late = format!("on eu-prod \u{b7} {note}, but it does not answer any more");
            assert_eq!(list.note(), late);
            list.hear(Err(Failure::SignedOut("Unauthorized".into())));
            let out = format!("on eu-prod \u{b7} {note}, but you are not signed in any more");
            assert_eq!(list.note(), out);
        }
    }

    #[test]
    fn the_folder_matters_for_paths_that_begin_there() {
        let place = |kubeconfig: &str, directory: &str| Place {
            kubeconfig: kubeconfig.into(),
            directory: directory.into(),
            ..Place::default()
        };
        for (kubeconfig, is_same) in [
            ("", true),
            ("/a:/b", true),
            (":/a:", true),
            ("dev", false),
            ("/a:dev", false),
            ("~/dev", false),
        ] {
            let (here, there) = (place(kubeconfig, "/x"), place(kubeconfig, "/y"));
            assert_eq!(here.is_same(&there), is_same, "{kubeconfig}");
            assert!(here.is_same(&here));
            assert!(!here.is_same(&place("/other", "/x")));
        }
    }
}
