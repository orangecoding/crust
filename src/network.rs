//! Recognizes the network this Mac is in.
//!
//! The name of a Wi-Fi would be nicer, but macOS only tells it to apps that may know where the user
//! is. The hardware address of the router needs no permission, works with a cable as well, and is
//! what macOS itself tells networks apart by.

use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSString};

use crate::limits::{member, text};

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

/// Whether the way to a server begins at the connection this Mac uses for everything else, the one
/// with the router. Through a VPN for single networks it does not. Takes a moment if the name has to
/// be looked up, so it does not belong on the main thread.
pub fn is_direct(name: &str, port: u16) -> bool {
    let Ok(all) = (name, port).to_socket_addrs() else {
        return false;
    };
    let own = own_addresses();
    // The server may have been reached at any of them, unless there is no way to it. Those that only
    // count on one cable or Wi-Fi exist at every connection and tell nothing.
    let is_local =
        |to: &SocketAddr| matches!(to, SocketAddr::V6(v6) if v6.ip().is_unicast_link_local());
    let mut from = all.filter(|to| !is_local(to)).filter_map(leaves_from);
    from.next().is_some_and(|first| own.contains(&first)) && from.all(|a| own.contains(&a))
}

/// The address of this Mac that a server would see. Nothing is sent for that.
fn leaves_from(to: SocketAddr) -> Option<IpAddr> {
    let any: IpAddr = match to.is_ipv4() {
        true => Ipv4Addr::UNSPECIFIED.into(),
        false => Ipv6Addr::UNSPECIFIED.into(),
    };
    let socket = UdpSocket::bind((any, 0)).ok()?;
    socket.connect(to).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// The addresses of the connection with the router.
fn own_addresses() -> Vec<IpAddr> {
    let global = state("Global/IPv4");
    let Some(name) = global.and_then(|g| text(&g, "PrimaryInterface")) else {
        return Vec::new();
    };
    let of = |kind| {
        let known = state(&format!("Interface/{name}/{kind}"))?;
        member(&known, "Addresses")?.downcast::<NSArray>().ok()
    };
    let all = ["IPv4", "IPv6"].into_iter().filter_map(of);
    let all = all.flat_map(|all| all.to_vec());
    let all = all.filter_map(|a| a.downcast::<NSString>().ok());
    all.filter_map(|a| a.to_string().parse().ok()).collect()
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

    #[test]
    fn knows_which_way_a_server_is() {
        assert!(!is_direct("127.0.0.1", 8123), "never leaves this Mac");
        assert!(!is_direct("::1", 8123));
        // There may be no network.
        let gate = state("Global/IPv4").and_then(|g| text(&g, "Router"));
        let (Some(gate), Some(_)) = (gate, router()) else {
            return;
        };
        assert!(is_direct(&gate, 8123), "the router itself");
    }
}
