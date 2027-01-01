//! Fonts and glyph bitmaps, by way of CoreText.

use std::ffi::c_void;
use std::ptr::{self, NonNull};

use objc2_core_foundation::{
    CFArray, CFAttributedString, CFBoolean, CFDictionary, CFRetained, CFString, CFType, CGSize,
};
use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace, CGContext};
use objc2_core_text::{
    CTFont, CTFontDescriptor, CTFontOrientation, CTFontSymbolicTraits, CTLine, CTRun,
    kCTFontAttributeName, kCTFontCascadeListAttribute, kCTForegroundColorFromContextAttributeName,
};

use crate::boxdraw;

/// Stands in for fonts that are not there.
pub const USUAL: &str = "Menlo-Regular";

/// Whether this is one of the fonts macOS keeps for its own windows. Their names begin with a dot,
/// and most have letters of uneven width, which fall apart in the cells of a terminal.
pub fn is_private(name: &str) -> bool {
    name.starts_with('.')
}

/// Fonts that carry the icons many prompts use. The first one installed serves as a fallback.
const ICON_FONTS: [&str; 5] = [
    "SymbolsNFM",
    "JetBrainsMonoNLNFM-Regular",
    "JetBrainsMonoNFM-Regular",
    "HackNFM-Regular",
    "MesloLGSNFM-Regular",
];

/// A rendered character. `left` and `top` place it relative to the upper left corner of its cell.
pub struct Bitmap {
    pub width: usize,
    pub height: usize,
    pub left: i32,
    pub top: i32,
    /// One coverage byte per pixel, or four bytes (BGRA, premultiplied) if `colored`.
    pub data: Vec<u8>,
    pub colored: bool,
}

pub struct FontSet {
    /// Regular, bold, italic, bold italic.
    faces: [CFRetained<CTFont>; 4],
    pub cell_width: usize,
    pub cell_height: usize,
    baseline: i32,
    pub underline: usize,
}

impl FontSet {
    /// `size` is in pixels. An unknown name falls back to Menlo, and so does a private one.
    pub fn new(name: &str, size: f64) -> FontSet {
        let regular = load(name, size);
        let styled = |traits| {
            unsafe { regular.copy_with_symbolic_traits(0.0, ptr::null(), traits, traits) }
                .unwrap_or_else(|| regular.clone())
        };
        let bold = CTFontSymbolicTraits::TraitBold;
        let italic = CTFontSymbolicTraits::TraitItalic;
        let faces = [
            regular.clone(),
            styled(bold),
            styled(italic),
            styled(bold | italic),
        ];

        let (ascent, descent, leading) =
            unsafe { (regular.ascent(), regular.descent(), regular.leading()) };
        let height = (ascent + descent + leading).ceil().max(1.0);
        FontSet {
            cell_width: advance(&regular, 'M').round().max(1.0) as usize,
            cell_height: height as usize,
            baseline: (ascent + leading / 2.0).round() as i32,
            underline: unsafe { regular.underline_thickness() }.round().max(1.0) as usize,
            faces,
        }
    }

    /// Top of the underline, measured from the top of the cell.
    pub fn underline_top(&self) -> usize {
        let below = (self.cell_height as i32 - self.baseline).max(0) as usize;
        self.cell_height - below + (below / 3).max(1)
    }

    pub fn strikeout_top(&self) -> usize {
        (self.baseline as f32 * 0.68) as usize
    }

    /// Renders `text`, one character with its combining marks, into a cell `cells` wide. `None`
    /// means there is nothing to see, as with a space.
    pub fn render(&self, text: &str, bold: bool, italic: bool, cells: usize) -> Option<Bitmap> {
        let first = text.chars().next()?;
        let (cw, ch) = (self.cell_width, self.cell_height);
        if let Some(data) = boxdraw::glyph(first, cw, ch) {
            return Some(Bitmap {
                width: cw,
                height: ch,
                left: 0,
                top: 0,
                data,
                colored: false,
            });
        }

        let line = layout(text, &self.faces[bold as usize | (italic as usize) << 1])?;
        let (colored, own_font) = inspect(&line, &self.faces);

        let mut scratch = [0u8; 4];
        let bounds = unsafe {
            let ctx = context(&mut scratch, 1, 1, false)?;
            line.image_bounds(Some(&ctx))
        };
        if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
            return None;
        }

        // Icons and emoji from other fonts can be larger than the cell. Shrink those to fit.
        let room = (cells * cw) as f64;
        let scale = if own_font {
            1.0
        } else {
            let slack = if colored { 1.0 } else { 1.15 };
            (room * slack / bounds.size.width)
                .min(ch as f64 / bounds.size.height)
                .min(1.0)
        };
        let x0 = (bounds.origin.x * scale).floor() as i32 - 1;
        let y0 = (bounds.origin.y * scale).floor() as i32 - 1;
        let x1 = ((bounds.origin.x + bounds.size.width) * scale).ceil() as i32 + 1;
        let y1 = ((bounds.origin.y + bounds.size.height) * scale).ceil() as i32 + 1;
        let (width, height) = ((x1 - x0) as usize, (y1 - y0) as usize);

        let mut data = vec![0u8; width * height * if colored { 4 } else { 1 }];
        unsafe {
            let ctx = context(&mut data, width, height, colored)?;
            CGContext::set_should_smooth_fonts(Some(&ctx), false);
            CGContext::set_gray_fill_color(Some(&ctx), 1.0, 1.0);
            CGContext::translate_ctm(Some(&ctx), -x0 as f64, -y0 as f64);
            CGContext::scale_ctm(Some(&ctx), scale, scale);
            CGContext::set_text_position(Some(&ctx), 0.0, 0.0);
            line.draw(&ctx);
        }

        let mut top = self.baseline - y1;
        if scale < 1.0 {
            // A shrunken glyph would hang on the baseline, the middle of the cell looks better.
            top = (ch as i32 - height as i32) / 2;
        }
        Some(Bitmap {
            width,
            height,
            left: x0,
            top,
            data,
            colored,
        })
    }
}

fn load(name: &str, size: f64) -> CFRetained<CTFont> {
    let find = |name: &str| unsafe {
        let font = CTFont::with_name(&CFString::from_str(name), size, ptr::null());
        // CoreText answers with some other font instead of failing.
        let found =
            font.post_script_name().to_string() == name || font.family_name().to_string() == name;
        found.then_some(font)
    };
    let wanted = Some(name).filter(|name| !is_private(name));
    let font = wanted.and_then(find).unwrap_or_else(|| unsafe {
        CTFont::with_name(&CFString::from_static_str(USUAL), size, ptr::null())
    });
    let Some(icons) = ICON_FONTS.iter().find_map(|n| find(n)) else {
        return font;
    };

    unsafe {
        let list = CFArray::from_objects(&[&*icons.font_descriptor()]);
        let attributes = CFDictionary::<CFString, CFType>::from_slices(
            &[kCTFontCascadeListAttribute],
            &[list.as_ref()],
        );
        let descriptor: CFRetained<CTFontDescriptor> = font
            .font_descriptor()
            .copy_with_attributes(attributes.as_opaque());
        CTFont::with_font_descriptor(&descriptor, size, ptr::null())
    }
}

fn advance(font: &CTFont, c: char) -> f64 {
    let (mut unit, mut glyph) = (c as u16, 0u16);
    let mut size = CGSize::ZERO;
    unsafe {
        font.glyphs_for_characters(NonNull::from(&mut unit), NonNull::from(&mut glyph), 1);
        font.advances_for_glyphs(
            CTFontOrientation::Horizontal,
            NonNull::from(&mut glyph),
            &mut size,
            1,
        )
    }
}

fn layout(text: &str, font: &CTFont) -> Option<CFRetained<CTLine>> {
    unsafe {
        let attributes = CFDictionary::<CFString, CFType>::from_slices(
            &[
                kCTFontAttributeName,
                kCTForegroundColorFromContextAttributeName,
            ],
            &[font.as_ref(), CFBoolean::new(true).as_ref()],
        );
        let string = CFAttributedString::new(
            None,
            Some(&CFString::from_str(text)),
            Some(attributes.as_opaque()),
        )?;
        Some(CTLine::with_attributed_string(&string))
    }
}

/// Whether the line contains color glyphs, and whether it got by without a fallback font.
fn inspect(line: &CTLine, faces: &[CFRetained<CTFont>]) -> (bool, bool) {
    let (mut colored, mut own) = (false, true);
    unsafe {
        let runs = line.glyph_runs();
        for run in runs.cast_unchecked::<CTRun>().iter() {
            let attributes = run.attributes();
            let attributes = attributes.cast_unchecked::<CFString, CFType>();
            let Some(value) = attributes.get(kCTFontAttributeName) else {
                continue;
            };
            let Some(font) = value.downcast_ref::<CTFont>() else {
                continue;
            };
            colored |= font
                .symbolic_traits()
                .contains(CTFontSymbolicTraits::TraitColorGlyphs);
            let name = font.post_script_name();
            own &= faces.iter().any(|f| f.post_script_name() == name);
        }
    }
    (colored, own)
}

/// A context that draws into `data`: gray for coverage, BGRA for color glyphs.
///
/// # Safety
/// The context must not be used after `data` is gone.
unsafe fn context(
    data: &mut [u8],
    width: usize,
    height: usize,
    colored: bool,
) -> Option<CFRetained<CGContext>> {
    // kCGImageAlphaNone, or premultiplied first in little endian order.
    let (space, info, bytes) = if colored {
        (CGColorSpace::new_device_rgb(), 2 | 2 << 12, 4)
    } else {
        (CGColorSpace::new_device_gray(), 0, 1)
    };
    let out = data.as_mut_ptr().cast::<c_void>();
    unsafe { CGBitmapContextCreate(out, width, height, 8, width * bytes, space.as_deref(), info) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_follows_the_font() {
        let small = FontSet::new("Menlo-Regular", 22.0);
        let large = FontSet::new("Menlo-Regular", 44.0);
        assert_eq!((small.cell_width, small.cell_height), (13, 26));
        assert!(large.cell_width > small.cell_width * 2 - 2);
        assert!(small.underline_top() + small.underline <= small.cell_height);
    }

    #[test]
    fn unknown_fonts_fall_back_to_menlo() {
        let (a, b) = (
            FontSet::new("Does Not Exist", 22.0),
            FontSet::new("Menlo-Regular", 22.0),
        );
        assert_eq!((a.cell_width, a.cell_height), (b.cell_width, b.cell_height));
    }

    #[test]
    fn renders_text_and_skips_blanks() {
        let f = FontSet::new("Menlo-Regular", 22.0);
        assert!(f.render(" ", false, false, 1).is_none());
        let a = f.render("A", false, false, 1).unwrap();
        assert!(!a.colored && a.data.iter().any(|&v| v > 200));
        assert!(a.top >= 0 && a.top as usize + a.height <= f.cell_height + 2);
        let bold = f.render("A", true, false, 1).unwrap();
        let ink = |b: &Bitmap| b.data.iter().map(|&v| v as u32).sum::<u32>();
        assert!(ink(&bold) > ink(&a));
    }

    #[test]
    fn combining_marks_and_fallback_fonts() {
        let f = FontSet::new("Menlo-Regular", 22.0);
        let (plain, marked) = (
            f.render("e", false, false, 1).unwrap(),
            f.render("e\u{301}", false, false, 1).unwrap(),
        );
        assert!(marked.height > plain.height);
        assert!(f.render("漢", false, false, 2).is_some());
        assert!(f.render("❯", false, false, 1).is_some());
    }

    #[test]
    fn emoji_are_colored_and_fit_two_cells() {
        let f = FontSet::new("Menlo-Regular", 22.0);
        let e = f.render("🚀", false, false, 2).unwrap();
        assert!(e.colored);
        assert!(e.width <= 2 * f.cell_width + 3 && e.height <= f.cell_height + 3);
        assert!(e.data.chunks(4).any(|p| p[3] > 200 && p[0] != p[2]));
    }

    #[test]
    fn private_fonts_fall_back_to_menlo() {
        let menlo = FontSet::new(USUAL, 22.0);
        let widths = |f: &FontSet| ["i", "W"].map(|c| f.render(c, false, false, 1).unwrap().width);
        for name in [".AppleSystemUIFont", ".SFNS-Regular"] {
            let font = FontSet::new(name, 22.0);
            assert_eq!(font.cell_width, menlo.cell_width, "{name}");
            assert_eq!(widths(&font), widths(&menlo), "{name}");
        }
    }
}
