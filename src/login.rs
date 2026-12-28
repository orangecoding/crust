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
        (true, SMAppServiceStatus::NotRegistered | SMAppServiceStatus::RequiresApproval) => {
            return false;
        }
        _ => {}
    }
    wanted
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
