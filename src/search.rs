//! Finds text in what a terminal has printed.
//!
//! The match somebody is looking at is simply selected. So it stays with its text while new output
//! comes in, it can be copied, and the scrollback around it is not packed.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::search::RegexSearch;
use alacritty_terminal::term::{Term, viewport_to_point};
use objc2_foundation::NSString;
use unicode_width::UnicodeWidthChar;

/// So many rows above and below the screen can belong to a match that goes on there.
const ROWS: i32 = 100;

/// First and last cell of a match.
pub type Found = (Point, Point);

/// Text to look for.
pub struct Needle {
    regex: RegexSearch,
    /// What belongs to each of its letters, such as the dots of an umlaut. File names on a Mac have
    /// them apart from the letter, and the library does not look at them then.
    marks: Vec<String>,
}

/// Where to go from the match on display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// To the next older one, or to the newest after the oldest.
    Up,
    /// To the next newer one, or to the oldest after the newest.
    Down,
    /// To the first one at this point or above it.
    From(Point),
    Nowhere,
}

/// Where a search began: at the last cell that could be seen. New output moves the text up, and the
/// beginning with it. The match on display tells how far, because it stays with its text.
#[derive(Clone, Copy, Debug, Default)]
pub struct Start(Option<(Point, Found)>);

impl Start {
    /// The place it has by now. Until something is selected, that is what can be seen.
    pub fn now<T>(self, term: &Term<T>) -> Point {
        let Some((point, before)) = self.0 else {
            return last_visible(term);
        };
        let shape = |(start, end): Found| (start.column, end.line - start.line, end.column);
        // Somebody can have selected something else with the mouse.
        let same = selected(term).filter(|now| shape(*now) == shape(before));
        let moved = same.map_or(Line(0), |now| now.0.line - before.0.line);
        Point::new(point.line + moved, point.column)
    }

    /// Takes note of where it is, seen from what is selected now.
    pub fn note<T>(&mut self, point: Point, term: &Term<T>) {
        let before = self.0.map(|(_, found)| found);
        self.0 = selected(term).or(before).map(|found| (point, found));
    }
}

/// Which match is on display, the newest is the first, and how many there are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Count {
    pub at: Option<usize>,
    pub all: usize,
}

impl Needle {
    /// Upper case only counts if there is some in the text. Blanks alone would be found in every
    /// line that is not full.
    pub fn new(text: &str) -> Option<Needle> {
        if text.trim().is_empty() {
            return None;
        }
        let mut plain = String::with_capacity(text.len());
        let mut marks = Vec::new();
        for letter in letters(text) {
            let forms: Vec<String> = forms(&letter).into_iter().map(escaped).collect();
            match &forms[..] {
                [only] => plain += only,
                _ => plain += &format!("(?:{})", forms.join("|")),
            }
            marks.push(apart(&letter).chars().skip(1).collect());
        }
        let regex = RegexSearch::new(&plain).ok()?;
        Some(Needle { regex, marks })
    }

    /// Everything there is, from top to bottom.
    pub fn all<T>(&mut self, term: &Term<T>) -> Vec<Found> {
        let start = Point::new(term.topmost_line(), Column(0));
        self.between(term, start, bottom(term))
    }

    /// What can be seen right now.
    pub fn visible<T>(&mut self, term: &Term<T>) -> Vec<Found> {
        let offset = term.grid().display_offset();
        let first = viewport_to_point(offset, Point::new(0, Column(0)));
        let last = last_visible(term);
        // It may begin further up or end further down, in a line that goes on over several rows.
        let mut start = term.line_search_left(first);
        start.line = start.line.max(first.line - ROWS);
        let mut end = term.line_search_right(last);
        end.line = end.line.min(last.line + ROWS);
        let mut all = self.between(term, start, end);
        all.retain(|(start, end)| *start <= last && *end >= first);
        all
    }

    fn between<T>(&mut self, term: &Term<T>, start: Point, end: Point) -> Vec<Found> {
        let mut all = Vec::new();
        let mut from = start;
        while let Some(found) = term.regex_search_right(&mut self.regex, from, end) {
            let found = (*found.start(), *found.end());
            // From the last cell on it can start over at the top, if a wide character had no room
            // there.
            if found.0 < from || found.0 > end {
                break;
            }
            let fits = self.has_marks(term, found.0);
            if fits {
                all.push(found);
            }
            // What begins in the middle of a wrong one can still be right.
            let done = term.expand_wide(if fits { found.1 } else { found.0 }, Direction::Right);
            from = done.add(term, Boundary::Grid, 1);
            if from > end || from <= done {
                break;
            }
        }
        all
    }

    /// Whether all marks that were typed are there, in what begins at this point.
    fn has_marks<T>(&self, term: &Term<T>, start: Point) -> bool {
        let next = |p: &Point| Some(p.add(term, Boundary::Grid, 1));
        let spacer = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
        let cells = std::iter::successors(Some(start), next).map(|p| &term.grid()[p]);
        let cells = cells.filter(|c| !c.flags.intersects(spacer));
        let has = |cell: &Cell, marks: &str| {
            let letter: String = [cell.c]
                .iter()
                .chain(cell.zerowidth().unwrap_or(&[]))
                .collect();
            let there = apart(&letter);
            marks.chars().all(|m| there.contains(m))
        };
        let mut all = self.marks.iter().zip(cells);
        all.all(|(marks, cell)| marks.is_empty() || has(cell, marks))
    }
}

/// The text in pieces that take up one cell each, or two if they are wide.
fn letters(text: &str) -> Vec<String> {
    let mut letters: Vec<String> = Vec::new();
    for c in text.chars() {
        match letters.last_mut() {
            Some(last) if c.width() == Some(0) => last.push(c),
            _ => letters.push(c.into()),
        }
    }
    letters
}

/// The characters a letter can have in its cell. The rest of it is a mark there.
fn forms(letter: &str) -> Vec<char> {
    let apart: Vec<char> = apart(letter).chars().collect();
    let Some((base, marks)) = apart.split_first() else {
        return Vec::new();
    };
    let joined = |marks: &[char]| {
        let text: String = [*base].iter().chain(marks).collect();
        let text = NSString::from_str(&text).precomposedStringWithCanonicalMapping();
        text.to_string().chars().next()
    };
    let several = (1..=marks.len()).map(|n| joined(&marks[..n]));
    let single = marks.chunks(1).map(joined);
    let mut forms = Vec::from_iter(letter.chars().take(1));
    let others = [Some(*base)].into_iter().chain(several).chain(single);
    for form in others.flatten() {
        if !forms.contains(&form) {
            forms.push(form);
        }
    }
    forms
}

/// A letter followed by its marks, in an order that is always the same.
fn apart(letter: &str) -> String {
    let text = NSString::from_str(letter).decomposedStringWithCanonicalMapping();
    text.to_string()
}

fn escaped(c: char) -> String {
    // These two would become the edges of a word.
    if c.is_ascii_punctuation() && !matches!(c, '<' | '>') {
        format!("\\{c}")
    } else {
        c.into()
    }
}

/// First and last cell of what is selected.
pub fn selected<T>(term: &Term<T>) -> Option<Found> {
    let range = term.selection.as_ref()?.to_range(term)?;
    Some((range.start, range.end))
}

fn last_visible<T>(term: &Term<T>) -> Point {
    let last = Point::new(term.screen_lines() - 1, term.last_column());
    viewport_to_point(term.grid().display_offset(), last)
}

fn bottom<T>(term: &Term<T>) -> Point {
    Point::new(term.bottommost_line(), term.last_column())
}

/// The match a step leads to, coming from the one that is selected.
pub fn go(all: &[Found], selected: Option<Found>, step: Step) -> Option<usize> {
    let last = all.len().checked_sub(1)?;
    let begins = |found: &Found| found.0;
    let from = selected.as_ref().map(begins);
    match step {
        Step::Up => {
            let above = from.map(|p| all.partition_point(|f| begins(f) < p));
            Some(above.and_then(|n| n.checked_sub(1)).unwrap_or(last))
        }
        Step::Down => {
            let above = from.map_or(0, |p| all.partition_point(|f| begins(f) <= p));
            Some(if above > last { 0 } else { above })
        }
        Step::From(p) => {
            let above = all.partition_point(|f| begins(f) <= p);
            Some(above.checked_sub(1).unwrap_or(last))
        }
        Step::Nowhere => selected.and_then(|s| all.binary_search(&s).ok()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::grid::Scroll;
    use alacritty_terminal::index::Line;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::vte::ansi::Processor;

    fn printed(text: &str) -> Term<VoidListener> {
        let mut term = Term::new(Config::default(), &TermSize::new(10, 4), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, text.as_bytes());
        term
    }

    /// What it finds, as text.
    fn found(term: &Term<VoidListener>, text: &str) -> Vec<String> {
        let all = Needle::new(text).map(|mut n| n.all(term));
        let all = all.unwrap_or_default().into_iter();
        all.map(|(start, end)| term.bounds_to_string(start, end))
            .collect()
    }

    fn at(line: i32, column: usize) -> Point {
        Point::new(Line(line), Column(column))
    }

    #[test]
    fn a_capital_letter_makes_it_exact() {
        let term = printed("Error\r\nerror\r\nERROR");
        assert_eq!(found(&term, "error"), ["Error", "error", "ERROR"]);
        assert_eq!(found(&term, "Error"), ["Error"]);
        assert_eq!(found(&term, "none"), [""; 0]);
    }

    #[test]
    fn signs_have_no_special_meaning() {
        let term = printed("a.c abc\r\n[1] $x|y\r\n\\d (z)*");
        assert_eq!(found(&term, "a.c"), ["a.c"]);
        assert_eq!(found(&term, "[1]"), ["[1]"]);
        assert_eq!(found(&term, "$x|"), ["$x|"]);
        assert_eq!(found(&term, "\\d"), ["\\d"]);
        assert_eq!(found(&term, "(z)*"), ["(z)*"]);
        let term = printed("a <b> c");
        assert_eq!(found(&term, "<b>"), ["<b>"]);
    }

    #[test]
    fn blanks_alone_are_nothing_to_look_for() {
        assert!(Needle::new("").is_none());
        assert!(Needle::new("  ").is_none());
        let term = printed("a b");
        assert_eq!(found(&term, "a b"), ["a b"]);
    }

    #[test]
    fn finds_what_continues_on_the_next_line() {
        let term = printed("12345678needle 9\r\n漢字 ok");
        let all = Needle::new("needle").unwrap().all(&term);
        assert_eq!(all, [(at(0, 8), at(1, 3))]);
        assert_eq!(found(&term, "字 o"), ["字 o"]);
    }

    #[test]
    fn finds_what_has_scrolled_away() {
        let lines: String = (0..20).map(|n| format!("line {n}\r\n")).collect();
        let mut term = printed(&lines);
        let mut needle = Needle::new("line").unwrap();
        assert_eq!(needle.all(&term).len(), 20);
        assert_eq!(needle.visible(&term).len(), 3, "and one empty line");
        term.scroll_display(Scroll::Delta(5));
        assert_eq!(needle.visible(&term)[0], (at(-5, 0), at(-5, 3)));
        assert_eq!(needle.visible(&term).len(), 4);
    }

    #[test]
    fn sees_a_match_that_begins_above_the_screen() {
        let mut term = printed("12345678needle\r\n2\r\n3\r\n4");
        assert_eq!(term.history_size(), 1);
        let mut needle = Needle::new("needle").unwrap();
        assert_eq!(needle.visible(&term), [(at(-1, 8), at(0, 3))]);
        term.scroll_display(Scroll::Top);
        assert_eq!(needle.visible(&term), [(at(-1, 8), at(0, 3))]);
    }

    #[test]
    fn walks_up_and_down_and_around() {
        let all = [0, 2, 4].map(|line| (at(line, 0), at(line, 3)));
        let from = |line| go(&all, None, Step::From(at(line, 0)));
        assert_eq!(from(9), Some(2), "the newest");
        assert_eq!(from(4), Some(2));
        assert_eq!(from(3), Some(1), "never one below");
        assert_eq!(from(-1), Some(2), "unless there is none above");

        let walk = |i: usize, step| go(&all, Some(all[i]), step);
        assert_eq!([2, 1, 0].map(|i| walk(i, Step::Up)), [1, 0, 2].map(Some));
        assert_eq!([2, 1, 0].map(|i| walk(i, Step::Down)), [0, 2, 1].map(Some));
        assert_eq!(walk(1, Step::Nowhere), Some(1));

        // Something else is selected.
        let other = Some((at(3, 0), at(3, 9)));
        assert_eq!(go(&all, other, Step::Up), Some(1));
        assert_eq!(go(&all, other, Step::Down), Some(2));
        assert_eq!(go(&all, other, Step::Nowhere), None);
        // Or nothing.
        assert_eq!(go(&all, None, Step::Up), Some(2));
        assert_eq!(go(&all, None, Step::Down), Some(0));
        assert_eq!(go(&[], None, Step::Up), None);
    }

    #[test]
    fn a_wide_character_without_room_does_not_start_it_over() {
        let mut term = printed("xx\r\n1\r\n2\r\nxxxxxxxxx漢 end\r\n3\r\n4\r\n漢 xx");
        term.scroll_display(Scroll::Top);
        let edge = last_visible(&term);
        let spacer = Flags::LEADING_WIDE_CHAR_SPACER;
        assert!(term.grid()[edge].flags.contains(spacer));
        // Up to the edge, and with the rest of the line.
        for (text, short, long) in [("漢", 1, 1), ("x漢 e", 0, 1), ("xx", 5, 5), ("end", 0, 0)] {
            let mut needle = Needle::new(text).unwrap();
            let all = needle.between(&term, at(-4, 0), edge);
            assert_eq!(all.len(), short, "{text}");
            assert!(all.windows(2).all(|w| w[0].1 < w[1].0), "{text}");
            assert_eq!(needle.visible(&term).len(), long, "{text}");
        }
    }

    #[test]
    fn sees_a_match_that_ends_below_the_screen() {
        let mut term = printed("1\r\n2\r\n3\r\n12345678needle\r\n5\r\nneedle");
        term.scroll_display(Scroll::Top);
        let mut needle = Needle::new("needle").unwrap();
        assert_eq!(needle.visible(&term), [(at(0, 8), at(1, 3))]);
        assert_eq!(needle.all(&term).len(), 2);
    }

    #[test]
    fn accents_can_be_apart_from_their_letters() {
        let same = |text: &str, on_screen: &str| {
            let term = printed(on_screen);
            let all = Needle::new(text).unwrap().all(&term);
            assert_eq!(all.len(), 1, "{text:?} in {on_screen:?}");
            term.bounds_to_string(all[0].0, all[0].1)
        };
        let (one, two) = ("f\u{fc}r", "fu\u{308}r");
        for text in [one, two] {
            assert_eq!(same(text, "fur f\u{fc}r.txt"), one);
            assert_eq!(same(text, "fur fu\u{308}r.txt"), two);
            assert_eq!(same(text, "F\u{dc}R fo\u{308}r"), "F\u{dc}R");
            assert_eq!(same(text, "FU\u{308}R fo"), "FU\u{308}R");
        }
        // Two accents, all in one, one of them apart, or both in any order.
        let several = [
            "\u{1ec7}",
            "\u{1eb9}\u{302}",
            "\u{ea}\u{323}",
            "e\u{323}\u{302}",
        ];
        for (a, b) in several.iter().flat_map(|a| several.map(|b| (a, b))) {
            assert_eq!(same(a, &format!("e \u{ea} {b}")), b);
        }
        let (one, two) = ("\u{d55c}", "\u{1112}\u{1161}\u{11ab}");
        assert_eq!(same(one, two), two, "Korean letters have parts as well");
        assert_eq!(same(two, one), one);
        assert_eq!(same("b", "a\u{308}b"), "b");
    }

    #[test]
    fn a_wrong_accent_hides_nothing() {
        // The first two letters look right, until the accents count.
        let term = printed("uu\u{308} uu");
        let all = Needle::new("u\u{fc}").unwrap().all(&term);
        assert_eq!(all, [(at(0, 0), at(0, 1))]);
        let term = printed("uuu\u{308} uu");
        let all = Needle::new("u\u{fc}").unwrap().all(&term);
        assert_eq!(all, [(at(0, 1), at(0, 2))]);
    }
}
