//! Things programs say to the terminal that the terminal emulation does not know about: that they
//! need the user, that they are done, or simply a message. Read along while the output passes by.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use memchr::memchr;

/// Longest message to the terminal that is still looked at. The status protocol allows 4096.
const LONGEST: usize = 4096;

/// How many times programs may switch on the keyboard protocol. The library keeps all requests that
/// have not been taken back, and more than 4096 of them would end the app.
pub const MOST_REQUESTS: usize = 2000;

/// From so many on it is time to make the library forget them. Programs that clean up after
/// themselves have taken them back long ago, but only the library knows that.
pub const MANY_REQUESTS: usize = MOST_REQUESTS / 2;

/// The mode in which the library collects output instead of showing it, and the only sequence that
/// ends this at once.
const COLLECTING: u16 = 2026;
const SHOW_IT: u64 = u64::from_be_bytes(*b"\x1b[?2026l");

/// Answer to the question whether this terminal understands the status protocol.
pub const STATUS_ANSWER: &[u8] =
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    /// A program asks whether the status protocol is understood.
    AsksForStatus,
    Status(Status),
    /// A plain message for the user, as iTerm2 and others know it.
    Message {
        title: Option<String>,
        text: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Permission,
    Question,
    Login,
}

/// What a program does right now, see
/// <https://www.superlogical.com/rex/docs/build/program-status>.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub state: State,
    /// Part of the program that is meant. Empty for the program as a whole.
    pub id: String,
    pub kind: Option<Kind>,
    pub app: Option<String>,
    pub text: Option<String>,
}

/// How often and when programs asked for the keyboard protocol.
///
/// The library keeps a list for each of its two screens and does not tell how long they are. So this
/// counts what can be in there at most: all that have gone to the library, without those it had
/// already dealt with when it forgot its lists.
#[derive(Debug)]
pub struct Requests {
    /// So many have gone to the library,
    sent: AtomicUsize,
    /// it has surely dealt with so many of them,
    settled: AtomicUsize,
    /// and so many it has forgotten.
    forgotten: AtomicUsize,
    /// Milliseconds since `start`.
    last: AtomicU64,
    start: Instant,
}

impl Default for Requests {
    fn default() -> Requests {
        Requests {
            sent: AtomicUsize::new(0),
            settled: AtomicUsize::new(0),
            forgotten: AtomicUsize::new(0),
            last: AtomicU64::new(0),
            start: Instant::now(),
        }
    }
}

impl Requests {
    pub fn count(&self) -> usize {
        // In this order, since the other number can only get up to this one.
        let forgotten = self.forgotten.load(Ordering::Acquire);
        self.sent.load(Ordering::Acquire) - forgotten
    }

    /// How many of them `forget` would take off.
    pub fn forgettable(&self) -> usize {
        let forgotten = self.forgotten.load(Ordering::Acquire);
        self.settled.load(Ordering::Acquire) - forgotten
    }

    /// Milliseconds since the last one.
    pub fn age(&self) -> u64 {
        let now = self.start.elapsed().as_millis() as u64;
        now.saturating_sub(self.last.load(Ordering::Acquire))
    }

    /// The library has just forgotten its lists, and the terminal is still locked. What it has not
    /// dealt with yet will be on them later, so that goes on counting.
    pub fn forget(&self) {
        let settled = self.settled.load(Ordering::Acquire);
        self.forgotten.store(settled, Ordering::Release);
    }

    /// Returns whether one more is fine.
    fn note(&self) -> bool {
        let now = self.start.elapsed().as_millis() as u64;
        self.last.store(now, Ordering::Release);
        let is_fine = self.count() < MOST_REQUESTS;
        if is_fine {
            self.sent.fetch_add(1, Ordering::AcqRel);
        }
        is_fine
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum At {
    #[default]
    Text,
    Escape,
    /// Inside of a control sequence.
    Control(Control),
    /// Inside of a message to the terminal.
    Message,
    /// The escape character that may end the message.
    MessageEscape,
}

/// What a control sequence has said so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Control {
    /// There was a `>`.
    asks: bool,
    /// The number that is just coming in.
    number: u16,
    /// One of the numbers before it was `COLLECTING`.
    collects: bool,
}

#[derive(Debug, Default)]
pub struct Scanner {
    at: At,
    message: Vec<u8>,
    pub requests: Arc<Requests>,
    /// The last eight bytes, as long as there is something to look at.
    recent: u64,
    /// The library may be collecting output. It can also stop by itself, but nobody hears of that.
    is_collected: bool,
}

impl Scanner {
    /// The library has got all the output so far. Unless it collects that, it is done with it.
    pub fn settle(&self) {
        if !self.is_collected {
            let sent = self.requests.sent.load(Ordering::Acquire);
            self.requests.settled.store(sent, Ordering::Release);
        }
    }

    /// Looks through output on its way to the terminal emulation.
    pub fn scan(&mut self, output: &mut [u8], mut found: impl FnMut(Signal)) {
        const ESC: u8 = 0x1b;
        let mut i = 0;
        while i < output.len() {
            if self.at == At::Text {
                match memchr(ESC, &output[i..]) {
                    Some(n) => i += n + 1,
                    None => return,
                }
                self.at = At::Escape;
                self.recent = ESC.into();
                continue;
            }
            let byte = output[i];
            self.recent = self.recent << 8 | u64::from(byte);
            self.at = match (self.at, byte) {
                (At::Message, ESC) => At::MessageEscape,
                (At::MessageEscape, b'\\') | (At::Message, 0x07) => {
                    if let Some(signal) = parse(&self.message) {
                        found(signal);
                    }
                    self.message = Vec::new();
                    At::Text
                }
                (_, ESC) => At::Escape,
                // These two break off whatever is going on.
                (_, 0x18 | 0x1a) => At::Text,
                (At::Message, _) => {
                    if self.message.len() < LONGEST {
                        self.message.push(byte);
                        At::Message
                    } else {
                        At::Text
                    }
                }
                (At::Escape | At::MessageEscape, b'[') => At::Control(Control::default()),
                (At::Escape | At::MessageEscape, b']') => {
                    self.message.clear();
                    At::Message
                }
                // Other control characters take effect without ending the sequence, and what is not
                // ASCII is passed over.
                (at, 0..0x20 | 0x7f..) => at,
                (At::Control(c), b'0'..=b'9') => At::Control(Control {
                    number: c
                        .number
                        .saturating_mul(10)
                        .saturating_add((byte - b'0').into()),
                    ..c
                }),
                (At::Control(c), 0x20..0x40) => At::Control(Control {
                    asks: c.asks || byte == b'>',
                    number: 0,
                    collects: c.collects || c.number == COLLECTING,
                }),
                (At::Control(c), b'h') if c.collects || c.number == COLLECTING => {
                    self.is_collected = true;
                    At::Text
                }
                (At::Control(_), b'l') => {
                    self.is_collected &= self.recent != SHOW_IT;
                    At::Text
                }
                (At::Control(Control { asks: true, .. }), b'u') => {
                    if !self.requests.note() {
                        // Makes it a sequence that has no meaning.
                        output[i] = b'z';
                    }
                    At::Text
                }
                _ => At::Text,
            };
            i += 1;
        }
    }
}

fn parse(message: &[u8]) -> Option<Signal> {
    let (number, rest) = split(message, b';')?;
    match number {
        b"7501" if rest == b"?" => Some(Signal::AsksForStatus),
        b"7501" => status(rest).map(Signal::Status),
        b"9" => {
            // A number first means something else, for example the progress of a download.
            let first = split(rest, b';').map_or(rest, |s| s.0);
            if first.iter().all(u8::is_ascii_digit) {
                return None;
            }
            let text = readable(&String::from_utf8_lossy(rest))?;
            Some(Signal::Message { title: None, text })
        }
        b"777" => {
            let (what, rest) = split(rest, b';')?;
            let (title, text) = split(rest, b';').unwrap_or((b"", rest));
            let clean = |s: &[u8]| readable(&String::from_utf8_lossy(s));
            let title = clean(title);
            let text = clean(text).or_else(|| title.clone())?;
            (what == b"notify").then_some(Signal::Message { title, text })
        }
        _ => None,
    }
}

fn split(bytes: &[u8], at: u8) -> Option<(&[u8], &[u8])> {
    let i = memchr(at, bytes)?;
    Some((&bytes[..i], &bytes[i + 1..]))
}

fn status(pairs: &[u8]) -> Option<Status> {
    let mut state = None;
    let mut status = Status {
        state: State::Idle,
        id: String::new(),
        kind: None,
        app: None,
        text: None,
    };
    for pair in pairs.split(|b| *b == b':') {
        let Some((key, value)) = split(pair, b'=') else {
            continue;
        };
        let (key, value) = (key.trim_ascii(), value.trim_ascii());
        let allowed = |b: &u8| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(b);
        if !value.iter().all(allowed) {
            continue;
        }
        let name = |longest: usize| {
            let fine = |b: &u8| b.is_ascii_alphanumeric() || b"_.+-/".contains(b);
            let fits = (1..=longest).contains(&value.len()) && value.iter().all(fine);
            fits.then(|| String::from_utf8_lossy(value).into_owned())
        };
        match key {
            b"state" => {
                state = match value {
                    b"idle" => Some(State::Idle),
                    b"working" => Some(State::Working),
                    b"done" => Some(State::Done),
                    b"blocked" => Some(State::Blocked),
                    b"error" => Some(State::Error),
                    b"clear" => Some(State::Clear),
                    _ => None,
                }
            }
            // One that breaks the rules must not end up as the program itself.
            b"id" => status.id = name(128)?,
            b"app" => status.app = name(32).filter(|n| !n.contains('/')),
            b"kind" => {
                status.kind = match value {
                    b"permission" => Some(Kind::Permission),
                    b"question" => Some(Kind::Question),
                    b"auth" => Some(Kind::Login),
                    _ => None,
                }
            }
            b"msg" => {
                let text = String::from_utf8(decode(value)?).ok()?;
                if text.contains(char::is_control) {
                    return None;
                }
                status.text = readable(&text);
            }
            _ => {}
        }
    }
    status.state = state?;
    Some(status)
}

fn decode(base64: &[u8]) -> Option<Vec<u8>> {
    let digits = base64.trim_ascii_end();
    let end = digits.iter().position(|b| *b == b'=');
    let (digits, padding) = digits.split_at(end.unwrap_or(digits.len()));
    if padding.len() > 2 || padding.iter().any(|b| *b != b'=') || digits.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(digits.len() * 3 / 4);
    let (mut bits, mut count) = (0u32, 0);
    for digit in digits {
        let value = match digit {
            b'A'..=b'Z' => digit - b'A',
            b'a'..=b'z' => digit - b'a' + 26,
            b'0'..=b'9' => digit - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | value as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}

/// Text from a program as it can be shown outside of the terminal. Characters that cannot be seen
/// could make it look like something else.
pub fn readable(text: &str) -> Option<String> {
    let hidden = |c: char| {
        matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
    };
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|c| !hidden(*c))
        .take(300)
        .collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::vte::ansi::{
        Handler, KeyboardModes, NamedPrivateMode, PrivateMode, Processor, StdSyncHandler,
    };

    fn scan(scanner: &mut Scanner, output: &str) -> Vec<Signal> {
        let mut found = Vec::new();
        scanner.scan(&mut output.as_bytes().to_vec(), |s| found.push(s));
        found
    }

    fn signals(output: &str) -> Vec<Signal> {
        // However the output is cut into pieces, the result has to be the same.
        let whole = scan(&mut Scanner::default(), output);
        let mut scanner = Scanner::default();
        let mut pieces = Vec::new();
        for byte in output.as_bytes() {
            scanner.scan(&mut [*byte], |s| pieces.push(s));
        }
        assert_eq!(whole, pieces);
        whole
    }

    fn message(title: Option<&str>, text: &str) -> Signal {
        Signal::Message {
            title: title.map(Into::into),
            text: text.into(),
        }
    }

    #[test]
    fn finds_messages_of_iterm_and_others() {
        assert_eq!(
            signals("a\x1b]9;Hello you\x07b"),
            [message(None, "Hello you")]
        );
        assert_eq!(
            signals("\x1b]9;Hi; there\x1b\\"),
            [message(None, "Hi; there")]
        );
        assert_eq!(
            signals("\x1b]777;notify;Claude Code;Waits\x07"),
            [message(Some("Claude Code"), "Waits")]
        );
        for other in [
            "\x1b]9;4;1;50\x07",
            "\x1b]9;4\x07",
            "\x1b]9;\x07",
            "\x1b]0;title\x07",
            "\x1b]777;precmd\x07",
            "\x1b]9;never ends",
            "\x1b]9;broken\x18off\x07",
            "\x1b]9;broken\x1b[0m off\x07",
            "]9;no escape\x07",
        ] {
            assert_eq!(signals(other), [], "{other:?}");
        }
        let long = format!("\x1b]9;{}\x07", "x".repeat(LONGEST));
        assert_eq!(signals(&long), []);
    }

    #[test]
    fn shows_only_what_can_be_seen() {
        assert_eq!(readable(" a\u{202e}b\n\tc\u{200b} "), Some("ab c".into()));
        assert_eq!(readable("\u{200b}\n"), None);
        assert_eq!(readable(&"ü".repeat(900)).unwrap().chars().count(), 300);
    }

    #[test]
    fn understands_what_claude_code_reports() {
        assert_eq!(signals("\x1b]7501;?\x07"), [Signal::AsksForStatus]);
        let report = "\x1b]7501;state=blocked:app=claude-code:kind=permission:\
                      msg=YXBwcm92ZSBCYXNoOiB0b3VjaCBtYXJrZXI=\x07";
        let expected = Status {
            state: State::Blocked,
            id: String::new(),
            kind: Some(Kind::Permission),
            app: Some("claude-code".into()),
            text: Some("approve Bash: touch marker".into()),
        };
        assert_eq!(signals(report), [Signal::Status(expected)]);
    }

    #[test]
    fn follows_the_rules_for_broken_reports() {
        let state = |pairs: &str| status(pairs.as_bytes()).map(|s| s.state);
        assert_eq!(state("state=done"), Some(State::Done));
        assert_eq!(
            state(" state = done : new=1 : junk : x=%"),
            Some(State::Done)
        );
        assert_eq!(state("state=done:state=error"), Some(State::Error));
        assert_eq!(state("app=x"), None);
        assert_eq!(state("state=paused"), None);
        assert_eq!(state("state=done:msg=a"), None, "not base64");
        assert_eq!(state("state=done:msg=YQpi"), None, "a line break");
        assert_eq!(state("state=done:id=a b"), Some(State::Done));
        assert_eq!(state("state=done:id=a,b"), None);
        assert_eq!(status(b"state=idle:kind=new:app=a,b").unwrap().kind, None);
        assert_eq!(status(b"state=idle:id=a/b").unwrap().id, "a/b");
        assert_eq!(decode(b"Zm9vYg==").unwrap(), b"foob");
        assert_eq!(decode(b"Zm9vYg").unwrap(), b"foob");
        assert_eq!(decode(b"Zm=v"), None);
    }

    #[test]
    fn limits_requests_for_the_keyboard_protocol() {
        let mut scanner = Scanner::default();
        let mut output = b"\x1b[>1u\x1b[<u\x1b[?u\x1b[>4;2m\x1b[1\n;2>5u".to_vec();
        scanner.scan(&mut output, |_| {});
        assert_eq!(scanner.requests.count(), 2);
        let mut flood = b"\x1b[>1u".repeat(MOST_REQUESTS);
        scanner.scan(&mut flood, |_| {});
        let kept = flood.iter().filter(|b| **b == b'u').count();
        assert_eq!(kept, MOST_REQUESTS - 2);
        assert!(flood.ends_with(b"\x1b[>1z"));
    }

    /// The same numbers every time.
    struct Random(u64);

    impl Random {
        fn below(&mut self, end: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 16) as usize % end
        }
    }

    /// Keeps the two lists of requests like the library, but tells how long they are.
    #[derive(Default)]
    struct Lists {
        here: usize,
        other: usize,
        /// All requests there have ever been.
        all: usize,
    }

    impl Handler for Lists {
        fn push_keyboard_mode(&mut self, _: KeyboardModes) {
            self.here += 1;
            self.all += 1;
        }

        fn pop_keyboard_modes(&mut self, count: u16) {
            self.here = self.here.saturating_sub(count.into());
        }

        fn set_private_mode(&mut self, mode: PrivateMode) {
            if mode == PrivateMode::Named(NamedPrivateMode::SwapScreenAndSetRestoreCursor) {
                std::mem::swap(&mut self.here, &mut self.other);
            }
        }
    }

    #[test]
    fn sees_every_request_that_the_library_sees() {
        for request in [
            &b"\x1b[>1\x80u"[..],
            b"\x1b\x80[>1u",
            b"\x1b\xc3\xbc[>\xff1u",
        ] {
            let mut scanner = Scanner::default();
            scanner.scan(&mut request.to_vec(), |_| {});
            assert_eq!(scanner.requests.count(), 1, "{request:?}");
        }
        const PARTS: [&[u8]; 24] = [
            b"\x1b",
            b"[",
            b">",
            b"1",
            b"u",
            b"\x1b[",
            b"\x1b[>",
            b"\x1b[>1u",
            b"]",
            b"9;",
            b"\x07",
            b"\\",
            b"\x80",
            b"\x9b",
            b"\xc3\xbc",
            b"\xff",
            b"\x7f",
            b"\x18",
            b"\x1a",
            b"\n",
            b" ",
            b"?",
            b"P",
            b"x",
        ];
        let mut random = Random(7);
        let (mut seen, mut all) = (0, 0);
        for _ in 0..30_000 {
            let mut output = Vec::new();
            for _ in 0..12 {
                output.extend(PARTS[random.below(PARTS.len())]);
            }
            let mut lists = Lists::default();
            Processor::<StdSyncHandler>::new().advance(&mut lists, &output);
            let mut scanner = Scanner::default();
            let (first, second) = output.split_at_mut(random.below(12));
            scanner.scan(first, |_| {});
            scanner.scan(second, |_| {});
            let count = scanner.requests.count();
            assert!(count >= lists.all, "{count} of {}: {output:?}", lists.all);
            seen += count;
            all += lists.all;
        }
        assert!(all > 5000 && seen < all + all / 20, "{seen} of {all}");
    }

    /// Everything the reader and the rest of the app do, at random, with programs that only want to
    /// make the lists as long as possible.
    #[test]
    fn the_lists_of_requests_never_get_too_long() {
        let request = |count: usize| b"\x1b[>1u".repeat(count);
        let (mut longest, mut forgot, mut all) = (0, 0, 0);
        for seed in 1..=40 {
            let mut random = Random(seed);
            let mut scanner = Scanner::default();
            let (mut lists, mut library) = (Lists::default(), Processor::<StdSyncHandler>::new());
            // What has been read, but not been handed on yet.
            let mut buffer = Vec::new();
            for _ in 0..400 {
                let mut output = match random.below(12) {
                    0..4 => request(random.below(900)),
                    4 => b"\x1b[<900u".to_vec(),
                    5 => b"\x1b[?1049h".to_vec(),
                    6 => b"\x1b[?2026h".to_vec(),
                    7 => b"\x1b[?2026l".to_vec(),
                    8 => b"\x1b[?1;2026;5h\x1b[?2026;1l".to_vec(),
                    9 => b"\x1b[?2026l\x1b[?2026h".to_vec(),
                    10 => b"\x1b[?2026".to_vec(),
                    _ => b"text\x1b[".to_vec(),
                };
                scanner.scan(&mut output, |_| {});
                buffer.extend(output);
                if random.below(2) == 0 {
                    library.advance(&mut lists, &buffer);
                    buffer.clear();
                    scanner.settle();
                }
                if random.below(6) == 0 {
                    library.stop_sync(&mut lists);
                }
                if random.below(4) == 0 {
                    forgot += scanner.requests.forgettable();
                    (lists.here, lists.other) = (0, 0);
                    scanner.requests.forget();
                }
                longest = longest.max(lists.here.max(lists.other));
                assert!(longest <= MOST_REQUESTS, "{longest} with {seed}");
            }
            all += lists.all;
        }
        // It has to come close, and go on afterwards.
        assert!(longest > MOST_REQUESTS * 9 / 10, "{longest}");
        assert!(
            forgot > 20 * MOST_REQUESTS && all > forgot / 2,
            "{forgot} of {all}"
        );
    }
}
