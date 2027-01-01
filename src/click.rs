//! Puts the text cursor where the user clicks.
//!
//! The nano and vi of macOS do not ask for the mouse, and neither do shells. But the cursor can
//! walk there with the arrow keys. Tabs look like spaces on the screen, so one step can be longer
//! than it seems. That is why the walk looks where it has got to before it goes on.

use std::ops::RangeInclusive;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, NamedColor};

use crate::input::{self, Mods, key};
use crate::syntax::{ABOVE, BELOW, nano_title};

/// Time between two looks, in milliseconds.
pub const PAUSE: u64 = 20;
/// Looks without any movement after which the cursor is taken to be stuck. Long enough for SSH.
const PATIENCE: u8 = 25;
/// The same once it has moved. More keys may still be on their way.
const REST: u8 = 5;
/// Far more than it takes. Only there so that nothing can go on forever.
const STEPS: u8 = 16;
const TAB: usize = 8;

/// Programs in which the cursor can walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Program {
    /// Waits for a command. Up and Down lead to earlier commands there.
    Shell,
    Vim,
    Nano,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Wait,
    Press(Vec<u8>),
    Stop,
}

#[derive(Debug)]
pub struct Walk {
    program: Program,
    target: Point,
    /// First to the line, then to the column.
    in_line: bool,
    /// Whether spaces that could be a tab are taken for one.
    tabs: bool,
    /// The last direction, and whether the cursor has already gone too far in it.
    forward: Option<bool>,
    careful: bool,
    /// Where the cursor was when keys were pressed, and at the last look. `looks` counts how often
    /// it has been there since.
    before: Option<Point>,
    seen: Point,
    looks: u8,
    steps: u8,
}

impl Walk {
    /// Returns `None` if the cursor cannot get there.
    pub fn new<T>(term: &Term<T>, program: Program, target: Point) -> Option<Walk> {
        let cursor = term.grid().cursor.point;
        let possible = match program {
            Program::Shell => lines(term, cursor.line).contains(&target.line.0),
            _ => is_text(term, program, cursor.line) && is_text(term, program, target.line),
        };
        (possible && cursor != target).then_some(Walk {
            program,
            target,
            in_line: program == Program::Shell,
            tabs: program != Program::Shell,
            forward: None,
            careful: false,
            before: None,
            seen: cursor,
            looks: 0,
            steps: 0,
        })
    }

    /// Looks where the cursor is and says what to do.
    pub fn next<T>(&mut self, term: &Term<T>) -> Next {
        // The window can have become smaller on the way.
        if self.target.line > term.bottommost_line() || self.target.column > term.last_column() {
            return Next::Stop;
        }
        let cursor = term.grid().cursor.point;
        let mut stuck = false;
        if let Some(before) = self.before {
            self.looks = if cursor == self.seen {
                self.looks + 1
            } else {
                0
            };
            self.seen = cursor;
            stuck = cursor == before;
            let enough = if stuck {
                PATIENCE
            } else if self.has_arrived(term, cursor) {
                1
            } else {
                REST
            };
            if self.looks < enough {
                return Next::Wait;
            }
        }
        // A message or a menu can have come up in the meantime.
        if self.steps == STEPS || !is_text(term, self.program, cursor.line) {
            return Next::Stop;
        }
        if !self.in_line {
            let way = self.lines_to_go(term, cursor.line);
            if way != 0 && !stuck && self.turn(way > 0) {
                let count = if self.careful {
                    1
                } else {
                    way.unsigned_abs() as usize
                };
                let code = if way > 0 { key::DOWN } else { key::UP };
                return self.press(term, code, count);
            }
            // Below the last line there is nowhere to go, but the column can still be right.
            (self.in_line, self.forward, self.careful) = (true, None, false);
            stuck = false;
        }
        let (from, to, line) = self.columns(term, cursor);
        if from == to || stuck || !self.turn(to > from) {
            return Next::Stop;
        }
        let count = if self.careful {
            1
        } else {
            presses(&line, from, to, self.tabs)
        };
        // If this does not get all the way, there were no tabs.
        self.tabs = false;
        let code = if to > from { key::RIGHT } else { key::LEFT };
        self.press(term, code, count)
    }

    fn has_arrived<T>(&self, term: &Term<T>, cursor: Point) -> bool {
        if !self.in_line {
            return self.lines_to_go(term, cursor.line) == 0;
        }
        let (from, to, _) = self.columns(term, cursor);
        from == to
    }

    /// Returns false if the target cannot be reached, because the cursor has jumped over it from
    /// both sides. That happens inside of a tab.
    fn turn(&mut self, forward: bool) -> bool {
        let turned = self.forward.replace(forward).is_some_and(|f| f != forward);
        !(turned && std::mem::replace(&mut self.careful, true))
    }

    fn press<T>(&mut self, term: &Term<T>, code: u16, count: usize) -> Next {
        let cursor = term.grid().cursor.point;
        (self.before, self.seen) = (Some(cursor), cursor);
        self.looks = 0;
        self.steps += 1;
        let application = term.mode().contains(TermMode::APP_CURSOR);
        let bytes = input::encode_key(code, Mods::default(), "", application);
        Next::Press(bytes.unwrap_or_default().repeat(count))
    }

    /// Lines of the text, which can take up several on the screen.
    fn lines_to_go<T>(&self, term: &Term<T>, from: Line) -> i32 {
        let target = self.target.line;
        let begins = |l: &i32| !continues(term, *l);
        let (first, last) = (from.min(target).0, from.max(target).0);
        let count = (first + 1..=last).filter(begins).count() as i32;
        if target > from { count } else { -count }
    }

    /// Where the cursor is in its line, where it should be, and what the line looks like.
    fn columns<T>(&self, term: &Term<T>, cursor: Point) -> (usize, usize, Vec<Look>) {
        let rows = lines(term, cursor.line);
        let place =
            |row: Line, column: Column| (row.0 - rows.start()) as usize * term.columns() + column.0;
        let mut line = Vec::new();
        for row in rows.clone() {
            let row = &term.grid()[Line(row)];
            line.extend((0..term.columns()).map(|c| Look::of(&row[Column(c)])));
        }
        let from = place(cursor.line, cursor.column);
        let end = line.iter().rposition(|l| *l != Look::Blank);
        let mut end = end.map_or(0, |e| e + 1);
        if self.program == Program::Shell {
            // What the shell proposes begins at the cursor or behind it, and can contain blanks.
            let cells = rows.clone().flat_map(|row| &term.grid()[Line(row)][..]);
            let proposal = cells.skip(from).position(is_gray);
            end = end.min(proposal.map_or(end, |p| from + p));
        }
        let row = if rows.contains(&self.target.line.0) {
            self.target.line
        } else {
            cursor.line
        };
        let mut to = place(row, self.target.column).min(end.max(from));
        while to > 0 && line.get(to) == Some(&Look::Half) {
            to -= 1;
        }
        (from, to, line)
    }
}

/// What a cell means for the way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    Blank,
    Character,
    /// Belongs to the wide character before it.
    Half,
    /// What some shells suggest behind the cursor, in gray. Going there would accept it.
    Proposal,
}

impl Look {
    fn of(cell: &Cell) -> Look {
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            Look::Half
        } else if matches!(cell.c, ' ' | '\t') {
            Look::Blank
        } else if is_gray(cell) {
            Look::Proposal
        } else {
            Look::Character
        }
    }
}

fn is_gray(cell: &Cell) -> bool {
    matches!(
        cell.fg,
        Color::Named(NamedColor::BrightBlack) | Color::Indexed(8)
    )
}

/// How many key presses lead from one place in a line to the other. With `tabs` it can be too few,
/// but never too many.
fn presses(line: &[Look], from: usize, to: usize, tabs: bool) -> usize {
    let (mut count, mut i) = (0, from.min(to));
    while i < from.max(to) {
        let stop = (i / TAB + 1) * TAB;
        let blank = |i| line.get(i).is_none_or(|l| *l == Look::Blank);
        count += (line.get(i) != Some(&Look::Half)) as usize;
        i = if tabs && (i..stop).all(blank) {
            stop
        } else {
            i + 1
        };
    }
    count
}

/// Whether the row is the rest of a line that was too long.
fn continues<T>(term: &Term<T>, row: i32) -> bool {
    row > term.topmost_line().0
        && term.grid()[Line(row - 1)][term.last_column()]
            .flags
            .contains(Flags::WRAPLINE)
}

/// All rows of the line that this one belongs to.
fn lines<T>(term: &Term<T>, row: Line) -> RangeInclusive<i32> {
    let (mut first, mut last) = (row.0, row.0);
    while continues(term, first) {
        first -= 1;
    }
    while last < term.bottommost_line().0 && continues(term, last + 1) {
        last += 1;
    }
    first..=last
}

/// Whether the row shows text that can be edited, and not a title, a message or a command.
fn is_text<T>(term: &Term<T>, program: Program, row: Line) -> bool {
    let end = term.screen_lines() as i32;
    let rows = match program {
        Program::Shell => return true,
        Program::Vim => 0..end - 1,
        Program::Nano if nano_title(term).is_some() => ABOVE as i32..end - BELOW as i32,
        Program::Nano => return false,
    };
    term.mode().contains(TermMode::ALT_SCREEN) && rows.contains(&row.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::vte::ansi::Processor;

    #[test]
    fn a_tab_is_one_press() {
        let line: Vec<Look> = "        a       b  c"
            .chars()
            .map(|c| {
                if c == ' ' {
                    Look::Blank
                } else {
                    Look::Character
                }
            })
            .collect();
        assert_eq!(presses(&line, 0, 8, true), 1);
        assert_eq!(presses(&line, 0, 8, false), 8);
        assert_eq!(presses(&line, 0, 16, true), 3, "tab, letter, tab");
        assert_eq!(presses(&line, 16, 8, true), 2, "the same way back");
        assert_eq!(presses(&line, 16, 19, true), 3, "too short for a tab");
        let wide = [Look::Character, Look::Half, Look::Character, Look::Half];
        assert_eq!(presses(&wide, 0, 4, true), 2);
    }

    fn printed(text: &str) -> Term<VoidListener> {
        let mut term = Term::new(Config::default(), &TermSize::new(40, 10), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, text.as_bytes());
        term
    }

    fn at(line: i32, column: usize) -> Point {
        Point::new(Line(line), Column(column))
    }

    #[test]
    fn a_window_that_gets_smaller_ends_the_walk() {
        let text: String = (0..9).map(|n| format!("line {n}\r\n")).collect();
        let vim = printed(&format!("\x1b[?1049h\x1b[H{text}\x1b[H"));
        let shell = printed("> echo some more words\x1b[3G");
        for (mut term, program, target) in [
            (vim, Program::Vim, at(7, 3)),
            (shell, Program::Shell, at(0, 15)),
        ] {
            let mut walk = Walk::new(&term, program, target).unwrap();
            assert!(matches!(walk.next(&term), Next::Press(_)), "{program:?}");
            term.resize(TermSize::new(12, 4));
            assert_eq!(walk.next(&term), Next::Stop, "{program:?}");
        }
    }

    #[test]
    fn a_click_accepts_nothing_the_shell_proposes() {
        // Typed is only "echo", the cursor is back behind it.
        let ends = |proposal: &str, right: &str| {
            let (gray, plain) = ("\x1b[90m", "\x1b[39m");
            let text = format!("> echo{gray}{proposal}{plain}\x1b[36G{right}\x1b[7G");
            let term = printed(&text);
            let mut walk = Walk::new(&term, Program::Shell, at(0, 30)).unwrap();
            walk.next(&term) == Next::Stop
        };
        assert!(ends("-it", ""));
        assert!(ends(" hello big world", ""));
        assert!(ends("-it", "12:30"));
        assert!(ends(" hello big world", "12:30"));

        let term = printed("> echo hello\x1b[90m big world\x1b[39m\x1b[7G");
        let mut walk = Walk::new(&term, Program::Shell, at(0, 30)).unwrap();
        let Next::Press(keys) = walk.next(&term) else {
            panic!("it can go on")
        };
        assert_eq!(keys, b"\x1b[C".repeat(6), "up to where it begins");
    }
}
