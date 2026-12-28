//! Keeps the older part of the scrollback in a compact form.
//!
//! The grid stores 24 bytes for every cell, also for empty ones, which makes tens of megabytes for
//! a full scrollback. Nearly all of the time nobody looks at it. So the lines further up are packed
//! into their text plus the stretches with the same style, and compressed on top of that. They
//! return to the grid when somebody scrolls there.
//!
//! Lines in the grid count from the bottom, so adding older ones on top moves nothing. That is why
//! selections and the scroll position stay valid.

use std::collections::VecDeque;
use std::mem;

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Dimensions, Grid, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Term, TermMode};

/// Lines above the screen that always stay in the grid.
pub const KEEP: usize = 100;
/// Lines that are packed, and come back, together.
const BLOCK: usize = 1000;
/// Fewer lines than this are not packed.
const WORTH_IT: usize = 50;
/// Set in the first cell of the grid's oldest line while there are packed lines above it. Programs
/// can clear the scrollback at any time. Then this line is gone, and the packed ones have to follow.
const MARK: Flags = Flags::from_bits_retain(1 << 15);

pub struct Archive {
    /// Oldest first.
    blocks: VecDeque<Block>,
    /// Most lines of scrollback to have, packed or not.
    limit: usize,
}

impl Archive {
    pub fn new(limit: usize) -> Archive {
        Archive {
            blocks: VecDeque::new(),
            limit,
        }
    }

    /// Packs all lines nobody can see, unless the user is reading or selecting something.
    pub fn pack<T: EventListener>(&mut self, term: &mut Term<T>) {
        let in_use = term.selection.is_some() || term.grid().display_offset() != 0;
        // Full screen programs have a grid of their own. The scrollback is out of reach meanwhile.
        if !in_use && !term.mode().contains(TermMode::ALT_SCREEN) {
            self.drop_if_cleared(term.grid());
            self.pack_grid(term.grid_mut());
        }
        // The grid also keeps up to a thousand empty lines in reserve.
        term.grid_mut().truncate();
    }

    fn pack_grid(&mut self, grid: &mut Grid<Cell>) {
        let history = grid.history_size();
        let most = history.saturating_sub(KEEP);
        let oldest = -(history as i32);
        // A line that continues below stays in one piece, so that it can be wrapped anew. Only
        // enormous ones are cut.
        let whole = |n: &usize| *n == 0 || !continues(&grid[Line(oldest + *n as i32 - 1)]);
        let mut cuts = (most.saturating_sub(BLOCK)..=most).rev();
        let count = cuts.find(whole).unwrap_or(most);
        if count < WORTH_IT {
            return;
        }
        mark(grid, false);
        for i in 0..count as i32 {
            let row = &grid[Line(oldest + i)];
            let columns = row.len();
            let fits = |b: &Block| {
                let room = b.rows < BLOCK || (b.open && b.rows < 2 * BLOCK);
                room && b.columns == columns && b.packed.is_none()
            };
            if !self.blocks.back().is_some_and(fits) {
                self.blocks.push_back(Block::new(columns));
            }
            if let Some(block) = self.blocks.back_mut() {
                block.push(row);
            }
        }
        grid.update_history(history - count);
        grid.update_history(self.limit);
        mark(grid, true);

        let mut lines: usize = self.blocks.iter().map(|b| b.rows).sum();
        while let Some(first) = self.blocks.front()
            && lines - first.rows + KEEP >= self.limit
        {
            lines -= first.rows;
            self.blocks.pop_front();
        }
        // The last one still grows.
        let full = self.blocks.len() - 1;
        self.blocks.iter_mut().take(full).for_each(Block::compress);
        self.blocks.iter_mut().skip(full).for_each(Block::shrink);
    }

    /// Makes sure the grid has at least this many lines of scrollback, if they exist.
    pub fn unpack<T: EventListener>(&mut self, term: &mut Term<T>, wanted: usize) {
        if term.mode().contains(TermMode::ALT_SCREEN) || term.history_size() >= wanted {
            return;
        }
        self.drop_if_cleared(term.grid());
        let grid = term.grid_mut();
        while grid.history_size() < wanted.min(self.limit)
            && let Some(block) = self.blocks.pop_back()
        {
            mark(grid, false);
            let mut lines = block.unpack(grid.columns());
            // The empty line at the bottom that every grid has.
            let bottom = usize::from(lines[Line(0)].is_clear());
            let (history, all) = (grid.history_size(), lines.total_lines() - bottom);
            let count = all.min(self.limit - history);
            // Together these two add empty lines at the top.
            grid.update_history(history + count);
            grid.initialize_all();
            for i in 1..=count as i32 {
                let from = Line(1 - bottom as i32 - i);
                mem::swap(&mut grid[Line(-(history as i32) - i)], &mut lines[from]);
            }
            grid.update_history(self.limit);
            if count < all {
                self.blocks.clear();
            }
            mark(grid, !self.blocks.is_empty());
        }
        grid.truncate();
    }

    pub fn clear(&mut self) {
        self.blocks.clear();
    }

    fn drop_if_cleared(&mut self, grid: &Grid<Cell>) {
        if !grid[grid.topmost_line()][Column(0)].flags.contains(MARK) {
            self.blocks.clear();
        }
    }
}

fn mark(grid: &mut Grid<Cell>, on: bool) {
    let top = grid.topmost_line();
    grid[top][Column(0)].flags.set(MARK, on);
}

/// Whether the text goes on in the next line because it reached the edge.
fn continues(row: &Row<Cell>) -> bool {
    row.last()
        .is_some_and(|c| c.flags.contains(Flags::WRAPLINE))
}

/// Some lines of the same width, packed.
struct Block {
    columns: usize,
    rows: usize,
    /// Whether the last line continues in the one that comes next.
    open: bool,
    /// The characters of all lines without the empty cells at their ends.
    text: String,
    /// For every line the number of its cells, then length and style of each stretch.
    runs: Vec<u8>,
    /// Cells that stand for everything but the character.
    styles: Vec<Cell>,
    /// `text` and `runs` compressed, which are empty then, with their lengths.
    packed: Option<(Box<[u8]>, usize, usize)>,
}

impl Block {
    fn new(columns: usize) -> Block {
        Block {
            columns,
            rows: 0,
            open: false,
            text: String::new(),
            runs: Vec::new(),
            styles: Vec::new(),
            packed: None,
        }
    }

    fn push(&mut self, row: &Row<Cell>) {
        let blank = Cell::default();
        let cells = &row[..];
        let used = cells.iter().rposition(|c| *c != blank);
        let cells = &cells[..used.map_or(0, |i| i + 1)];
        write_number(&mut self.runs, cells.len());
        for run in cells.chunk_by(same_style) {
            write_number(&mut self.runs, run.len());
            let style = self.style(&run[0]);
            write_number(&mut self.runs, style);
            self.text.extend(run.iter().map(|c| c.c));
        }
        self.rows += 1;
        self.open = continues(row);
    }

    /// Number of a style. Looks only at the latest ones, a few repeat all the time.
    fn style(&mut self, cell: &Cell) -> usize {
        let recent = self.styles.len().saturating_sub(16);
        let known = self.styles[recent..]
            .iter()
            .rposition(|s| same_style(s, cell));
        known.map_or_else(
            || {
                self.styles.push(Cell {
                    c: ' ',
                    ..cell.clone()
                });
                self.styles.len() - 1
            },
            |i| recent + i,
        )
    }

    fn shrink(&mut self) {
        self.text.shrink_to_fit();
        self.runs.shrink_to_fit();
        self.styles.shrink_to_fit();
    }

    fn compress(&mut self) {
        if self.packed.is_none() {
            let plain = [self.text.as_bytes(), &self.runs].concat();
            if let Some(small) = compression::pack(&plain) {
                self.packed = Some((small, self.text.len(), self.runs.len()));
                (self.text, self.runs) = Default::default();
            }
            self.shrink();
        }
    }

    fn expand(&mut self) {
        if let Some((small, text, runs)) = self.packed.take() {
            let mut plain = compression::unpack(&small, text + runs);
            self.runs = plain.split_off(text);
            self.text = String::from_utf8(plain).expect("this was a string before");
        }
    }

    /// A grid with these lines as its scrollback, wrapped to a width, and an empty screen.
    fn unpack(mut self, columns: usize) -> Grid<Cell> {
        self.expand();
        let mut grid = Grid::new(1, self.columns, self.rows);
        grid.initialize_all();
        let (mut runs, mut text) = (self.runs.iter(), self.text.chars());
        for i in 0..self.rows as i32 {
            let used = read_number(&mut runs);
            let cells = &mut grid[Line(i - self.rows as i32)][..Column(used)];
            let mut done = 0;
            while done < used {
                let end = done + read_number(&mut runs);
                let style = &self.styles[read_number(&mut runs)];
                for (cell, c) in cells[done..end].iter_mut().zip(&mut text) {
                    *cell = Cell { c, ..style.clone() };
                }
                done = end;
            }
        }
        if columns != self.columns {
            // One line can become as many as it has cells.
            grid.update_history((self.rows + 1) * self.columns);
            grid.resize(true, 1, columns);
        }
        grid
    }
}

/// The compression that comes with macOS. LZFSE makes text several times smaller and needs a small
/// fraction of a millisecond to bring a block back.
mod compression {
    const LZFSE: i32 = 0x801;

    #[link(name = "compression")]
    unsafe extern "C" {
        fn compression_encode_buffer(
            to: *mut u8,
            room: usize,
            from: *const u8,
            length: usize,
            scratch: *mut u8,
            algorithm: i32,
        ) -> usize;
        fn compression_decode_buffer(
            to: *mut u8,
            room: usize,
            from: *const u8,
            length: usize,
            scratch: *mut u8,
            algorithm: i32,
        ) -> usize;
    }

    /// Returns `None` if it would not get smaller.
    pub fn pack(plain: &[u8]) -> Option<Box<[u8]>> {
        let mut out = vec![0; plain.len()];
        let (to, from, none) = (out.as_mut_ptr(), plain.as_ptr(), std::ptr::null_mut());
        // SAFETY: Both buffers are as long as stated.
        let n = unsafe { compression_encode_buffer(to, out.len(), from, plain.len(), none, LZFSE) };
        (n > 0).then(|| out[..n].into())
    }

    pub fn unpack(small: &[u8], length: usize) -> Vec<u8> {
        let mut out = vec![0; length];
        let (to, from, none) = (out.as_mut_ptr(), small.as_ptr(), std::ptr::null_mut());
        // SAFETY: Both buffers are as long as stated.
        let n = unsafe { compression_decode_buffer(to, length, from, small.len(), none, LZFSE) };
        assert_eq!(n, length, "packed here, so it has to be complete");
        out
    }
}

fn same_style(a: &Cell, b: &Cell) -> bool {
    a.fg == b.fg && a.bg == b.bg && a.flags == b.flags && a.extra == b.extra
}

/// Seven bits per byte, the eighth says that more follow.
fn write_number(out: &mut Vec<u8>, mut n: usize) {
    while n > 0x7f {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

fn read_number<'a>(bytes: &mut impl Iterator<Item = &'a u8>) -> usize {
    let mut n = 0;
    for (i, b) in bytes.enumerate() {
        n |= ((b & 0x7f) as usize) << (7 * i);
        if b & 0x80 == 0 {
            break;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::grid::{GridCell, Scroll};
    use alacritty_terminal::term::Config;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::vte::ansi::Processor;

    struct Screen {
        term: Term<VoidListener>,
        parser: Processor,
        archive: Archive,
    }

    impl Screen {
        fn new(columns: usize, rows: usize, limit: usize) -> Screen {
            let config = Config {
                scrolling_history: limit,
                ..Config::default()
            };
            Screen {
                term: Term::new(config, &TermSize::new(columns, rows), VoidListener),
                parser: Processor::new(),
                archive: Archive::new(limit),
            }
        }

        fn feed(&mut self, text: &str) {
            self.parser.advance(&mut self.term, text.as_bytes());
        }

        fn pack(&mut self) {
            self.archive.pack(&mut self.term);
        }

        fn unpack(&mut self, lines: usize) {
            self.archive.unpack(&mut self.term, lines);
        }

        fn packed(&self) -> usize {
            self.archive.blocks.iter().map(|b| b.rows).sum()
        }

        /// Every cell, scrollback first.
        fn cells(&self) -> Vec<Vec<Cell>> {
            let grid = self.term.grid();
            (grid.topmost_line().0..=grid.bottommost_line().0)
                .map(|l| grid[Line(l)][..].to_vec())
                .collect()
        }

        fn numbers(&self) -> Vec<usize> {
            let text = |row: Vec<Cell>| row.iter().map(|c| c.c).collect::<String>();
            let rows = self.cells().into_iter();
            rows.filter_map(|r| text(r).trim().parse().ok()).collect()
        }
    }

    fn count(from: usize, to: usize) -> String {
        (from..=to).map(|n| format!("{n}\r\n")).collect()
    }

    /// Small and good enough for tests.
    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }

        /// Output with colors, wide and combined characters, links, long lines and gaps.
        fn output(&mut self) -> String {
            let mut out = String::new();
            for _ in 0..self.below(400) {
                match self.below(14) {
                    0 => out += &format!("\x1b[{}m", [0, 1, 3, 4, 7, 9, 31, 42, 97][self.below(9)]),
                    1 => out += &format!("\x1b[38;2;{};7;9m", self.below(256)),
                    2 => out += &format!("\x1b[48;5;{}m", self.below(256)),
                    3 => out += "漢字かな",
                    4 => out += "e\u{301}🙂",
                    5 => out += "\x1b]8;id=a;https://example.org\x1b\\link\x1b]8;;\x1b\\",
                    6 => out += &"long ".repeat(self.below(60)),
                    7 => out += "\t",
                    8 => out += "\x1b[K",
                    9 => out += "\x1b[4:3m\x1b[58;5;9mcurl\x1b[0m",
                    _ => out += &format!("word{} ", self.below(1000)),
                }
                if self.below(3) == 0 {
                    out += "\r\n";
                }
            }
            out
        }
    }

    #[test]
    fn numbers_survive_packing() {
        let mut bytes = Vec::new();
        let all = [0, 1, 127, 128, 300, 16_383, 16_384, 1_000_000];
        all.iter().for_each(|&n| write_number(&mut bytes, n));
        let mut bytes = bytes.iter();
        assert_eq!(all.map(|_| read_number(&mut bytes)), all);
    }

    const SEEDS: u64 = 12;

    /// Runs the same random session with and without packing.
    fn compare(seed: u64, resize: bool) -> (Screen, Screen) {
        let mut random = Random(seed * 7919);
        let (mut plain, mut packed) = (Screen::new(80, 24, 50_000), Screen::new(80, 24, 50_000));
        for _ in 0..25 {
            let text = random.output();
            plain.feed(&text);
            packed.feed(&text);
            match random.below(6) {
                0 if resize => {
                    let (columns, rows) = (20 + random.below(120), 5 + random.below(50));
                    packed.unpack(rows + KEEP);
                    plain.term.resize(TermSize::new(columns, rows));
                    packed.term.resize(TermSize::new(columns, rows));
                }
                1 => packed.unpack(random.below(3000)),
                2 => {
                    // A full screen program that comes and goes.
                    plain.feed("\x1b[?1049h\x1b[2Jvim\x1b[?1049l");
                    packed.feed("\x1b[?1049h\x1b[2Jvim");
                    packed.pack();
                    packed.unpack(usize::MAX);
                    packed.feed("\x1b[?1049l");
                }
                _ => packed.pack(),
            }
        }
        packed.pack();
        assert!(packed.packed() > 0 && packed.term.history_size() < KEEP + 100);
        packed.unpack(usize::MAX);
        assert_eq!(packed.packed(), 0);
        let cursor = |s: &Screen| s.term.grid().cursor.point;
        assert_eq!(cursor(&plain), cursor(&packed), "seed {seed}");
        (plain, packed)
    }

    #[test]
    fn packing_changes_no_cell() {
        for seed in 1..=SEEDS {
            let (plain, packed) = compare(seed, false);
            assert!(plain.cells() == packed.cells(), "seed {seed}");
        }
    }

    #[test]
    fn packed_lines_wrap_like_all_others() {
        // Wrapping drops invisible cells at the end of a line. Packed lines are not wrapped again
        // for every width in between, so they may keep some.
        let visible = |s: &Screen| {
            let mut cells = s.cells();
            let empty = cells.iter_mut().flatten().filter(|c| c.is_empty());
            empty.for_each(|c| *c = Cell::default());
            cells
        };
        for seed in 1..=SEEDS {
            let (plain, packed) = compare(seed, true);
            let (a, b) = (visible(&plain), visible(&packed));
            let text = |r: &Vec<Cell>| r.iter().map(|c| c.c).collect::<String>();
            if let Some(i) = a.iter().zip(&b).position(|(a, b)| a != b) {
                panic!(
                    "seed {seed}, line {i}\n{:?}\n{:?}",
                    text(&a[i]),
                    text(&b[i])
                );
            }
            assert_eq!(a.len(), b.len(), "seed {seed}");
        }
    }

    #[test]
    fn scrolling_back_brings_only_what_is_needed() {
        let mut s = Screen::new(40, 10, 10_000);
        s.feed(&count(1, 9000));
        s.pack();
        assert_eq!(s.term.history_size(), KEEP);
        s.unpack(KEEP);
        assert_eq!(s.term.history_size(), KEEP);
        s.unpack(KEEP + 1);
        assert!(s.term.history_size() <= KEEP + 2 * BLOCK);
        // The position stays while older lines arrive and new ones are printed.
        s.term.scroll_display(Scroll::Delta(500));
        let top = |s: &Screen| {
            let row = Line(-(s.term.grid().display_offset() as i32));
            s.term.grid()[row][..]
                .iter()
                .map(|c| c.c)
                .collect::<String>()
        };
        let before = top(&s);
        s.unpack(5000);
        assert_eq!(top(&s), before);
        s.pack();
        assert!(
            s.term.history_size() >= 5000,
            "not while somebody is reading"
        );
        s.unpack(usize::MAX);
        assert_eq!(s.numbers(), (1..=9000).collect::<Vec<_>>());
    }

    #[test]
    fn enormous_lines_are_packed_as_well() {
        let text: String = (0..60_000).map(|n| format!("{n},")).collect();
        let letters = |s: &Screen| {
            let cells = s.cells().into_iter().flatten().map(|c| c.c);
            cells.filter(|c| *c != ' ').collect::<String>()
        };
        for columns in [60, 80, 131] {
            let (mut plain, mut s) = (Screen::new(80, 24, 50_000), Screen::new(80, 24, 50_000));
            for part in [&text, "\r\nend\r\n"] {
                plain.feed(part);
                s.feed(part);
                s.pack();
            }
            assert!(s.packed() > 4000 && s.term.history_size() < KEEP + WORTH_IT);
            s.term.resize(TermSize::new(columns, 24));
            s.unpack(usize::MAX);
            assert_eq!(letters(&s), text.clone() + "end", "{columns} columns");
            if columns == 80 {
                assert!(plain.cells() == s.cells());
            }
        }
    }

    #[test]
    fn never_more_lines_than_allowed() {
        let mut s = Screen::new(40, 10, 3000);
        for i in 0..40 {
            s.feed(&count(i * 250 + 1, i * 250 + 250));
            s.pack();
            assert!(s.packed() < 3000 + 2 * BLOCK);
        }
        s.unpack(usize::MAX);
        assert_eq!(s.term.history_size(), 3000);
        let numbers = s.numbers();
        assert_eq!(numbers.last(), Some(&10_000));
        assert!(numbers.windows(2).all(|w| w[1] == w[0] + 1));
    }

    #[test]
    fn cleared_scrollback_stays_cleared() {
        // The sequences of `clear` and `reset`, followed by a little or a lot of output.
        for clear in ["\x1b[H\x1b[2J\x1b[3J", "\x1bc", "\x1b[?1049h\x1bc"] {
            for lines in [3, 700, 5000] {
                let mut s = Screen::new(40, 10, 10_000);
                s.feed(&count(1, 4000));
                s.pack();
                assert!(s.packed() > 3000);
                s.feed(clear);
                s.feed(&count(10_001, 10_000 + lines));
                s.unpack(usize::MAX);
                assert_eq!(s.packed(), 0);
                assert_eq!(s.numbers(), (10_001..=10_000 + lines).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn output_that_replaces_the_whole_scrollback_replaces_the_packed_part_too() {
        let mut s = Screen::new(40, 10, 2000);
        s.feed(&count(1, 1500));
        s.pack();
        s.feed(&count(1501, 9000));
        s.unpack(usize::MAX);
        let numbers = s.numbers();
        assert!(numbers.windows(2).all(|w| w[1] == w[0] + 1));
        assert_eq!((numbers.len(), numbers.last()), (2009, Some(&9000)));
    }

    #[test]
    fn packed_lines_are_small() {
        let mut s = Screen::new(140, 40, 10_000);
        let line =
            "\x1b[32mGET\x1b[0m /api/v1/items?page=12 \x1b[1m200\x1b[0m in 13 ms, 48 rows\r\n";
        s.feed(&line.repeat(9000));
        s.pack();
        let size = |b: &Block| {
            let small = b.packed.as_ref().map_or(0, |p| p.0.len());
            small + b.text.len() + b.runs.len() + b.styles.len() * size_of::<Cell>()
        };
        let bytes: usize = s.archive.blocks.iter().map(size).sum();
        let before = s.packed() * 140 * size_of::<Cell>();
        assert!(bytes * 200 < before, "{bytes} of {before} bytes");
    }
}
