//! Keeps other programs from reading along on the keyboard, for as long as somebody types a
//! password. macOS offers that to every app, and Terminal has a menu item for it.

use std::cell::Cell;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn EnableSecureEventInput() -> i32;
    fn DisableSecureEventInput() -> i32;
}

/// It applies to all programs, so it must never stay on longer than necessary. macOS counts the
/// calls, and ends it by itself if the program is gone.
#[derive(Default)]
pub struct SecureInput(Cell<bool>);

impl SecureInput {
    pub fn is_on(&self) -> bool {
        self.0.get()
    }

    pub fn set(&self, on: bool) {
        if on == self.is_on() {
            return;
        }
        // SAFETY: Both can be called at any time, and every call of the first has one of the second.
        let status = unsafe {
            match on {
                true => EnableSecureEventInput(),
                false => DisableSecureEventInput(),
            }
        };
        self.0.set(on && status == 0);
    }
}
