//! Finds text in what a terminal has printed.
//!
//! The match somebody is looking at is simply selected. So it stays with its text while new output
//! comes in, it can be copied, and the scrollback around it is not packed.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Direction, Point};
use alacritty_terminal::term::search::{RegexIter, RegexSearch};
use alacritty_terminal::term::{Term, viewport_to_point};

/// So many rows above the screen can belong to a match that goes on there.
const ROWS: i32 = 100;

/// First and last cell of a match.
pub type Found = (Point, Point);

/// Text to look for.
pub struct Needle(RegexSearch);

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
        for c in text.chars() {
            // These two would become the edges of a word.
            if c.is_ascii_punctuation() && !matches!(c, '<' | '>') {
                plain.push('\\');
            }
            plain.push(c);
        }
        RegexSearch::new(&plain).ok().map(Needle)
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
        let last = Point::new(term.screen_lines() - 1, term.last_column());
        // It may begin further up, in a line that goes on over several rows.
        let mut start = term.line_search_left(first);
        start.line = start.line.max(first.line - ROWS);
        let mut all = self.between(term, start, viewport_to_point(offset, last));
        all.retain(|(_, end)| *end >= first);
        all
    }

    fn between<T>(&mut self, term: &Term<T>, start: Point, end: Point) -> Vec<Found> {
        let all = RegexIter::new(start, end, Direction::Right, term, &mut self.0);
        all.map(|m| (*m.start(), *m.end())).collect()
    }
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
}
