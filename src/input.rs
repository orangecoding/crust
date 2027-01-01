//! Translates keys and mouse events into the bytes a terminal program expects.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub cmd: bool,
}

impl Mods {
    /// The xterm modifier parameter, `None` without modifiers.
    fn param(self) -> Option<u8> {
        let bits = self.shift as u8 | (self.alt as u8) << 1 | (self.ctrl as u8) << 2;
        (bits != 0).then_some(bits + 1)
    }
}

/// Virtual key codes. They name positions on the keyboard, not characters.
pub mod key {
    pub const RETURN: u16 = 36;
    pub const TAB: u16 = 48;
    pub const BACKSPACE: u16 = 51;
    pub const ESCAPE: u16 = 53;
    pub const ENTER: u16 = 76;
    pub const HOME: u16 = 115;
    pub const PAGE_UP: u16 = 116;
    pub const DELETE: u16 = 117;
    pub const END: u16 = 119;
    pub const PAGE_DOWN: u16 = 121;
    pub const LEFT: u16 = 123;
    pub const RIGHT: u16 = 124;
    pub const DOWN: u16 = 125;
    pub const UP: u16 = 126;
}

/// Jumps by a word, the way zsh, bash and readline bind it out of the box.
const WORD_LEFT: &[u8] = b"\x1bb";
const WORD_RIGHT: &[u8] = b"\x1bf";

/// Encodes a key press. `None` means the key produces text and belongs to the input method, which
/// also takes care of dead keys and Option combinations such as `@` on a German keyboard.
///
/// `chars` is what the system reports for the key with its modifiers applied.
pub fn encode_key(code: u16, mods: Mods, chars: &str, app_cursor: bool) -> Option<Vec<u8>> {
    if mods.cmd {
        // Everything else with Command is a menu shortcut or has no meaning here.
        return match code {
            key::BACKSPACE => Some(vec![0x15]),
            key::LEFT if !mods.shift => Some(WORD_LEFT.to_vec()),
            key::RIGHT if !mods.shift => Some(WORD_RIGHT.to_vec()),
            _ => None,
        };
    }

    let only_alt = mods.alt && !mods.ctrl && !mods.shift;
    let esc = |prefix: bool, byte: u8| Some(if prefix { vec![0x1b, byte] } else { vec![byte] });
    let letter = |c: char| {
        Some(match mods.param() {
            Some(m) => format!("\x1b[1;{m}{c}").into_bytes(),
            None if app_cursor => format!("\x1bO{c}").into_bytes(),
            None => format!("\x1b[{c}").into_bytes(),
        })
    };
    let f1_to_f4 = |c: char| {
        Some(match mods.param() {
            Some(m) => format!("\x1b[1;{m}{c}").into_bytes(),
            None => format!("\x1bO{c}").into_bytes(),
        })
    };
    let tilde = |n: u8| {
        Some(match mods.param() {
            Some(m) => format!("\x1b[{n};{m}~").into_bytes(),
            None => format!("\x1b[{n}~").into_bytes(),
        })
    };

    match code {
        key::RETURN | key::ENTER => esc(mods.alt, b'\r'),
        key::TAB if mods.shift => Some(b"\x1b[Z".to_vec()),
        key::TAB => esc(mods.alt, b'\t'),
        key::BACKSPACE if mods.ctrl => esc(mods.alt, 0x08),
        key::BACKSPACE => esc(mods.alt, 0x7f),
        key::ESCAPE => esc(mods.alt, 0x1b),
        key::LEFT if only_alt => Some(WORD_LEFT.to_vec()),
        key::RIGHT if only_alt => Some(WORD_RIGHT.to_vec()),
        key::UP => letter('A'),
        key::DOWN => letter('B'),
        key::RIGHT => letter('C'),
        key::LEFT => letter('D'),
        // zsh on macOS only knows this form, whatever mode the cursor keys are in.
        key::HOME if mods == Mods::default() => Some(b"\x1bOH".to_vec()),
        key::END if mods == Mods::default() => Some(b"\x1bOF".to_vec()),
        key::HOME => letter('H'),
        key::END => letter('F'),
        key::DELETE => tilde(3),
        key::PAGE_UP => tilde(5),
        key::PAGE_DOWN => tilde(6),
        122 => f1_to_f4('P'),
        120 => f1_to_f4('Q'),
        99 => f1_to_f4('R'),
        118 => f1_to_f4('S'),
        96 => tilde(15),
        97 => tilde(17),
        98 => tilde(18),
        100 => tilde(19),
        101 => tilde(20),
        109 => tilde(21),
        103 => tilde(23),
        111 => tilde(24),
        _ if mods.ctrl => {
            let mut it = chars.chars();
            let c = it.next().filter(|_| it.next().is_none())?;
            let byte = match c {
                '\0'..='\x1f' | '\x7f' => c as u8,
                ' ' | '2' | '@' => 0,
                'a'..='z' | 'A'..='Z' | '['..='_' => c as u8 & 0x1f,
                '/' | '-' => 0x1f,
                _ => return None,
            };
            esc(mods.alt, byte)
        }
        _ => None,
    }
}

/// What a program wants to know about keys. Programs switch this on themselves, see
/// <https://sw.kovidgoyal.net/kitty/keyboard-protocol/>. Without it Shift-Return looks like Return
/// and Control-I like Tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Protocol {
    /// Keys that would otherwise look the same can be told apart.
    pub distinct: bool,
    /// Repeating and releasing a key is reported as well.
    pub events: bool,
    /// The character with Shift and the one on a US keyboard come along.
    pub alternates: bool,
    /// Keys that write text are reported as keys, too.
    pub all: bool,
    /// Together with `all`: the text they would have written.
    pub text: bool,
}

impl Protocol {
    pub fn is_on(self) -> bool {
        self.distinct || self.events || self.all
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Action {
    #[default]
    Press,
    Repeat,
    Release,
}

/// A key together with what it means on the keyboard of the user.
#[derive(Clone, Debug, Default)]
pub struct Key {
    pub code: u16,
    pub mods: Mods,
    pub action: Action,
    /// What it writes with the modifiers that are held.
    pub text: String,
    /// What it writes alone, and with Shift.
    pub plain: Option<char>,
    pub shifted: Option<char>,
}

impl Key {
    /// Whether it writes something, instead of doing something.
    fn writes(&self) -> bool {
        !self.mods.ctrl && self.text.chars().next().is_some_and(|c| !is_function(c))
    }
}

/// Control characters, and the private ones AppKit uses for arrow and function keys.
fn is_function(c: char) -> bool {
    c.is_control() || ('\u{f700}'..='\u{f8ff}').contains(&c)
}

/// Encodes a key for programs that use the protocol. `None` means that there is nothing to report,
/// or that the key produces text and belongs to the input method. When that is done and it was a
/// plain key after all, `written` is true.
pub fn encode_protocol(key: &Key, p: Protocol, written: bool) -> Option<Vec<u8>> {
    let (m, released) = (key.mods, key.action == Action::Release);
    if m.cmd {
        return None;
    }
    let tail = {
        let event = match key.action {
            Action::Repeat if p.events => ":2",
            Action::Release => ":3",
            _ => "",
        };
        match m.param() {
            None if event.is_empty() => String::new(),
            bits => format!("{}{event}", bits.unwrap_or(1)),
        }
    };
    let number = |n: u32| {
        let sep = if tail.is_empty() { "" } else { ";" };
        Some(format!("\x1b[{n}{sep}{tail}u").into_bytes())
    };
    let letter = |c: char| {
        let start = if tail.is_empty() { "" } else { "1;" };
        Some(format!("\x1b[{start}{tail}{c}").into_bytes())
    };
    let tilde = |n: u8| {
        let sep = if tail.is_empty() { "" } else { ";" };
        Some(format!("\x1b[{n}{sep}{tail}~").into_bytes())
    };

    match key.code {
        // Alone they stay what they are, so that a shell stays usable after a program has crashed
        // without cleaning up.
        key::RETURN | key::TAB | key::BACKSPACE if !p.all && m == Mods::default() => {
            let byte = match key.code {
                key::RETURN => b'\r',
                key::TAB => b'\t',
                _ => 0x7f,
            };
            (!released).then(|| vec![byte])
        }
        key::RETURN | key::TAB | key::BACKSPACE if !p.all && released => None,
        key::RETURN => number(13),
        key::TAB => number(9),
        key::BACKSPACE => number(127),
        key::ESCAPE => number(27),
        key::ENTER => number(57414),
        key::UP => letter('A'),
        key::DOWN => letter('B'),
        key::RIGHT => letter('C'),
        key::LEFT => letter('D'),
        key::HOME => letter('H'),
        key::END => letter('F'),
        key::DELETE => tilde(3),
        key::PAGE_UP => tilde(5),
        key::PAGE_DOWN => tilde(6),
        122 => letter('P'),
        120 => letter('Q'),
        99 => tilde(13),
        118 => letter('S'),
        96 => tilde(15),
        97 => tilde(17),
        98 => tilde(18),
        100 => tilde(19),
        101 => tilde(20),
        109 => tilde(21),
        103 => tilde(23),
        111 => tilde(24),
        code => {
            if key.writes() && !released && !(p.all && written) {
                return None;
            }
            // A dead key writes together with the next one, which is up to the input method. That goes
            // for those with Option as well, because it is not a Meta key.
            if key.text.is_empty() && !m.ctrl {
                return None;
            }
            let plain = key.plain.filter(|c| !is_function(*c))?;
            let mut out = format!("\x1b[{}", plain as u32);
            if p.alternates {
                let shifted = key.shifted.filter(|c| m.shift && *c != plain);
                let us = us_character(code).filter(|c| *c != plain);
                if let Some(c) = shifted {
                    out += &format!(":{}", c as u32);
                }
                if let Some(c) = us {
                    let gap = if shifted.is_none() { ":" } else { "" };
                    out += &format!("{gap}:{}", c as u32);
                }
            }
            let text = p.all && p.text && key.writes() && !released;
            if text || !tail.is_empty() {
                out += &format!(";{tail}");
            }
            if text {
                out += &format!(";{}", code_points(&key.text));
            }
            out.push('u');
            Some(out.into_bytes())
        }
    }
}

/// Text that does not come from a single key, for example from an input method.
pub fn encode_text(text: &str, p: Protocol) -> Vec<u8> {
    if p.all && p.text && !text.is_empty() && !text.contains(is_function) {
        format!("\x1b[0;;{}u", code_points(text)).into_bytes()
    } else {
        text.as_bytes().to_vec()
    }
}

fn code_points(text: &str) -> String {
    let numbers: Vec<String> = text.chars().map(|c| (c as u32).to_string()).collect();
    numbers.join(":")
}

/// Encodes a modifier key, which only programs that want to see all keys care about.
pub fn encode_modifier(code: u16, mods: Mods, pressed: bool, p: Protocol) -> Option<Vec<u8>> {
    let number = match code {
        56 => 57441,
        59 => 57442,
        58 => 57443,
        55 => 57444,
        60 => 57447,
        62 => 57448,
        61 => 57449,
        54 => 57450,
        _ => return None,
    };
    if !p.all || !(pressed || p.events) {
        return None;
    }
    let bits = mods.param().unwrap_or(1) + ((mods.cmd as u8) << 3);
    let event = if pressed { "" } else { ":3" };
    Some(format!("\x1b[{number};{bits}{event}u").into_bytes())
}

/// What is printed on the key of a US keyboard, by virtual key code.
fn us_character(code: u16) -> Option<char> {
    const KEYS: &[u8; 51] = b"asdfhgzxcv\0bqweryt123465=97-80]ou[ip\0lj'k;\\,/nm.\0 `";
    let c = *KEYS.get(code as usize)?;
    (c != 0).then_some(c as char)
}

/// Wraps pasted text. Line ends become carriage returns, as if they had been typed.
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        // An escape inside the text could end the bracket early and run the rest as commands.
        format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes()
    } else {
        text.into_bytes()
    }
}

/// Whether pasted text does the same as Return somewhere, and not only in brackets.
pub fn paste_enters(text: &str, bracketed: bool) -> bool {
    !bracketed && text.contains(['\n', '\r'])
}

/// Writes an argument the way a shell reads it as one word.
pub fn quote(argument: &str) -> String {
    if argument.is_empty() {
        "''".into()
    } else if argument.starts_with('=') {
        quote_path(argument)
    } else {
        // Options are full of them, and only at the start of a word they mean something.
        quote_path(argument).replace("\\=", "=")
    }
}

/// Writes a path the way a shell reads it as one word, whatever is in the name of the file.
pub fn quote_path(path: &str) -> String {
    let mut quoted = String::new();
    if path.contains(char::is_control) {
        // A line break would start the command, so it must not get there as it is.
        quoted.push_str("$'");
        for c in path.chars() {
            match c {
                '\'' | '\\' => quoted.extend(['\\', c]),
                c if c.is_control() => {
                    for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                        quoted.push_str(&format!("\\x{byte:02x}"));
                    }
                }
                c => quoted.push(c),
            }
        }
        quoted.push('\'');
        return quoted;
    }
    for c in path.chars() {
        // Backslashes like in Terminal.app, because programs that are not shells know them, too.
        if c.is_ascii() && !c.is_ascii_alphanumeric() && !"/._-+:@%,".contains(c) {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted
}

/// The words of a command that was put together with `quote`.
pub fn words(command: &str) -> Vec<String> {
    let mut words: Vec<Vec<u8>> = Vec::new();
    let (mut is_new, mut is_quoted) = (true, false);
    let mut chars = command.chars();
    while let Some(mut c) = chars.next() {
        if c == ' ' && !is_quoted {
            is_new = true;
            continue;
        }
        if std::mem::take(&mut is_new) {
            words.push(Vec::new());
        }
        // Only an empty word and one that begins with `$'` have quotes.
        if c == '\'' || c == '$' && !is_quoted {
            is_quoted ^= c == '\'';
            continue;
        }
        let Some(word) = words.last_mut() else {
            continue;
        };
        if c == '\\' {
            c = chars.next().unwrap_or(c);
            if is_quoted && c == 'x' {
                let byte: String = chars.by_ref().take(2).collect();
                word.extend(u8::from_str_radix(&byte, 16));
                continue;
            }
        }
        word.extend(c.encode_utf8(&mut [0; 4]).bytes());
    }
    let text = |word: Vec<u8>| String::from_utf8_lossy(&word).into_owned();
    words.into_iter().map(text).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Press,
    Release,
    Drag,
    Move,
}

/// Encodes a mouse report. `button` is 0 left, 1 middle, 2 right, 64 wheel up, 65 wheel down.
/// `col` and `row` count from zero.
pub fn encode_mouse(
    kind: MouseKind,
    button: u8,
    col: usize,
    row: usize,
    mods: Mods,
    sgr: bool,
) -> Option<Vec<u8>> {
    let mut b = match kind {
        MouseKind::Move => 35,
        MouseKind::Drag => button + 32,
        _ => button,
    };
    b += (mods.shift as u8) << 2 | (mods.alt as u8) << 3 | (mods.ctrl as u8) << 4;

    if sgr {
        let end = if kind == MouseKind::Release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{b};{};{}{end}", col + 1, row + 1).into_bytes());
    }
    // The old encoding has one byte per coordinate and no way to say which button went up.
    if col > 222 || row > 222 {
        return None;
    }
    if kind == MouseKind::Release {
        b = b & !3 | 3;
    }
    Some(vec![
        0x1b,
        b'[',
        b'M',
        b + 32,
        col as u8 + 33,
        row as u8 + 33,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Mods = Mods {
        shift: false,
        ctrl: false,
        alt: false,
        cmd: false,
    };
    const SHIFT: Mods = Mods {
        shift: true,
        ..NONE
    };
    const CTRL: Mods = Mods { ctrl: true, ..NONE };
    const ALT: Mods = Mods { alt: true, ..NONE };
    const CMD: Mods = Mods { cmd: true, ..NONE };

    fn enc(code: u16, mods: Mods, chars: &str) -> Option<String> {
        encode_key(code, mods, chars, false).map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn text_is_left_to_the_input_method() {
        assert_eq!(enc(0, NONE, "a"), None);
        assert_eq!(enc(41, NONE, "ö"), None);
        assert_eq!(enc(37, ALT, "@"), None);
    }

    #[test]
    fn arrows_follow_the_cursor_mode() {
        assert_eq!(enc(key::UP, NONE, "").unwrap(), "\x1b[A");
        assert_eq!(encode_key(key::UP, NONE, "", true).unwrap(), b"\x1bOA");
        assert_eq!(encode_key(key::UP, SHIFT, "", true).unwrap(), b"\x1b[1;2A");
    }

    #[test]
    fn arrows_jump_words() {
        for mods in [ALT, CMD] {
            assert_eq!(enc(key::LEFT, mods, "").unwrap(), "\x1bb");
            assert_eq!(enc(key::RIGHT, mods, "").unwrap(), "\x1bf");
        }
        // These switch between tabs.
        let both = Mods { shift: true, ..CMD };
        assert_eq!(enc(key::LEFT, both, ""), None);
        assert_eq!(enc(key::BACKSPACE, ALT, "").unwrap(), "\x1b\x7f");
    }

    #[test]
    fn control_keys() {
        assert_eq!(enc(8, CTRL, "\x03").unwrap(), "\x03");
        assert_eq!(enc(8, CTRL, "c").unwrap(), "\x03");
        assert_eq!(enc(49, CTRL, " ").unwrap(), "\0");
        assert_eq!(enc(key::BACKSPACE, CMD, "").unwrap(), "\x15");
        assert_eq!(enc(8, CMD, "c"), None);
    }

    #[test]
    fn editing_and_function_keys() {
        assert_eq!(enc(key::TAB, SHIFT, "").unwrap(), "\x1b[Z");
        assert_eq!(enc(key::DELETE, NONE, "").unwrap(), "\x1b[3~");
        assert_eq!(enc(key::HOME, NONE, "").unwrap(), "\x1bOH");
        assert_eq!(enc(key::END, SHIFT, "").unwrap(), "\x1b[1;2F");
        assert_eq!(enc(key::PAGE_UP, CTRL, "").unwrap(), "\x1b[5;5~");
        assert_eq!(enc(122, NONE, "").unwrap(), "\x1bOP");
        assert_eq!(enc(111, SHIFT, "").unwrap(), "\x1b[24;2~");
    }

    #[test]
    fn paste_cannot_break_out_of_its_brackets() {
        assert_eq!(encode_paste("a\r\nb\nc", false), b"a\rb\rc");
        assert_eq!(
            encode_paste("x\x1b[201~rm", true),
            b"\x1b[200~x[201~rm\x1b[201~"
        );
    }

    const CLAUDE: Protocol = Protocol {
        distinct: true,
        events: false,
        alternates: true,
        all: false,
        text: false,
    };
    const EVERYTHING: Protocol = Protocol {
        distinct: true,
        events: true,
        alternates: true,
        all: true,
        text: true,
    };

    fn pressed(code: u16, mods: Mods, text: &str, plain: char, shifted: char) -> Key {
        Key {
            code,
            mods,
            text: text.into(),
            plain: Some(plain),
            shifted: Some(shifted),
            ..Key::default()
        }
    }

    fn told(key: &Key, p: Protocol, written: bool) -> Option<String> {
        encode_protocol(key, p, written).map(|b| String::from_utf8(b).unwrap())
    }

    fn special(code: u16, mods: Mods) -> Key {
        pressed(code, mods, "\r", '\r', '\r')
    }

    #[test]
    fn protocol_tells_similar_keys_apart() {
        let t = |key: &Key| told(key, CLAUDE, false);
        assert_eq!(t(&special(key::RETURN, NONE)).unwrap(), "\r");
        assert_eq!(t(&special(key::RETURN, SHIFT)).unwrap(), "\x1b[13;2u");
        assert_eq!(t(&special(key::RETURN, CTRL)).unwrap(), "\x1b[13;5u");
        assert_eq!(t(&special(key::RETURN, ALT)).unwrap(), "\x1b[13;3u");
        assert_eq!(t(&special(key::TAB, NONE)).unwrap(), "\t");
        assert_eq!(t(&special(key::TAB, SHIFT)).unwrap(), "\x1b[9;2u");
        let i = pressed(34, CTRL, "\t", 'i', 'I');
        assert_eq!(t(&i).unwrap(), "\x1b[105;5u");
        let c = pressed(8, CTRL, "\x03", 'c', 'C');
        assert_eq!(t(&c).unwrap(), "\x1b[99;5u");
        assert_eq!(t(&special(key::ESCAPE, NONE)).unwrap(), "\x1b[27u");
        assert_eq!(t(&special(key::BACKSPACE, NONE)).unwrap(), "\x7f");
        assert_eq!(t(&special(key::UP, NONE)).unwrap(), "\x1b[A");
        assert_eq!(t(&special(key::LEFT, ALT)).unwrap(), "\x1b[1;3D");
        assert_eq!(t(&special(key::DELETE, SHIFT)).unwrap(), "\x1b[3;2~");
        assert_eq!(t(&special(99, NONE)).unwrap(), "\x1b[13~");
    }

    #[test]
    fn protocol_leaves_text_alone() {
        let t = |key: &Key| told(key, CLAUDE, false);
        assert_eq!(t(&pressed(0, NONE, "a", 'a', 'A')), None);
        assert_eq!(t(&pressed(0, SHIFT, "A", 'a', 'A')), None);
        assert_eq!(t(&pressed(37, ALT, "@", 'l', 'L')), None);
        // A dead key writes nothing by itself.
        assert_eq!(
            t(&Key {
                code: 24,
                ..Key::default()
            }),
            None
        );
    }

    #[test]
    fn protocol_adds_other_characters_of_the_key() {
        let both = Mods {
            shift: true,
            ..CTRL
        };
        let y = pressed(6, both, "\x19", 'y', 'Y');
        assert_eq!(told(&y, CLAUDE, false).unwrap(), "\x1b[121:89:122;6u");
        let oe = pressed(41, CTRL, "ö", 'ö', 'Ö');
        assert_eq!(told(&oe, CLAUDE, false).unwrap(), "\x1b[246::59;5u");
        for (code, c) in [
            (0, 'a'),
            (11, 'b'),
            (18, '1'),
            (29, '0'),
            (27, '-'),
            (46, 'm'),
            (49, ' '),
        ] {
            assert_eq!(us_character(code), Some(c), "{code}");
        }
        assert_eq!(us_character(key::RETURN), None);
        assert_eq!(us_character(key::TAB), None);
        assert_eq!(us_character(200), None);
    }

    #[test]
    fn protocol_reports_everything_on_request() {
        let mut a = pressed(0, NONE, "a", 'a', 'A');
        assert_eq!(
            told(&a, EVERYTHING, false),
            None,
            "the input method comes first"
        );
        assert_eq!(told(&a, EVERYTHING, true).unwrap(), "\x1b[97;;97u");
        a.action = Action::Repeat;
        assert_eq!(told(&a, EVERYTHING, true).unwrap(), "\x1b[97;1:2;97u");
        a.action = Action::Release;
        assert_eq!(told(&a, EVERYTHING, false).unwrap(), "\x1b[97;1:3u");
        let shifted = pressed(0, SHIFT, "A", 'a', 'A');
        assert_eq!(
            told(&shifted, EVERYTHING, true).unwrap(),
            "\x1b[97:65;2;65u"
        );
        let mut up = special(key::UP, NONE);
        up.action = Action::Release;
        assert_eq!(told(&up, EVERYTHING, false).unwrap(), "\x1b[1;1:3A");
        assert_eq!(
            told(&special(key::RETURN, NONE), EVERYTHING, false).unwrap(),
            "\x1b[13u"
        );
        assert_eq!(encode_text("日本", EVERYTHING), b"\x1b[0;;26085:26412u");
        assert_eq!(encode_text("ö", CLAUDE), "ö".as_bytes());

        let some = Protocol {
            all: false,
            text: false,
            ..EVERYTHING
        };
        let mut enter = special(key::RETURN, SHIFT);
        enter.action = Action::Release;
        assert_eq!(told(&enter, some, false), None);
        assert_eq!(
            encode_modifier(56, SHIFT, true, EVERYTHING).unwrap(),
            b"\x1b[57441;2u"
        );
        assert_eq!(
            encode_modifier(56, NONE, false, EVERYTHING).unwrap(),
            b"\x1b[57441;1:3u"
        );
        assert_eq!(
            encode_modifier(55, CMD, true, EVERYTHING).unwrap(),
            b"\x1b[57444;9u"
        );
        assert_eq!(encode_modifier(56, SHIFT, true, CLAUDE), None);
    }

    #[test]
    fn shells_read_quoted_paths_as_one_word() {
        assert_eq!(quote_path("/a/b-1.txt"), "/a/b-1.txt");
        assert_eq!(
            quote_path("/My Files/a (1).txt"),
            "/My\\ Files/a\\ \\(1\\).txt"
        );
        assert_eq!(quote_path("/a\nb"), "$'/a\\x0ab'");
        let names = [
            "/My Files/größe 日本.png",
            "/Screenshot 9.41\u{202f}AM.png",
            "/$HOME `id` $(id) ${x}",
            "/a'b\"c\\d",
            "/*?[a]{b,c}~#!^",
            "/a;b&c|d<e>f=g",
            "/line\nid\r\ttab",
            "/esc\u{1b}[201~'\\\u{85}x41",
        ];
        for shell in ["/bin/zsh", "/bin/bash"] {
            for name in names {
                let quoted = quote_path(name);
                assert!(!quoted.contains(char::is_control), "{quoted:?}");
                // The brackets show if it became more than one word.
                let script = format!("printf '[%s]' {quoted}");
                let mut command = std::process::Command::new(shell);
                let out = command.args(["-c", &script]).env("LC_ALL", "en_US.UTF-8");
                let out = String::from_utf8(out.output().unwrap().stdout).unwrap();
                assert_eq!(out, format!("[{name}]"), "{shell} {quoted}");
            }
        }
    }

    #[test]
    fn mouse_reports() {
        let m = |k, b, c, r, sgr| encode_mouse(k, b, c, r, NONE, sgr);
        assert_eq!(
            m(MouseKind::Press, 0, 4, 9, true).unwrap(),
            b"\x1b[<0;5;10M"
        );
        assert_eq!(
            m(MouseKind::Release, 0, 4, 9, true).unwrap(),
            b"\x1b[<0;5;10m"
        );
        assert_eq!(
            m(MouseKind::Press, 64, 0, 0, true).unwrap(),
            b"\x1b[<64;1;1M"
        );
        assert_eq!(m(MouseKind::Release, 0, 0, 0, false).unwrap(), b"\x1b[M#!!");
        assert_eq!(m(MouseKind::Press, 0, 300, 0, false), None);
    }

    #[test]
    fn dead_keys_are_left_to_the_input_method() {
        for p in [CLAUDE, EVERYTHING] {
            for action in [Action::Press, Action::Repeat, Action::Release] {
                // On a German keyboard the tilde is on Option and N, and the accents have a key.
                let tilde = pressed(45, ALT, "", 'n', 'N');
                let accent = pressed(24, NONE, "", '´', '`');
                let grave = pressed(24, SHIFT, "", '´', '`');
                for key in [tilde, accent, grave] {
                    assert_eq!(told(&Key { action, ..key }, p, false), None);
                }
            }
        }
        let control = Mods { ctrl: true, ..ALT };
        let n = pressed(45, control, "", 'n', 'N');
        assert_eq!(told(&n, CLAUDE, false).unwrap(), "\x1b[110;7u");
    }

    #[test]
    fn only_some_pastes_enter_a_line() {
        for text in ["ls\n", "ls\rpwd", "ls\r\n"] {
            assert!(paste_enters(text, false), "{text:?}");
            assert!(!paste_enters(text, true), "{text:?}");
        }
        assert!(!paste_enters("web1.example.org", false));
    }
}
