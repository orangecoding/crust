//! System-wide hotkey. Carbon's hotkey calls are old but still the only ones that work without
//! asking the user for accessibility rights.

use std::ffi::c_void;
use std::ptr;

use crate::input::Mods;

const COMMAND: u32 = 1 << 8;
const SHIFT: u32 = 1 << 9;
const OPTION: u32 = 1 << 11;
const CONTROL: u32 = 1 << 12;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub code: u16,
    /// Carbon modifier bits.
    pub modifiers: u32,
    /// How it is shown, for example "⌃⌥Space". Saved because it depends on the keyboard layout.
    pub label: String,
}

impl Hotkey {
    /// Builds a hotkey from a key press. `None` if the key is needed for normal typing.
    pub fn from_key(code: u16, mods: Mods, chars: &str) -> Option<Hotkey> {
        // Keys that type nothing useful alone: function keys, and the one next to 1 or left shift.
        let works_alone = function_key(code).is_some() || matches!(code, 10 | 50);
        if !works_alone && !(mods.cmd || mods.ctrl || mods.alt) {
            return None;
        }
        let name = key_name(code, chars)?;
        let modifiers = held(mods).map(|(bit, _)| bit).sum();
        Some(Hotkey {
            code,
            modifiers,
            label: signs(mods) + &name,
        })
    }
}

/// Carbon bit and sign of every modifier that is down, in the order macOS shows them.
fn held(mods: Mods) -> impl Iterator<Item = (u32, char)> {
    [
        (mods.ctrl, CONTROL, '⌃'),
        (mods.alt, OPTION, '⌥'),
        (mods.shift, SHIFT, '⇧'),
        (mods.cmd, COMMAND, '⌘'),
    ]
    .into_iter()
    .filter_map(|(on, bit, sign)| on.then_some((bit, sign)))
}

fn signs(mods: Mods) -> String {
    held(mods).map(|(_, sign)| sign).collect()
}

/// What the field shows while it waits for a shortcut: the modifiers held so far, or why the last
/// key was turned down.
pub fn prompt(mods: Mods, refused: bool) -> String {
    if mods != Mods::default() {
        signs(mods) + "…"
    } else if refused {
        "Add ⌘, ⌃ or ⌥".into()
    } else {
        "Press a shortcut…".into()
    }
}

fn function_key(code: u16) -> Option<u8> {
    const CODES: [u16; 20] = [
        122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79, 80, 90,
    ];
    CODES.iter().position(|&c| c == code).map(|i| i as u8 + 1)
}

fn key_name(code: u16, chars: &str) -> Option<String> {
    if let Some(n) = function_key(code) {
        return Some(format!("F{n}"));
    }
    Some(match code {
        36 => "↩".into(),
        48 => "⇥".into(),
        49 => "Space".into(),
        51 => "⌫".into(),
        53 => "⎋".into(),
        76 => "⌤".into(),
        115 => "↖".into(),
        116 => "⇞".into(),
        117 => "⌦".into(),
        119 => "↘".into(),
        121 => "⇟".into(),
        123 => "←".into(),
        124 => "→".into(),
        125 => "↓".into(),
        126 => "↑".into(),
        // A dead key reports nothing, its position is all there is to show.
        10 if chars.is_empty() => "^".into(),
        50 if chars.is_empty() => "`".into(),
        _ if chars.is_empty() => format!("Key {code}"),
        _ => {
            let c = chars.chars().next()?;
            if c.is_control() {
                return None;
            }
            c.to_uppercase().collect()
        }
    })
}

#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

#[repr(C)]
struct EventHotKeyId {
    signature: u32,
    id: u32,
}

type Handler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetEventDispatcherTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: Handler,
        count: usize,
        types: *const EventTypeSpec,
        data: *mut c_void,
        out: *mut *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: EventHotKeyId,
        target: *mut c_void,
        options: u32,
        out: *mut *mut c_void,
    ) -> i32;
    fn UnregisterEventHotKey(key: *mut c_void) -> i32;
}

const SIGNATURE: u32 = u32::from_be_bytes(*b"rmnl");

/// Makes `pressed` run on the main thread for every registered hotkey. Call once.
pub fn install(pressed: extern "C" fn()) -> bool {
    extern "C" fn handler(_: *mut c_void, _: *mut c_void, data: *mut c_void) -> i32 {
        // SAFETY: `data` is the function pointer passed to InstallEventHandler below.
        let pressed: extern "C" fn() = unsafe { std::mem::transmute(data) };
        pressed();
        0
    }
    let spec = EventTypeSpec {
        class: u32::from_be_bytes(*b"keyb"),
        kind: 5,
    };
    let data = pressed as *mut c_void;
    unsafe {
        InstallEventHandler(
            GetEventDispatcherTarget(),
            handler,
            1,
            &spec,
            data,
            ptr::null_mut(),
        ) == 0
    }
}

/// A registered hotkey. Dropping it gives the key back to the other apps.
pub struct Registration(*mut c_void);

impl Registration {
    /// Fails if macOS does not take the key. That other apps use it as well is no reason: several
    /// may have the same one, and macOS does not say who they are.
    pub fn new(key: &Hotkey) -> Option<Registration> {
        let mut out = ptr::null_mut();
        let id = EventHotKeyId {
            signature: SIGNATURE,
            id: 1,
        };
        let rc = unsafe {
            let target = GetEventDispatcherTarget();
            RegisterEventHotKey(key.code as u32, key.modifiers, id, target, 0, &mut out)
        };
        (rc == 0 && !out.is_null()).then_some(Registration(out))
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        unsafe { UnregisterEventHotKey(self.0) };
    }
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

    #[test]
    fn typing_keys_need_a_modifier() {
        assert_eq!(Hotkey::from_key(0, NONE, "a"), None);
        assert_eq!(
            Hotkey::from_key(
                0,
                Mods {
                    shift: true,
                    ..NONE
                },
                "A"
            ),
            None
        );
        assert!(Hotkey::from_key(0, Mods { ctrl: true, ..NONE }, "a").is_some());
    }

    #[test]
    fn function_keys_and_the_corner_key_work_alone() {
        assert_eq!(Hotkey::from_key(111, NONE, "").unwrap().label, "F12");
        assert_eq!(Hotkey::from_key(10, NONE, "").unwrap().label, "^");
        assert_eq!(Hotkey::from_key(50, NONE, "<").unwrap().label, "<");
    }

    #[test]
    fn label_and_bits_follow_the_modifiers() {
        let all = Mods {
            shift: true,
            ctrl: true,
            alt: true,
            cmd: true,
        };
        let k = Hotkey::from_key(49, all, " ").unwrap();
        assert_eq!(k.label, "⌃⌥⇧⌘Space");
        assert_eq!(k.modifiers, 0x1b00);
        assert_eq!(
            Hotkey::from_key(17, Mods { alt: true, ..NONE }, "t")
                .unwrap()
                .label,
            "⌥T"
        );
    }

    #[test]
    fn prompt_reacts_to_every_key() {
        assert_eq!(prompt(NONE, false), "Press a shortcut…");
        assert_eq!(prompt(NONE, true), "Add ⌘, ⌃ or ⌥");
        let held = Mods {
            ctrl: true,
            alt: true,
            ..NONE
        };
        assert_eq!(prompt(held, false), "⌃⌥…");
        assert_eq!(prompt(held, true), "⌃⌥…");
    }

    #[test]
    fn registers_and_releases_a_key() {
        let key = Hotkey::from_key(
            90,
            Mods {
                shift: true,
                ctrl: true,
                alt: true,
                cmd: true,
            },
            "",
        );
        let key = key.unwrap();
        drop(Registration::new(&key).expect("free key"));
        assert!(
            Registration::new(&key).is_some(),
            "free again after dropping"
        );
    }
}
