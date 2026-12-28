//! The user's settings, kept in the macOS preferences of the app.

use objc2_foundation::{NSString, NSUserDefaults};

use crate::hotkey::Hotkey;
use crate::profile::Profile;
use crate::theme::Theme;

pub const FONT_SIZES: std::ops::RangeInclusive<f64> = 6.0..=48.0;
/// Below this the text becomes hard to read and the window hard to find.
pub const OPACITY: std::ops::RangeInclusive<f64> = 0.2..=1.0;
pub const BLUR: std::ops::RangeInclusive<f64> = 0.0..=64.0;
/// In seconds. Below this an animation is over before anyone sees it.
pub const DURATION: std::ops::RangeInclusive<f64> = 0.1..=3.0;

/// What happens when the hotkey shows or hides the terminal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Animation {
    None,
    #[default]
    Fade,
    BlackHole,
    Explosion,
}

impl Animation {
    pub const ALL: [Animation; 4] = [
        Animation::None,
        Animation::Fade,
        Animation::BlackHole,
        Animation::Explosion,
    ];

    /// For the menu and for the saved settings.
    pub fn name(self) -> &'static str {
        match self {
            Animation::None => "None",
            Animation::Fade => "Fade",
            Animation::BlackHole => "Black Hole",
            Animation::Explosion => "Explosion",
        }
    }

    /// How long it takes in seconds, unless the user wants something else.
    const fn usual_duration(self) -> f64 {
        match self {
            Animation::None => 0.0,
            Animation::Fade => 0.1,
            Animation::BlackHole | Animation::Explosion => 0.9,
        }
    }

    /// Whether it plays in a window of its own, see `Stage`.
    pub fn is_staged(self) -> bool {
        matches!(self, Animation::BlackHole | Animation::Explosion)
    }

    pub fn from_name(name: &str) -> Option<Animation> {
        Self::ALL.into_iter().find(|a| a.name() == name)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub theme_name: String,
    pub theme: Theme,
    pub font: String,
    pub font_size: f64,
    pub opacity: f64,
    pub blur: f64,
    pub status_bar: bool,
    /// Whether the status bar shows how much of the limits of Claude Code is used up.
    pub limits: bool,
    /// Where Claude Code is, or a script that calls it. Empty if Crust should find it.
    pub claude_path: String,
    pub dock_icon: bool,
    pub start_at_login: bool,
    /// Whether the tabs come back in their directories after a restart.
    pub restore_tabs: bool,
    /// Whether a tab that needs the user may show a message while nobody is looking.
    pub notify: bool,
    /// Whether to ask before closing a tab in which a program is running.
    pub confirm_close: bool,
    /// Whether code in vi and nano gets colors.
    pub color_code: bool,
    pub animation: Animation,
    /// How long each animation takes in seconds, in the order of `Animation::ALL`. What suits a
    /// fade is far too short for a black hole, so every one has its own.
    pub durations: [f64; Animation::ALL.len()],
    pub hotkey: Option<Hotkey>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            theme_name: "Glas".into(),
            theme: Theme::GLAS,
            font: "Menlo-Regular".into(),
            font_size: 11.0,
            opacity: 0.75,
            blur: 20.0,
            status_bar: true,
            limits: true,
            claude_path: String::new(),
            dock_icon: true,
            start_at_login: true,
            restore_tabs: true,
            notify: true,
            confirm_close: true,
            color_code: true,
            animation: Animation::default(),
            durations: Animation::ALL.map(Animation::usual_duration),
            hotkey: None,
        }
    }
}

/// Where the duration of an animation is saved. Without one, there is nothing to set.
fn duration_key(animation: Animation) -> Option<&'static str> {
    match animation {
        Animation::None => None,
        Animation::Fade => Some("fadeDuration"),
        Animation::BlackHole => Some("blackHoleDuration"),
        Animation::Explosion => Some("explosionDuration"),
    }
}

/// Can be there before anything else has been saved, for those who use `defaults write`.
pub fn claude_path(prefs: &NSUserDefaults) -> String {
    let path = prefs.stringForKey(&NSString::from_str("claudePath"));
    path.map(|p| p.to_string()).unwrap_or_default()
}

impl Settings {
    /// Applies whatever a profile specifies and keeps the rest.
    pub fn adopt(&mut self, profile: Profile) {
        self.theme_name = profile.name;
        self.theme = profile.theme;
        if let Some((name, size)) = profile.font {
            self.font = name;
            self.font_size = size.clamp(*FONT_SIZES.start(), *FONT_SIZES.end());
        }
        if let Some(v) = profile.opacity {
            self.opacity = v.clamp(*OPACITY.start(), *OPACITY.end());
        }
        if let Some(v) = profile.blur {
            self.blur = v.clamp(*BLUR.start(), *BLUR.end());
        }
    }

    /// Returns `None` if nothing has been saved yet.
    pub fn load(prefs: &NSUserDefaults) -> Option<Settings> {
        let text = |key: &str| {
            prefs
                .stringForKey(&NSString::from_str(key))
                .map(|s| s.to_string())
        };
        let number = |key: &str| {
            let key = NSString::from_str(key);
            prefs.objectForKey(&key).map(|_| prefs.doubleForKey(&key))
        };
        let switch = |key: &str| number(key).is_none_or(|v| v != 0.0);
        let within = |v: f64, r: std::ops::RangeInclusive<f64>| v.clamp(*r.start(), *r.end());

        let theme = Theme::parse(&text("theme")?)?;
        let d = Settings::default();
        let hotkey = number("hotkeyCode").map(|code| Hotkey {
            code: code as u16,
            modifiers: number("hotkeyModifiers").unwrap_or(0.0) as u32,
            label: text("hotkeyLabel").unwrap_or_default(),
        });
        Some(Settings {
            theme_name: text("themeName").unwrap_or(d.theme_name),
            theme,
            font: text("font").unwrap_or(d.font),
            font_size: within(number("fontSize").unwrap_or(d.font_size), FONT_SIZES),
            opacity: within(number("opacity").unwrap_or(d.opacity), OPACITY),
            blur: within(number("blur").unwrap_or(d.blur), BLUR),
            status_bar: switch("statusBar"),
            limits: switch("claudeLimits"),
            claude_path: claude_path(prefs),
            dock_icon: switch("dockIcon"),
            start_at_login: switch("startAtLogin"),
            restore_tabs: switch("restoreTabs"),
            notify: switch("notify"),
            confirm_close: switch("confirmClose"),
            color_code: switch("colorCode"),
            animation: text("animation")
                .and_then(|a| Animation::from_name(&a))
                .unwrap_or_default(),
            durations: Animation::ALL.map(|a| {
                let saved = duration_key(a).and_then(number);
                saved.map_or(a.usual_duration(), |v| within(v, DURATION))
            }),
            hotkey,
        })
    }

    pub fn save(&self, prefs: &NSUserDefaults) {
        let text = |key: &str, value: &str| unsafe {
            prefs.setObject_forKey(Some(&NSString::from_str(value)), &NSString::from_str(key));
        };
        let number = |key: &str, v: f64| prefs.setDouble_forKey(v, &NSString::from_str(key));
        text("themeName", &self.theme_name);
        text("theme", &self.theme.serialize());
        text("font", &self.font);
        text("animation", self.animation.name());
        match self.claude_path.as_str() {
            "" => prefs.removeObjectForKey(&NSString::from_str("claudePath")),
            path => text("claudePath", path),
        }
        number("fontSize", self.font_size);
        number("opacity", self.opacity);
        number("blur", self.blur);
        for (animation, duration) in Animation::ALL.into_iter().zip(self.durations) {
            if let Some(key) = duration_key(animation) {
                number(key, duration);
            }
        }
        for (key, on) in [
            ("statusBar", self.status_bar),
            ("claudeLimits", self.limits),
            ("dockIcon", self.dock_icon),
            ("startAtLogin", self.start_at_login),
            ("restoreTabs", self.restore_tabs),
            ("notify", self.notify),
            ("confirmClose", self.confirm_close),
            ("colorCode", self.color_code),
        ] {
            prefs.setBool_forKey(on, &NSString::from_str(key));
        }
        match &self.hotkey {
            Some(h) => {
                number("hotkeyCode", h.code as f64);
                number("hotkeyModifiers", h.modifiers as f64);
                text("hotkeyLabel", &h.label);
            }
            None => {
                for key in ["hotkeyCode", "hotkeyModifiers", "hotkeyLabel"] {
                    prefs.removeObjectForKey(&NSString::from_str(key));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::AnyThread;

    #[test]
    fn settings_survive_saving() {
        let suite = NSString::from_str("crust-test");
        let prefs =
            NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite)).unwrap();
        prefs.removePersistentDomainForName(&suite);
        assert_eq!(Settings::load(&prefs), None);

        let mut s = Settings {
            opacity: 0.4,
            status_bar: false,
            limits: false,
            claude_path: "~/claude-vm.sh".into(),
            dock_icon: false,
            start_at_login: false,
            restore_tabs: false,
            notify: false,
            confirm_close: false,
            color_code: false,
            animation: Animation::BlackHole,
            durations: [0.0, 0.3, 2.5, 1.0],
            hotkey: Some(Hotkey {
                code: 49,
                modifiers: 0x1000,
                label: "⌃Space".into(),
            }),
            ..Default::default()
        };
        s.save(&prefs);
        assert_eq!(Settings::load(&prefs), Some(s.clone()));

        s.hotkey = None;
        s.claude_path.clear();
        s.save(&prefs);
        assert_eq!(Settings::load(&prefs), Some(s));

        prefs.setDouble_forKey(-3.0, &NSString::from_str("opacity"));
        prefs.setDouble_forKey(60.0, &NSString::from_str("fadeDuration"));
        let bent = Settings::load(&prefs).unwrap();
        assert_eq!((bent.opacity, bent.durations), (0.2, [0.0, 3.0, 2.5, 1.0]));
        // Settings from before there was a choice.
        for key in [
            "dockIcon",
            "startAtLogin",
            "restoreTabs",
            "notify",
            "confirmClose",
            "colorCode",
            "animation",
            "blackHoleDuration",
        ] {
            prefs.removeObjectForKey(&NSString::from_str(key));
        }
        let old = Settings::load(&prefs).unwrap();
        assert!(old.start_at_login && old.restore_tabs && old.notify);
        assert!(old.confirm_close && old.color_code);
        assert!(old.dock_icon && old.animation == Animation::Fade);
        assert_eq!(old.durations[2], Settings::default().durations[2]);
        prefs.removePersistentDomainForName(&suite);
    }

    #[test]
    fn adopting_a_color_file_keeps_font_and_transparency() {
        let mut s = Settings {
            font_size: 15.0,
            opacity: 0.5,
            ..Default::default()
        };
        s.adopt(Profile {
            name: "Other".into(),
            theme: Theme {
                bg: crate::theme::Rgb(1, 2, 3),
                ..Theme::GLAS
            },
            font: None,
            opacity: None,
            blur: Some(500.0),
        });
        assert_eq!((s.font_size, s.opacity, s.blur), (15.0, 0.5, 64.0));
        assert_eq!(s.theme.bg, crate::theme::Rgb(1, 2, 3));
    }
}
