//! Explains what Home Assistant needs before it can answer: an assistant, and devices that are
//! exposed to it. The pictures show its public demo (demo.home-assistant.io, Apache-2.0), so
//! nobody's home is in them.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{AnyThread, MainThreadMarker, sel};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::ui::rect;

const WIDTH: f64 = 460.0;
const MARGIN: f64 = 16.0;
/// The rest can be scrolled to.
const HEIGHT: f64 = 540.0;
/// Between two parts, and what a title gets on top of that.
const GAP: f64 = 10.0;
const ABOVE: f64 = 8.0;

/// The same for a light and a dark window. Twice as large as it is shown.
struct Picture {
    light: &'static [u8],
    dark: &'static [u8],
}

macro_rules! picture {
    ($name:literal) => {
        Picture {
            light: include_bytes!(concat!("../resources/help/", $name, "-light.png")),
            dark: include_bytes!(concat!("../resources/help/", $name, "-dark.png")),
        }
    };
}

static ASSISTANTS: Picture = picture!("assistants");
static ADD: Picture = picture!("add");
static EXPOSE: Picture = picture!("expose");

impl Picture {
    fn image(&self, is_dark: bool) -> Option<Retained<NSImage>> {
        let data = NSData::with_bytes(if is_dark { self.dark } else { self.light });
        let image = NSImage::initWithData(NSImage::alloc(), &data)?;
        let pixels = image.representations().firstObject()?;
        let size = (pixels.pixelsWide() as f64, pixels.pixelsHigh() as f64);
        image.setSize(NSSize::new(size.0 / 2.0, size.1 / 2.0));
        Some(image)
    }
}

enum Part {
    Title(&'static str),
    Text(&'static str),
    Picture(&'static Picture, &'static str),
    Button(&'static str, Sel),
    Small(&'static str),
}

fn parts() -> [Part; 15] {
    [
        Part::Text(
            "Crust hands your sentence to a voice assistant in your Home Assistant. So there has to be one, and it has to know your devices. You do this once, in the browser and as an administrator.",
        ),
        Part::Title("1. Have an assistant"),
        Part::Text(
            "It is under Settings, “Voice assistants”. Most installations come with one called “Home Assistant”, and that is enough to begin. For another one, click “Add assistant”:",
        ),
        Part::Picture(
            &ASSISTANTS,
            "The list of assistants, with “Add assistant” marked",
        ),
        Part::Text(
            "Give it a name and your language. The conversation agent is the part that understands you. “Home Assistant” knows simple commands, such as “Turn on the light in the kitchen”. Claude, ChatGPT and others also understand everything else, once you have added their integration.",
        ),
        Part::Picture(&ADD, "The name, the language and the conversation agent"),
        Part::Text(
            "Speech-to-text and text-to-speech can stay at “None”, because Crust neither listens nor speaks. Then click “Create”.",
        ),
        Part::Button("Open Voice Assistants", sel!(openAssistants:)),
        Part::Title("2. Give it the star"),
        Part::Text(
            "Crust takes the one with the star. If you have several, click the three dots next to yours and choose “Set as preferred”.",
        ),
        Part::Title("3. Expose your devices"),
        Part::Text(
            "The assistant only sees what you expose to it. Click “Expose entities”, tick the devices you want to talk about, and confirm:",
        ),
        Part::Picture(
            &EXPOSE,
            "Three lights are ticked, and “Expose 3 entities” is marked",
        ),
        Part::Button("Open Exposed Devices", sel!(openExposed:)),
        Part::Small(
            "Lights, switches, covers and the like are exposed by themselves when you add them, unless “Expose new entities” is off. Locks, alarm systems and scripts never are. If the answer is that there is no such device, it is missing here or has another name.",
        ),
    ]
}

/// `target` gets the clicks on the buttons. Without an address there is nothing to open.
pub fn popover(
    target: &AnyObject,
    has_address: bool,
    is_dark: bool,
    mtm: MainThreadMarker,
) -> Retained<NSPopover> {
    let root = NSView::new(mtm);
    let inner = WIDTH - 2.0 * MARGIN;
    // From the bottom to the top.
    let mut y = MARGIN;
    let mut add = |view: &NSView, size: NSSize, above: f64| {
        view.setFrame(rect(MARGIN, y, size.width, size.height));
        root.addSubview(view);
        y += size.height + GAP + above;
    };
    let text = |text: &str, font: &NSFont| {
        let l = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
        l.setFont(Some(font));
        let room = NSRect::new(NSPoint::ZERO, NSSize::new(inner, 1000.0));
        let height = l.cell().map_or(0.0, |c| c.cellSizeForBounds(room).height);
        (l, NSSize::new(inner, height.ceil()))
    };
    for part in parts().iter().rev() {
        match part {
            Part::Title(title) => {
                let (l, size) = text(title, &NSFont::boldSystemFontOfSize(13.0));
                add(&l, size, ABOVE);
            }
            Part::Text(words) => {
                let (l, size) = text(words, &NSFont::systemFontOfSize(12.0));
                add(&l, size, 0.0);
            }
            Part::Small(words) => {
                let (l, size) = text(words, &NSFont::systemFontOfSize(11.0));
                l.setTextColor(Some(&NSColor::secondaryLabelColor()));
                add(&l, size, 0.0);
            }
            Part::Picture(picture, description) => {
                let Some(image) = picture.image(is_dark) else {
                    continue;
                };
                image.setAccessibilityDescription(Some(&NSString::from_str(description)));
                let view = NSImageView::imageViewWithImage(&image, mtm);
                view.setWantsLayer(true);
                if let Some(layer) = view.layer() {
                    layer.setCornerRadius(8.0);
                    layer.setMasksToBounds(true);
                    layer.setBorderWidth(1.0);
                    let ink = if is_dark { 1.0 } else { 0.0 };
                    let line = NSColor::colorWithWhite_alpha(ink, 0.15);
                    layer.setBorderColor(Some(&line.CGColor()));
                }
                add(&view, image.size(), 0.0);
            }
            Part::Button(title, action) => {
                let title = NSString::from_str(title);
                // SAFETY: The settings have both actions.
                let b = unsafe {
                    NSButton::buttonWithTitle_target_action(
                        &title,
                        Some(target),
                        Some(*action),
                        mtm,
                    )
                };
                b.setEnabled(has_address);
                b.sizeToFit();
                add(&b, b.frame().size, 0.0);
            }
        }
    }
    let whole = NSSize::new(WIDTH, y - GAP + MARGIN);
    root.setFrameSize(whole);

    let size = NSSize::new(WIDTH, whole.height.min(HEIGHT));
    let scroll = NSScrollView::new(mtm);
    scroll.setFrameSize(size);
    scroll.setDrawsBackground(false);
    scroll.setHasVerticalScroller(true);
    scroll.setDocumentView(Some(&root));
    root.scrollPoint(NSPoint::new(0.0, whole.height));

    let controller = NSViewController::new(mtm);
    controller.setView(&scroll);
    let help = NSPopover::new(mtm);
    help.setContentViewController(Some(&controller));
    help.setContentSize(size);
    help.setBehavior(NSPopoverBehavior::Transient);
    help
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_all_pictures() {
        for picture in [&ASSISTANTS, &ADD, &EXPOSE] {
            assert_ne!(picture.light, picture.dark);
            for is_dark in [false, true] {
                let size = picture.image(is_dark).unwrap().size();
                assert_eq!(size.width, WIDTH - 2.0 * MARGIN);
                assert!(size.height < HEIGHT, "fits without scrolling");
            }
        }
    }
}
