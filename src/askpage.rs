//! The page above the hints of the line that asks: the question, the answer with its code and
//! commands, or the text that would be sent. It scrolls if it gets too long.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::ptr::NonNull;
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObjectProtocol};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::links::{self, Target};
use crate::markdown::{Block, Span};
use crate::secrets::BLACK;
use crate::syntax;
use crate::theme::{Rgb, Theme};
use crate::ui::{self, Look, color, paragraph, rect};
use crate::verdict::Verdict;

/// Between two pieces.
const GAP: f64 = 12.0;
/// In front of a box, which belongs to what is above it.
const GAP_BOX: f64 = 8.0;
/// Around the text in a box.
const PADDING: (f64, f64) = (14.0, 11.0);
/// Longer lines are hard to read.
const WIDEST: f64 = 820.0;
/// Width of the sign with the gap behind it.
pub const SIGN: f64 = 34.0;
/// Height of the row with the keys.
pub const HINTS: f64 = 22.0;

/// The colors of the panel, made from those of the terminal.
#[derive(Clone)]
pub struct Colors {
    pub text: Retained<NSColor>,
    /// Hints and what else is not as important.
    pub light: Retained<NSColor>,
    pub grey: Retained<NSColor>,
    /// The terminal in the panel: code and commands.
    pub paper: Retained<NSColor>,
    pub key: Retained<NSColor>,
    pub edge: Retained<NSColor>,
    pub line: Retained<NSColor>,
    pub red: Retained<NSColor>,
    pub yellow: Retained<NSColor>,
    pub green: Retained<NSColor>,
    pub blue: Retained<NSColor>,
    /// Names and the like in the middle of a sentence.
    pub name: Retained<NSColor>,
    theme: Theme,
}

impl Colors {
    pub fn new(theme: &Theme) -> Colors {
        let mixed = |amount| color(theme.bg.mix(theme.fg, amount), 1.0);
        let ansi = |i: usize| color(theme.ansi[i], 1.0);
        Colors {
            text: mixed(1.0),
            light: mixed(0.83),
            grey: mixed(0.67),
            paper: color(theme.bg, 0.85),
            key: mixed(0.21),
            edge: mixed(0.27),
            line: color(theme.bg.mix(Rgb(0, 0, 0), 0.2), 0.9),
            red: ansi(9),
            yellow: ansi(11),
            green: ansi(10),
            blue: ansi(12),
            name: ansi(14),
            theme: theme.clone(),
        }
    }

    pub fn of(&self, verdict: &Verdict) -> &NSColor {
        if verdict.only_reads() {
            &self.green
        } else {
            &self.red
        }
    }

    /// Those of the sign. `step` counts up while the assistant thinks, and one after the other
    /// lights up. Without anybody to ask it is grey.
    pub fn sign(&self, step: Option<usize>, is_off: bool) -> [Retained<NSColor>; 3] {
        let mut all = [&self.red, &self.yellow, &self.green].map(|c| c.clone());
        if is_off {
            all = [&self.grey, &self.grey, &self.grey].map(|c| c.colorWithAlphaComponent(0.55));
        } else if let Some(step) = step {
            for (i, c) in all.iter_mut().enumerate() {
                if step % 6 != i {
                    *c = c.colorWithAlphaComponent(0.35);
                }
            }
        }
        all
    }
}

/// The keys that do something now, from the right, as many as there is room for. Adds what can be
/// clicked to `areas` and returns where they begin.
pub fn draw_hints<L: AsRef<str>, A: Copy>(
    hints: &[(&str, L, A)],
    place: NSRect,
    is_active: bool,
    colors: &Colors,
    areas: &mut Vec<(NSRect, A)>,
) -> f64 {
    let alpha = if is_active { 1.0 } else { 0.45 };
    let (key_font, font) = (
        ui::font(12.0, unsafe { NSFontWeightSemibold }),
        ui::font(12.0, unsafe { NSFontWeightRegular }),
    );
    let text = colors.text.colorWithAlphaComponent(alpha);
    let light = colors.light.colorWithAlphaComponent(alpha);
    let back = colors.key.colorWithAlphaComponent(alpha);
    let (y, height) = (place.origin.y, place.size.height);
    let mut x = place.origin.x + place.size.width;
    for (key, label, act) in hints.iter().rev() {
        let label = ui::text(label.as_ref(), &font, &light, NSTextAlignment::Left);
        let key = ui::text(key, &key_font, &text, NSTextAlignment::Left);
        let (label_size, key_size) = (label.size(), key.size());
        let key_width = key_size.width.ceil() + 14.0;
        let total = key_width + 7.0 + label_size.width.ceil();
        if x - total < place.origin.x {
            break;
        }
        let start = x - total;
        let cap = rect(start, y, key_width, height);
        back.setFill();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(cap, 5.0, 5.0).fill();
        let middle = |size: NSSize| y + (height - size.height) / 2.0;
        key.drawAtPoint(NSPoint::new(start + 7.0, middle(key_size)));
        label.drawAtPoint(NSPoint::new(start + key_width + 7.0, middle(label_size)));
        areas.push((rect(start, y, total, height), *act));
        x = start - 18.0;
    }
    x + 18.0
}

/// Text that knows its size and what is where in it.
struct Flow {
    /// Owns the rest.
    _storage: Retained<NSTextStorage>,
    manager: Retained<NSLayoutManager>,
    container: Retained<NSTextContainer>,
    size: NSSize,
    links: Vec<(NSRange, Target)>,
}

impl Flow {
    fn new(text: &NSAttributedString, width: f64, links: Vec<(NSRange, Target)>) -> Flow {
        let storage = NSTextStorage::new();
        storage.setAttributedString(text);
        let manager = NSLayoutManager::new();
        let size = NSSize::new(width.max(1.0), 1.0e6);
        let container = NSTextContainer::initWithSize(NSTextContainer::alloc(), size);
        container.setLineFragmentPadding(0.0);
        manager.addTextContainer(&container);
        storage.addLayoutManager(&manager);
        manager.ensureLayoutForTextContainer(&container);
        let size = manager.usedRectForTextContainer(&container).size;
        Flow {
            _storage: storage,
            manager,
            container,
            size: NSSize::new(size.width.ceil(), size.height.ceil()),
            links,
        }
    }

    fn draw(&self, at: NSPoint) {
        let all = self.manager.glyphRangeForTextContainer(&self.container);
        self.manager.drawBackgroundForGlyphRange_atPoint(all, at);
        self.manager.drawGlyphsForGlyphRange_atPoint(all, at);
    }

    /// Where the links are. One that goes on in the next line has an area in each of them, since a
    /// single one would be as wide as the text and cover the words around it.
    fn areas(&self) -> Vec<(NSRect, &Target)> {
        // Nothing is selected.
        let selected = NSRange::new(NSNotFound as usize, 0);
        let mut all = Vec::new();
        for (range, target) in &self.links {
            let glyphs = unsafe {
                self.manager
                    .glyphRangeForCharacterRange_actualCharacterRange(*range, std::ptr::null_mut())
            };
            let areas = Rc::new(RefCell::new(Vec::new()));
            let found = areas.clone();
            let add = RcBlock::new(move |area: NSRect, _: NonNull<Bool>| {
                found.borrow_mut().push(area);
            });
            self.manager
                .enumerateEnclosingRectsForGlyphRange_withinSelectedGlyphRange_inTextContainer_usingBlock(
                    glyphs,
                    selected,
                    &self.container,
                    &add,
                );
            all.extend(areas.take().into_iter().map(|area| (area, target)));
        }
        all
    }
}

enum Kind {
    /// With the sign in front of it.
    Question,
    Text,
    /// A box, for a command with its number and what it does.
    Code(Option<(usize, String, Retained<NSColor>)>),
}

struct Piece {
    kind: Kind,
    flow: Flow,
    /// Top, relative to the page.
    y: f64,
    height: f64,
}

/// What is under the pointer.
pub enum Hit {
    Command(usize),
    Link(Target),
}

#[derive(Default)]
pub struct Ivars {
    pieces: RefCell<Vec<Piece>>,
    colors: RefCell<Option<Colors>>,
    chosen: Cell<Option<usize>>,
    step: Cell<Option<usize>>,
}

define_class!(
    // SAFETY: NSView has no special requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "CrustAskPage"]
    pub struct AskPage;

    unsafe impl NSObjectProtocol for AskPage {}

    impl AskPage {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            self.draw();
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            let hand = NSCursor::pointingHandCursor();
            for area in self.areas() {
                self.addCursorRect_cursor(area.0, &hand);
            }
        }
    }
);

impl AskPage {
    pub fn new(mtm: MainThreadMarker) -> Retained<AskPage> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        unsafe { msg_send![super(this), init] }
    }

    fn fill(&self, width: f64, colors: &Colors, pieces: Vec<(Kind, Flow)>) -> f64 {
        let mut y = 0.0;
        let mut gap = [0.0, 0.0];
        let place = |(kind, flow): (Kind, Flow)| {
            y += gap[matches!(kind, Kind::Code(_)) as usize];
            gap = match kind {
                Kind::Question => [GAP, GAP],
                _ => [GAP, GAP_BOX],
            };
            let height = match kind {
                Kind::Code(_) => flow.size.height + 2.0 * PADDING.1,
                _ => flow.size.height,
            };
            let piece = Piece {
                kind,
                flow,
                y,
                height,
            };
            y += height;
            piece
        };
        let pieces: Vec<Piece> = pieces.into_iter().map(place).collect();
        let height = pieces.last().map_or(0.0, |p| p.y + p.height);
        self.ivars().pieces.replace(pieces);
        self.ivars().colors.replace(Some(colors.clone()));
        self.setFrameSize(NSSize::new(width, height));
        self.setNeedsDisplay(true);
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self);
        }
        height
    }

    /// Shows an answer and returns how high it is. `verdicts` belong to its commands, one by one.
    /// `directory` is where the files are that it talks about.
    pub fn show_answer(
        &self,
        width: f64,
        colors: &Colors,
        question: Option<&str>,
        answer: &[(Block, Vec<Span>)],
        verdicts: &[Verdict],
        directory: Option<&Path>,
    ) -> f64 {
        let look = |strong| Look {
            size: 14.0,
            strong,
            above: 0.0,
            spacing: 4.0,
        };
        let mut pieces = Vec::new();
        if let Some(question) = question {
            let span = Span {
                text: question.into(),
                ..Span::default()
            };
            // The user knows it already. The answer is what counts.
            let (text, _) = paragraph(false, &[span], look(false), &colors.grey);
            pieces.push((Kind::Question, Flow::new(&text, width - SIGN, Vec::new())));
        }
        let mut number = 0;
        for (block, spans) in answer {
            let code = || colored_code(&spans[0], colors);
            let room = width - 2.0 * PADDING.0;
            match block {
                Block::Command => {
                    let verdict = verdicts.get(number).unwrap_or(&Verdict::Unknown);
                    let tag = verdict.text();
                    let room = room - tag_width(&tag) - PADDING.0;
                    let color = Retained::from(colors.of(verdict));
                    let kind = Kind::Code(Some((number, tag, color)));
                    pieces.push((kind, Flow::new(&code(), room, Vec::new())));
                    number += 1;
                }
                Block::Code => {
                    pieces.push((Kind::Code(None), Flow::new(&code(), room, Vec::new())));
                }
                _ => {
                    let look = look(matches!(block, Block::Heading(_)));
                    let is_item = *block == Block::Item;
                    let (text, ranges) = paragraph(is_item, spans, look, &colors.text);
                    for (_, range) in spans.iter().zip(&ranges).filter(|(s, _)| s.code) {
                        tint(&text, *range, &colors.name);
                    }
                    let links = find_links(spans, &ranges, directory);
                    for (range, _) in &links {
                        underline(&text, *range, &colors.blue);
                    }
                    let flow = Flow::new(&text, width.min(WIDEST), links);
                    pieces.push((Kind::Text, flow));
                }
            }
        }
        self.fill(width, colors, pieces)
    }

    /// Shows what would be sent, exactly as it is, and returns how high that is. `rules` is where
    /// those begin, if there are any.
    pub fn show_message(
        &self,
        width: f64,
        colors: &Colors,
        message: &str,
        rules: Option<usize>,
    ) -> f64 {
        let text = code_text(message, 12.0, &colors.text);
        let tint = |range: NSRange, color: &NSColor| tint(&text, range, color);
        // The rules are always the same, and not what one wants to look at.
        if let Some((above, rules)) = rules.and_then(|at| message.split_at_checked(at)) {
            let length = |text: &str| text.encode_utf16().count();
            tint(NSRange::new(length(above), length(rules)), &colors.grey);
        }
        // The same goes for where one is.
        if let Some((place, _)) = message.split_once("\n\n")
            && !place.contains('\n')
            && !place.starts_with("Question: ")
        {
            tint(NSRange::new(0, place.encode_utf16().count()), &colors.grey);
        }
        let black = color(Rgb(8, 12, 14), 1.0);
        let mut from = 0;
        for (i, part) in message.split(BLACK).enumerate() {
            let length = BLACK.chars().count();
            if i > 0 {
                let range = NSRange::new(from, length);
                tint(range, &black);
                // Without it one sees where the characters meet.
                unsafe {
                    text.addAttribute_value_range(NSBackgroundColorAttributeName, &black, range);
                }
                from += length;
            }
            from += part.encode_utf16().count();
        }
        self.fill(
            width,
            colors,
            vec![(Kind::Text, Flow::new(&text, width, Vec::new()))],
        )
    }

    /// Which command is selected, if there is more than one.
    pub fn set_chosen(&self, chosen: Option<usize>) {
        if self.ivars().chosen.replace(chosen) != chosen {
            self.setNeedsDisplay(true);
            let pieces = self.ivars().pieces.borrow();
            let mut pieces = pieces.iter();
            let is_it =
                |p: &&Piece| matches!(&p.kind, Kind::Code(Some((i, ..))) if Some(*i) == chosen);
            if let Some(piece) = pieces.find(is_it) {
                let width = self.bounds().size.width;
                self.scrollRectToVisible(rect(0.0, piece.y - 4.0, width, piece.height + 8.0));
            }
        }
    }

    pub fn set_step(&self, step: Option<usize>) {
        if self.ivars().step.replace(step) != step {
            self.setNeedsDisplay(true);
        }
    }

    pub fn hit(&self, at: NSPoint) -> Option<Hit> {
        let mut areas = self.areas().into_iter();
        areas.find_map(|(area, hit)| NSPointInRect(at, area).then_some(hit))
    }

    /// Everything that can be clicked.
    fn areas(&self) -> Vec<(NSRect, Hit)> {
        let mut areas = Vec::new();
        for piece in &*self.ivars().pieces.borrow() {
            if let Kind::Code(Some((i, ..))) = piece.kind {
                let area = rect(0.0, piece.y, self.bounds().size.width, piece.height);
                areas.push((area, Hit::Command(i)));
            }
            for (area, target) in piece.flow.areas() {
                let area = NSOffsetRect(area, 0.0, piece.y);
                areas.push((area, Hit::Link(target.clone())));
            }
        }
        areas
    }

    fn draw(&self) {
        let iv = self.ivars();
        let Some(colors) = iv.colors.borrow().clone() else {
            return;
        };
        let width = self.bounds().size.width;
        for piece in &*iv.pieces.borrow() {
            match &piece.kind {
                Kind::Question => {
                    let sign = colors.sign(iv.step.get(), false);
                    let area = rect(0.0, piece.y, 24.0, 17.0);
                    ui::draw_chevrons(area, sign.each_ref().map(|c| &**c));
                    piece.flow.draw(NSPoint::new(SIGN, piece.y));
                }
                Kind::Text => piece.flow.draw(NSPoint::new(0.0, piece.y)),
                Kind::Code(command) => {
                    let area = rect(0.0, piece.y, width, piece.height);
                    let shape =
                        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, 8.0, 8.0);
                    colors.paper.setFill();
                    shape.fill();
                    piece
                        .flow
                        .draw(NSPoint::new(PADDING.0, piece.y + PADDING.1));
                    let Some((i, tag, tint)) = command else {
                        continue;
                    };
                    let room = tag_width(tag);
                    let place = rect(width - PADDING.0 - room, piece.y, room, piece.height);
                    ui::draw_text(tag, &tag_font(), tint, NSTextAlignment::Right, place);
                    if iv.chosen.get() == Some(*i) {
                        let edge = NSInsetRect(area, 1.0, 1.0);
                        let edge =
                            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(edge, 7.0, 7.0);
                        edge.setLineWidth(2.0);
                        colors.blue.setStroke();
                        edge.stroke();
                    }
                }
            }
        }
    }
}

fn tag_font() -> Retained<NSFont> {
    ui::font(12.0, unsafe { NSFontWeightSemibold })
}

fn tag_width(tag: &str) -> f64 {
    let text = ui::text(
        tag,
        &tag_font(),
        &NSColor::whiteColor(),
        NSTextAlignment::Left,
    );
    text.size().width.ceil() + 2.0
}

fn code_text(code: &str, size: f64, color: &NSColor) -> Retained<NSMutableAttributedString> {
    let span = Span {
        text: code.into(),
        code: true,
        ..Span::default()
    };
    let look = Look {
        size: size + 1.0,
        strong: false,
        above: 0.0,
        spacing: 3.0,
    };
    paragraph(false, &[span], look, color).0
}

/// In the colors of its language, as in nano.
fn colored_code(code: &Span, colors: &Colors) -> Retained<NSMutableAttributedString> {
    let text = code_text(&code.text, 13.0, &colors.text);
    let language = code.language.as_deref().unwrap_or_default();
    let mut at = 0;
    for (line, kinds) in code
        .text
        .split('\n')
        .zip(syntax::color_code(&code.text, language).unwrap_or_default())
    {
        for (c, kind) in line.chars().zip(kinds) {
            let length = c.len_utf16();
            if let Some(kind) = kind {
                let color = color(kind.color(&colors.theme), 1.0);
                tint(&text, NSRange::new(at, length), &color);
            }
            at += length;
        }
        at += line.ends_with('\r') as usize + 1;
    }
    text
}

fn tint(text: &NSMutableAttributedString, range: NSRange, color: &NSColor) {
    // SAFETY: The attribute gets a value of the type it is documented with.
    unsafe { text.addAttribute_value_range(NSForegroundColorAttributeName, color, range) };
}

/// Addresses, and files that exist. An answer often names the place in the code it is about.
fn find_links(
    spans: &[Span],
    ranges: &[NSRange],
    directory: Option<&Path>,
) -> Vec<(NSRange, Target)> {
    let find = |span: &Span| {
        let address = span.link.clone().map(Target::Web);
        let file = || links::named_file(&span.text, directory.filter(|_| span.code)?);
        address.or_else(file)
    };
    let all = spans.iter().zip(ranges);
    all.filter_map(|(span, range)| Some((*range, find(span)?)))
        .collect()
}

fn underline(text: &NSMutableAttributedString, range: NSRange, color: &NSColor) {
    let style = NSNumber::new_isize(NSUnderlineStyle::Single.0);
    tint(text, range, color);
    // SAFETY: The attribute gets a value of the type it is documented with.
    unsafe { text.addAttribute_value_range(NSUnderlineStyleAttributeName, &style, range) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_in_two_lines_does_not_cover_the_words_around_it() {
        let span = |text: &str, link: Option<&str>| Span {
            text: text.into(),
            link: link.map(String::from),
            ..Span::default()
        };
        let address = "https://example.com/a";
        let spans = [
            span("The reason is in the documentation, which you find ", None),
            span(
                "in the chapter on the scheduler and its queues",
                Some(address),
            ),
            span(" together with an example. Short: ", None),
            span("here", Some(address)),
        ];
        let look = Look {
            size: 14.0,
            strong: false,
            above: 0.0,
            spacing: 4.0,
        };
        let (text, ranges) = paragraph(false, &spans, look, &NSColor::blackColor());
        let flow = Flow::new(&text, 420.0, find_links(&spans, &ranges, None));
        let areas: Vec<NSRect> = flow.areas().into_iter().map(|a| a.0).collect();
        assert_eq!(areas.len(), 3, "{areas:?}");

        // Whether a click into the middle of a letter opens something.
        let linked = |i: usize| {
            let letter = NSRange::new(i, 1);
            let manager = &flow.manager;
            let glyph = unsafe {
                manager
                    .glyphRangeForCharacterRange_actualCharacterRange(letter, std::ptr::null_mut())
            };
            let area = manager.boundingRectForGlyphRange_inTextContainer(glyph, &flow.container);
            let middle = NSPoint::new(
                area.origin.x + area.size.width / 2.0,
                area.origin.y + area.size.height / 2.0,
            );
            areas.iter().any(|a| NSPointInRect(middle, *a))
        };
        let text = text.string().to_string();
        for (i, c) in text.char_indices().filter(|(_, c)| !c.is_whitespace()) {
            let is_link = [&ranges[1], &ranges[3]]
                .iter()
                .any(|r| (r.location..r.location + r.length).contains(&i));
            assert_eq!(linked(i), is_link, "{c} at {i}: {areas:?}");
        }
    }
}
