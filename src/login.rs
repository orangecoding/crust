//! Starts the app when the user logs in, by the login items of macOS.

use objc2::msg_send;
use objc2::rc::Retained;
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSBundle, NSString, NSUserDefaults,
};
use objc2_service_management::{SMAppService, SMAppServiceStatus};

/// Where the app was when it was entered last.
const PLACE: &str = "loginPlace";

/// The path of the installed app. Tests and the bare program must not enter themselves.
fn place() -> Option<String> {
    let bundle = NSBundle::mainBundle();
    let id = bundle.bundleIdentifier()?.to_string();
    (id == "com.github.orangecoding.crust").then(|| bundle.bundlePath().to_string())
}

fn status() -> SMAppServiceStatus {
    // SAFETY: Plain question to the system.
    unsafe { SMAppService::mainAppService().status() }
}

/// Enters the app or takes it out, because the user wants it.
pub fn set(on: bool, prefs: &NSUserDefaults) -> Result<(), String> {
    let Some(place) = place() else {
        return Ok(());
    };
    // SAFETY: The service belongs to this app.
    let result = unsafe {
        let service = SMAppService::mainAppService();
        if on {
            service.registerAndReturnError()
        } else if status() == SMAppServiceStatus::Enabled {
            service.unregisterAndReturnError()
        } else {
            Ok(())
        }
    };
    result.map_err(|e| e.localizedDescription().to_string())?;
    let key = NSString::from_str(PLACE);
    if on {
        // SAFETY: A string is what the preferences can hold.
        unsafe { prefs.setObject_forKey(Some(&NSString::from_str(&place)), &key) };
        if status() == SMAppServiceStatus::RequiresApproval {
            return Err("It is switched off in System Settings, under Login Items.".into());
        }
    } else {
        prefs.removeObjectForKey(&key);
    }
    Ok(())
}

/// What the setting has to say. The user can also change that in the System Settings, and what
/// macOS does counts, whatever Crust has wanted.
pub fn applies(wanted: bool) -> bool {
    match place() {
        Some(_) => in_effect(wanted, status()),
        None => wanted,
    }
}

fn in_effect(wanted: bool, status: SMAppServiceStatus) -> bool {
    match status {
        SMAppServiceStatus::Enabled => true,
        SMAppServiceStatus::NotRegistered | SMAppServiceStatus::RequiresApproval => false,
        // It has never heard of the app, and the next start tries again.
        _ => wanted,
    }
}

/// Brings the system in line with the setting when the app starts. Returns what applies from now
/// on: whoever took the app out in the System Settings does not want it back.
pub fn sync(wanted: bool, prefs: &NSUserDefaults) -> bool {
    let Some(place) = place() else {
        return wanted;
    };
    let before = prefs.stringForKey(&NSString::from_str(PLACE));
    let moved = before.is_some_and(|p| p.to_string() != place);
    match (wanted, status()) {
        // An app the system has never heard of. This is the first start.
        (true, SMAppServiceStatus::NotFound) => {
            let _ = set(true, prefs);
        }
        (true, SMAppServiceStatus::Enabled) if moved => {
            let _ = set(true, prefs);
        }
        _ => {}
    }
    applies(wanted)
}

/// Whether the system started the app by itself, and nobody is waiting for its window.
pub fn is_reason_for_start() -> bool {
    let four = |s: &[u8; 4]| u32::from_be_bytes(*s);
    let Some(event) = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent() else {
        return false;
    };
    // SAFETY: The signatures are those of the system's headers.
    let reason: Option<Retained<NSAppleEventDescriptor>> =
        unsafe { msg_send![&event, paramDescriptorForKeyword: four(b"prdt")] };
    let login = four(b"lgit");
    reason.is_some_and(|r| r.enumCodeValue() == login || r.typeCodeValue() == login)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_says_what_macos_does() {
        for wanted in [true, false] {
            let says = |status| in_effect(wanted, status);
            assert!(says(SMAppServiceStatus::Enabled), "allowed again");
            assert!(!says(SMAppServiceStatus::RequiresApproval));
            assert!(!says(SMAppServiceStatus::NotRegistered));
            assert_eq!(says(SMAppServiceStatus::NotFound), wanted);
        }
        // Tests do not get into the login items.
        assert!(applies(true) && !applies(false));
    }
}
