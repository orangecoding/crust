//! Messages in the corner of the screen, for when nobody is looking at the terminal.

use std::cell::OnceCell;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_foundation::*;
use objc2_user_notifications::*;

use crate::activity::Call;
use crate::app::on_main;

define_class!(
    // SAFETY: NSObject has no requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "CrustNotices"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn clicked(
            &self,
            _: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            done: &DynBlock<dyn Fn()>,
        ) {
            let name = response.notification().request().identifier().to_string();
            on_main(move |app| app.show_tab(tab(&name)));
            done.call(());
        }
    }
);

thread_local! {
    static CENTER: OnceCell<Option<(Retained<UNUserNotificationCenter>, Retained<Delegate>)>> =
        const { OnceCell::new() };
}

/// Loaded on first use, because most of the time nobody needs it.
fn center() -> Option<Retained<UNUserNotificationCenter>> {
    CENTER.with(|c| {
        let made = c.get_or_init(|| {
            // Without an app around it, the system ends the process.
            let bundle = NSBundle::mainBundle();
            if bundle.bundleIdentifier().is_none()
                || !bundle.bundlePath().to_string().ends_with(".app")
            {
                return None;
            }
            let center = UNUserNotificationCenter::currentNotificationCenter();
            let delegate = Delegate::alloc(MainThreadMarker::new()?).set_ivars(());
            let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
            center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            Some((center, delegate))
        });
        made.as_ref().map(|c| c.0.clone())
    })
}

/// The number of a tab is only unique as long as the app runs.
fn name(tab: u64) -> String {
    format!("{}-{tab}", std::process::id())
}

fn tab(name: &str) -> Option<u64> {
    let (process, tab) = name.split_once('-')?;
    (process == std::process::id().to_string()).then(|| tab.parse().ok())?
}

/// Asks the user for permission, if that has not happened yet. `answer` is called on the main
/// thread.
pub fn ask(answer: impl Fn(bool) + Send + Clone + 'static) {
    let Some(center) = center() else { return };
    let block = RcBlock::new(move |granted: Bool, _: *mut NSError| {
        let answer = answer.clone();
        on_main(move |_| answer(granted.as_bool()));
    });
    center.requestAuthorizationWithOptions_completionHandler(
        UNAuthorizationOptions::Alert | UNAuthorizationOptions::Badge,
        &block,
    );
}

/// Shows a message for a tab. It replaces the one before.
pub fn show(tab: u64, call: Call, place: String) {
    ask(move |granted| {
        let Some(center) = center().filter(|_| granted) else {
            return;
        };
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&call.title));
        content.setSubtitle(&NSString::from_str(&place));
        content.setBody(&NSString::from_str(&call.text));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&name(tab)),
            &content,
            None,
        );
        center.addNotificationRequest_withCompletionHandler(&request, None);
    });
}

/// Takes the message of a tab away again.
pub fn withdraw(tab: u64) {
    if let Some(center) = center() {
        let names = NSArray::from_retained_slice(&[NSString::from_str(&name(tab))]);
        center.removeDeliveredNotificationsWithIdentifiers(&names);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_belong_to_this_run() {
        assert_eq!(tab(&name(7)), Some(7));
        assert_eq!(tab("1-7"), None);
        assert_eq!(tab("nonsense"), None);
    }
}
