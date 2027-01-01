//! Talks to Home Assistant: a sentence goes to the voice assistant the user has set up there, and
//! the answer comes back as text. Nothing here knows about windows.
//!
//! This is the websocket Home Assistant's own pages use. Its simpler interface has no way to say
//! "whatever the user has set as the default", and would take the built-in agent. The network
//! library of macOS only comes into memory with the first connection.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2_foundation::*;

use crate::limits::{Light, member, parse, text};

/// Where Home Assistant listens, unless somebody has changed it.
const PORT: u16 = 8123;

/// The server, such as `http://homeassistant.local:8123`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    is_secure: bool,
    /// The name and the port, if there is one.
    place: String,
}

impl Address {
    /// Takes what people type or copy from the browser. `None` if it cannot be an address.
    pub fn parse(text: &str) -> Option<Address> {
        let text = text.trim();
        let (scheme, rest) = match text.split_once("://") {
            Some((scheme, rest)) => (Some(scheme.to_lowercase()), rest),
            None => (None, text),
        };
        let is_secure = match scheme.as_deref() {
            None | Some("http") => false,
            Some("https") => true,
            _ => return None,
        };
        let mut place = rest.split(['/', '?', '#']).next()?.to_lowercase();
        // The colons of an IPv6 address are in brackets.
        let is_v6 = place.starts_with('[');
        let end = match is_v6 {
            true => place.find(']')? + 1,
            false => place.find(':').unwrap_or(place.len()),
        };
        let (name, port) = place.split_at(end);
        let is_name = match is_v6 {
            true => name[1..end - 1].parse::<std::net::Ipv6Addr>().is_ok(),
            false => {
                let fits = |c: char| c.is_alphanumeric() || "-._".contains(c);
                !name.is_empty() && name.chars().all(fits)
            }
        };
        let is_port = match port.strip_prefix(':') {
            Some(port) => port.parse::<u16>().is_ok_and(|p| p > 0),
            None => port.is_empty(),
        };
        if !is_name || !is_port {
            return None;
        }
        if scheme.is_none() && port.is_empty() {
            place = format!("{place}:{PORT}");
        }
        Some(Address { is_secure, place })
    }

    /// The same for an address on the internet. Without `http://` in front it is a secure one,
    /// because the token must not go there for everybody to read.
    pub fn parse_outside(text: &str) -> Option<Address> {
        let text = text.trim();
        match text.contains("://") {
            true => Address::parse(text),
            false => Address::parse(&format!("https://{text}")),
        }
    }

    fn scheme(&self, plain: &str) -> String {
        let secure = if self.is_secure { "s" } else { "" };
        format!("{plain}{secure}://{}", self.place)
    }

    pub fn base(&self) -> String {
        self.scheme("http")
    }

    /// Short, for messages.
    pub fn shown(&self) -> &str {
        &self.place
    }

    pub fn socket(&self) -> String {
        self.scheme("ws") + "/api/websocket"
    }

    /// The name and the port, also if nobody has written one.
    pub fn target(&self) -> (&str, u16) {
        let usual = if self.is_secure { 443 } else { 80 };
        let written = self.place.rsplit_once(':');
        let written = written.and_then(|(name, port)| Some((name, port.parse().ok()?)));
        let (name, port) = written.unwrap_or((&self.place, usual));
        (name.trim_matches(['[', ']']), port)
    }

    /// Reads it from what the network library calls an address.
    fn of(url: &NSURL) -> Option<Address> {
        let url = url.absoluteString()?.to_string();
        Address::parse(&match url.strip_prefix("ws") {
            Some(rest) => format!("http{rest}"),
            None => url,
        })
    }

    /// Whether the token may go to where a server has sent Crust on to. That has to be the same
    /// server, and the connection must not be less secure.
    fn may_lead_to(&self, other: &Address) -> bool {
        let ((name, port), (other_name, other_port)) = (self.target(), other.target());
        let is_step_up = !self.is_secure && other.is_secure;
        let is_same = self.is_secure == other.is_secure && port == other_port;
        name == other_name && (is_same || is_step_up)
    }

    /// The page on which the user makes tokens.
    pub fn tokens(&self) -> String {
        self.base() + "/profile/security"
    }

    /// The page with the assistants.
    pub fn assistants(&self) -> String {
        self.base() + "/config/voice-assistants/assistants"
    }

    /// The page with the devices they may see. Without the end, it would be about Alexa as well.
    pub fn exposed(&self) -> String {
        self.base() + "/config/voice-assistants/expose?assistants=conversation"
    }
}

/// By which address Crust has got through, and why not by the other one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// There is no other.
    Only,
    Inside,
    /// The one from outside, because the one inside does not answer.
    Outside,
    /// The one from outside, because this is not the network at home.
    Elsewhere,
}

/// The addresses of one Home Assistant.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Home {
    /// Only good in the network at home.
    pub inside: Option<Address>,
    /// Good from everywhere.
    pub outside: Option<Address>,
}

impl Home {
    /// The marks next to the two addresses, after some or all of what there is to try.
    pub fn marks(&self, is_at_home: bool, tried: &[Tried], is_done: bool) -> [Mark; 2] {
        let has_both = self.inside.is_some() && self.outside.is_some();
        let mark = |address: &Option<Address>, is_inside: bool| {
            if address.is_none() {
                return Mark::None;
            }
            if is_inside && has_both && !is_at_home {
                return Mark::Strange;
            }
            let is_it = |way: Way| !has_both || is_inside == (way == Way::Inside);
            match tried.iter().find(|(way, _)| is_it(*way)) {
                Some((_, Ok(()))) => Mark::Good,
                Some((_, Err(failure))) => Mark::Bad(failure.clone()),
                None if is_done => Mark::None,
                None => Mark::Trying,
            }
        };
        [mark(&self.inside, true), mark(&self.outside, false)]
    }

    /// What to try, one after the other.
    pub fn ways(self, is_at_home: bool) -> Vec<(Way, Address)> {
        match (self.inside, self.outside) {
            (Some(inside), Some(outside)) if is_at_home => {
                vec![(Way::Inside, inside), (Way::Outside, outside)]
            }
            // In another network somebody else may have the address from home. Whoever asks for the
            // token gets it, so there it must not even be tried.
            (Some(_), Some(outside)) => vec![(Way::Elsewhere, outside)],
            (inside, outside) => {
                let one = inside.or(outside);
                one.map(|a| (Way::Only, a)).into_iter().collect()
            }
        }
    }
}

/// How trying one of the addresses has ended.
pub type Tried = (Way, Result<(), Failure>);

/// How one address is, for the mark next to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Mark {
    /// There is nothing to say about it.
    #[default]
    None,
    Trying,
    Good,
    Bad(Failure),
    /// Crust leaves it alone, because this is not the network at home.
    Strange,
    /// What was typed is not one.
    NoAddress,
}

impl Mark {
    pub fn explain(&self) -> Option<(Light, String)> {
        let unknown = "Not tried, because Crust does not know this network.";
        match self {
            Mark::None => None,
            Mark::Trying => Some((Light::Off, "Connecting…".into())),
            Mark::Good => Some((Light::Good, "Connected".into())),
            Mark::Bad(failure) => Some((Light::Bad, failure.explain())),
            Mark::Strange => Some((Light::Off, unknown.into())),
            Mark::NoAddress => Some((Light::Bad, "This is not an address.".into())),
        }
    }
}

/// So long connecting and signing in may take.
const HELLO: Duration = Duration::from_secs(10);
/// The same as long as there is another address to try. At home it takes a moment at most.
const FIRST: Duration = Duration::from_secs(2);
/// After so much silence nothing will come any more. Home Assistant gives up at the same time.
const PATIENCE: Duration = Duration::from_secs(300);
/// The reason for a timeout comes after the end.
const AFTERWARDS: Duration = Duration::from_secs(1);
/// So long a message may be. macOS ends the connection after 1 MB if nobody asks for more, and an
/// agent with tools may pass on everything they have returned.
const LONGEST: isize = 16 << 20;
/// How often to see whether somebody still wants to know.
const STEP: Duration = Duration::from_millis(100);

/// What an answer without words becomes, as from a script that only does something.
const SILENT: &str = "Done, without an answer.";
/// What a failure without words becomes.
const NO_REASON: &str = "Home Assistant reports an error.";

pub struct Request {
    pub ways: Vec<(Way, Address)>,
    /// The one to go on with.
    pub conversation: Option<String>,
    pub sentence: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// With the name of the conversation.
    Began(String),
    /// Everything of the answer that is there so far.
    Text(String),
    /// With the whole answer.
    Done(String),
    Failed(Failure),
}

/// Why there is no answer. The servers are as in `Address::shown`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Unreachable(String),
    Offline,
    Certificate(String),
    /// Something answers, but not the way Home Assistant does. With the number of its answer.
    Http(String, isize),
    /// The server sends Crust on to another one. That comes second, the way one would type it.
    Moved(String, String),
    /// The token is wrong.
    Refused,
    /// The token is not to be had from the keychain, or does not get into it. Nobody has asked Home
    /// Assistant.
    Keychain,
    /// After the sentence was sent.
    Lost,
    /// In the words of Home Assistant.
    Said(String),
    /// The assistant broke off, with its reason. Home Assistant keeps that in the conversation,
    /// where a model that has refused once tends to refuse everything after it.
    GaveUp(String),
}

impl Failure {
    /// Takes the number of an error from the network library.
    fn from_code(code: isize, shown: &str) -> Failure {
        match code {
            _ if code == NSURLErrorNotConnectedToInternet => Failure::Offline,
            NSURLErrorServerCertificateNotYetValid..=NSURLErrorSecureConnectionFailed => {
                Failure::Certificate(shown.into())
            }
            _ => Failure::Unreachable(shown.into()),
        }
    }

    pub fn explain(&self) -> String {
        match self {
            Failure::Unreachable(server) => format!("Home Assistant does not answer at {server}."),
            Failure::Offline => "No network, or macOS does not let Crust into yours. See System Settings, Privacy & Security, Local Network.".into(),
            Failure::Certificate(server) => format!(
                "No secure connection to {server}. This Mac does not trust its certificate, or it needs http:// instead."
            ),
            Failure::Http(server, 403) => format!(
                "{server} refuses this Mac (HTTP 403). Home Assistant does that after too many wrong tokens, until the address is gone from its file ip_bans.yaml."
            ),
            Failure::Http(server, number) => {
                format!("{server} answers, but not like Home Assistant (HTTP {number}).")
            }
            Failure::Moved(server, other) => format!(
                "{server} sends Crust on to {other}, which does not get the token. If that is your Home Assistant, enter its address."
            ),
            Failure::Refused => "Home Assistant does not accept the token.".into(),
            Failure::Keychain => "Crust cannot get to the token in your keychain. Unlock the keychain and try again, or enter the token once more.".into(),
            Failure::Lost => {
                "The connection broke off. Whether Home Assistant has done it is not known.".into()
            }
            Failure::Said(reason) => reason.clone(),
            Failure::GaveUp(reason) => format!(
                "{}. The assistant gave up, and whether it has done anything is not known. The next sentence begins a new conversation.",
                reason.trim_end_matches('.')
            ),
        }
    }
}

/// What the settings say about the connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// The address or the token is missing.
    #[default]
    Empty,
    Trying,
    Good(Way),
    Bad(Failure),
    /// What was typed is not one.
    NoAddress(String),
    NoToken,
}

impl State {
    /// Whether there may be another answer now without anything new being typed. Not after a refused
    /// token, and not after trouble with the keychain: with a locked one, macOS would ask for the
    /// password again and again.
    pub fn is_worth_another_try(&self) -> bool {
        match self {
            State::Empty => true,
            State::Bad(failure) => !matches!(failure, Failure::Refused | Failure::Keychain),
            // This Mac may be in another network by now.
            State::Good(way) => *way != Way::Only,
            _ => false,
        }
    }

    pub fn explain(&self) -> (Light, String) {
        match self {
            State::Empty => (
                Light::Off,
                "Enter an address and the token, and ⌘H asks your Home Assistant. One address is enough.".into(),
            ),
            State::Trying => (Light::Off, "Connecting…".into()),
            // Whoever has got this far wants to know how to use it.
            State::Good(Way::Inside) => (
                Light::Good,
                "Connected at home\u{2028}Go to the terminal, press ⌘H and type what you want, for example \"Turn on the light in the kitchen\". In other networks Crust uses the external address.".into(),
            ),
            State::Good(Way::Outside) => (
                Light::Good,
                "Connected through the external address\u{2028}The internal one does not work here.".into(),
            ),
            State::Good(Way::Elsewhere) => (
                Light::Good,
                "Connected through the external address\u{2028}Crust does not know this network.".into(),
            ),
            State::Good(Way::Only) => (
                Light::Good,
                "Connected\u{2028}Go to the terminal, press ⌘H and type what you want, for example \"Turn on the light in the kitchen\". Return sends it, and the answer appears right there.".into(),
            ),
            State::Bad(failure) => (Light::Bad, failure.explain()),
            State::NoAddress(text) => (Light::Bad, format!("\"{text}\" is not an address.")),
            State::NoToken => (Light::Bad, "This is not a token.".into()),
        }
    }
}

/// Sentences without an answer, also those nobody waits for any more.
static UNFINISHED: AtomicUsize = AtomicUsize::new(0);

/// Whether Home Assistant may still be doing something. It would stop halfway if Crust ended now.
pub fn is_busy() -> bool {
    UNFINISHED.load(Ordering::Acquire) > 0
}

/// Counts as one of them for as long as it exists.
struct Unfinished;

impl Unfinished {
    fn new() -> Unfinished {
        UNFINISHED.fetch_add(1, Ordering::AcqRel);
        Unfinished
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        UNFINISHED.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A sentence on its way. Dropping it only ends the waiting: what Home Assistant has begun, it
/// finishes. For that the connection stays, because it would stop as soon as that is closed.
pub struct Asking {
    is_over: Arc<AtomicBool>,
}

impl Asking {
    /// Both functions are called on another thread, `tell` not any more once this is dropped.
    /// Reading the token takes as long as the user does if the keychain is locked.
    pub fn new(
        request: Request,
        token: impl FnOnce() -> Option<String> + Send + 'static,
        tell: impl Fn(Event) + Send + 'static,
    ) -> Asking {
        let is_over: Arc<AtomicBool> = Arc::default();
        let asking = Asking {
            is_over: is_over.clone(),
        };
        let unfinished = Unfinished::new();
        std::thread::spawn(move || {
            let _unfinished = unfinished;
            let tell = |event| {
                if !is_over.load(Ordering::Acquire) {
                    tell(event);
                }
            };
            let answer = token().ok_or(Failure::Keychain).and_then(|token| {
                autoreleasepool(|_| ask(&request, &token, is_over.clone(), &tell))
            });
            tell(match answer {
                Ok(answer) => Event::Done(answer),
                Err(failure) => Event::Failed(failure),
            });
        });
        asking
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        self.is_over.store(true, Ordering::Release);
    }
}

/// Tries whether the token is good at each address. Takes as long as the server does, and tells
/// after each one what is known by then, and whether that was all.
pub fn check(ways: &[(Way, Address)], token: &str, mut tell: impl FnMut(&[Tried], bool)) {
    let mut tried = Vec::new();
    for (n, (way, address)) in ways.iter().enumerate() {
        let patience = patience(n, ways.len());
        let result =
            autoreleasepool(|_| Line::sign_in(address, token, Arc::default(), patience).map(drop));
        // It is the same Home Assistant, and it counts the wrong tokens.
        let is_done = n + 1 == ways.len() || result == Err(Failure::Refused);
        tried.push((*way, result));
        tell(&tried, is_done);
        if is_done {
            break;
        }
    }
}

/// How long to wait for one of several addresses.
fn patience(n: usize, count: usize) -> Duration {
    if n + 1 == count { HELLO } else { FIRST }
}

/// The first address that works, or why none does.
pub fn sum(tried: &[Tried]) -> Result<Way, Failure> {
    if let Some((way, _)) = tried.iter().find(|(_, result)| result.is_ok()) {
        return Ok(*way);
    }
    let failures = || tried.iter().filter_map(|(_, result)| result.as_ref().err());
    let silent: Option<Vec<&str>> = failures()
        .map(|failure| match failure {
            Failure::Unreachable(shown) => Some(shown.as_str()),
            _ => None,
        })
        .collect();
    Err(match (silent, failures().next_back()) {
        // Without a token there is nothing to try.
        (_, None) => Failure::Keychain,
        (Some(silent), _) => Failure::Unreachable(silent.join(" or ")),
        (None, Some(last)) => last.clone(),
    })
}

fn ask(
    request: &Request,
    token: &str,
    is_over: Arc<AtomicBool>,
    tell: &dyn Fn(Event),
) -> Result<String, Failure> {
    let mut line = Line::connect(&request.ways, token, is_over)?;
    if line.is_over.load(Ordering::Acquire) {
        // Called off before anything was said.
        return Err(Failure::Lost);
    }
    // From here on it is too late for that.
    line.is_over = Arc::default();
    let sentence = object(&[("text", &string(&request.sentence))]);
    let intent = string("intent");
    let mut run = vec![
        ("id", number(1)),
        ("type", string("assist_pipeline/run")),
        // Nothing to listen to before it, and nothing to say aloud after it.
        ("start_stage", intent.clone()),
        ("end_stage", intent),
        ("input", sentence),
    ];
    if let Some(conversation) = &request.conversation {
        run.push(("conversation_id", string(conversation)));
    }
    let run: Vec<_> = run.iter().map(|(name, value)| (*name, &**value)).collect();
    line.send(&object(&run));

    let mut answer = String::new();
    // An agent with tools also reports what they have returned.
    let mut is_answer = true;
    let mut until = Instant::now() + PATIENCE;
    let mut has_ended = false;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        let message = line.receive(left).map_err(|_| Failure::Lost)?;
        if let Some(error) = member(&message, "error") {
            return Err(said(&error));
        }
        let Some(event) = member(&message, "event") else {
            continue;
        };
        let kind = text(&event, "type").unwrap_or_default();
        // What comes after the end does not keep anybody waiting any longer.
        if !has_ended {
            has_ended = kind == "run-end";
            until = Instant::now() + if has_ended { AFTERWARDS } else { PATIENCE };
        }
        let Some(data) = member(&event, "data") else {
            continue;
        };
        match kind.as_str() {
            "run-start" => {
                if let Some(conversation) = text(&data, "conversation_id") {
                    tell(Event::Began(conversation));
                }
            }
            "intent-progress" => {
                let Some(delta) = member(&data, "chat_log_delta") else {
                    continue;
                };
                if let Some(role) = text(&delta, "role") {
                    is_answer = role == "assistant";
                    if is_answer {
                        answer.clear();
                    }
                }
                let more = text(&delta, "content").unwrap_or_default();
                if is_answer && !more.is_empty() {
                    answer += &more;
                    tell(Event::Text(answer.clone()));
                }
            }
            "intent-end" => {
                let inside = |names: &[&str]| {
                    let mut names = ["intent_output", "response"].iter().chain(names);
                    names.try_fold(data.clone(), |outer, name| member(&outer, name))
                };
                let plain = inside(&["speech", "plain"]);
                let speech = plain.and_then(|p| text(&p, "speech")).unwrap_or(answer);
                // It broke off. The other codes are answers: it has not understood, for example.
                let code = inside(&["data"]).and_then(|d| text(&d, "code"));
                if code.as_deref() == Some("unknown") {
                    let reason = match speech.trim() {
                        "" => NO_REASON,
                        reason => reason,
                    };
                    return Err(Failure::GaveUp(reason.into()));
                }
                return Ok(match speech.trim() {
                    "" => SILENT.into(),
                    speech => speech.into(),
                });
            }
            "error" => return Err(said(&data)),
            _ => {}
        }
    }
}

fn said(error: &AnyObject) -> Failure {
    let reason = text(error, "message").filter(|m| !m.trim().is_empty());
    let reason = reason.or_else(|| text(error, "code"));
    Failure::Said(reason.unwrap_or(NO_REASON.into()))
}

/// The number of an error, or 0 if somebody has stopped waiting or waited too long.
type Broken = isize;

/// A connection that is signed in.
struct Line {
    session: Retained<NSURLSession>,
    task: Retained<NSURLSessionWebSocketTask>,
    tell: Sender<Result<String, Broken>>,
    heard: Receiver<Result<String, Broken>>,
    is_over: Arc<AtomicBool>,
}

impl Drop for Line {
    fn drop(&mut self) {
        self.session.invalidateAndCancel();
    }
}

impl Line {
    /// Takes the first address that answers. Nothing has been asked by then, so trying the next
    /// one cannot do anything twice.
    fn connect(
        ways: &[(Way, Address)],
        token: &str,
        is_over: Arc<AtomicBool>,
    ) -> Result<Line, Failure> {
        let mut tried = Vec::new();
        for (n, (way, address)) in ways.iter().enumerate() {
            if is_over.load(Ordering::Acquire) {
                return Err(Failure::Lost);
            }
            let patience = patience(n, ways.len());
            match Line::sign_in(address, token, is_over.clone(), patience) {
                Ok(line) => return Ok(line),
                Err(Failure::Refused) => return Err(Failure::Refused),
                Err(failure) => tried.push((*way, Err(failure))),
            }
        }
        Err(sum(&tried).err().unwrap_or(Failure::Lost))
    }

    fn sign_in(
        address: &Address,
        token: &str,
        is_over: Arc<AtomicBool>,
        patience: Duration,
    ) -> Result<Line, Failure> {
        let nobody = || Failure::Unreachable(address.shown().into());
        let url =
            NSURL::URLWithString(&NSString::from_str(&address.socket())).ok_or_else(nobody)?;
        // Leaves nothing on the disk.
        let settings = NSURLSessionConfiguration::ephemeralSessionConfiguration();
        settings.setTimeoutIntervalForRequest(PATIENCE.as_secs_f64());
        let session = NSURLSession::sessionWithConfiguration(&settings);
        let task = session.webSocketTaskWithURL(&url);
        task.setMaximumMessageSize(LONGEST);
        let (tell, heard) = channel();
        let line = Line {
            session,
            task,
            tell,
            heard,
            is_over,
        };
        // The library may write a name in its own way, so this is the one to compare with.
        let asked = line.place().ok_or_else(nobody)?;
        line.task.resume();
        let until = Instant::now() + patience;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let message = line.receive(left);
            // By now Crust may be somewhere else, if the server has sent it there.
            if let Some(other) = line.place().filter(|other| !asked.may_lead_to(other)) {
                return Err(Failure::Moved(address.shown().into(), other.base()));
            }
            let message = message.map_err(|code| match line.status() {
                Some(number) => Failure::Http(address.shown().into(), number),
                None => Failure::from_code(code, address.shown()),
            })?;
            match text(&message, "type").as_deref() {
                Some("auth_required") => {
                    let (kind, token) = (string("auth"), string(token));
                    line.send(&object(&[("type", &kind), ("access_token", &token)]));
                }
                Some("auth_ok") => return Ok(line),
                Some("auth_invalid") => return Err(Failure::Refused),
                _ => {}
            }
        }
    }

    /// Where the connection leads right now.
    fn place(&self) -> Option<Address> {
        Address::of(&*self.task.currentRequest()?.URL()?)
    }

    /// The number of an answer over HTTP that is not the beginning of a conversation.
    fn status(&self) -> Option<isize> {
        let answer = self.task.response()?.downcast::<NSHTTPURLResponse>().ok()?;
        Some(answer.statusCode()).filter(|number| *number != 101)
    }

    /// If it does not arrive, there will be no answer either, and that is noticed.
    fn send(&self, message: &AnyObject) {
        let options = NSJSONWritingOptions::WithoutEscapingSlashes;
        // SAFETY: Only made of dictionaries, strings and numbers.
        let data =
            unsafe { NSJSONSerialization::dataWithJSONObject_options_error(message, options) };
        let text = data.ok().and_then(|data| {
            let utf8 = NSUTF8StringEncoding;
            NSString::initWithData_encoding(NSString::alloc(), &data, utf8)
        });
        let Some(text) = text else { return };
        let message = NSURLSessionWebSocketMessage::initWithString(
            NSURLSessionWebSocketMessage::alloc(),
            &text,
        );
        let done = RcBlock::new(|_: *mut NSError| {});
        // SAFETY: The block captures nothing.
        unsafe { self.task.sendMessage_completionHandler(&message, &done) };
    }

    /// The next message, if it comes in time.
    fn receive(&self, patience: Duration) -> Result<Retained<AnyObject>, Broken> {
        let until = Instant::now() + patience;
        let is_too_late = || self.is_over.load(Ordering::Acquire) || Instant::now() >= until;
        // Somebody who never stops talking does not get more time than somebody who is silent.
        while !is_too_late() {
            let tell = self.tell.clone();
            let done = RcBlock::new(
                move |message: *mut NSURLSessionWebSocketMessage, error: *mut NSError| {
                    // SAFETY: Both are valid while this runs, or null.
                    let (message, error) = unsafe { (message.as_ref(), error.as_ref()) };
                    let text = message.map(|m| m.string().map(|s| s.to_string()));
                    let _ = tell.send(match text {
                        Some(text) => Ok(text.unwrap_or_default()),
                        None => Err(error.map_or(0, |e| e.code())),
                    });
                },
            );
            // SAFETY: A sender can go to another thread.
            unsafe { self.task.receiveMessageWithCompletionHandler(&done) };
            let text = loop {
                match self.heard.recv_timeout(STEP) {
                    Ok(heard) => break heard?,
                    Err(RecvTimeoutError::Disconnected) => return Err(0),
                    Err(RecvTimeoutError::Timeout) if is_too_late() => return Err(0),
                    Err(RecvTimeoutError::Timeout) => {}
                }
            };
            if let Some(message) = parse(text.as_bytes()) {
                return Ok(message);
            }
        }
        Err(0)
    }
}

fn string(text: &str) -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(NSString::from_str(text)))
}

fn number(n: isize) -> Retained<AnyObject> {
    let number = NSNumber::numberWithInteger(n);
    Retained::into_super(Retained::into_super(Retained::into_super(number)))
}

fn object(members: &[(&str, &AnyObject)]) -> Retained<AnyObject> {
    let names: Vec<_> = members.iter().map(|m| NSString::from_str(m.0)).collect();
    let names: Vec<&NSString> = names.iter().map(|n| &**n).collect();
    let values: Vec<&AnyObject> = members.iter().map(|m| m.1).collect();
    let all = NSDictionary::<NSString, AnyObject>::from_slices(&names, &values);
    Retained::into_super(Retained::into_super(all))
}

#[cfg(test)]
#[path = "../tests/standin/mod.rs"]
mod standin;

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Instant;

    use super::standin::{CHATTER, StandIn, TOKEN};
    use super::*;

    #[test]
    fn reads_addresses_the_way_people_write_them() {
        let base = |t: &str| Address::parse(t).map(|a| a.base());
        let local = Some("http://ha.local:8123".to_string());
        for text in [
            "ha.local",
            "ha.local:8123",
            " http://ha.local:8123/ ",
            "HTTP://ha.local:8123",
            "http://ha.local:8123/lovelace/0?edit=1",
        ] {
            assert_eq!(base(text), local, "{text}");
        }
        for same in [
            "https://home.example.org",
            "http://[fd00::1]:8123",
            "http://ha.local",
        ] {
            assert_eq!(base(same).as_deref(), Some(same));
        }
        for text in [
            "",
            "  ",
            "ftp://ha.local",
            "http://",
            "ha local",
            "http://me:pw@ha.local",
            "ha.local:port",
            "ha.local:",
        ] {
            assert_eq!(base(text), None, "{text}");
        }
        let a = Address::parse("https://home.example.org").unwrap();
        assert_eq!(a.shown(), "home.example.org");
        assert_eq!(a.socket(), "wss://home.example.org/api/websocket");
        assert_eq!(a.tokens(), "https://home.example.org/profile/security");
        assert_eq!(
            a.assistants(),
            "https://home.example.org/config/voice-assistants/assistants"
        );
        assert_eq!(
            a.exposed(),
            "https://home.example.org/config/voice-assistants/expose?assistants=conversation"
        );
        let a = Address::parse("ha.local").unwrap();
        assert_eq!(a.socket(), "ws://ha.local:8123/api/websocket");
    }

    fn only(address: &str) -> (Way, Address) {
        (Way::Only, Address::parse(address).unwrap())
    }

    fn send(
        server: &StandIn,
        sentence: &str,
        conversation: Option<&str>,
    ) -> (Asking, Receiver<Event>) {
        let (tx, rx) = channel();
        let request = Request {
            ways: vec![only(&server.address())],
            conversation: conversation.map(String::from),
            sentence: sentence.into(),
        };
        let token = || Some(TOKEN.to_string());
        let asking = Asking::new(request, token, move |event| {
            let _ = tx.send(event);
        });
        (asking, rx)
    }

    /// All events of an answer, and what the server has heard.
    fn all(sentence: &str, conversation: Option<&str>) -> (Vec<Event>, Vec<String>) {
        let server = StandIn::start();
        let (_asking, rx) = send(&server, sentence, conversation);
        // It ends when the thread is done, because the other end is gone then.
        let events = rx.iter().collect();
        (events, server.heard())
    }

    #[test]
    fn an_answer_in_one_go() {
        let (events, heard) = all("Wie spät ist es?", None);
        let wanted = [
            Event::Began("conv-1".into()),
            Event::Done("Es ist 17:54".into()),
        ];
        assert_eq!(events, wanted);
        for part in [
            r#""type":"assist_pipeline/run""#,
            r#""start_stage":"intent""#,
            r#""end_stage":"intent""#,
        ] {
            assert!(heard[0].contains(part), "{part} in {}", heard[0]);
        }
        let preferred = !heard[0].contains(r#""pipeline":"#);
        assert!(preferred, "Home Assistant chooses the pipeline");
        assert!(!heard[0].contains("conversation_id"));
    }

    #[test]
    fn an_answer_in_pieces() {
        let wanted = [
            Event::Began("conv-1".into()),
            Event::Text("Moment.".into()),
            Event::Text("Im Flur ".into()),
            Event::Text("Im Flur ist es an.".into()),
            Event::Done("Im Flur ist es an.".into()),
        ];
        assert_eq!(all("pieces", None).0, wanted);
    }

    #[test]
    fn a_conversation_goes_on() {
        let (events, heard) = all("und jetzt?", Some("conv-7"));
        assert!(heard[0].contains(r#""conversation_id":"conv-7""#));
        assert_eq!(events[0], Event::Began("conv-7".into()));
    }

    #[test]
    fn sentences_arrive_letter_for_letter() {
        let odd = "sag \"Grüße\" \\ 🏠";
        assert_eq!(all(odd, None).0.last(), Some(&Event::Done(odd.into())));
    }

    #[test]
    fn says_what_went_wrong() {
        let last = |s: &str| all(s, None).0.pop().unwrap();
        let said = |s: &str| Event::Failed(Failure::Said(s.into()));
        assert_eq!(
            last("silent"),
            Event::Done("Done, without an answer.".into())
        );
        assert_eq!(last("error"), said("Unexpected error"));
        assert_eq!(last("not possible"), said("Pipeline not found"));
        assert_eq!(last("late"), said("Timeout running pipeline"));
        assert_eq!(last("hang up"), Event::Failed(Failure::Lost));
    }

    #[test]
    fn an_assistant_that_gives_up_has_not_answered() {
        let last = |s: &str| all(s, None).0.pop().unwrap();
        let reason = "Potential policy violation detected";
        assert_eq!(
            last("give up"),
            Event::Failed(Failure::GaveUp(reason.into()))
        );
        assert_eq!(
            last("give up silently"),
            Event::Failed(Failure::GaveUp("Home Assistant reports an error.".into()))
        );
        // It has understood nothing, but the conversation can go on.
        let answer = "Sorry, I couldn't understand that";
        assert_eq!(last("gibberish"), Event::Done(answer.into()));
    }

    #[test]
    fn calling_off_only_ends_the_waiting() {
        let server = StandIn::start();
        let (asking, rx) = send(&server, "slow", None);
        assert_eq!(rx.recv(), Ok(Event::Began("conv-1".into())));
        drop(asking);
        assert!(is_busy(), "quitting would stop it halfway");
        assert!(rx.recv().is_err(), "nothing comes any more");
        assert_eq!(server.finished(), 1, "it was carried out all the same");
        // The other tests may have sentences on their way.
        let start = Instant::now();
        while is_busy() {
            assert!(start.elapsed() < Duration::from_secs(30), "all are over");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn nothing_goes_out_without_a_token_or_after_calling_off() {
        let server = StandIn::start();
        let request = || Request {
            ways: vec![only(&server.address())],
            conversation: None,
            sentence: "Licht an".into(),
        };
        let (tx, rx) = channel();
        let tell = move |event| {
            let _ = tx.send(event);
        };
        let _asking = Asking::new(request(), || None, tell);
        assert_eq!(rx.recv(), Ok(Event::Failed(Failure::Keychain)));
        assert_eq!(sum(&[]), Err(Failure::Keychain), "for the settings");

        let (tx, rx) = channel();
        let (go, wait) = channel::<()>();
        let tell = move |event| {
            let _ = tx.send(event);
        };
        let token = move || wait.recv().ok().map(|()| TOKEN.to_string());
        let asking = Asking::new(request(), token, tell);
        drop(asking);
        go.send(()).unwrap();
        assert!(rx.recv().is_err());
        assert!(server.heard().is_empty());
    }

    #[test]
    fn checks_the_connection() {
        let server = StandIn::start();
        let ways = [only(&server.address())];
        assert_eq!(check(&ways, TOKEN), Ok(Way::Only));
        assert_eq!(check(&ways, "wrong"), Err(Failure::Refused));
        let secure = only(&server.address().replace("http:", "https:"));
        let place = secure.1.shown().to_string();
        assert_eq!(check(&[secure], TOKEN), Err(Failure::Certificate(place)));
        let place = nobody();
        let before = Instant::now();
        let result = check(&[only(&place)], TOKEN);
        assert_eq!(result, Err(Failure::Unreachable(place)));
        assert!(before.elapsed() < Duration::from_secs(2));
    }

    /// What all of it comes to.
    fn check(ways: &[(Way, Address)], token: &str) -> Result<Way, Failure> {
        let mut last = Vec::new();
        super::check(ways, token, |tried, _| last = tried.to_vec());
        sum(&last)
    }

    #[test]
    fn tells_how_each_address_is() {
        let told = |home: Home, token: &str| {
            let mut all = Vec::new();
            super::check(&home.ways(true), token, |tried, is_done| {
                all.push((tried.to_vec(), is_done));
            });
            all
        };
        let (server, place) = (StandIn::start(), nobody());
        let good = |way: Way| (way, Ok(()));
        let silent = |way: Way| (way, Err(Failure::Unreachable(place.clone())));
        // Nobody waits for the second one to learn that the first one works.
        let all = told(home(&server.address(), &place), TOKEN);
        let both = vec![good(Way::Inside), silent(Way::Outside)];
        assert_eq!(all, [(vec![good(Way::Inside)], false), (both, true)]);
        let all = told(home(&place, &server.address()), TOKEN);
        let both = vec![silent(Way::Inside), good(Way::Outside)];
        assert_eq!(all, [(vec![silent(Way::Inside)], false), (both, true)]);
        let all = told(home(&server.address(), &server.address()), "wrong");
        let refused = (Way::Inside, Err(Failure::Refused));
        assert_eq!(all, [(vec![refused], true)], "once is enough");
    }

    #[test]
    fn marks_each_address() {
        let both = home("ha.local", "https://home.example.org");
        let good = |way: Way| (way, Ok(()));
        let bad = |way: Way| (way, Err(Failure::Offline));
        let nothing: [Tried; 0] = [];
        let trying = [Mark::Trying, Mark::Trying];
        assert_eq!(both.marks(true, &nothing, false), trying);
        let marks = both.marks(true, &[good(Way::Inside)], false);
        assert_eq!(marks, [Mark::Good, Mark::Trying]);
        let marks = both.marks(true, &[bad(Way::Inside), good(Way::Outside)], true);
        assert_eq!(marks, [Mark::Bad(Failure::Offline), Mark::Good]);
        let marks = both.marks(false, &nothing, false);
        assert_eq!(marks, [Mark::Strange, Mark::Trying]);
        let marks = both.marks(false, &[good(Way::Elsewhere)], true);
        assert_eq!(marks, [Mark::Strange, Mark::Good]);
        let refused = [(Way::Inside, Err(Failure::Refused))];
        let marks = both.marks(true, &refused, true);
        assert_eq!(marks, [Mark::Bad(Failure::Refused), Mark::None]);
        for is_at_home in [true, false] {
            let marks = |home: Home| home.marks(is_at_home, &[good(Way::Only)], true);
            let (inside, outside) = (both.inside.clone(), both.outside.clone());
            let one = Home {
                inside,
                outside: None,
            };
            assert_eq!(marks(one), [Mark::Good, Mark::None]);
            let one = Home {
                inside: None,
                outside,
            };
            assert_eq!(marks(one), [Mark::None, Mark::Good]);
        }
    }

    #[test]
    fn explains_the_marks() {
        let explained = |mark: Mark| mark.explain();
        let shown = |light, text: &str| Some((light, text.to_string()));
        assert_eq!(explained(Mark::None), None);
        assert_eq!(explained(Mark::Trying), shown(Light::Off, "Connecting…"));
        assert_eq!(explained(Mark::Good), shown(Light::Good, "Connected"));
        let bad = Failure::Unreachable("ha.local:8123".into());
        let text = "Home Assistant does not answer at ha.local:8123.";
        assert_eq!(explained(Mark::Bad(bad)), shown(Light::Bad, text));
        let text = "Not tried, because Crust does not know this network.";
        assert_eq!(explained(Mark::Strange), shown(Light::Off, text));
        let text = "This is not an address.";
        assert_eq!(explained(Mark::NoAddress), shown(Light::Bad, text));
    }

    /// An address where nobody listens: bound and closed again.
    fn nobody() -> String {
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        free.local_addr().unwrap().to_string()
    }

    /// Somebody who listens and never says anything. Tells whether anybody has come.
    struct Silent(TcpListener);

    impl Silent {
        fn new() -> Silent {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            Silent(listener)
        }

        fn address(&self) -> String {
            self.0.local_addr().unwrap().to_string()
        }

        fn has_visitors(&self) -> bool {
            self.0.accept().is_ok()
        }
    }

    fn home(inside: &str, outside: &str) -> Home {
        let address = |text| Some(Address::parse(text).unwrap());
        Home {
            inside: address(inside),
            outside: address(outside),
        }
    }

    #[test]
    fn an_address_outside_is_a_secure_one() {
        let base = |t: &str| Address::parse_outside(t).map(|a| a.base());
        let wanted = Some("https://home.example.org".to_string());
        for text in [
            "home.example.org",
            " home.example.org/lovelace ",
            "https://home.example.org",
        ] {
            assert_eq!(base(text), wanted, "{text}");
        }
        let odd = base("home.example.org:8443");
        assert_eq!(odd.as_deref(), Some("https://home.example.org:8443"));
        let plain = base("http://home.example.org");
        let wanted = Some("http://home.example.org");
        assert_eq!(plain.as_deref(), wanted, "if somebody insists");
        assert_eq!(base("home example"), None);
        assert_eq!(base(""), None);
    }

    #[test]
    fn chooses_by_the_network() {
        let both = home("ha.local", "https://home.example.org");
        let (a, b) = (both.inside.clone().unwrap(), both.outside.clone().unwrap());
        let ways = [(Way::Inside, a.clone()), (Way::Outside, b.clone())];
        assert_eq!(both.clone().ways(true), ways);
        let ways = [(Way::Elsewhere, b.clone())];
        assert_eq!(both.ways(false), ways, "nothing goes to a stranger");
        for is_at_home in [true, false] {
            let one = |inside: Option<&Address>, outside: Option<&Address>| {
                let (inside, outside) = (inside.cloned(), outside.cloned());
                Home { inside, outside }.ways(is_at_home)
            };
            assert_eq!(one(Some(&a), None), [(Way::Only, a.clone())]);
            assert_eq!(one(None, Some(&b)), [(Way::Only, b.clone())]);
            assert_eq!(one(None, None), []);
        }
    }

    #[test]
    fn takes_the_other_address_if_the_first_does_not_answer() {
        let (inside, outside) = (StandIn::start(), StandIn::start());
        let both = home(&inside.address(), &outside.address());
        assert_eq!(check(&both.ways(true), TOKEN), Ok(Way::Inside));
        let gone = home(&nobody(), &outside.address());
        assert_eq!(check(&gone.ways(true), TOKEN), Ok(Way::Outside));
        let silent = Silent::new();
        let before = Instant::now();
        let ways = home(&silent.address(), &outside.address()).ways(true);
        assert_eq!(check(&ways, TOKEN), Ok(Way::Outside));
        assert!(
            before.elapsed() < Duration::from_secs(4),
            "without a long wait"
        );
        let (a, b) = (nobody(), nobody());
        let both = format!("{a} or {b}");
        let result = check(&home(&a, &b).ways(true), TOKEN);
        assert_eq!(result, Err(Failure::Unreachable(both)));
    }

    #[test]
    fn a_stranger_gets_nothing() {
        let (inside, outside) = (Silent::new(), StandIn::start());
        let ways = home(&inside.address(), &outside.address()).ways(false);
        assert_eq!(check(&ways, TOKEN), Ok(Way::Elsewhere));
        assert!(!inside.has_visitors());
        // It is the same Home Assistant, so it would not accept the token there either.
        let (inside, outside) = (StandIn::start(), Silent::new());
        let ways = home(&inside.address(), &outside.address()).ways(true);
        assert_eq!(check(&ways, "wrong"), Err(Failure::Refused));
        assert!(!outside.has_visitors());
    }

    #[test]
    fn a_sentence_goes_out_only_once() {
        let (inside, outside) = (StandIn::start(), StandIn::start());
        let ask = |inside: &str, sentence: &str| {
            let (tx, rx) = channel();
            let request = Request {
                ways: home(inside, &outside.address()).ways(true),
                conversation: None,
                sentence: sentence.into(),
            };
            let token = || Some(TOKEN.to_string());
            let _asking = Asking::new(request, token, move |event| {
                let _ = tx.send(event);
            });
            rx.iter().last().unwrap()
        };
        let lost = ask(&inside.address(), "hang up");
        assert_eq!(lost, Event::Failed(Failure::Lost));
        assert_eq!(inside.heard().len(), 1);
        assert!(outside.heard().is_empty(), "the light may be on already");
        let answer = ask(&nobody(), "Wie spät ist es?");
        assert_eq!(answer, Event::Done("Es ist 17:54".into()));
        assert_eq!(outside.heard().len(), 1);
    }

    #[test]
    fn knows_when_to_try_again() {
        let lost = Failure::Unreachable("ha.local:8123".into());
        for (state, again) in [
            (State::Empty, true),
            (State::Bad(lost), true),
            (State::Bad(Failure::Offline), true),
            (State::Bad(Failure::Refused), false),
            (State::Bad(Failure::Keychain), false),
            (State::Trying, false),
            (State::Good(Way::Only), false),
            // The network may be another one by now.
            (State::Good(Way::Inside), true),
            (State::Good(Way::Elsewhere), true),
            (State::NoAddress("ha local".into()), false),
        ] {
            assert_eq!(state.is_worth_another_try(), again, "{state:?}");
        }
    }

    #[test]
    fn explains_the_connection() {
        for (state, light, text) in [
            (
                State::default(),
                Light::Off,
                "Enter an address and the token, and ⌘H asks your Home Assistant. One address is enough.",
            ),
            (State::Trying, Light::Off, "Connecting…"),
            (
                State::Good(Way::Inside),
                Light::Good,
                "Connected at home\u{2028}Go to the terminal, press ⌘H and type what you want, for example \"Turn on the light in the kitchen\". In other networks Crust uses the external address.",
            ),
            (
                State::Good(Way::Outside),
                Light::Good,
                "Connected through the external address\u{2028}The internal one does not work here.",
            ),
            (
                State::Good(Way::Elsewhere),
                Light::Good,
                "Connected through the external address\u{2028}Crust does not know this network.",
            ),
            (
                State::Good(Way::Only),
                Light::Good,
                "Connected\u{2028}Go to the terminal, press ⌘H and type what you want, for example \"Turn on the light in the kitchen\". Return sends it, and the answer appears right there.",
            ),
            (
                State::NoAddress("ha local".into()),
                Light::Bad,
                "\"ha local\" is not an address.",
            ),
            (State::NoToken, Light::Bad, "This is not a token."),
            (
                State::Bad(Failure::Refused),
                Light::Bad,
                "Home Assistant does not accept the token.",
            ),
        ] {
            assert_eq!(state.explain(), (light, text.to_string()));
        }
    }

    #[test]
    fn explains_failures() {
        let of = |code| Failure::from_code(code, "ha.local:8123").explain();
        assert_eq!(
            of(-1004),
            "Home Assistant does not answer at ha.local:8123."
        );
        assert_eq!(of(57), of(-1004));
        assert_eq!(
            of(-1009),
            "No network, or macOS does not let Crust into yours. See System Settings, Privacy & Security, Local Network."
        );
        for code in -1204..=-1200 {
            assert_eq!(
                of(code),
                "No secure connection to ha.local:8123. This Mac does not trust its certificate, or it needs http:// instead."
            );
        }
        assert_eq!(
            Failure::Refused.explain(),
            "Home Assistant does not accept the token."
        );
        assert_eq!(
            Failure::Keychain.explain(),
            "Crust cannot get to the token in your keychain. Unlock the keychain and try again, or enter the token once more."
        );
        assert_eq!(
            Failure::Lost.explain(),
            "The connection broke off. Whether Home Assistant has done it is not known."
        );
        assert_eq!(Failure::Said("Oh no".into()).explain(), "Oh no");
        for reason in ["Oh no", "Oh no."] {
            assert_eq!(
                Failure::GaveUp(reason.into()).explain(),
                "Oh no. The assistant gave up, and whether it has done anything is not known. The next sentence begins a new conversation."
            );
        }
    }

    /// Somebody who gives everybody the same answer over HTTP.
    fn always(answer: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let end = "Content-Length: 0\r\nConnection: close\r\n\r\n";
        let answer = format!("HTTP/1.1 {answer}\r\n{end}");
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                // What is left unread would cut the answer off.
                let _ = stream.read(&mut [0; 4096]);
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        address
    }

    #[test]
    fn the_token_does_not_follow_to_another_server() {
        let other = StandIn::start();
        let port = other.address().rsplit_once(':').unwrap().1.to_string();
        for scheme in ["http", "ws"] {
            for name in ["127.0.0.1", "localhost"] {
                let to = format!("{name}:{port}");
                let sends = format!("302 Found\r\nLocation: {scheme}://{to}/api/websocket");
                let asked = always(&sends);
                let moved = Failure::Moved(asked.clone(), format!("http://{to}"));
                assert_eq!(check(&[only(&asked)], TOKEN), Err(moved), "{sends}");
            }
        }
        assert_eq!(other.tokens(), 0);
        // Not every server that one is sent on to is one for conversations.
        let page = format!("http://{}", always("200 OK"));
        let asked = always(&format!("302 Found\r\nLocation: {page}/login"));
        let moved = Failure::Moved(asked.clone(), page);
        assert_eq!(check(&[only(&asked)], TOKEN), Err(moved));
    }

    #[test]
    fn the_token_may_go_to_the_same_server_or_a_safer_connection() {
        let may = |from: &str, to: &str| {
            let of = |text: &str| {
                let url = NSURL::URLWithString(&NSString::from_str(text)).unwrap();
                Address::of(&url).unwrap()
            };
            let asked = of(&Address::parse(from).unwrap().socket());
            asked.may_lead_to(&of(to))
        };
        for (from, to) in [
            ("ha.local", "http://ha.local:8123/other/websocket"),
            ("ha.local", "ws://HA.local:8123/api/websocket"),
            ("ha.local", "https://ha.local/api/websocket"),
            ("http://ha.local", "ws://ha.local:80/api/websocket"),
            ("https://ha.local", "wss://ha.local:443/api/websocket"),
            ("http://[fd00::1]:8123", "https://[fd00::1]/api/websocket"),
            ("http://münchen.example", "https://münchen.example/api"),
        ] {
            assert!(may(from, to), "{from} to {to}");
        }
        for (from, to) in [
            ("ha.local", "http://ha.local/api/websocket"),
            ("ha.local", "http://ha.local.example.org:8123/api/websocket"),
            ("ha.local", "https://other.example.org/api/websocket"),
            ("https://ha.local", "http://ha.local:443/api/websocket"),
            ("https://ha.local", "https://ha.local:8443/api/websocket"),
            ("http://[fd00::1]:8123", "http://[fd00::2]:8123/"),
        ] {
            assert!(!may(from, to), "{from} to {to}");
        }
    }

    #[test]
    fn says_if_something_else_answers() {
        for (answer, number) in [
            ("200 OK", 200),
            ("401 Unauthorized", 401),
            ("403 Forbidden", 403),
            ("404 Not Found", 404),
            ("502 Bad Gateway", 502),
        ] {
            let place = always(answer);
            let wanted = Failure::Http(place.clone(), number);
            assert_eq!(check(&[only(&place)], TOKEN), Err(wanted));
        }
        let of = |number| Failure::Http("ha.local:8123".into(), number).explain();
        assert_eq!(
            of(502),
            "ha.local:8123 answers, but not like Home Assistant (HTTP 502)."
        );
        assert_eq!(
            of(403),
            "ha.local:8123 refuses this Mac (HTTP 403). Home Assistant does that after too many wrong tokens, until the address is gone from its file ip_bans.yaml."
        );
        assert_eq!(
            Failure::Moved("ha.local:8123".into(), "https://example.org".into()).explain(),
            "ha.local:8123 sends Crust on to https://example.org, which does not get the token. If that is your Home Assistant, enter its address."
        );
    }

    #[test]
    fn a_long_answer_arrives() {
        let answer = "long ".repeat(400_000);
        let wanted = Event::Done(answer.trim().into());
        assert!(all("long", None).0.pop() == Some(wanted));
    }

    #[test]
    fn nobody_gets_more_time_by_talking() {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let server = StandIn::start();
            let (_, address) = only(&server.address());
            let patience = Duration::from_millis(300);
            let line = Line::sign_in(&address, CHATTER, Arc::default(), patience);
            let _ = tx.send(line.err());
            // The reason for a timeout may come after the end, but not anything else.
            let (_asking, events) = send(&server, "chatter", None);
            let _ = tx.send(events.iter().last().map(|event| match event {
                Event::Failed(failure) => failure,
                other => panic!("{other:?}"),
            }));
        });
        let next = || rx.recv_timeout(Duration::from_secs(5)).expect("it ends");
        assert!(matches!(next(), Some(Failure::Unreachable(_))));
        assert_eq!(next(), Some(Failure::Lost));
    }
}
