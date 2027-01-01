//! The user's settings, kept in the macOS preferences of the app.

use objc2_foundation::{NSString, NSUserDefaults};

use crate::font;
use crate::home::{Address, Home};
use crate::hotkey::Hotkey;
use crate::limits::Assistant;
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

/// Stands in for the name of an assistant.
pub const NOBODY: &str = "None";

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub theme_name: String,
    pub theme: Theme,
    pub font: String,
    pub font_size: f64,
    pub opacity: f64,
    pub blur: f64,
    pub status_bar: bool,
    /// Whether the status bar shows the cluster kubectl would use.
    pub kube: bool,
    /// The one assistant that answers questions and whose limits are shown. `None` for no AI at all.
    pub assistant: Option<Assistant>,
    /// Whether the status bar shows how much of its limits is used up.
    pub limits: bool,
    /// Whether Command-K asks it. Otherwise that clears the buffer.
    pub ask: bool,
    /// Whether passwords and keys are blacked out before anything is sent to it.
    pub black_out: bool,
    /// Whether to show what is sent before every question.
    pub preview: bool,
    /// Where Claude Code is, or a script that calls it. Empty if Crust should find it.
    pub claude_path: String,
    /// The same for Codex.
    pub codex_path: String,
    /// The address of Home Assistant in the network at home. Empty for none.
    pub home_server: String,
    /// The one from everywhere else. Empty for none.
    pub home_outside: String,
    /// Where the first one works, see `network::router`.
    pub home_networks: Vec<String>,
    /// Whether there is a token for it in the keychain.
    pub home_token: bool,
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
    /// Whether to look for new versions of Crust.
    pub check_updates: bool,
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
            font: font::USUAL.into(),
            font_size: 11.0,
            opacity: 0.8,
            blur: 45.0,
            status_bar: true,
            kube: true,
            assistant: Some(Assistant::default()),
            limits: true,
            ask: true,
            black_out: true,
            preview: false,
            claude_path: String::new(),
            codex_path: String::new(),
            home_server: String::new(),
            home_outside: String::new(),
            home_networks: Vec::new(),
            home_token: false,
            dock_icon: true,
            start_at_login: true,
            restore_tabs: true,
            notify: true,
            confirm_close: true,
            color_code: true,
            check_updates: true,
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

fn path(prefs: &NSUserDefaults, key: &str) -> String {
    let path = prefs.stringForKey(&NSString::from_str(key));
    path.map(|p| p.to_string()).unwrap_or_default()
}

/// On, unless somebody has switched it off. With `defaults write`, a "true" may well be a word.
fn switch(prefs: &NSUserDefaults, key: &str) -> bool {
    let key = NSString::from_str(key);
    prefs.objectForKey(&key).is_none() || prefs.boolForKey(&key)
}

impl Settings {
    /// For the first start. These can be there before anything else has been saved, for those who
    /// use `defaults write`.
    pub fn first(prefs: &NSUserDefaults) -> Settings {
        Settings {
            claude_path: path(prefs, "claudePath"),
            codex_path: path(prefs, "codexPath"),
            check_updates: switch(prefs, "checkUpdates"),
            ..Settings::default()
        }
    }

    /// Where the selected assistant is, see `claude_path`.
    pub fn assistant_path(&self) -> &str {
        self.assistant.map_or("", |a| self.path_of(a))
    }

    pub fn path_of(&self, assistant: Assistant) -> &str {
        match assistant {
            Assistant::Claude => &self.claude_path,
            Assistant::Codex => &self.codex_path,
        }
    }

    pub fn set_assistant_path(&mut self, path: &str) {
        match self.assistant {
            Some(Assistant::Claude) => self.claude_path = path.into(),
            Some(Assistant::Codex) => self.codex_path = path.into(),
            None => {}
        }
    }

    /// Whom Command-K asks, if anybody.
    pub fn asks(&self) -> Option<Assistant> {
        self.assistant.filter(|_| self.ask)
    }

    /// Whom Command-H asks, once there is all it takes.
    pub fn home(&self) -> Option<Home> {
        let home = Home {
            inside: Address::parse(&self.home_server),
            outside: Address::parse(&self.home_outside),
        };
        Some(home).filter(|h| self.home_token && *h != Home::default())
    }

    /// Whether this is the network at home, as far as Crust knows.
    pub fn is_at_home(&self, router: Option<&str>) -> bool {
        router.is_some_and(|router| self.home_networks.iter().any(|n| n == router))
    }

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
        let switch = |key: &str| switch(prefs, key);
        // Those that are off until somebody wants them.
        let is_on = |key: &str| prefs.boolForKey(&NSString::from_str(key));
        let within = |v: f64, r: std::ops::RangeInclusive<f64>| v.clamp(*r.start(), *r.end());

        prefs.objectForKey(&NSString::from_str("theme"))?;
        let d = Settings::default();
        // One that is damaged must not take everything else with it.
        let theme = text("theme").and_then(|t| Theme::parse(&t));
        let theme_name = text("themeName").filter(|_| theme.is_some());
        let hotkey = number("hotkeyCode").map(|code| Hotkey {
            code: code as u16,
            modifiers: number("hotkeyModifiers").unwrap_or(0.0) as u32,
            label: text("hotkeyLabel").unwrap_or_default(),
        });
        Some(Settings {
            theme_name: theme_name.unwrap_or(d.theme_name),
            theme: theme.unwrap_or(d.theme),
            // Earlier versions have taken over such a name from Terminal.
            font: text("font")
                .filter(|f| !font::is_private(f))
                .unwrap_or(d.font),
            font_size: within(number("fontSize").unwrap_or(d.font_size), FONT_SIZES),
            opacity: within(number("opacity").unwrap_or(d.opacity), OPACITY),
            blur: within(number("blur").unwrap_or(d.blur), BLUR),
            status_bar: switch("statusBar"),
            kube: switch("kubernetes"),
            assistant: match text("limitsOf").as_deref() {
                Some(NOBODY) => None,
                name => Some(name.and_then(Assistant::from_name).unwrap_or_default()),
            },
            limits: switch("claudeLimits"),
            ask: switch("askAI"),
            black_out: switch("blackOutSecrets"),
            preview: is_on("showBeforeSending"),
            claude_path: path(prefs, "claudePath"),
            codex_path: path(prefs, "codexPath"),
            home_server: path(prefs, "homeAssistantServer"),
            home_outside: path(prefs, "homeAssistantOutside"),
            home_networks: {
                let all = path(prefs, "homeAssistantNetworks");
                all.split_whitespace().map(String::from).collect()
            },
            home_token: is_on("homeAssistantToken"),
            dock_icon: switch("dockIcon"),
            start_at_login: switch("startAtLogin"),
            restore_tabs: switch("restoreTabs"),
            notify: switch("notify"),
            confirm_close: switch("confirmClose"),
            color_code: switch("colorCode"),
            check_updates: switch("checkUpdates"),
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
        text("limitsOf", self.assistant.map_or(NOBODY, Assistant::name));
        for (key, path) in [
            ("claudePath", &self.claude_path),
            ("codexPath", &self.codex_path),
            ("homeAssistantServer", &self.home_server),
            ("homeAssistantOutside", &self.home_outside),
            ("homeAssistantNetworks", &self.home_networks.join(" ")),
        ] {
            match path.as_str() {
                "" => prefs.removeObjectForKey(&NSString::from_str(key)),
                path => text(key, path),
            }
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
            ("kubernetes", self.kube),
            ("claudeLimits", self.limits),
            ("askAI", self.ask),
            ("blackOutSecrets", self.black_out),
            ("showBeforeSending", self.preview),
            ("homeAssistantToken", self.home_token),
            ("dockIcon", self.dock_icon),
            ("startAtLogin", self.start_at_login),
            ("restoreTabs", self.restore_tabs),
            ("notify", self.notify),
            ("confirmClose", self.confirm_close),
            ("colorCode", self.color_code),
            ("checkUpdates", self.check_updates),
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
    use objc2::rc::Retained;
    use objc2_foundation::NSArray;

    #[test]
    fn settings_survive_saving() {
        let suite = NSString::from_str("crust-test");
        let prefs =
            NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite)).unwrap();
        prefs.removePersistentDomainForName(&suite);
        assert_eq!(Settings::load(&prefs), None);
        assert_eq!(Settings::first(&prefs), Settings::default());
        // Somebody could not wait.
        prefs.setBool_forKey(false, &NSString::from_str("checkUpdates"));
        let codex = NSString::from_str("~/codex");
        unsafe { prefs.setObject_forKey(Some(&codex), &NSString::from_str("codexPath")) };
        let first = Settings::first(&prefs);
        assert_eq!(
            (first.codex_path.as_str(), first.check_updates),
            ("~/codex", false)
        );

        let mut s = Settings {
            opacity: 0.4,
            status_bar: false,
            kube: false,
            limits: false,
            ask: false,
            black_out: false,
            preview: true,
            assistant: Some(Assistant::Codex),
            claude_path: "~/claude-vm.sh".into(),
            codex_path: "~/codex-vm.sh".into(),
            home_server: "http://ha.local:8123".into(),
            home_outside: "https://home.example.org".into(),
            home_networks: vec!["0:1:2:3:4:5".into(), "a:b:c:d:e:f".into()],
            home_token: true,
            dock_icon: false,
            start_at_login: false,
            restore_tabs: false,
            notify: false,
            confirm_close: false,
            color_code: false,
            check_updates: false,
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
        let home = Home {
            inside: Address::parse("ha.local"),
            outside: Address::parse("https://home.example.org"),
        };
        assert_eq!(s.home(), Some(home.clone()));
        assert!(s.is_at_home(Some("a:b:c:d:e:f")));
        assert!(!s.is_at_home(Some("a:b:c:d:e:0")));
        assert!(!s.is_at_home(None));
        s.home_token = false;
        assert_eq!(s.home(), None);
        (s.home_server, s.home_token) = (String::new(), true);
        let inside = None;
        assert_eq!(s.home(), Some(Home { inside, ..home }), "one is enough");
        s.home_outside = String::new();
        s.home_networks.clear();
        assert_eq!(s.home(), None);
        s.save(&prefs);
        assert_eq!(Settings::load(&prefs), Some(s.clone()));

        s.hotkey = None;
        s.claude_path.clear();
        assert_eq!(s.assistant_path(), "~/codex-vm.sh");
        s.set_assistant_path("");
        s.save(&prefs);
        assert_eq!(Settings::load(&prefs), Some(s.clone()));

        s.assistant = None;
        s.set_assistant_path("~/nobody");
        assert_eq!(s.assistant_path(), "");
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
            "checkUpdates",
            "limitsOf",
            "askAI",
            "blackOutSecrets",
            "showBeforeSending",
            "kubernetes",
            "animation",
            "blackHoleDuration",
        ] {
            prefs.removeObjectForKey(&NSString::from_str(key));
        }
        let old = Settings::load(&prefs).unwrap();
        assert!(old.start_at_login && old.restore_tabs && old.notify);
        assert!(old.confirm_close && old.color_code && old.check_updates);
        assert!(old.kube && old.asks() == Some(Assistant::Claude));
        assert!(old.black_out && !old.preview);
        assert!(old.dock_icon && old.animation == Animation::Fade);
        assert_eq!(old.durations[2], Settings::default().durations[2]);
        prefs.removePersistentDomainForName(&suite);
    }

    #[test]
    fn a_first_start_is_see_through_and_calm() {
        let suite = NSString::from_str(&format!("crust-first-{}", std::process::id()));
        let prefs = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite));
        let new = Settings::first(&prefs.unwrap());
        assert_eq!((new.opacity, new.blur), (0.8, 45.0));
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

    /// Preferences of a test, gone at the end. With a path for a name they stay out of the folder
    /// of the user, where macOS would leave an empty file behind.
    struct Own(Retained<NSUserDefaults>, String);

    impl Own {
        fn new(name: &str) -> Own {
            // The same in every run, because macOS writes an empty file there a moment after the end.
            let name = format!("crust-test-{name}");
            let name = std::env::temp_dir()
                .join(name)
                .to_string_lossy()
                .into_owned();
            let suite = NSString::from_str(&name);
            let prefs = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite));
            Own(prefs.unwrap(), name)
        }

        fn write(&self, key: &str, value: &str) {
            let (key, value) = (NSString::from_str(key), NSString::from_str(value));
            unsafe { self.0.setObject_forKey(Some(&value), &key) };
        }
    }

    impl Drop for Own {
        fn drop(&mut self) {
            let suite = NSString::from_str(&self.1);
            self.0.removePersistentDomainForName(&suite);
        }
    }

    #[test]
    fn a_damaged_theme_takes_nothing_else_with_it() {
        let prefs = Own::new("damaged");
        let mut s = Settings {
            theme_name: "Mine".into(),
            theme: Theme {
                bg: crate::theme::Rgb(1, 2, 3),
                ..Theme::GLAS
            },
            codex_path: "~/codex".into(),
            home_token: true,
            dock_icon: false,
            ..Default::default()
        };
        s.save(&prefs.0);
        assert_eq!(Settings::load(&prefs.0), Some(s.clone()));
        (s.theme_name, s.theme) = ("Glas".into(), Theme::GLAS);
        prefs.write("theme", "nonsense");
        assert_eq!(Settings::load(&prefs.0), Some(s.clone()));
        // Not even a text.
        let (list, key) = (NSArray::<NSString>::new(), NSString::from_str("theme"));
        unsafe { prefs.0.setObject_forKey(Some(&list), &key) };
        assert_eq!(Settings::load(&prefs.0), Some(s));
        prefs.0.removeObjectForKey(&key);
        assert_eq!(Settings::load(&prefs.0), None, "the first start");
    }

    #[test]
    fn a_switch_can_be_a_word() {
        let prefs = Own::new("words");
        Settings::default().save(&prefs.0);
        for (word, on) in [("true", true), ("YES", true), ("1", true), ("false", false)] {
            for key in ["blackOutSecrets", "showBeforeSending", "homeAssistantToken"] {
                prefs.write(key, word);
            }
            let s = Settings::load(&prefs.0).unwrap();
            assert_eq!([s.black_out, s.preview, s.home_token], [on; 3], "{word}");
        }
        prefs.write("checkUpdates", "YES");
        assert!(Settings::first(&prefs.0).check_updates);
    }

    #[test]
    fn a_private_font_is_not_kept() {
        let prefs = Own::new("font");
        let mut s = Settings {
            font: ".AppleSystemUIFont".into(),
            font_size: 12.0,
            ..Default::default()
        };
        s.save(&prefs.0);
        s.font = "Menlo-Regular".into();
        assert_eq!(Settings::load(&prefs.0), Some(s));
    }
}
