//! The settings window. Every change takes effect immediately.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::app::app;
use crate::config::{Animation, BLUR, DURATION, FONT_SIZES, OPACITY, Settings};
use crate::hotkey::{self, Hotkey};
use crate::input::Mods;
use crate::limits::{self, Answer};
use crate::profile;
use crate::theme::Theme;
use crate::ui::{self, mods, rect};
use crate::view::set_pasteboard;

const WIDTH: f64 = 470.0;
const LABEL: f64 = 140.0;
const FIELD: f64 = LABEL + 12.0;

pub struct Controls {
    window: Retained<NSWindow>,
    opacity: Retained<NSSlider>,
    opacity_text: Retained<NSTextField>,
    blur: Retained<NSSlider>,
    blur_text: Retained<NSTextField>,
    animation: Retained<NSPopUpButton>,
    duration: Retained<NSSlider>,
    duration_text: Retained<NSTextField>,
    font: Retained<NSPopUpButton>,
    size: Retained<NSStepper>,
    size_text: Retained<NSTextField>,
    theme_text: Retained<NSTextField>,
    status_bar: Retained<NSButton>,
    limits: Retained<NSButton>,
    limits_text: Retained<NSTextField>,
    claude_path: Retained<NSTextField>,
    /// Explains the path. Kept because nobody else does while it is open.
    help: RefCell<Option<Retained<NSPopover>>>,
    login: Retained<NSButton>,
    restore_tabs: Retained<NSButton>,
    notify: Retained<NSButton>,
    confirm_close: Retained<NSButton>,
    color_code: Retained<NSButton>,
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

        // Otherwise the field would keep waiting, and the current hotkey would stay switched off.
        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _: &NSNotification) {
            self.controls().recorder.set_recording(false);
            self.keep_claude_path();
        }
    }

    impl SettingsWindow {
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
        fn size_changed(&self, sender: &NSStepper) {
            app().change(|s| s.font_size = sender.doubleValue());
        }

        #[unsafe(method(statusBarChanged:))]
        fn status_bar_changed(&self, sender: &NSButton) {
            app().change(|s| s.status_bar = sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(loginChanged:))]
        fn login_changed(&self, sender: &NSButton) {
            app().set_start_at_login(sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(limitsChanged:))]
        fn limits_changed(&self, sender: &NSButton) {
            app().change(|s| s.limits = sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(claudePathChanged:))]
        fn claude_path_changed(&self, _sender: &NSTextField) {
            self.keep_claude_path();
        }

        #[unsafe(method(chooseClaude:))]
        fn choose_claude(&self, _sender: Option<&AnyObject>) {
            self.controls().window.makeFirstResponder(None);
            let panel = NSOpenPanel::openPanel(self.mtm());
            panel.setMessage(Some(ns_string!("Choose Claude Code or a script that calls it")));
            // It usually is a link in a hidden folder, and leads somewhere else after an update.
            panel.setShowsHiddenFiles(true);
            panel.setResolvesAliases(false);
            if panel.runModal() != NSModalResponseOK {
                return;
            }
            if let Some(path) = panel.URLs().firstObject().and_then(|u| u.path()) {
                app().set_claude_path(&path.stringByAbbreviatingWithTildeInPath().to_string());
            }
        }

        #[unsafe(method(explainClaudePath:))]
        fn explain_claude_path(&self, sender: &NSButton) {
            let help = self.build_help();
            help.showRelativeToRect_ofView_preferredEdge(
                sender.bounds(),
                sender,
                NSRectEdge::MaxX,
            );
            self.controls().help.replace(Some(help));
        }

        #[unsafe(method(copyScript:))]
        fn copy_script(&self, sender: &NSButton) {
            set_pasteboard(limits::SSH_SCRIPT);
            sender.setTitle(ns_string!("Copied"));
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
        this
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

    fn keep_claude_path(&self) {
        let path = self.controls().claude_path.stringValue().to_string();
        app().set_claude_path(path.trim());
    }

    /// Brings all controls in line with the settings.
    pub fn refresh(&self, s: &Settings) {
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
        c.size.setDoubleValue(s.font_size);
        set(&c.size_text, format!("{} pt", s.font_size));
        set(&c.theme_text, s.theme_name.clone());
        for (checkbox, on) in [
            (&c.status_bar, s.status_bar),
            (&c.limits, s.limits),
            (&c.login, s.start_at_login),
            (&c.restore_tabs, s.restore_tabs),
            (&c.notify, s.notify),
            (&c.confirm_close, s.confirm_close),
            (&c.color_code, s.color_code),
            (&c.dock_icon, s.dock_icon),
        ] {
            checkbox.setState(if on {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
        c.limits.setEnabled(s.status_bar);
        c.claude_path.setEnabled(s.status_bar && s.limits);
        // Not while somebody is typing there.
        if c.claude_path.currentEditor().is_none() {
            set(&c.claude_path, s.claude_path.clone());
        }
        c.recorder
            .show_key(s.hotkey.as_ref().map(|k| k.label.clone()));

        // The setting may hold a style name such as "Menlo-Regular", the menu lists families.
        let name = NSString::from_str(&s.font);
        let family = NSFont::fontWithName_size(&name, 12.0).and_then(|f| f.familyName());
        c.font.selectItemWithTitle(&family.unwrap_or(name));
    }

    pub fn explain_limits(&self, answer: Answer) {
        let text = NSString::from_str(answer.explain());
        self.controls().limits_text.setStringValue(&text);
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
        text(limits::SSH_LOGIN, &fixed, &mut y);
        text(HELP_BELOW, &small, &mut y);
        add(&copy, 28.0, &mut y);
        copy.setFrameSize(NSSize::new(110.0, 28.0));
        text(limits::SSH_SCRIPT.trim_end(), &fixed, &mut y);
        text(HELP, &small, &mut y);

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
        let height = 674.0;
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect(0.0, 0.0, WIDTH, height),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                true,
            )
        };
        window.setTitle(ns_string!("Settings"));
        unsafe { window.setReleasedWhenClosed(false) };
        window.setCollectionBehavior(NSWindowCollectionBehavior::MoveToActiveSpace);
        let root = window
            .contentView()
            .expect("new windows have a content view");

        let label = |text: &str, y: f64| {
            let l = NSTextField::labelWithString(&NSString::from_str(text), mtm);
            l.setAlignment(NSTextAlignment::Right);
            l.setFrame(rect(0.0, y, LABEL, 18.0));
            root.addSubview(&l);
        };
        let value = |x: f64, y: f64, w: f64| {
            let l = NSTextField::labelWithString(ns_string!(""), mtm);
            l.setFrame(rect(x, y, w, 18.0));
            root.addSubview(&l);
            l
        };
        let hint = |text: &str, y: f64| {
            let l = value(FIELD, y, WIDTH - FIELD - 16.0);
            l.setFrameSize(NSSize::new(WIDTH - FIELD - 16.0, 30.0));
            l.setStringValue(&NSString::from_str(text));
            l.setFont(Some(&NSFont::systemFontOfSize(11.0)));
            l.setTextColor(Some(&NSColor::secondaryLabelColor()));
            l
        };
        let target: &AnyObject = self;
        let slider = |range: &std::ops::RangeInclusive<f64>, action: Sel, y: f64| {
            let s = unsafe {
                NSSlider::sliderWithValue_minValue_maxValue_target_action(
                    *range.start(),
                    *range.start(),
                    *range.end(),
                    Some(target),
                    Some(action),
                    mtm,
                )
            };
            s.setFrame(rect(FIELD, y, 230.0, 22.0));
            root.addSubview(&s);
            s
        };
        let button = |title: &str, action: Sel, x: f64, y: f64, w: f64| {
            let b = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &NSString::from_str(title),
                    Some(target),
                    Some(action),
                    mtm,
                )
            };
            b.setFrame(rect(x, y, w, 28.0));
            root.addSubview(&b);
            b
        };

        let checkbox = |title: &str, action: Sel, y: f64| {
            let b = unsafe {
                NSButton::checkboxWithTitle_target_action(
                    &NSString::from_str(title),
                    Some(target),
                    Some(action),
                    mtm,
                )
            };
            b.setFrame(rect(FIELD, y, WIDTH - FIELD - 16.0, 20.0));
            root.addSubview(&b);
            b
        };

        label("Hotkey", 624.0);
        let recorder = Recorder::new(mtm);
        recorder.setFrame(rect(FIELD, 619.0, 170.0, 28.0));
        root.addSubview(&recorder);
        button("Remove", sel!(clearHotkey:), FIELD + 178.0, 619.0, 90.0);
        hint(
            "Shows and hides the terminal from anywhere.\nUse ⌘, ⌃ or ⌥, or just an F key or the key left of 1.",
            584.0,
        );

        let menu = |action: Sel, y: f64| {
            let m = NSPopUpButton::initWithFrame_pullsDown(
                NSPopUpButton::alloc(mtm),
                rect(FIELD - 2.0, y, 210.0, 28.0),
                false,
            );
            unsafe {
                m.setTarget(Some(target));
                m.setAction(Some(action));
            }
            root.addSubview(&m);
            m
        };
        label("Animation", 550.0);
        let animation = menu(sel!(animationChanged:), 545.0);
        for a in Animation::ALL {
            animation.addItemWithTitle(&NSString::from_str(a.name()));
        }

        label("Duration", 514.0);
        let duration = slider(&DURATION, sel!(durationChanged:), 512.0);
        let duration_text = value(FIELD + 240.0, 514.0, 60.0);

        label("Opacity", 472.0);
        let opacity = slider(&OPACITY, sel!(opacityChanged:), 470.0);
        let opacity_text = value(FIELD + 240.0, 472.0, 60.0);
        label("Blur", 440.0);
        let blur = slider(&BLUR, sel!(blurChanged:), 438.0);
        let blur_text = value(FIELD + 240.0, 440.0, 60.0);

        label("Font", 398.0);
        let font = menu(sel!(fontChanged:), 393.0);
        for name in fixed_width_fonts(mtm) {
            font.addItemWithTitle(&name);
        }
        let size_text = value(FIELD + 218.0, 398.0, 44.0);
        let size = NSStepper::new(mtm);
        size.setMinValue(*FONT_SIZES.start());
        size.setMaxValue(*FONT_SIZES.end());
        size.setValueWraps(false);
        size.setFrame(rect(FIELD + 264.0, 393.0, 20.0, 28.0));
        unsafe {
            size.setTarget(Some(target));
            size.setAction(Some(sel!(sizeChanged:)));
        }
        root.addSubview(&size);

        label("Colors", 354.0);
        let theme_text = value(FIELD, 354.0, WIDTH - FIELD - 16.0);
        button("Import…", sel!(importTheme:), FIELD - 5.0, 320.0, 100.0);
        button("Use Glas", sel!(resetTheme:), FIELD + 98.0, 320.0, 100.0);
        let color_code = checkbox("Color code in vi and nano", sel!(colorCodeChanged:), 292.0);

        let status_bar = checkbox("Show status bar", sel!(statusBarChanged:), 254.0);
        let limits = checkbox("Show Claude Code limits in it", sel!(limitsChanged:), 230.0);
        let limits_text = hint("", 213.0);
        limits_text.setFrameSize(NSSize::new(WIDTH - FIELD - 16.0, 15.0));
        label("Override Claude path", 184.0);
        let claude_path = NSTextField::textFieldWithString(ns_string!(""), mtm);
        claude_path.setPlaceholderString(Some(ns_string!("Found automatically")));
        claude_path.setFrame(rect(FIELD, 182.0, 178.0, 22.0));
        unsafe {
            claude_path.setTarget(Some(target));
            claude_path.setAction(Some(sel!(claudePathChanged:)));
        }
        if let Some(cell) = claude_path.cell() {
            cell.setSendsActionOnEndEditing(true);
            cell.setScrollable(true);
        }
        root.addSubview(&claude_path);
        button("Choose…", sel!(chooseClaude:), FIELD + 180.0, 179.0, 88.0);
        let question = button("", sel!(explainClaudePath:), FIELD + 270.0, 180.0, 26.0);
        question.setBezelStyle(NSBezelStyle::HelpButton);
        let notify = checkbox(
            "Notify me when a tab needs attention",
            sel!(notifyChanged:),
            150.0,
        );
        let login = checkbox("Start at login", sel!(loginChanged:), 126.0);
        let restore_tabs = checkbox(
            "Reopen tabs after a restart",
            sel!(restoreTabsChanged:),
            102.0,
        );
        let confirm_close = checkbox(
            "Ask before closing a busy tab",
            sel!(confirmCloseChanged:),
            78.0,
        );
        let dock_icon = checkbox("Show icon in the Dock", sel!(dockIconChanged:), 54.0);
        hint(
            "Without it, there is an icon in the menu bar instead,\nwhich leads back here, and no entry in ⌘Tab.",
            20.0,
        );

        Controls {
            window,
            opacity,
            opacity_text,
            blur,
            blur_text,
            animation,
            duration,
            duration_text,
            font,
            size,
            size_text,
            theme_text,
            status_bar,
            limits,
            limits_text,
            claude_path,
            help: RefCell::default(),
            login,
            restore_tabs,
            notify,
            confirm_close,
            color_code,
            dock_icon,
            recorder,
        }
    }
}

const HELP: &str = "\
Crust finds Claude Code by itself in the usual places. Enter a path here if yours is somewhere else.

It can also be a script. This one asks the Claude Code in a virtual machine over SSH:";

const HELP_BELOW: &str = "\
Put in your user and machine, save it as ~/claude-vm.sh, for example, and run chmod +x on it. SSH has to work without a password, and Claude Code has to be signed in over there.

If that is a Mac, sign in over SSH, even if you already are, because SSH cannot read its keychain:";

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
            if let Some(window) = self.window() {
                window.makeFirstResponder(Some(self));
            }
            self.set_recording(true);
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
            NSColor::controlBackgroundColor().setFill();
            shape.fill();
            let accent = NSColor::controlAccentColor();
            let edge = if recording { accent } else { NSColor::separatorColor() };
            edge.setStroke();
            shape.setLineWidth(if recording { 2.0 } else { 1.0 });
            shape.stroke();

            let label = self.ivars().label.borrow();
            let prompt = hotkey::prompt(self.ivars().held.get(), self.ivars().refused.get());
            let (text, color) = match (&*label, recording) {
                (_, true) => (prompt.as_str(), NSColor::secondaryLabelColor()),
                (Some(l), _) => (l.as_str(), NSColor::labelColor()),
                (None, _) => ("Click to record", NSColor::secondaryLabelColor()),
            };
            let font = ui::font(13.0, unsafe { NSFontWeightRegular });
            ui::draw_text(text, &font, &color, NSTextAlignment::Center, bounds);
        }
    }
);

impl Recorder {
    fn new(mtm: MainThreadMarker) -> Retained<Recorder> {
        let this = Self::alloc(mtm).set_ivars(RecorderIvars::default());
        unsafe { msg_send![super(this), init] }
    }

    fn show_key(&self, label: Option<String>) {
        self.ivars().label.replace(label);
        self.setNeedsDisplay(true);
    }

    fn set_recording(&self, on: bool) {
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
