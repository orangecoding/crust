//! Recognizes the network this Mac is in.
//!
//! The name of a Wi-Fi would be nicer, but macOS only tells it to apps that may know where the user
//! is. The hardware address of the router needs no permission, works with a cable as well, and is
//! what macOS itself tells networks apart by.

use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::NSString;

use crate::limits::text;

#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    fn SCDynamicStoreCopyValue(store: *const c_void, key: &NSString) -> *mut AnyObject;
}

/// What macOS knows about its network connections right now.
fn state(key: &str) -> Option<Retained<AnyObject>> {
    let key = NSString::from_str(&format!("State:/Network/{key}"));
    // SAFETY: Without a store it takes one of its own for this question. A string may be passed as
    // the one of Core Foundation, and the caller owns the answer.
    unsafe { Retained::from_raw(SCDynamicStoreCopyValue(std::ptr::null(), &key)) }
}

/// The hardware address of the router. `None` without a network, or if a VPN takes everything.
pub fn router() -> Option<String> {
    let service = text(&*state("Global/IPv4")?, "PrimaryService")?;
    let connection = state(&format!("Service/{service}/IPv4"))?;
    text(&connection, "ARPResolvedHardwareAddress")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_router() {
        // There may be no network. The program `arp` cannot confirm the answer, because macOS hides
        // that table from programs that may not look around in the network.
        let Some(found) = router() else { return };
        let numbers = found.split(':').map(|n| u8::from_str_radix(n, 16));
        assert_eq!(numbers.filter(Result::is_ok).count(), 6, "{found}");
        assert_eq!(router(), Some(found), "the same every time");
        assert!(state("Global/Nothing").is_none());
    }
}
