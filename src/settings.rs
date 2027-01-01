//! The settings window. Every change takes effect immediately.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::app::app;
use crate::askpage::Colors;
use crate::config::{Animation, BLUR, DURATION, FONT_SIZES, NOBODY, OPACITY, Settings};
use crate::home::{self, Address, Home};
use crate::homehelp;
use crate::hotkey::{self, Hotkey};
use crate::input::Mods;
use crate::limits::{self, Answer, Assistant, Light};
use crate::network;
use crate::profile;
use crate::session;
use crate::theme::{Rgb, Theme};
use crate::ui::{self, mods, rect};
use crate::view::set_pasteboard;

/// Every tab has the same size, so that nothing jumps.
const SIZE: NSSize = NSSize::new(520.0, 250.0);
/// Right edge of the labels, and left edge of what they are for.
const LABEL: f64 = 140.0;
const FIELD: f64 = 152.0;
/// Stands in the field for the token when there is one. The token itself never comes here.
const SAVED: &str = "················";

/// The tabs of the window, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    General,
    Window,
    Appearance,
    Ai,
    Home,
}

impl Page {
    const ALL: [Page; 5] = [
        Page::General,
        Page::Window,
        Page::Appearance,
        Page::Ai,
        Page::Home,
    ];

    fn name(self) -> &'static str {
        match self {
            Page::General => "General",
            Page::Window => "Window",
            Page::Appearance => "Appearance",
            Page::Ai => "AI",
            Page::Home => "Home Assistant",
        }
    }

    fn names() -> Retained<NSArray<NSString>> {
        NSArray::from_retained_slice(&Page::ALL.map(|p| NSString::from_str(p.name())))
    }

    fn icon(self) -> Option<Retained<NSImage>> {
        let symbol = match self {
            Page::General => ns_string!("gearshape"),
            Page::Window => ns_string!("macwindow"),
            Page::Appearance => ns_string!("textformat"),
            Page::Ai => return Some(chevrons()),
            Page::Home => ns_string!("house"),
        };
        NSImage::imageWithSystemSymbolName_accessibilityDescription(symbol, None)
    }
}

/// The sign of the line that asks. The colors of the system can be seen on any background.
fn chevrons() -> Retained<NSImage> {
    let draw = RcBlock::new(|area: NSRect| -> Bool {
        let colors = [
            NSColor::systemRedColor(),
            NSColor::systemYellowColor(),
            NSColor::systemGreenColor(),
        ];
        ui::draw_chevrons(area, colors.each_ref().map(|c| &**c));
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(24.0, 18.0), false, &draw)
}

pub struct Controls {
    window: Retained<NSWindow>,
    pages: [Retained<NSView>; Page::ALL.len()],
    opacity: Retained<NSSlider>,
    opacity_text: Retained<NSTextField>,
    blur: Retained<NSSlider>,
    blur_text: Retained<NSTextField>,
    animation: Retained<NSPopUpButton>,
    duration: Retained<NSSlider>,
    duration_text: Retained<NSTextField>,
    font: Retained<NSPopUpButton>,
    size: Retained<NSPopUpButton>,
    theme_text: Retained<NSTextField>,
    status_bar: Retained<NSButton>,
    kube: Retained<NSButton>,
    assistant: Retained<NSPopUpButton>,
    sign_in: Retained<NSButton>,
    /// How the connection to the assistant is.
    state: Retained<NSTextField>,
    /// The place of the program. There is none without an assistant.
    program: [Retained<NSView>; 4],
    assistant_path: Retained<NSTextField>,
    /// Explains the path. Kept because nobody else does while it is open.
    help: RefCell<Option<Retained<NSPopover>>>,
    ask: Retained<NSButton>,
    limits: Retained<NSButton>,
    black_out: Retained<NSButton>,
    preview: Retained<NSButton>,
    home_server: Retained<NSTextField>,
    home_outside: Retained<NSTextField>,
    /// How the two addresses are, next to them.
    home_marks: [Retained<NSTextField>; 2],
    /// Says that this is the network at home. Only there if Crust does not know it.
    home_here: Retained<NSButton>,
    home_token: Retained<NSSecureTextField>,
    /// Leads to the page on which Home Assistant makes a token.
    home_create: Retained<NSButton>,
    home_question: Retained<NSButton>,
    home_state: Retained<NSTextField>,
    login: Retained<NSButton>,
    restore_tabs: Retained<NSButton>,
    notify: Retained<NSButton>,
    confirm_close: Retained<NSButton>,
    color_code: Retained<NSButton>,
    check_updates: Retained<NSButton>,
    dock_icon: Retained<NSButton>,
    recorder: Retained<Recorder>,
}

define_class!(
    // SAFETY: NSObject has no requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = std::cell::OnceCell<Controls>]
    #[name = "CrustSettings"]
    pub struct SettingsWindow;

    unsafe impl NSObjectProtocol for SettingsWindow {}

    unsafe impl NSWindowDelegate for SettingsWindow {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _: &NSNotification) {
            // Whoever types a path and closes the window wants to keep it.
            self.controls().window.makeFirstResponder(None);
            app().window_closes();
        }

        /// Whoever has just signed in or installed something wants to see that here.
        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, _: &NSNotification) {
            app().check_assistant();
            app().check_login();
            // The same goes for those who have just made a token, or let Crust into the network.
            let is_seen = !self.controls().pages[Page::Home as usize].isHidden();
            if is_seen && app().home_state().is_worth_another_try() {
                app().check_home();
            }
        }

        // Otherwise the field would keep waiting, and the current hotkey would stay switched off.
        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _: &NSNotification) {
            self.controls().recorder.set_recording(false);
            self.keep_assistant_path();
            self.keep_home_servers();
            self.keep_home_token();
        }
    }

    unsafe impl NSControlTextEditingDelegate for SettingsWindow {
        #[unsafe(method(controlTextDidChange:))]
        fn did_change(&self, _: &NSNotification) {
            self.allow_create();
            // Whoever has just pasted it does not expect to have to press Return as well.
            let text = self.controls().home_token.stringValue().to_string();
            if typed_token(&text).is_some_and(|token| is_whole(&token)) {
                self.keep_home_token();
            }
        }
    }

    unsafe impl NSTextFieldDelegate for SettingsWindow {}

    unsafe impl NSPopoverDelegate for SettingsWindow {
        /// The pictures in it need a few megabytes.
        #[unsafe(method(popoverDidClose:))]
        fn popover_did_close(&self, _: &NSNotification) {
            let mut help = self.controls().help.borrow_mut();
            if let Some(closed) = help.take_if(|h| !h.isShown()) {
                // It is still busy closing.
                let _ = Retained::autorelease_ptr(closed);
            }
        }
    }

    unsafe impl NSToolbarDelegate for SettingsWindow {
        #[unsafe(method_id(toolbar:itemForItemIdentifier:willBeInsertedIntoToolbar:))]
        fn toolbar_item(
            &self,
            _: &NSToolbar,
            name: &NSToolbarItemIdentifier,
            _: bool,
        ) -> Option<Retained<NSToolbarItem>> {
            self.item(name)
        }

        #[unsafe(method_id(toolbarDefaultItemIdentifiers:))]
        fn default_items(&self, _: &NSToolbar) -> Retained<NSArray<NSToolbarItemIdentifier>> {
            Page::names()
        }

        #[unsafe(method_id(toolbarAllowedItemIdentifiers:))]
        fn allowed_items(&self, _: &NSToolbar) -> Retained<NSArray<NSToolbarItemIdentifier>> {
            Page::names()
        }

        #[unsafe(method_id(toolbarSelectableItemIdentifiers:))]
        fn selectable_items(&self, _: &NSToolbar) -> Retained<NSArray<NSToolbarItemIdentifier>> {
            Page::names()
        }
    }

    impl SettingsWindow {
        #[unsafe(method(showPage:))]
        fn show_page(&self, sender: &NSToolbarItem) {
            if let Some(page) = Page::ALL.get(sender.tag() as usize) {
                self.select(*page);
            }
        }

        #[unsafe(method(opacityChanged:))]
        fn opacity_changed(&self, sender: &NSSlider) {
            app().change(|s| s.opacity = sender.doubleValue());
        }

        #[unsafe(method(blurChanged:))]
        fn blur_changed(&self, sender: &NSSlider) {
            app().change(|s| s.blur = sender.doubleValue().round());
        }

        #[unsafe(method(animationChanged:))]
        fn animation_changed(&self, sender: &NSPopUpButton) {
            let selected = usize::try_from(sender.indexOfSelectedItem()).ok();
            if let Some(a) = selected.and_then(|i| Animation::ALL.get(i)) {
                app().change(|s| s.animation = *a);
            }
        }

        /// Belongs to the selected animation, the others keep theirs.
        #[unsafe(method(durationChanged:))]
        fn duration_changed(&self, sender: &NSSlider) {
            let seconds = (sender.doubleValue() * 20.0).round() / 20.0;
            app().change(|s| s.durations[s.animation as usize] = seconds);
        }

        #[unsafe(method(fontChanged:))]
        fn font_changed(&self, sender: &NSPopUpButton) {
            if let Some(name) = sender.titleOfSelectedItem() {
                app().change(|s| s.font = name.to_string());
            }
        }

        #[unsafe(method(sizeChanged:))]
        fn size_changed(&self, sender: &NSPopUpButton) {
            let size = sender.selectedTag() as f64;
            app().change(|s| s.font_size = size.clamp(*FONT_SIZES.start(), *FONT_SIZES.end()));
        }

        #[unsafe(method(statusBarChanged:))]
        fn status_bar_changed(&self, sender: &NSButton) {
            app().change(|s| s.status_bar = sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(loginChanged:))]
        fn login_changed(&self, sender: &NSButton) {
            app().set_start_at_login(sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(kubeChanged:))]
        fn kube_changed(&self, sender: &NSButton) {
            app().change(|s| s.kube = sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(limitsChanged:))]
        fn limits_changed(&self, sender: &NSButton) {
            app().change(|s| s.limits = sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(askChanged:))]
        fn ask_changed(&self, sender: &NSButton) {
            app().change(|s| s.ask = sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(blackOutChanged:))]
        fn black_out_changed(&self, sender: &NSButton) {
            app().change(|s| s.black_out = sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(previewChanged:))]
        fn preview_changed(&self, sender: &NSButton) {
            app().change(|s| s.preview = sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(signIn:))]
        fn sign_in(&self, _sender: Option<&AnyObject>) {
            // With the path that is still being typed.
            self.controls().window.makeFirstResponder(None);
            app().sign_in();
        }

        #[unsafe(method(assistantChanged:))]
        fn assistant_changed(&self, sender: &NSPopUpButton) {
            // Saving a path also brings the menu back to what is saved.
            let name = sender.titleOfSelectedItem().unwrap_or_default();
            // One that is still being typed belongs to the one before.
            self.controls().window.makeFirstResponder(None);
            app().set_assistant(Assistant::from_name(&name.to_string()));
        }

        #[unsafe(method(checkUpdatesChanged:))]
        fn check_updates_changed(&self, sender: &NSButton) {
            app().set_check_updates(sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(assistantPathChanged:))]
        fn assistant_path_changed(&self, _sender: &NSTextField) {
            self.keep_assistant_path();
        }

        #[unsafe(method(chooseAssistant:))]
        fn choose_assistant(&self, _sender: Option<&AnyObject>) {
            self.controls().window.makeFirstResponder(None);
            let panel = NSOpenPanel::openPanel(self.mtm());
            let name = app().settings().assistant.unwrap_or_default().name();
            let message = format!("Choose {name} or a script that calls it");
            panel.setMessage(Some(&NSString::from_str(&message)));
            // It usually is a link in a hidden folder, and leads somewhere else after an update.
            panel.setShowsHiddenFiles(true);
            panel.setResolvesAliases(false);
            if panel.runModal() != NSModalResponseOK {
                return;
            }
            if let Some(path) = panel.URLs().firstObject().and_then(|u| u.path()) {
                app().set_assistant_path(&path.stringByAbbreviatingWithTildeInPath().to_string());
            }
        }

        #[unsafe(method(explainAssistantPath:))]
        fn explain_assistant_path(&self, sender: &NSButton) {
            self.show_help(self.build_help(), sender);
        }

        #[unsafe(method(copyScript:))]
        fn copy_script(&self, sender: &NSButton) {
            set_pasteboard(&limits::ssh_script(
                app().settings().assistant.unwrap_or_default(),
            ));
            sender.setTitle(ns_string!("Copied"));
        }

        #[unsafe(method(homeServerChanged:))]
        fn home_server_changed(&self, _sender: &NSTextField) {
            self.keep_home_servers();
        }

        #[unsafe(method(homeOutsideChanged:))]
        fn home_outside_changed(&self, _sender: &NSTextField) {
            self.keep_home_servers();
        }

        #[unsafe(method(homeIsHere:))]
        fn home_is_here(&self, _sender: Option<&AnyObject>) {
            self.controls().window.makeFirstResponder(None);
            app().claim_home();
        }

        #[unsafe(method(homeTokenChanged:))]
        fn home_token_changed(&self, _sender: &NSTextField) {
            self.keep_home_token();
        }

        #[unsafe(method(createToken:))]
        fn create_token(&self, _sender: Option<&AnyObject>) {
            self.controls().window.makeFirstResponder(None);
            self.open_home(Address::tokens);
        }

        #[unsafe(method(explainHome:))]
        fn explain_home(&self, sender: &NSButton) {
            self.controls().window.makeFirstResponder(None);
            let has_address = self.typed_address().is_some();
            let looks = [unsafe { NSAppearanceNameAqua }, unsafe {
                NSAppearanceNameDarkAqua
            }];
            let look = sender
                .effectiveAppearance()
                .bestMatchFromAppearancesWithNames(&NSArray::from_slice(&looks));
            let is_dark = look.is_some_and(|l| &*l == looks[1]);
            let help = homehelp::popover(self, has_address, is_dark, self.mtm());
            // Also for a click on the text next to it.
            self.show_help(help, &self.controls().home_question);
        }

        #[unsafe(method(openAssistants:))]
        fn open_assistants(&self, _sender: Option<&AnyObject>) {
            self.open_home(Address::assistants);
        }

        #[unsafe(method(openExposed:))]
        fn open_exposed(&self, _sender: Option<&AnyObject>) {
            self.open_home(Address::exposed);
        }

        #[unsafe(method(notifyChanged:))]
        fn notify_changed(&self, sender: &NSButton) {
            app().set_notify(sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(restoreTabsChanged:))]
        fn restore_tabs_changed(&self, sender: &NSButton) {
            app().set_restore_tabs(sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(confirmCloseChanged:))]
        fn confirm_close_changed(&self, sender: &NSButton) {
            let on = sender.state() == NSControlStateValueOn;
            app().change(|s| s.confirm_close = on);
        }

        #[unsafe(method(colorCodeChanged:))]
        fn color_code_changed(&self, sender: &NSButton) {
            let on = sender.state() == NSControlStateValueOn;
            app().change(|s| s.color_code = on);
        }

        #[unsafe(method(dockIconChanged:))]
        fn dock_icon_changed(&self, sender: &NSButton) {
            app().set_dock_icon(sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(importTheme:))]
        fn import_theme(&self, _sender: Option<&AnyObject>) {
            let panel = NSOpenPanel::openPanel(self.mtm());
            panel.setMessage(Some(ns_string!("Choose an .itermcolors or .terminal file")));
            if panel.runModal() != NSModalResponseOK {
                return;
            }
            let path = panel.URLs().firstObject().and_then(|u| u.path());
            match path.and_then(|p| profile::from_file(&p.to_string())) {
                Some(profile) => app().change(|s| s.adopt(profile)),
                None => ui::inform(
                    self.mtm(),
                    "This file contains no terminal colors.",
                    "Export the colors in iTerm2 (.itermcolors) or a profile in Terminal (.terminal) and choose that file.",
                ),
            }
        }

        #[unsafe(method(resetTheme:))]
        fn reset_theme(&self, _sender: Option<&AnyObject>) {
            app().change(|s| {
                s.theme = Theme::GLAS;
                s.theme_name = "Glas".into();
            });
        }

        #[unsafe(method(clearHotkey:))]
        fn clear_hotkey(&self, _sender: Option<&AnyObject>) {
            app().set_hotkey(None);
        }
    }
);

impl SettingsWindow {
    pub fn new(mtm: MainThreadMarker) -> Retained<SettingsWindow> {
        let this = Self::alloc(mtm).set_ivars(std::cell::OnceCell::new());
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        let controls = this.build();
        controls
            .window
            .setDelegate(Some(ProtocolObject::from_ref(&*this)));
        let _ = this.ivars().set(controls);
        this.select(Page::General);
        this
    }

    /// For the row of tabs.
    fn item(&self, name: &NSString) -> Option<Retained<NSToolbarItem>> {
        let page = Page::ALL
            .into_iter()
            .find(|p| p.name() == name.to_string())?;
        let item = NSToolbarItem::initWithItemIdentifier(NSToolbarItem::alloc(self.mtm()), name);
        item.setLabel(name);
        item.setImage(page.icon().as_deref());
        item.setTag(page as isize);
        let target: &AnyObject = self;
        unsafe {
            item.setTarget(Some(target));
            item.setAction(Some(sel!(showPage:)));
        }
        Some(item)
    }

    /// Brings a tab to the front.
    pub fn select(&self, page: Page) {
        let c = self.controls();
        // Whoever types a path and goes on wants to keep it.
        c.window.makeFirstResponder(None);
        for (i, view) in c.pages.iter().enumerate() {
            view.setHidden(i != page as usize);
        }
        let name = NSString::from_str(page.name());
        c.window.setTitle(&name);
        if let Some(bar) = c.window.toolbar() {
            bar.setSelectedItemIdentifier(Some(&name));
        }
        if page == Page::Home {
            app().check_home();
        }
    }

    pub fn show(&self) {
        let window = &self.controls().window;
        if !window.isVisible() {
            window.center();
            // Otherwise the cursor would blink in the only text field.
            window.makeFirstResponder(None);
        }
        window.makeKeyAndOrderFront(None);
    }

    fn controls(&self) -> &Controls {
        self.ivars().get().expect("set in new")
    }

    fn keep_assistant_path(&self) {
        let path = self.controls().assistant_path.stringValue().to_string();
        app().set_assistant_path(path.trim());
    }

    fn show_help(&self, help: Retained<NSPopover>, button: &NSButton) {
        help.setDelegate(Some(ProtocolObject::from_ref(self)));
        let edge = NSRectEdge::MaxX;
        help.showRelativeToRect_ofView_preferredEdge(button.bounds(), button, edge);
        self.controls().help.replace(Some(help));
    }

    /// Opens a page of Home Assistant in the browser.
    fn open_home(&self, page: fn(&Address) -> String) {
        if let Some(address) = self.typed_address()
            && let Some(url) = NSURL::URLWithString(&NSString::from_str(&page(&address)))
        {
            NSWorkspace::sharedWorkspace().openURL(&url);
        }
    }

    /// The one that is good in this network.
    fn typed_address(&self) -> Option<Address> {
        let c = self.controls();
        let [inside, outside] = [&c.home_server, &c.home_outside].map(|f| f.stringValue());
        let home = Home {
            inside: Address::parse(&inside.to_string()),
            outside: Address::parse_outside(&outside.to_string()),
        };
        let ways = home.ways(app().is_at_home());
        ways.into_iter().next().map(|(_, address)| address)
    }

    fn allow_create(&self) {
        let is_possible = self.typed_address().is_some();
        self.controls().home_create.setEnabled(is_possible);
    }

    fn keep_home_servers(&self) {
        let c = self.controls();
        let [inside, outside] = [&c.home_server, &c.home_outside].map(|f| f.stringValue());
        app().set_home_servers(&inside.to_string(), &outside.to_string());
    }

    fn keep_home_token(&self) {
        let field = &self.controls().home_token;
        let had_token = app().settings().home_token;
        let Some(token) = typed_token(&field.stringValue().to_string()) else {
            return;
        };
        if had_token || !token.is_empty() {
            app().set_home_token(&token);
        }
        if !app().is_keeping_home_token() {
            field.setStringValue(&token_shown(&app().settings()));
        }
    }

    /// The token has got into the keychain or out of it, or has not. Something else that was typed
    /// in the meantime stays.
    pub fn home_token_kept(&self, token: &str) {
        let field = &self.controls().home_token;
        if typed_token(&field.stringValue().to_string()).as_deref() == Some(token) {
            field.setStringValue(&token_shown(&app().settings()));
        }
    }

    /// Brings all controls in line with the settings. `answer` is what the assistant said last.
    pub fn refresh(&self, s: &Settings, answer: Answer) {
        let c = self.controls();
        let set =
            |field: &NSTextField, text: String| field.setStringValue(&NSString::from_str(&text));
        c.opacity.setDoubleValue(s.opacity);
        set(&c.opacity_text, format!("{:.0}%", s.opacity * 100.0));
        c.blur.setDoubleValue(s.blur);
        set(&c.blur_text, format!("{:.0}", s.blur));
        c.animation
            .selectItemWithTitle(&NSString::from_str(s.animation.name()));
        let (seconds, animated) = (
            s.durations[s.animation as usize],
            s.animation != Animation::None,
        );
        c.duration.setEnabled(animated);
        c.duration.setDoubleValue(seconds);
        let text = if animated {
            format!("{seconds:.2} s")
        } else {
            String::new()
        };
        set(&c.duration_text, text);
        let points = s.font_size.round() as isize;
        if !c.size.selectItemWithTag(points) {
            // From another terminal, or with Command-Plus.
            let above = |i: &isize| {
                c.size
                    .itemAtIndex(*i)
                    .is_some_and(|item| item.tag() > points)
            };
            let place = (0..c.size.numberOfItems()).find(above);
            add_size(&c.size, points, place.unwrap_or(c.size.numberOfItems()));
            c.size.selectItemWithTag(points);
        }
        set(&c.theme_text, s.theme_name.clone());
        for (checkbox, on) in [
            (&c.status_bar, s.status_bar),
            (&c.kube, s.kube),
            (&c.limits, s.limits),
            (&c.ask, s.ask),
            (&c.black_out, s.black_out),
            (&c.preview, s.preview),
            (&c.login, s.start_at_login),
            (&c.restore_tabs, s.restore_tabs),
            (&c.notify, s.notify),
            (&c.confirm_close, s.confirm_close),
            (&c.color_code, s.color_code),
            (&c.check_updates, s.check_updates),
            (&c.dock_icon, s.dock_icon),
        ] {
            checkbox.setState(if on {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
        c.kube.setEnabled(s.status_bar);
        self.show_assistant(s, answer);
        self.show_home(s);
        c.recorder
            .show_key(s.hotkey.as_ref().map(|k| k.label.clone()));

        // The setting may hold a style name such as "Menlo-Regular", the menu lists families.
        let name = NSString::from_str(&s.font);
        let family = NSFont::fontWithName_size(&name, 12.0).and_then(|f| f.familyName());
        c.font.selectItemWithTitle(&family.unwrap_or(name));
    }

    /// The tab with the one assistant everything goes to.
    fn show_assistant(&self, s: &Settings, answer: Answer) {
        let c = self.controls();
        let name = s.assistant.map_or(NOBODY, Assistant::name);
        c.assistant.selectItemWithTitle(&NSString::from_str(name));
        let (light, text) = match s.assistant {
            Some(assistant) => answer.explain(assistant),
            None => (
                Light::Off,
                "No AI. ⌘K clears the buffer, as it always did.".into(),
            ),
        };
        c.state.setAttributedStringValue(&with_light(light, &text));
        c.sign_in.setHidden(answer != Answer::NoPlan);
        for view in &c.program {
            view.setHidden(s.assistant.is_none());
        }
        let usable = s.assistant.is_some() && light != Light::Bad;
        for checkbox in [&c.ask, &c.black_out, &c.preview] {
            checkbox.setEnabled(usable);
        }
        c.limits.setEnabled(usable && s.status_bar);
        c.black_out.setEnabled(usable && s.ask);
        c.preview.setEnabled(usable && s.ask);
        let Some(assistant) = s.assistant else { return };
        let home = std::env::var("HOME").unwrap_or_default();
        let found = limits::find(assistant, "", &PathBuf::from(&home));
        let found = found.map(|p| session::shorten(&p.to_string_lossy(), &home));
        let found = NSString::from_str(found.as_deref().unwrap_or("Not found"));
        c.assistant_path.setPlaceholderString(Some(&found));
        // Not while somebody is typing there.
        if c.assistant_path.currentEditor().is_none() {
            let path = NSString::from_str(s.assistant_path());
            c.assistant_path.setStringValue(&path);
        }
    }

    /// The tab with Home Assistant.
    fn show_home(&self, s: &Settings) {
        let c = self.controls();
        let state = app().home_state();
        // Not while somebody is typing there, and what is no address stays to be corrected.
        let is_wrong = app().home_marks().contains(&home::Mark::NoAddress);
        let fields = [
            (&c.home_server, &s.home_server),
            (&c.home_outside, &s.home_outside),
        ];
        for (field, saved) in fields {
            if field.currentEditor().is_none() && !is_wrong {
                field.setStringValue(&NSString::from_str(saved));
            }
        }
        for (field, mark) in c.home_marks.iter().zip(app().home_marks()) {
            let explained = mark.explain();
            field.setHidden(explained.is_none());
            if let Some((light, text)) = explained {
                field.setAttributedStringValue(&with_light(light, ""));
                let text = NSString::from_str(&text);
                field.setToolTip(Some(&text));
                field.setAccessibilityLabel(Some(&text));
            }
        }
        // Only useful where Crust can recognize the network the next time.
        let is_elsewhere = state == home::State::Good(home::Way::Elsewhere);
        let asks = is_elsewhere && network::router().is_some();
        c.home_here.setHidden(!asks);
        if c.home_token.currentEditor().is_none() && !app().is_keeping_home_token() {
            c.home_token.setStringValue(&token_shown(s));
        }
        self.allow_create();
        let (light, text) = state.explain();
        let text = with_light(light, &text);
        // This one can be longer than a line. The others begin below the first word.
        let style = NSMutableParagraphStyle::new();
        style.setHeadIndent(17.0);
        let all = NSRange::new(0, text.length());
        // SAFETY: The attribute gets a value of the type it is documented with.
        unsafe { text.addAttribute_value_range(NSParagraphStyleAttributeName, &style, all) };
        c.home_state.setAttributedStringValue(&text);
    }

    fn build_help(&self) -> Retained<NSPopover> {
        const WIDTH: f64 = 400.0;
        const MARGIN: f64 = 16.0;
        let mtm = self.mtm();
        let root = NSView::new(mtm);
        // From the bottom to the top.
        let mut y = MARGIN;
        let add = |view: &NSView, height: f64, y: &mut f64| {
            view.setFrame(rect(MARGIN, *y, WIDTH - 2.0 * MARGIN, height));
            root.addSubview(view);
            *y += height + 10.0;
        };
        let text = |text: &str, font: &NSFont, y: &mut f64| {
            let l = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
            l.setFont(Some(font));
            let room = NSSize::new(WIDTH - 2.0 * MARGIN, 1000.0);
            let height = l.cell().map_or(0.0, |c| {
                c.cellSizeForBounds(NSRect::new(NSPoint::ZERO, room)).height
            });
            add(&l, height.ceil(), y);
        };
        let target: &AnyObject = self;
        let copy = unsafe {
            NSButton::buttonWithTitle_target_action(
                ns_string!("Copy Script"),
                Some(target),
                Some(sel!(copyScript:)),
                mtm,
            )
        };
        let small = NSFont::systemFontOfSize(12.0);
        let fixed = NSFont::monospacedSystemFontOfSize_weight(11.0, unsafe { NSFontWeightRegular });
        let assistant = app().settings().assistant.unwrap_or_default();
        let program = assistant.program();
        let named = |text: &str| {
            text.replace("NAME", assistant.name())
                .replace("PROGRAM", program)
        };
        text(limits::ssh_login(assistant), &fixed, &mut y);
        let keychain = match assistant {
            Assistant::Claude => HELP_KEYCHAIN,
            Assistant::Codex => HELP_LOGIN,
        };
        text(keychain, &small, &mut y);
        text(&named(HELP_BELOW), &small, &mut y);
        add(&copy, 28.0, &mut y);
        copy.setFrameSize(NSSize::new(110.0, 28.0));
        let script = limits::ssh_script(assistant);
        text(script.trim_end(), &fixed, &mut y);
        text(&named(HELP), &small, &mut y);

        let size = NSSize::new(WIDTH, y - 10.0 + MARGIN);
        root.setFrameSize(size);
        let controller = NSViewController::new(mtm);
        controller.setView(&root);
        let help = NSPopover::new(mtm);
        help.setContentViewController(Some(&controller));
        help.setContentSize(size);
        help.setBehavior(NSPopoverBehavior::Transient);
        help
    }

    fn build(&self) -> Controls {
        let mtm = self.mtm();
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::ZERO, SIZE),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                true,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setCollectionBehavior(NSWindowCollectionBehavior::MoveToActiveSpace);
        let bar = NSToolbar::initWithIdentifier(NSToolbar::alloc(mtm), ns_string!("settings"));
        bar.setDelegate(Some(ProtocolObject::from_ref(self)));
        bar.setDisplayMode(NSToolbarDisplayMode::IconAndLabel);
        bar.setAllowsUserCustomization(false);
        window.setToolbarStyle(NSWindowToolbarStyle::Preference);
        window.setToolbar(Some(&bar));
        window.setContentSize(SIZE);
        let root = window
            .contentView()
            .expect("new windows have a content view");
        let pages = Page::ALL.map(|_| {
            let page = NSView::new(mtm);
            page.setFrame(NSRect::new(NSPoint::ZERO, SIZE));
            root.addSubview(&page);
            page
        });
        let target: &AnyObject = self;
        let on = |page: Page| Sheet {
            view: &pages[page as usize],
            target,
            mtm,
        };

        let p = on(Page::General);
        p.label("Crust", 20.0);
        let login = p.checkbox("Start at login", sel!(loginChanged:), 20.0);
        let title = "Look for new versions";
        let check_updates = p.checkbox(title, sel!(checkUpdatesChanged:), 44.0);
        let dock_icon = p.checkbox("Show icon in the Dock", sel!(dockIconChanged:), 68.0);
        let hint = p.hint(
            "Without it, there is an icon in the menu bar instead.",
            92.0,
        );
        hint.setFrameOrigin(NSPoint::new(FIELD + 20.0, hint.frame().origin.y));
        p.label("Tabs", 128.0);
        let title = "Reopen them after a restart";
        let restore_tabs = p.checkbox(title, sel!(restoreTabsChanged:), 128.0);
        let title = "Ask before closing a busy one";
        let confirm_close = p.checkbox(title, sel!(confirmCloseChanged:), 152.0);
        let title = "Notify me when one needs attention";
        let notify = p.checkbox(title, sel!(notifyChanged:), 176.0);

        let p = on(Page::Window);
        p.label("Hotkey", 22.0);
        let recorder = Recorder::new(mtm, false);
        p.add(&recorder, FIELD, 20.0, 170.0, 28.0);
        p.button("Remove", sel!(clearHotkey:), FIELD + 176.0, 20.0, 90.0);
        p.hint("Shows and hides the window from anywhere.", 50.0);
        p.label("Animation", 84.0);
        let animation = p.menu(sel!(animationChanged:), FIELD, 82.0, 184.0);
        for a in Animation::ALL {
            animation.addItemWithTitle(&NSString::from_str(a.name()));
        }
        p.label("Duration", 114.0);
        let (duration, duration_text) = p.slider(&DURATION, sel!(durationChanged:), 114.0);
        p.label("Status bar", 158.0);
        let title = "Show it below the terminal";
        let status_bar = p.checkbox(title, sel!(statusBarChanged:), 158.0);
        let title = "With the Kubernetes context and namespace";
        let kube = p.checkbox(title, sel!(kubeChanged:), 182.0);

        let p = on(Page::Appearance);
        p.label("Font", 22.0);
        let font = p.menu(sel!(fontChanged:), FIELD, 20.0, 184.0);
        for name in fixed_width_fonts(mtm) {
            font.addItemWithTitle(&name);
        }
        let size = p.menu(sel!(sizeChanged:), FIELD + 188.0, 20.0, 84.0);
        for (i, points) in [8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 24, 28, 32, 40, 48]
            .into_iter()
            .enumerate()
        {
            add_size(&size, points, i as isize);
        }
        p.label("Colors", 56.0);
        let theme_text = p.text(FIELD, 56.0, 120.0);
        p.button("Import…", sel!(importTheme:), FIELD + 124.0, 54.0, 96.0);
        p.button("Use Glas", sel!(resetTheme:), FIELD + 222.0, 54.0, 96.0);
        let title = "Color code in vi and nano";
        let color_code = p.checkbox(title, sel!(colorCodeChanged:), 86.0);
        p.label("Opacity", 128.0);
        let (opacity, opacity_text) = p.slider(&OPACITY, sel!(opacityChanged:), 128.0);
        p.label("Blur", 156.0);
        let (blur, blur_text) = p.slider(&BLUR, sel!(blurChanged:), 156.0);

        let p = on(Page::Ai);
        p.label("Agent", 22.0);
        let assistant = p.menu(sel!(assistantChanged:), FIELD, 20.0, 184.0);
        for name in Assistant::ALL
            .map(Assistant::name)
            .into_iter()
            .chain([NOBODY])
        {
            assistant.addItemWithTitle(&NSString::from_str(name));
        }
        let sign_in = p.button("Sign In…", sel!(signIn:), FIELD + 188.0, 20.0, 96.0);
        let state = p.text(FIELD, 50.0, SIZE.width - FIELD - 12.0);
        let program = p.label("Program", 78.0);
        let assistant_path = NSTextField::textFieldWithString(ns_string!(""), mtm);
        p.add(&assistant_path, FIELD, 77.0, 196.0, 22.0);
        unsafe {
            assistant_path.setTarget(Some(target));
            assistant_path.setAction(Some(sel!(assistantPathChanged:)));
        }
        if let Some(cell) = assistant_path.cell() {
            cell.setSendsActionOnEndEditing(true);
            cell.setScrollable(true);
        }
        let choose = p.button("Choose…", sel!(chooseAssistant:), FIELD + 200.0, 74.0, 92.0);
        let question = p.button("", sel!(explainAssistantPath:), FIELD + 294.0, 74.0, 28.0);
        question.setBezelStyle(NSBezelStyle::HelpButton);
        p.label("Use it to", 118.0);
        let ask = p.checkbox("Answer questions with ⌘K", sel!(askChanged:), 118.0);
        let title = "Show its limits in the status bar";
        let limits = p.checkbox(title, sel!(limitsChanged:), 142.0);
        p.label("Before sending", 180.0);
        let title = "Black out passwords and keys";
        let black_out = p.checkbox(title, sel!(blackOutChanged:), 180.0);
        let title = "Always show me the text first";
        let preview = p.checkbox(title, sel!(previewChanged:), 204.0);

        let p = on(Page::Home);
        let right = SIZE.width - 20.0;
        let how = p.button("How to configure", sel!(explainHome:), 0.0, 8.0, 0.0);
        how.setBordered(false);
        how.sizeToFit();
        let width = how.frame().size.width;
        p.add(&how, right - 28.0 - 6.0 - width, 8.0, width, 28.0);
        let home_question = p.button("", sel!(explainHome:), right - 28.0, 8.0, 28.0);
        home_question.setBezelStyle(NSBezelStyle::HelpButton);
        let edit = |field: &NSTextField, action: Sel| unsafe {
            field.setTarget(Some(target));
            field.setAction(Some(action));
            if let Some(cell) = field.cell() {
                cell.setSendsActionOnEndEditing(true);
                cell.setScrollable(true);
            }
        };
        let server = |label: &str, example: &str, action: Sel, top: f64| {
            p.label(label, top + 1.0);
            let field = NSTextField::textFieldWithString(ns_string!(""), mtm);
            field.setPlaceholderString(Some(&NSString::from_str(example)));
            unsafe { field.setDelegate(Some(ProtocolObject::from_ref(self))) };
            edit(&field, action);
            p.add(&field, FIELD, top, 292.0, 22.0);
            field
        };
        let example = "homeassistant.local:8123";
        let action = sel!(homeServerChanged:);
        let home_server = server("Internal address", example, action, 42.0);
        let example = "https://home.example.org";
        let action = sel!(homeOutsideChanged:);
        let home_outside = server("External address", example, action, 72.0);
        let home_marks = [42.0, 72.0].map(|top| {
            let field = p.text(FIELD + 300.0, top + 1.0, 20.0);
            field.setIdentifier(Some(ns_string!("HomeMark")));
            field
        });
        p.label("Token", 103.0);
        let home_token = NSSecureTextField::new(mtm);
        unsafe { home_token.setDelegate(Some(ProtocolObject::from_ref(self))) };
        edit(&home_token, sel!(homeTokenChanged:));
        p.add(&home_token, FIELD, 102.0, 196.0, 22.0);
        unsafe {
            home_server.setNextKeyView(Some(&home_outside));
            home_outside.setNextKeyView(Some(&home_token));
            home_token.setNextKeyView(Some(&home_server));
        }
        let home_create = p.button("Create…", sel!(createToken:), FIELD + 200.0, 99.0, 92.0);
        let home_state = p.text(FIELD, 133.0, SIZE.width - FIELD - 24.0);
        home_state.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
        home_state.setUsesSingleLineMode(false);
        home_state.setMaximumNumberOfLines(4);
        p.add(&home_state, FIELD, 136.0, SIZE.width - FIELD - 24.0, 66.0);
        let home_here = p.button(
            "I Am at Home",
            sel!(homeIsHere:),
            FIELD + 14.0,
            173.0,
            120.0,
        );
        let hint = "Your devices have to be exposed to the voice assistant first.";
        p.hint(hint, 209.0);
        let hint = "Only what you type after ⌘H is sent, nothing from the terminal.";
        p.hint(hint, 226.0);

        let program: [Retained<NSView>; 4] = [
            Retained::into_super(Retained::into_super(program)),
            Retained::into_super(Retained::into_super(assistant_path.clone())),
            Retained::into_super(Retained::into_super(choose)),
            Retained::into_super(Retained::into_super(question)),
        ];

        Controls {
            window,
            pages,
            opacity,
            opacity_text,
            blur,
            blur_text,
            animation,
            duration,
            duration_text,
            font,
            size,
            theme_text,
            status_bar,
            kube,
            assistant,
            sign_in,
            state,
            program,
            assistant_path,
            help: RefCell::default(),
            ask,
            limits,
            black_out,
            preview,
            home_server,
            home_outside,
            home_marks,
            home_here,
            home_token,
            home_create,
            home_state,
            home_question,
            login,
            restore_tabs,
            notify,
            confirm_close,
            color_code,
            check_updates,
            dock_icon,
            recorder,
        }
    }
}

/// How a connection is, in a color and in words.
fn with_light(light: Light, text: &str) -> Retained<NSMutableAttributedString> {
    let (mark, tint) = match light {
        Light::Off => ("○", NSColor::secondaryLabelColor()),
        Light::Good => ("●", NSColor::systemGreenColor()),
        Light::Almost => ("●", NSColor::systemOrangeColor()),
        Light::Bad => ("✕", NSColor::systemRedColor()),
    };
    let font = ui::font(12.0, unsafe { NSFontWeightRegular });
    let whole = NSMutableAttributedString::new();
    for (part, color) in [(mark, tint), (&format!("  {text}"), NSColor::labelColor())] {
        whole.appendAttributedString(&ui::text(part, &font, &color, NSTextAlignment::Left));
    }
    whole
}

fn token_shown(s: &Settings) -> Retained<NSString> {
    NSString::from_str(if s.home_token { SAVED } else { "" })
}

/// What was typed into the field for the token. `None` if that was nothing, and empty if the token
/// is to go. Whoever pastes into the dots does not always select them before.
fn typed_token(text: &str) -> Option<String> {
    let token = text.replace('·', "");
    let is_untouched = token.is_empty() && !text.is_empty();
    (!is_untouched).then(|| token.trim().into())
}

/// Whether nothing is missing from a token of Home Assistant. They have three parts, and the
/// signature at the end always has the same length. Trying one that is only half typed would count
/// as a failed login there.
fn is_whole(token: &str) -> bool {
    const SIGNATURE: usize = 43;
    let parts: Vec<&str> = token.split('.').collect();
    parts.len() == 3 && !parts[0].is_empty() && !parts[1].is_empty() && parts[2].len() == SIGNATURE
}

/// Puts controls on a page. `top` is their distance from the upper edge.
struct Sheet<'a> {
    view: &'a NSView,
    target: &'a AnyObject,
    mtm: MainThreadMarker,
}

impl Sheet<'_> {
    fn add(&self, view: &NSView, x: f64, top: f64, w: f64, h: f64) {
        view.setFrame(rect(x, SIZE.height - top - h, w, h));
        self.view.addSubview(view);
    }

    fn label(&self, text: &str, top: f64) -> Retained<NSTextField> {
        let l = NSTextField::labelWithString(&NSString::from_str(text), self.mtm);
        l.setAlignment(NSTextAlignment::Right);
        self.add(&l, 0.0, top + 3.0, LABEL, 18.0);
        l
    }

    /// Changes later.
    fn text(&self, x: f64, top: f64, w: f64) -> Retained<NSTextField> {
        let l = NSTextField::labelWithString(ns_string!(""), self.mtm);
        l.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        self.add(&l, x, top + 3.0, w, 18.0);
        l
    }

    fn hint(&self, text: &str, top: f64) -> Retained<NSTextField> {
        let l = self.text(FIELD, top - 3.0, SIZE.width - FIELD - 24.0);
        l.setStringValue(&NSString::from_str(text));
        l.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        l.setTextColor(Some(&NSColor::secondaryLabelColor()));
        l
    }

    /// With its value next to it.
    fn slider(
        &self,
        range: &std::ops::RangeInclusive<f64>,
        action: Sel,
        top: f64,
    ) -> (Retained<NSSlider>, Retained<NSTextField>) {
        let s = unsafe {
            NSSlider::sliderWithValue_minValue_maxValue_target_action(
                *range.start(),
                *range.start(),
                *range.end(),
                Some(self.target),
                Some(action),
                self.mtm,
            )
        };
        self.add(&s, FIELD, top + 1.0, 230.0, 22.0);
        (s, self.text(FIELD + 240.0, top, 60.0))
    }

    fn button(&self, title: &str, action: Sel, x: f64, top: f64, w: f64) -> Retained<NSButton> {
        let title = NSString::from_str(title);
        let b = unsafe {
            NSButton::buttonWithTitle_target_action(
                &title,
                Some(self.target),
                Some(action),
                self.mtm,
            )
        };
        self.add(&b, x, top, w, 28.0);
        b
    }

    fn checkbox(&self, title: &str, action: Sel, top: f64) -> Retained<NSButton> {
        let title = NSString::from_str(title);
        let b = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &title,
                Some(self.target),
                Some(action),
                self.mtm,
            )
        };
        self.add(&b, FIELD, top + 2.0, SIZE.width - FIELD - 24.0, 20.0);
        b
    }

    fn menu(&self, action: Sel, x: f64, top: f64, w: f64) -> Retained<NSPopUpButton> {
        let m = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(self.mtm),
            NSRect::ZERO,
            false,
        );
        unsafe {
            m.setTarget(Some(self.target));
            m.setAction(Some(action));
        }
        self.add(&m, x - 2.0, top, w, 28.0);
        m
    }
}

fn add_size(menu: &NSPopUpButton, points: isize, place: isize) {
    menu.insertItemWithTitle_atIndex(&NSString::from_str(&format!("{points} pt")), place);
    if let Some(item) = menu.itemAtIndex(place) {
        item.setTag(points);
    }
}

const HELP: &str = "\
Crust finds NAME by itself in the usual places. Enter a path here if yours is somewhere else.

It can also be a script. This one asks the NAME in a virtual machine over SSH:";

const HELP_BELOW: &str = "\
Put in your user and machine, save it as ~/PROGRAM-vm.sh, for example, and run chmod +x on it. SSH has to work without a password, and NAME has to be signed in over there.";

const HELP_KEYCHAIN: &str = "\
If that is a Mac, sign in over SSH, even if you already are, because SSH cannot read its keychain:";

const HELP_LOGIN: &str = "This signs in over there without a browser:";

fn fixed_width_fonts(mtm: MainThreadMarker) -> Vec<Retained<NSString>> {
    let families = NSFontManager::sharedFontManager(mtm).availableFontFamilies();
    let fixed = |family: &NSString| {
        NSFont::fontWithName_size(family, 12.0).is_some_and(|f| {
            // Emoji and symbol fonts are fixed width too, but have no letters.
            f.isFixedPitch() && f.coveredCharacterSet().characterIsMember(b'a' as u16)
        })
    };
    families.iter().filter(|f| fixed(f)).collect()
}

#[derive(Default)]
pub struct RecorderIvars {
    recording: Cell<bool>,
    /// Modifiers that are down at the moment.
    held: Cell<Mods>,
    /// Whether the last key was not usable.
    refused: Cell<bool>,
    label: RefCell<Option<String>>,
    /// The card there has the colors of the terminal, and more room for words.
    is_in_tour: bool,
}

define_class!(
    // SAFETY: NSView has no special requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RecorderIvars]
    #[name = "CrustHotkeyRecorder"]
    /// Click it and press the keys to use.
    pub struct Recorder;

    unsafe impl NSObjectProtocol for Recorder {}

    impl Recorder {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            self.begin();
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            self.set_recording(false);
            true
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if self.ivars().recording.get() {
                self.record(event);
            } else {
                app().tour().handle_key(event);
            }
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            self.ivars().held.set(mods(event));
            self.setNeedsDisplay(true);
        }

        /// Combinations with Command arrive here, before the menu gets to see them.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            let recording = self.ivars().recording.get();
            if recording {
                self.record(event);
            }
            recording
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let recording = self.ivars().recording.get();
            let area = rect(1.0, 1.0, bounds.size.width - 2.0, bounds.size.height - 2.0);
            let shape = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, 6.0, 6.0);
            let is_in_tour = self.ivars().is_in_tour;
            let (fill, edge) = if is_in_tour {
                let theme = app().settings().theme.clone();
                let dark = theme.bg.mix(Rgb(0, 0, 0), 0.18);
                (ui::color(dark, 1.0), ui::color(theme.ansi[12], 1.0))
            } else if recording {
                (NSColor::controlBackgroundColor(), NSColor::controlAccentColor())
            } else {
                (NSColor::controlBackgroundColor(), NSColor::separatorColor())
            };
            // On that ground, the text needs the colors of the theme as well.
            let (strong, weak) = if is_in_tour {
                let colors = Colors::new(&app().settings().theme);
                (colors.text, colors.light)
            } else {
                (NSColor::labelColor(), NSColor::secondaryLabelColor())
            };
            fill.setFill();
            shape.fill();
            edge.setStroke();
            shape.setLineWidth(if recording { 2.0 } else { 1.0 });
            shape.stroke();

            let label = self.ivars().label.borrow();
            let prompt = hotkey::prompt(self.ivars().held.get(), self.ivars().refused.get());
            let invitation = match is_in_tour {
                true => "Click here, then press a key",
                false => "Click to record",
            };
            let (text, color) = match (&*label, recording) {
                (_, true) => (prompt.as_str(), weak),
                (Some(l), _) => (l.as_str(), strong),
                (None, _) => (invitation, weak),
            };
            let font = ui::font(13.0, unsafe { NSFontWeightRegular });
            ui::draw_text(text, &font, &color, NSTextAlignment::Center, bounds);
        }
    }
);

impl Recorder {
    pub fn new(mtm: MainThreadMarker, is_in_tour: bool) -> Retained<Recorder> {
        let this = Self::alloc(mtm).set_ivars(RecorderIvars {
            is_in_tour,
            ..RecorderIvars::default()
        });
        unsafe { msg_send![super(this), init] }
    }

    pub fn show_key(&self, label: Option<String>) {
        self.ivars().label.replace(label);
        self.setNeedsDisplay(true);
    }

    /// As if it had been clicked.
    pub fn begin(&self) {
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(self));
        }
        self.set_recording(true);
    }

    pub fn set_recording(&self, on: bool) {
        if self.ivars().recording.replace(on) != on {
            // The current hotkey would otherwise hide the window instead of being recorded.
            app().pause_hotkey(on);
            self.ivars().held.take();
            self.ivars().refused.take();
            self.setNeedsDisplay(true);
        }
    }

    fn record(&self, event: &NSEvent) {
        let m = mods(event);
        let escape = event.keyCode() == crate::input::key::ESCAPE;
        if escape && m == Default::default() {
            return self.set_recording(false);
        }
        let chars = event
            .charactersIgnoringModifiers()
            .map(|c| c.to_string())
            .unwrap_or_default();
        match Hotkey::from_key(event.keyCode(), m, &chars) {
            Some(key) => {
                self.set_recording(false);
                app().set_hotkey(Some(key));
            }
            None => {
                self.ivars().refused.set(true);
                self.setNeedsDisplay(true);
                NSBeep();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_token_stays() {
        let typed = |text: &str| typed_token(text);
        assert_eq!(typed(SAVED), None);
        assert_eq!(typed("···"), None, "somebody has pressed Delete once");
        assert_eq!(typed(""), Some("".into()));
        assert_eq!(typed("abc.d_e-f\n"), Some("abc.d_e-f".into()));
        let pasted = format!("····abc{}", &SAVED[8..]);
        assert_eq!(typed(&pasted), Some("abc".into()), "in the middle");
    }

    #[test]
    fn knows_a_whole_token() {
        let whole = format!("eyJhbGci.eyJpc3Mi.{}", "x".repeat(43));
        assert!(is_whole(&whole));
        assert!(!is_whole(&whole[1..].replace("yJhbGci", "")), "no head");
        assert!(!is_whole(&whole[..whole.len() - 1]), "one is missing");
        assert!(!is_whole(&format!("{whole}x")));
        assert!(!is_whole(""));
    }
}
