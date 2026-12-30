//! Talks to Home Assistant: a sentence goes to the voice assistant the user has set up there, and
//! the answer comes back as text. Nothing here knows about windows.
//!
//! This is the websocket Home Assistant's own pages use. Its simpler interface has no way to say
//! "whatever the user has set as the default", and would take the built-in agent. The network
//! library of macOS only comes into memory with the first connection.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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

/// So long connecting and signing in may take.
const HELLO: Duration = Duration::from_secs(10);
/// After so much silence nothing will come any more. Home Assistant gives up at the same time.
const PATIENCE: Duration = Duration::from_secs(300);
/// The reason for a timeout comes after the end.
const AFTERWARDS: Duration = Duration::from_secs(1);
/// How often to see whether somebody still wants to know.
const STEP: Duration = Duration::from_millis(100);

/// What an answer without words becomes, as from a script that only does something.
const SILENT: &str = "Done, without an answer.";
/// What a failure without words becomes.
const NO_REASON: &str = "Home Assistant reports an error.";

pub struct Request {
    pub address: Address,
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
    /// The token is wrong, or there is none.
    Refused,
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
            Failure::Refused => "Home Assistant does not accept the token.".into(),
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
    Good,
    Bad(Failure),
    /// What was typed is not one.
    NoAddress,
    NoToken,
}

impl State {
    /// Whether the connection may work now without anything new being typed. Not after a refused
    /// token: with a locked keychain, macOS would ask for the password again and again.
    pub fn is_worth_another_try(&self) -> bool {
        match self {
            State::Empty => true,
            State::Bad(failure) => *failure != Failure::Refused,
            _ => false,
        }
    }

    pub fn explain(&self) -> (Light, String) {
        match self {
            State::Empty => (
                Light::Off,
                "Enter both, and ⌘H asks your Home Assistant.".into(),
            ),
            State::Trying => (Light::Off, "Connecting…".into()),
            // Whoever has got this far wants to know how to use it.
            State::Good => (
                Light::Good,
                "Connected\u{2028}Go to the terminal, press ⌘H and type what you want, for example \"Turn on the light in the kitchen\". Return sends it, and the answer appears right there.".into(),
            ),
            State::Bad(failure) => (Light::Bad, failure.explain()),
            State::NoAddress => (Light::Bad, "This is not an address.".into()),
            State::NoToken => (Light::Bad, "This is not a token.".into()),
        }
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
        std::thread::spawn(move || {
            let tell = |event| {
                if !is_over.load(Ordering::Acquire) {
                    tell(event);
                }
            };
            let answer = token().ok_or(Failure::Refused).and_then(|token| {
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

/// Tries whether the token is good. Takes as long as the server does.
pub fn check(address: &Address, token: &str) -> Result<(), Failure> {
    autoreleasepool(|_| Line::sign_in(address, token, Arc::default()).map(drop))
}

fn ask(
    request: &Request,
    token: &str,
    is_over: Arc<AtomicBool>,
    tell: &dyn Fn(Event),
) -> Result<String, Failure> {
    let mut line = Line::sign_in(&request.address, token, is_over)?;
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
    let mut patience = PATIENCE;
    loop {
        let message = line.receive(patience).map_err(|_| Failure::Lost)?;
        if let Some(error) = member(&message, "error") {
            return Err(said(&error));
        }
        let Some(event) = member(&message, "event") else {
            continue;
        };
        let kind = text(&event, "type").unwrap_or_default();
        if kind == "run-end" {
            patience = AFTERWARDS;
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
    fn sign_in(address: &Address, token: &str, is_over: Arc<AtomicBool>) -> Result<Line, Failure> {
        let nobody = || Failure::Unreachable(address.shown().into());
        let url =
            NSURL::URLWithString(&NSString::from_str(&address.socket())).ok_or_else(nobody)?;
        // Leaves nothing on the disk.
        let settings = NSURLSessionConfiguration::ephemeralSessionConfiguration();
        settings.setTimeoutIntervalForRequest(PATIENCE.as_secs_f64());
        let session = NSURLSession::sessionWithConfiguration(&settings);
        let task = session.webSocketTaskWithURL(&url);
        let (tell, heard) = channel();
        let line = Line {
            session,
            task,
            tell,
            heard,
            is_over,
        };
        line.task.resume();
        let until = Instant::now() + HELLO;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let message = line.receive(left);
            let message = message.map_err(|code| Failure::from_code(code, address.shown()))?;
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
        loop {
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
                    Err(RecvTimeoutError::Timeout) => {
                        if self.is_over.load(Ordering::Acquire) || Instant::now() >= until {
                            return Err(0);
                        }
                    }
                }
            };
            if let Some(message) = parse(text.as_bytes()) {
                return Ok(message);
            }
        }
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
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Instant;

    use super::standin::{StandIn, TOKEN};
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

    fn send(
        server: &StandIn,
        sentence: &str,
        conversation: Option<&str>,
    ) -> (Asking, Receiver<Event>) {
        let (tx, rx) = channel();
        let request = Request {
            address: Address::parse(&server.address()).unwrap(),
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
        assert!(rx.recv().is_err(), "nothing comes any more");
        assert_eq!(server.finished(), 1, "it was carried out all the same");
    }

    #[test]
    fn nothing_goes_out_without_a_token_or_after_calling_off() {
        let server = StandIn::start();
        let request = || Request {
            address: Address::parse(&server.address()).unwrap(),
            conversation: None,
            sentence: "Licht an".into(),
        };
        let (tx, rx) = channel();
        let tell = move |event| {
            let _ = tx.send(event);
        };
        let _asking = Asking::new(request(), || None, tell);
        assert_eq!(rx.recv(), Ok(Event::Failed(Failure::Refused)));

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
        let address = Address::parse(&server.address()).unwrap();
        assert_eq!(check(&address, TOKEN), Ok(()));
        assert_eq!(check(&address, "wrong"), Err(Failure::Refused));
        let secure = server.address().replace("http:", "https:");
        let secure = Address::parse(&secure).unwrap();
        let place = secure.shown().to_string();
        assert_eq!(check(&secure, TOKEN), Err(Failure::Certificate(place)));
        // Bound and closed again, so nobody listens there.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let place = free.local_addr().unwrap().to_string();
        drop(free);
        let before = Instant::now();
        let nobody = check(&Address::parse(&place).unwrap(), TOKEN);
        assert_eq!(nobody, Err(Failure::Unreachable(place)));
        assert!(before.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn knows_when_to_try_again() {
        let lost = Failure::Unreachable("ha.local:8123".into());
        for (state, again) in [
            (State::Empty, true),
            (State::Bad(lost), true),
            (State::Bad(Failure::Offline), true),
            (State::Bad(Failure::Refused), false),
            (State::Trying, false),
            (State::Good, false),
            (State::NoAddress, false),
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
                "Enter both, and ⌘H asks your Home Assistant.",
            ),
            (State::Trying, Light::Off, "Connecting…"),
            (
                State::Good,
                Light::Good,
                "Connected\u{2028}Go to the terminal, press ⌘H and type what you want, for example \"Turn on the light in the kitchen\". Return sends it, and the answer appears right there.",
            ),
            (State::NoAddress, Light::Bad, "This is not an address."),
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
}
