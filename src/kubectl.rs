//! Asks kubectl about the pods of a cluster, in the background. Only questions that change nothing.
//!
//! kubectl often needs other programs to sign in, and an app does not get to see what the shell of
//! the user knows about them. So the shell is asked once for its environment.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::agent::stop;
use crate::limits;
use crate::pods::{Failure, Place, Pod, read};

/// So long kubectl itself waits for the cluster.
const REQUEST: &str = "--request-timeout=8s";
/// So long everything may take, with signing in and several attempts.
const PATIENCE: Duration = Duration::from_secs(30);
/// Some shells load a lot before they are ready.
const SHELL_PATIENCE: Duration = Duration::from_secs(10);
/// More than any answer worth showing.
const LIMIT: usize = 0x400_0000;

type Environment = Vec<(OsString, OsString)>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    Pods,
    /// Of the pod with this name.
    Config(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The pods, and how many have ended. `is_oc` says that there is no kubectl, but its relative
    /// from OpenShift.
    Pods {
        pods: Vec<Pod>,
        finished: usize,
        is_oc: bool,
    },
    Config(String),
    Failed(Failure),
}

/// A question on its way. Dropping it calls it off.
pub struct Asking {
    call: Arc<Call>,
}

#[derive(Default)]
struct Call {
    /// The group of the program, while it runs.
    running: Mutex<Option<i32>>,
    is_over: AtomicBool,
}

impl Asking {
    /// `shell` is the one whose settings count. `tell` is called on another thread, and not any more
    /// once this is dropped.
    pub fn new(
        question: Question,
        place: Place,
        shell: PathBuf,
        tell: impl FnOnce(Answer) + Send + 'static,
    ) -> Asking {
        let call = Arc::new(Call::default());
        let asking = Asking { call: call.clone() };
        std::thread::spawn(move || {
            let answer = ask(&question, &place, &shell, &call);
            if !call.is_over.load(Ordering::Acquire)
                && let Some(answer) = answer
            {
                tell(answer);
            }
        });
        asking
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        self.call.is_over.store(true, Ordering::Release);
        if !stop(&self.call.running, libc::SIGTERM) {
            return;
        }
        // Interactive shells do not listen to that.
        let call = self.call.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            stop(&call.running, libc::SIGKILL);
        });
    }
}

/// `None` if it was called off.
fn ask(question: &Question, place: &Place, shell: &Path, call: &Call) -> Option<Answer> {
    let environment = environment(shell, call);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let places = places(&environment, &home.unwrap_or_default());
    let Some((program, is_oc)) = find(&places) else {
        return Some(Answer::Failed(Failure::Missing));
    };
    let mut command = Command::new(program);
    match question {
        Question::Pods => command.args(["get", "pods"]),
        Question::Config(name) => command.args(["get", "pod", name, "--output=yaml"]),
    };
    command
        .arg(format!("--context={}", place.context))
        .arg(format!("--namespace={}", place.namespace))
        .arg(REQUEST)
        .envs(environment)
        .env_remove("KUBECONFIG");
    if let Ok(path) = std::env::join_paths(&places) {
        command.env("PATH", path);
    }
    if !place.kubeconfig.is_empty() {
        command.env("KUBECONFIG", &place.kubeconfig);
    }
    if place.directory.is_dir() {
        command.current_dir(&place.directory);
    }
    let output = run(&mut command, call, PATIENCE, |_| false)?;
    let text = String::from_utf8_lossy(&output.text).into_owned();
    // It also warns about things that do not matter here.
    let is_empty = output.complaint.contains("No resources found");
    Some(match question {
        _ if output.is_late || text.trim().is_empty() && !is_empty => {
            Answer::Failed(failure(&output))
        }
        Question::Pods => match read(&text) {
            Some((pods, finished)) => Answer::Pods {
                pods,
                finished,
                is_oc,
            },
            None => {
                let line = text.lines().next().unwrap_or_default();
                let line: String = line.chars().take(200).collect();
                Answer::Failed(Failure::Other(format!(
                    "This is not a list of pods: {line}"
                )))
            }
        },
        Question::Config(_) => Answer::Config(text),
    })
}

fn failure(output: &Output) -> Failure {
    if output.is_late && output.complaint.trim().is_empty() {
        let seconds = PATIENCE.as_secs();
        // Without a cluster it complains long before that. Programs that sign in can wait for a
        // browser, and asking again would open one more.
        return Failure::SignedOut(format!(
            "kubectl said nothing for {seconds} seconds. It may be waiting for you to sign in."
        ));
    }
    match Failure::of(&output.complaint) {
        // Some of these programs say first which page they are about to open.
        Failure::Other(text) if output.is_late => Failure::SignedOut(text),
        failure => failure,
    }
}

/// Where programs are: the places the shell knows, and those where kubectl and what it needs to
/// sign in usually are.
fn places(environment: &Environment, home: &Path) -> Vec<PathBuf> {
    let path = environment.iter().find(|(name, _)| name == "PATH");
    let known = path.map(|(_, path)| std::env::split_paths(path).collect::<Vec<_>>());
    let mut places = known.unwrap_or_default();
    // Those begin in the folder somebody happens to be in, and anything can be in there.
    places.retain(|p| p.is_absolute());
    places.extend(
        [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/opt/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
            "/opt/homebrew/share/google-cloud-sdk/bin",
        ]
        .map(PathBuf::from),
    );
    let below_home = [
        "google-cloud-sdk/bin",
        ".local/bin",
        ".rd/bin",
        ".asdf/shims",
        ".local/share/mise/shims",
        "bin",
    ];
    places.extend(below_home.map(|p| home.join(p)));
    places
}

/// The program, and whether it is `oc`.
fn find(places: &[PathBuf]) -> Option<(PathBuf, bool)> {
    let is_program = |path: &PathBuf| {
        let file = std::fs::metadata(path);
        file.is_ok_and(|f| f.is_file() && f.permissions().mode() & 0o111 != 0)
    };
    let find = |name: &str| places.iter().map(|p| p.join(name)).find(is_program);
    let kubectl = find("kubectl").map(|p| (p, false));
    kubectl.or_else(|| Some((find("oc")?, true)))
}

/// What the shells have said. It takes them a moment, and it hardly ever changes.
static KNOWN: Mutex<Option<HashMap<PathBuf, Environment>>> = Mutex::new(None);

/// The next question asks the shell once more. The user may have installed something.
pub fn forget_shell() {
    KNOWN.lock().unwrap().take();
}

fn environment(shell: &Path, call: &Call) -> Environment {
    let known = |all: &Option<HashMap<_, Environment>>| all.as_ref()?.get(shell).cloned();
    if let Some(environment) = known(&KNOWN.lock().unwrap()) {
        return environment;
    }
    // Without it, the usual places have to do.
    let environment = ask_shell(shell, call, SHELL_PATIENCE).unwrap_or_default();
    if !call.is_over.load(Ordering::Acquire) {
        let mut all = KNOWN.lock().unwrap();
        let all = all.get_or_insert_default();
        all.insert(shell.into(), environment.clone());
    }
    environment
}

/// Starts the shell like a tab does, and lets it print its environment.
fn ask_shell(shell: &Path, call: &Call, patience: Duration) -> Option<Environment> {
    // It may greet the user before and after that.
    const MARK: &[u8] = b"\0CRUST\0";
    const PRINT: &str =
        r"/usr/bin/printf '\0CRUST\0'; /usr/bin/env -0; /usr/bin/printf '\0CRUST\0'";
    let find = |text: &[u8]| memchr::memmem::find(text, MARK);
    let between = move |text: &[u8]| {
        let start = find(text)? + MARK.len();
        Some(start..start + find(&text[start..])?)
    };
    let mut command = Command::new(shell);
    command
        .args(["-l", "-i", "-c", PRINT])
        .env("TERM", "xterm-256color")
        .env("TERM_PROGRAM", "crust");
    let output = run(&mut command, call, patience, move |text| {
        between(text).is_some()
    })?;
    let variables = output.text[between(&output.text)?].split(|b| *b == 0);
    let pair = |variable: &[u8]| {
        let at = variable
            .iter()
            .position(|b| *b == b'=')
            .filter(|at| *at > 0)?;
        let (name, value) = (&variable[..at], &variable[at + 1..]);
        // These say something about that shell and nothing about the user.
        let is_own = [&b"PWD"[..], b"OLDPWD", b"SHLVL", b"_"].contains(&name);
        let own = |bytes: &[u8]| OsStr::from_bytes(bytes).to_owned();
        (!is_own).then(|| (own(name), OsString::from_vec(value.to_vec())))
    };
    Some(variables.filter_map(pair).collect())
}

struct Output {
    text: Vec<u8>,
    complaint: String,
    /// It was ended because it took too long.
    is_late: bool,
}

/// Runs a program and collects what it prints, until it ends or `is_enough` says so. `None` if it
/// was called off before that.
fn run(
    command: &mut Command,
    call: &Call,
    patience: Duration,
    is_enough: impl Fn(&[u8]) -> bool + Send + 'static,
) -> Option<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: Only a system call that is allowed between fork and exec. In a session of its own it
    // is the head of a group, and cannot ask for a password in the terminal Crust came from.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = {
        let mut running = call.running.lock().unwrap();
        if call.is_over.load(Ordering::Acquire) {
            return None;
        }
        match command.spawn() {
            Ok(child) => {
                *running = Some(child.id() as i32);
                child
            }
            Err(e) => {
                return Some(Output {
                    text: Vec::new(),
                    complaint: format!("It could not be started: {e}"),
                    is_late: false,
                });
            }
        }
    };
    let end = Instant::now() + patience;
    let text = child.stdout.take().map(|pipe| collect(pipe, is_enough));
    let complaint = child.stderr.take().map(|pipe| collect(pipe, |_| false));
    let (text, complaint) = text.zip(complaint)?;
    let left = || end.saturating_duration_since(Instant::now());
    let mut is_late = text.done.recv_timeout(left()).is_err();
    // What it started may still hold on to this one.
    let moment = if is_late {
        Duration::ZERO
    } else {
        Duration::from_millis(300)
    };
    let _ = complaint.done.recv_timeout(moment);
    let answer = std::mem::take(&mut *text.all.lock().unwrap());
    let complaint = std::mem::take(&mut *complaint.all.lock().unwrap());
    if is_late {
        stop(&call.running, libc::SIGKILL);
    }
    is_late &= !call.is_over.load(Ordering::Acquire);
    // From here on its number may soon belong to somebody else.
    *call.running.lock().unwrap() = None;
    std::thread::spawn(move || limits::end(child));
    Some(Output {
        text: answer,
        complaint: String::from_utf8_lossy(&complaint).into_owned(),
        is_late,
    })
}

/// What has come out of a pipe so far, and a word when that is all.
struct Collected {
    all: Arc<Mutex<Vec<u8>>>,
    done: Receiver<()>,
}

fn collect(
    mut pipe: impl Read + Send + 'static,
    is_enough: impl Fn(&[u8]) -> bool + Send + 'static,
) -> Collected {
    let all = Arc::new(Mutex::new(Vec::new()));
    let (tell, done) = channel();
    let collected = Collected {
        all: all.clone(),
        done,
    };
    std::thread::spawn(move || {
        let mut piece = [0; 0x4000];
        while let Ok(length @ 1..) = pipe.read(&mut piece) {
            let mut all = all.lock().unwrap();
            // The rest has to go somewhere, or the program would wait.
            if all.len() < LIMIT {
                all.extend_from_slice(&piece[..length]);
            }
            if is_enough(&all) {
                let _ = tell.send(());
            }
        }
        let _ = tell.send(());
    });
    collected
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const TABLE: &str =
        "NAME      READY   STATUS    RESTARTS   AGE\nredis-0   1/1     Running   0          4d\n";

    /// A shell and a kubectl of its own.
    struct Mac(PathBuf);

    impl Mac {
        fn new(name: &str, kubectl: &str) -> Mac {
            let folder = format!("crust-kubectl-{name}-{}", std::process::id());
            let mac = Mac(std::env::temp_dir().join(folder));
            fs::create_dir_all(mac.0.join("bin")).unwrap();
            // Called with -l, -i, -c and what to do. It is talkative, like many.
            let bin = mac.0.join("bin");
            let shell = format!(
                "echo 'Welcome back, USER=nobody'\nexport SIGNED_IN='as me\nand more' PATH='{}:/usr/bin:/bin'\necho x >> '{}'\neval \"$4\"\necho Bye",
                bin.display(),
                mac.0.join("shells").display()
            );
            mac.write("shell", &shell);
            mac.write("bin/kubectl", kubectl);
            mac
        }

        fn write(&self, name: &str, script: &str) {
            let path = self.0.join(name);
            fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.0.join(name)).unwrap_or_default()
        }

        fn place(&self) -> Place {
            Place {
                namespace: "shop".into(),
                context: "arn:aws:eks:eu:1:cluster/eu-prod".into(),
                kubeconfig: "mine:other".into(),
                directory: self.0.clone(),
                ..Place::default()
            }
        }

        fn start(&self, question: Question) -> (Asking, Receiver<Answer>) {
            let (tx, rx) = channel();
            let tell = move |answer| tx.send(answer).unwrap();
            let shell = self.0.join("shell");
            (Asking::new(question, self.place(), shell, tell), rx)
        }

        fn ask(&self, question: Question) -> Answer {
            let (_asking, rx) = self.start(question);
            rx.recv_timeout(Duration::from_secs(10)).unwrap()
        }
    }

    impl Drop for Mac {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn lists_the_pods_with_what_the_shell_knows() {
        let mac = Mac::new(
            "list",
            &format!("echo \"$@|$KUBECONFIG|$SIGNED_IN|$PWD\" >> asked\ncat <<END\n{TABLE}END"),
        );
        let answer = mac.ask(Question::Pods);
        let Answer::Pods {
            pods,
            finished,
            is_oc,
        } = answer
        else {
            panic!("{answer:?}");
        };
        assert_eq!((pods.len(), finished, is_oc), (1, 0, false));
        assert_eq!(pods[0].name, "redis-0");
        let asked = mac.read("asked");
        assert!(
            asked.starts_with(
                "get pods --context=arn:aws:eks:eu:1:cluster/eu-prod --namespace=shop --request-timeout=8s|mine:other|as me\nand more|"
            ),
            "{asked}"
        );
        let folder = mac.0.file_name().unwrap().to_str().unwrap();
        assert!(
            asked.trim_end().ends_with(folder),
            "paths begin in the folder of the tab: {asked}"
        );
        mac.ask(Question::Pods);
        assert_eq!(mac.read("shells"), "x\n", "the shell is asked once");
        forget_shell();
        mac.ask(Question::Pods);
        assert_eq!(mac.read("shells"), "x\nx\n");
    }

    #[test]
    fn an_empty_namespace_is_no_failure() {
        let mac = Mac::new("empty", "echo 'No resources found in shop namespace.' >&2");
        let nothing = Answer::Pods {
            pods: vec![],
            finished: 0,
            is_oc: false,
        };
        assert_eq!(mac.ask(Question::Pods), nothing);
    }

    #[test]
    fn shows_the_config_of_a_pod() {
        let mac = Mac::new(
            "config",
            "echo \"$@\" > asked; echo 'Warning: old' >&2; echo 'kind: Pod'",
        );
        let answer = mac.ask(Question::Config("redis-0".into()));
        assert_eq!(answer, Answer::Config("kind: Pod\n".into()));
        assert!(
            mac.read("asked")
                .starts_with("get pod redis-0 --output=yaml --context=")
        );
    }

    #[test]
    fn hands_on_what_is_wrong() {
        let mac = Mac::new(
            "wrong",
            "echo 'error: You must be logged in to the server (Unauthorized)' >&2; exit 1",
        );
        let failure =
            Failure::SignedOut("You must be logged in to the server (Unauthorized)".into());
        assert_eq!(mac.ask(Question::Pods), Answer::Failed(failure.clone()));
        assert_eq!(
            mac.ask(Question::Config("x".into())),
            Answer::Failed(failure)
        );
        fs::write(mac.0.join("bin/kubectl"), "#!/no/such/program\n").unwrap();
        let answer = mac.ask(Question::Pods);
        let Answer::Failed(Failure::Other(reason)) = answer else {
            panic!("{answer:?}");
        };
        assert!(reason.starts_with("It could not be started"), "{reason}");
    }

    #[test]
    fn finds_kubectl_where_the_shell_would() {
        let mac = Mac::new("find", "");
        let bin = mac.0.join("bin");
        let path = format!(".::relative/bin:{}", bin.display());
        let environment = vec![(OsString::from("PATH"), OsString::from(path))];
        let places = places(&environment, Path::new("/Users/me"));
        assert_eq!(places[0], bin, "nothing from the folder somebody is in");
        assert!(places.contains(&"/opt/homebrew/bin".into()));
        assert!(places.contains(&"/Users/me/google-cloud-sdk/bin".into()));
        let only = [bin.clone()];
        assert_eq!(find(&only), Some((bin.join("kubectl"), false)));
        mac.write("bin/oc", "");
        assert_eq!(find(&only), Some((bin.join("kubectl"), false)));
        fs::set_permissions(bin.join("kubectl"), fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(find(&only), Some((bin.join("oc"), true)));
        assert_eq!(find(std::slice::from_ref(&mac.0)), None);
    }

    #[test]
    fn a_shell_that_does_not_get_ready_is_left_alone() {
        let mac = Mac::new("stuck", "");
        mac.write("stuck", "sleep 60");
        let start = Instant::now();
        let call = Call::default();
        let known = ask_shell(&mac.0.join("stuck"), &call, Duration::from_millis(400));
        assert_eq!(known, None);
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(
            ask_shell(Path::new("/no/such/shell"), &call, PATIENCE),
            None
        );
    }

    #[test]
    fn whoever_closes_the_list_ends_kubectl() {
        let mac = Mac::new("end", "echo $$ > pid; sleep 60 & wait");
        let (asking, rx) = mac.start(Question::Pods);
        let start = Instant::now();
        while mac.read("pid").trim().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10), "never started");
            std::thread::sleep(Duration::from_millis(10));
        }
        let pid: i32 = mac.read("pid").trim().parse().unwrap();
        drop(asking);
        // SAFETY: Only asks whether the group is still there.
        while unsafe { libc::kill(-pid, 0) } == 0 {
            assert!(start.elapsed() < Duration::from_secs(10), "still running");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "nobody is there to hear it"
        );
    }

    #[test]
    fn a_cluster_that_says_nothing_is_out_of_reach() {
        let mac = Mac::new(
            "late",
            "echo 'E1229 19:00:01.0 8 memcache.go:265] dial tcp: i/o timeout' >&2; sleep 60",
        );
        let program = mac.0.join("bin/kubectl");
        let output = run(
            &mut Command::new(program),
            &Call::default(),
            Duration::from_millis(500),
            |_| false,
        );
        let output = output.unwrap();
        assert!(output.is_late && output.text.is_empty());
        assert_eq!(
            failure(&output),
            Failure::Unreachable("dial tcp: i/o timeout".into())
        );
        let silent = Output {
            complaint: String::new(),
            ..output
        };
        assert_eq!(
            failure(&silent),
            Failure::SignedOut(
                "kubectl said nothing for 30 seconds. It may be waiting for you to sign in.".into()
            )
        );
        // Asked again every minute, this would open one page after the other.
        let browser = "Attempting to open your default browser.";
        let says = |complaint: &str, is_late| {
            failure(&Output {
                text: Vec::new(),
                complaint: complaint.into(),
                is_late,
            })
        };
        assert_eq!(says(browser, true), Failure::SignedOut(browser.into()));
        assert_eq!(says(browser, false), Failure::Other(browser.into()));
        let slow = "Get \"https://10.0.0.1:6443/api\": net/http: TLS handshake timeout";
        assert_eq!(says(slow, true), Failure::Unreachable(slow.into()));
    }
}
