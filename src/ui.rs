//! Drawing helpers shared by the tab bar, the status bar and the settings.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::input::Mods;
use crate::markdown::Span;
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

/// The height a text takes in a column.
pub fn height_of(text: &NSAttributedString, width: f64) -> f64 {
    let room = NSSize::new(width.max(1.0), 1.0e6);
    let options = NSStringDrawingOptions::UsesLineFragmentOrigin;
    text.boundingRectWithSize_options(room, options)
        .size
        .height
        .ceil()
}

/// How a paragraph looks.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub size: f64,
    pub strong: bool,
    /// Room above it, and between its lines.
    pub above: f64,
    pub spacing: f64,
}

/// A paragraph without a line break at its end, and where each of the pieces went.
pub fn paragraph(
    is_item: bool,
    spans: &[Span],
    look: Look,
    color: &NSColor,
) -> (Retained<NSMutableAttributedString>, Vec<NSRange>) {
    let style = NSMutableParagraphStyle::new();
    style.setParagraphSpacingBefore(look.above);
    style.setLineSpacing(look.spacing);
    let whole = NSMutableAttributedString::new();
    if is_item {
        const INDENT: f64 = 14.0;
        let stop = unsafe {
            NSTextTab::initWithTextAlignment_location_options(
                NSTextTab::alloc(),
                NSTextAlignment::Left,
                INDENT,
                &NSDictionary::new(),
            )
        };
        style.setTabStops(Some(&NSArray::from_retained_slice(&[stop])));
        style.setHeadIndent(INDENT);
        let dot = NSFont::systemFontOfSize(look.size);
        whole.appendAttributedString(&text("•\t", &dot, color, NSTextAlignment::Left));
    }
    let mut ranges = Vec::new();
    for span in spans {
        let (regular, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightSemibold) };
        let weight = if look.strong || span.bold {
            semibold
        } else {
            regular
        };
        let font = if span.code {
            NSFont::monospacedSystemFontOfSize_weight(look.size - 1.0, weight)
        } else {
            NSFont::systemFontOfSize_weight(look.size, weight)
        };
        let piece = text(&span.text, &font, color, NSTextAlignment::Left);
        ranges.push(NSRange::new(whole.length(), piece.length()));
        whole.appendAttributedString(&piece);
    }
    let all = NSRange::new(0, whole.length());
    // SAFETY: The attribute gets a value of the type it is documented with.
    unsafe { whole.addAttribute_value_range(NSParagraphStyleAttributeName, &style, all) };
    (whole, ranges)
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

/// The sign of the line that asks: three prompts, one after the other.
pub fn draw_chevrons(area: NSRect, colors: [&NSColor; 3]) {
    let unit = area.size.height / 18.0;
    let y = area.origin.y + area.size.height / 2.0;
    for (i, color) in colors.into_iter().enumerate() {
        let x = area.origin.x + (2.0 + 7.0 * i as f64) * unit;
        draw_chevron(NSPoint::new(x, y), unit, color);
    }
}

/// One of them. `at` is the middle of its left side.
pub fn draw_chevron(at: NSPoint, unit: f64, color: &NSColor) {
    let path = NSBezierPath::new();
    path.moveToPoint(NSPoint::new(at.x, at.y - 6.0 * unit));
    path.lineToPoint(NSPoint::new(at.x + 5.0 * unit, at.y));
    path.lineToPoint(NSPoint::new(at.x, at.y + 6.0 * unit));
    path.setLineWidth(2.8 * unit);
    path.setLineCapStyle(NSLineCapStyle::Round);
    path.setLineJoinStyle(NSLineJoinStyle::Round);
    color.setStroke();
    path.stroke();
}

/// Lets a view know where the mouse is.
pub fn track(view: &NSView) {
    for area in view.trackingAreas() {
        // The others are its tooltips.
        let owner = area.owner();
        if owner.is_some_and(|o| std::ptr::eq(&*o, (view as *const NSView).cast())) {
            view.removeTrackingArea(&area);
        }
    }
    let options = NSTrackingAreaOptions::MouseEnteredAndExited
        | NSTrackingAreaOptions::MouseMoved
        | NSTrackingAreaOptions::ActiveInKeyWindow
        | NSTrackingAreaOptions::InVisibleRect;
    // SAFETY: The view has the methods for these events, and it owns the area.
    let area = unsafe {
        NSTrackingArea::initWithRect_options_owner_userInfo(
            NSTrackingArea::alloc(),
            view.bounds(),
            options,
            Some(view),
            None,
        )
    };
    view.addTrackingArea(&area);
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

/// Whether it is Command with this letter and without Shift. A layout without Latin letters, like
/// the Russian one, still has them for Command, which is also where the menus find theirs.
pub fn is_command(event: &NSEvent, letter: &str) -> bool {
    let m = mods(event);
    let typed = event.charactersByApplyingModifiers(NSEventModifierFlags::Command);
    m.cmd && !m.shift && typed.is_some_and(|c| c.to_string() == letter)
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
