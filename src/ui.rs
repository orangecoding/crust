//! Drawing helpers shared by the tab bar, the status bar and the settings.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::input::Mods;
use crate::theme::{Rgb, Theme};

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

pub fn color(c: Rgb, alpha: f64) -> Retained<NSColor> {
    let part = |v: u8| v as f64 / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(part(c.0), part(c.1), part(c.2), alpha)
}

/// Background of the bars: the terminal's own, moved a little towards the text color, and less
/// transparent so that small text stays readable.
pub fn bar_color(theme: &Theme, opacity: f64) -> Retained<NSColor> {
    color(theme.bg.mix(theme.fg, 0.09), (opacity + 0.12).min(1.0))
}

pub fn font(size: f64, weight: NSFontWeight) -> Retained<NSFont> {
    // Digits of equal width, otherwise the status bar would twitch with every update.
    NSFont::monospacedDigitSystemFontOfSize_weight(size, weight)
}

pub fn text(
    s: &str,
    font: &NSFont,
    color: &NSColor,
    alignment: NSTextAlignment,
) -> Retained<NSAttributedString> {
    let style = NSMutableParagraphStyle::new();
    style.setAlignment(alignment);
    style.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    unsafe {
        let attributes = NSDictionary::<NSAttributedStringKey, AnyObject>::from_slices(
            &[
                NSFontAttributeName,
                NSForegroundColorAttributeName,
                NSParagraphStyleAttributeName,
            ],
            &[font.as_ref(), color.as_ref(), style.as_ref()],
        );
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(s),
            Some(&attributes),
        )
    }
}

/// Draws one line of text, vertically centered in the rectangle.
pub fn draw_text(
    s: &str,
    font: &NSFont,
    color: &NSColor,
    alignment: NSTextAlignment,
    area: NSRect,
) {
    let string = text(s, font, color, alignment);
    let height = string.size().height;
    let y = area.origin.y + (area.size.height - height) / 2.0;
    string.drawInRect(rect(area.origin.x, y, area.size.width, height));
}

/// A tinted SF Symbol.
pub fn symbol(name: &str, size: f64, color: &NSColor) -> Option<Retained<NSImage>> {
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        None,
    )?;
    let look = NSImageSymbolConfiguration::configurationWithPointSize_weight(size, unsafe {
        NSFontWeightRegular
    });
    let tint =
        NSImageSymbolConfiguration::configurationWithPaletteColors(&NSArray::from_slice(&[color]));
    image.imageWithSymbolConfiguration(&look.configurationByApplyingConfiguration(&tint))
}

pub fn mods(event: &NSEvent) -> Mods {
    let f = event.modifierFlags();
    Mods {
        shift: f.contains(NSEventModifierFlags::Shift),
        ctrl: f.contains(NSEventModifierFlags::Control),
        alt: f.contains(NSEventModifierFlags::Option),
        cmd: f.contains(NSEventModifierFlags::Command),
    }
}

/// Asks before something that cannot be undone. Returns true if the user agrees.
pub fn confirm(mtm: MainThreadMarker, question: &str, detail: &str, button: &str) -> bool {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(question));
    alert.setInformativeText(&NSString::from_str(detail));
    alert.addButtonWithTitle(&NSString::from_str(button));
    alert.addButtonWithTitle(ns_string!("Cancel"));
    alert.runModal() == NSAlertFirstButtonReturn
}

pub fn inform(mtm: MainThreadMarker, message: &str, detail: &str) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(message));
    alert.setInformativeText(&NSString::from_str(detail));
    alert.runModal();
}
