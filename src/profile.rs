//! Takes over colors, font and transparency from iTerm2 and Terminal.
//!
//! A `.zshrc` only says "yellow". Which yellow that is has always been up to the terminal, so the
//! real colors have to come from the profile of the terminal used before.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, ClassType};
use objc2_app_kit::{NSColor, NSColorSpace, NSFont};
use objc2_foundation::{
    NSArray, NSData, NSDictionary, NSKeyedUnarchiver, NSNumber, NSString, NSUserDefaults,
};

use crate::theme::{Rgb, Theme};

type Dict = NSDictionary<NSString, AnyObject>;

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub name: String,
    pub theme: Theme,
    pub font: Option<(String, f64)>,
    pub opacity: Option<f64>,
    pub blur: Option<f64>,
}

/// The default profile of iTerm2, else the one of Terminal.
pub fn installed() -> Option<Profile> {
    iterm_default().or_else(terminal_default)
}

/// Reads an exported `.itermcolors` or `.terminal` file.
pub fn from_file(path: &str) -> Option<Profile> {
    #[allow(deprecated)] // The replacement only reads dictionaries with typed values.
    let dict: Retained<Dict> =
        unsafe { NSDictionary::dictionaryWithContentsOfFile(&NSString::from_str(path)) }?;
    let name = std::path::Path::new(path)
        .file_stem()?
        .to_string_lossy()
        .into_owned();
    if dict
        .objectForKey(&NSString::from_str("Background Color"))
        .is_some()
    {
        from_iterm(&dict, name)
    } else {
        from_terminal(&dict, name)
    }
}

fn preferences(app: &str) -> Option<Retained<NSUserDefaults>> {
    NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&NSString::from_str(app)))
}

fn iterm_default() -> Option<Profile> {
    let prefs = preferences("com.googlecode.iterm2")?;
    let default = prefs.stringForKey(&NSString::from_str("Default Bookmark Guid"))?;
    let profiles = prefs.objectForKey(&NSString::from_str("New Bookmarks"))?;
    let profiles: Retained<NSArray<AnyObject>> = downcast_array(profiles)?;
    for profile in profiles.iter() {
        let Some(profile) = as_dict(&profile) else {
            continue;
        };
        if string(&profile, "Guid").as_deref() == Some(&default.to_string()) {
            let name = string(&profile, "Name").unwrap_or_else(|| "iTerm2".into());
            return from_iterm(&profile, name);
        }
    }
    None
}

fn terminal_default() -> Option<Profile> {
    let prefs = preferences("com.apple.Terminal")?;
    let name = prefs.stringForKey(&NSString::from_str("Default Window Settings"))?;
    let all = prefs.dictionaryForKey(&NSString::from_str("Window Settings"))?;
    let profile = as_dict(&*all.objectForKey(&name)?)?;
    from_terminal(&profile, name.to_string())
}

fn from_iterm(dict: &Dict, name: String) -> Option<Profile> {
    // Profiles with separate light and dark colors keep the dark ones under their own names.
    let split = number(dict, "Use Separate Colors for Light and Dark Mode") == Some(1.0);
    let color = |key: &str| {
        let dark = split
            .then(|| iterm_color(dict, &format!("{key} (Dark)")))
            .flatten();
        dark.or_else(|| iterm_color(dict, key))
    };
    let mut theme = Theme {
        bg: color("Background Color")?,
        ..Theme::GLAS
    };
    theme.fg = color("Foreground Color")?;
    theme.cursor = color("Cursor Color").unwrap_or(theme.fg);
    theme.selection = color("Selection Color").unwrap_or(theme.selection);
    for (i, slot) in theme.ansi.iter_mut().enumerate() {
        *slot = color(&format!("Ansi {i} Color")).unwrap_or(*slot);
    }

    // "Menlo-Regular 12"
    let font = string(dict, "Normal Font").and_then(|f| {
        let (name, size) = f.rsplit_once(' ')?;
        Some((name.to_string(), size.parse().ok()?))
    });
    let blur_on = number(dict, "Blur").map(|b| b != 0.0);
    Some(Profile {
        name,
        theme,
        font,
        opacity: number(dict, "Transparency").map(|t| 1.0 - t),
        blur: blur_on.map(|on| {
            if on {
                number(dict, "Blur Radius").unwrap_or(20.0)
            } else {
                0.0
            }
        }),
    })
}

fn iterm_color(dict: &Dict, key: &str) -> Option<Rgb> {
    let c = as_dict(&*dict.objectForKey(&NSString::from_str(key))?)?;
    let part = |name: &str| number(&c, &format!("{name} Component"));
    let (r, g, b) = (part("Red")?, part("Green")?, part("Blue")?);
    let color = match string(&c, "Color Space").as_deref() {
        Some("sRGB") => NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, 1.0),
        Some("P3") => NSColor::colorWithDisplayP3Red_green_blue_alpha(r, g, b, 1.0),
        _ => NSColor::colorWithCalibratedRed_green_blue_alpha(r, g, b, 1.0),
    };
    Some(to_rgb(&color)?.0)
}

fn from_terminal(dict: &Dict, name: String) -> Option<Profile> {
    let color = |key: &str| {
        let data = dict
            .objectForKey(&NSString::from_str(key))?
            .downcast::<NSData>()
            .ok()?;
        to_rgb(&*unarchive::<NSColor>(&data)?)
    };
    let (bg, opacity) = color("BackgroundColor")?;
    let mut theme = Theme { bg, ..Theme::GLAS };
    if let Some((c, _)) = color("TextColor") {
        theme.fg = c;
    }
    theme.cursor = color("CursorColor").map_or(theme.fg, |c| c.0);
    theme.selection = color("SelectionColor").map_or(theme.selection, |c| c.0);
    const NAMES: [&str; 8] = [
        "Black", "Red", "Green", "Yellow", "Blue", "Magenta", "Cyan", "White",
    ];
    for (i, slot) in theme.ansi.iter_mut().enumerate() {
        let bright = if i < 8 { "" } else { "Bright" };
        *slot = color(&format!("ANSI{bright}{}Color", NAMES[i % 8])).map_or(*slot, |c| c.0);
    }

    let font = dict
        .objectForKey(&NSString::from_str("Font"))
        .and_then(|o| o.downcast::<NSData>().ok())
        .and_then(|data| unarchive::<NSFont>(&data))
        .map(|f| (f.fontName().to_string(), f.pointSize()));
    Some(Profile {
        name,
        theme,
        font,
        opacity: Some(opacity),
        // Terminal counts from 0 to 1, the window server in pixels.
        blur: number(dict, "BackgroundBlur").map(|b| b * 40.0),
    })
}

/// Converts to sRGB and splits off the opacity.
fn to_rgb(color: &NSColor) -> Option<(Rgb, f64)> {
    let c = color.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    let byte = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let rgb = Rgb(
        byte(c.redComponent()),
        byte(c.greenComponent()),
        byte(c.blueComponent()),
    );
    Some((rgb, c.alphaComponent()))
}

fn unarchive<T: ClassType + objc2::DowncastTarget>(data: &NSData) -> Option<Retained<T>> {
    unsafe { NSKeyedUnarchiver::unarchivedObjectOfClass_fromData_error(T::class(), data) }
        .ok()?
        .downcast::<T>()
        .ok()
}

fn as_dict(object: &AnyObject) -> Option<Retained<Dict>> {
    let dict = object.downcast_ref::<NSDictionary>()?;
    // Property lists only allow strings as keys.
    Some(unsafe { Retained::cast_unchecked(objc2::Message::retain(dict)) })
}

fn downcast_array(object: Retained<AnyObject>) -> Option<Retained<NSArray<AnyObject>>> {
    object.downcast::<NSArray>().ok()
}

fn string(dict: &Dict, key: &str) -> Option<String> {
    let value = dict.objectForKey(&NSString::from_str(key))?;
    value.downcast_ref::<NSString>().map(|s| s.to_string())
}

fn number(dict: &Dict, key: &str) -> Option<f64> {
    let value = dict.objectForKey(&NSString::from_str(key))?;
    value.downcast_ref::<NSNumber>().map(|n| n.doubleValue())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(name: &str, entries: &str) -> String {
        let path = std::env::temp_dir().join(format!("{}-{name}", std::process::id()));
        let text =
            format!("<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>{entries}</dict></plist>");
        std::fs::write(&path, text).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn color(key: &str, r: f64, g: f64, b: f64) -> String {
        format!(
            "<key>{key}</key><dict><key>Color Space</key><string>sRGB</string>\
             <key>Red Component</key><real>{r}</real><key>Green Component</key><real>{g}</real>\
             <key>Blue Component</key><real>{b}</real></dict>"
        )
    }

    #[test]
    fn reads_iterm_colors() {
        let path = write(
            "a.itermcolors",
            &[
                color("Background Color", 0.0, 0.0, 0.2),
                color("Foreground Color", 1.0, 1.0, 1.0),
                color("Ansi 1 Color", 1.0, 0.0, 0.0),
            ]
            .concat(),
        );
        let p = from_file(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(p.theme.bg, Rgb(0, 0, 51));
        assert_eq!(
            p.theme.cursor,
            Rgb(255, 255, 255),
            "falls back to the text color"
        );
        assert_eq!(p.theme.ansi[1], Rgb(255, 0, 0));
        assert_eq!((p.font, p.opacity, p.blur), (None, None, None));
    }

    #[test]
    fn reads_a_whole_iterm_profile() {
        let path = write(
            "b.itermcolors",
            &[
                color("Background Color", 1.0, 1.0, 1.0),
                color("Background Color (Dark)", 0.0, 0.0, 0.0),
                color("Foreground Color", 0.4, 0.4, 0.4),
                "<key>Use Separate Colors for Light and Dark Mode</key><true/>\
                 <key>Normal Font</key><string>JetBrainsMonoNLNFM-Regular 13</string>\
                 <key>Transparency</key><real>0.25</real><key>Blur</key><true/>\
                 <key>Blur Radius</key><real>12</real>"
                    .into(),
            ]
            .concat(),
        );
        let p = from_file(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(p.theme.bg, Rgb(0, 0, 0));
        assert_eq!(p.font, Some(("JetBrainsMonoNLNFM-Regular".into(), 13.0)));
        assert_eq!((p.opacity, p.blur), (Some(0.75), Some(12.0)));
    }

    #[test]
    fn rejects_other_files() {
        let path = write("c.plist", "<key>Hello</key><string>World</string>");
        assert_eq!(from_file(&path), None);
        std::fs::remove_file(path).unwrap();
        assert_eq!(from_file("/does/not/exist.terminal"), None);
    }
}
