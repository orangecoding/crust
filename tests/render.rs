//! Feeds real terminal output through the emulator and checks the pixels Metal produces.
//!
//! Set CRUST_SNAPSHOT to a path to also get the test screen as a PPM image.

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::{Config, Term, test::TermSize};
use alacritty_terminal::vte::ansi::Processor;
use crust::font::FontSet;
use crust::renderer::{Look, Renderer};
use crust::theme::{Rgb, Theme};

struct Screen {
    term: Term<VoidListener>,
    parser: Processor,
    renderer: Renderer,
    pixels: Vec<u8>,
    width: usize,
    link: Option<(Point, Point)>,
    found: Vec<(Point, Point)>,
    color_code: bool,
}

const PAD: usize = 8;

impl Screen {
    fn new(cols: usize, rows: usize) -> Screen {
        let renderer = Renderer::new(FontSet::new("Menlo-Regular", 22.0)).unwrap();
        let term = Term::new(Config::default(), &TermSize::new(cols, rows), VoidListener);
        Screen {
            term,
            parser: Processor::new(),
            renderer,
            pixels: Vec::new(),
            width: 0,
            link: None,
            found: Vec::new(),
            color_code: true,
        }
    }

    fn feed(&mut self, bytes: &str) {
        self.parser.advance(&mut self.term, bytes.as_bytes());
    }

    fn draw(&mut self, opacity: f64, focused: bool, marked: &str) {
        let look = Look {
            theme: &Theme::GLAS,
            opacity,
            focused,
            marked,
            padding: (PAD as f32, PAD as f32),
            link: self.link,
            found: &self.found,
            color_code: self.color_code,
        };
        let (cw, ch) = (
            self.renderer.fonts.cell_width,
            self.renderer.fonts.cell_height,
        );
        self.width = self.term.columns() * cw + 2 * PAD;
        let height = self.term.screen_lines() * ch + 2 * PAD;
        self.pixels = self
            .renderer
            .snapshot(&self.term, &look, self.width, height)
            .unwrap();
    }

    fn pixel(&self, x: usize, y: usize) -> [u8; 4] {
        let i = (y * self.width + x) * 4;
        let p = &self.pixels[i..i + 4];
        [p[2], p[1], p[0], p[3]]
    }

    /// All pixels of a cell as RGBA.
    fn cell(&self, col: usize, row: usize) -> Vec<[u8; 4]> {
        let (cw, ch) = (
            self.renderer.fonts.cell_width,
            self.renderer.fonts.cell_height,
        );
        let (x0, y0) = (PAD + col * cw, PAD + row * ch);
        (y0..y0 + ch)
            .flat_map(|y| (x0..x0 + cw).map(move |x| (x, y)))
            .map(|(x, y)| self.pixel(x, y))
            .collect()
    }

    fn has(&self, col: usize, row: usize, c: Rgb) -> bool {
        self.cell(col, row).contains(&[c.0, c.1, c.2, 255])
    }
}

#[test]
fn background_is_transparent_and_text_is_not() {
    let mut s = Screen::new(10, 3);
    s.feed("\x1b[?25l█x");
    s.draw(0.5, true, "");
    let empty = s.pixel(PAD + 100, PAD + 60);
    let Rgb(r, g, b) = Theme::GLAS.bg;
    for (got, full) in empty.into_iter().zip([r, g, b, 255]) {
        assert!(
            (got as f64 - full as f64 / 2.0).abs() <= 1.0,
            "half, premultiplied: {empty:?}"
        );
    }
    let Rgb(r, g, b) = Theme::GLAS.fg;
    assert!(s.cell(0, 0).iter().all(|p| *p == [r, g, b, 255]));
    assert!(s.cell(1, 0).iter().any(|p| p[3] > 240));
}

#[test]
fn ansi_colors_come_from_the_theme() {
    let mut s = Screen::new(10, 3);
    s.feed("\x1b[?25l\x1b[31m█\x1b[94m█\x1b[38;5;196m█\x1b[38;2;1;2;3m█\x1b[0;42m \x1b[0;7m ");
    s.draw(0.75, true, "");
    assert!(s.has(0, 0, Theme::GLAS.ansi[1]));
    assert!(s.has(1, 0, Theme::GLAS.ansi[12]));
    assert!(s.has(2, 0, Rgb(255, 0, 0)));
    assert!(s.has(3, 0, Rgb(1, 2, 3)));
    assert!(s.has(4, 0, Theme::GLAS.ansi[2]));
    assert!(s.has(5, 0, Theme::GLAS.fg));
}

#[test]
fn programs_can_redefine_colors() {
    let mut s = Screen::new(10, 3);
    s.feed("\x1b[?25l\x1b]4;1;rgb:12/34/56\x07\x1b[31m█");
    s.draw(1.0, true, "");
    assert!(s.has(0, 0, Rgb(0x12, 0x34, 0x56)));
}

#[test]
fn cursor_is_solid_with_focus_and_hollow_without() {
    let mut s = Screen::new(10, 3);
    let filled = |s: &Screen| {
        let c = Theme::GLAS.cursor;
        s.cell(0, 0)
            .iter()
            .filter(|p| **p == [c.0, c.1, c.2, 255])
            .count()
    };
    s.draw(0.75, true, "");
    assert_eq!(filled(&s), s.cell(0, 0).len());
    s.draw(0.75, false, "");
    assert!(filled(&s) > 0 && filled(&s) < s.cell(0, 0).len() / 3);
    s.feed("\x1b[?25l");
    s.draw(0.75, true, "");
    assert_eq!(filled(&s), 0);
}

#[test]
fn selection_and_scrollback() {
    let mut s = Screen::new(10, 3);
    s.feed("\x1b[?25l1\r\n2\r\n3\r\n\x1b[31m█\x1b[0m");
    let mut sel = Selection::new(
        SelectionType::Simple,
        Point::new(Line(0), Column(3)),
        Side::Left,
    );
    sel.update(Point::new(Line(0), Column(5)), Side::Right);
    s.term.selection = Some(sel);
    s.draw(0.75, true, "");
    assert!(s.has(4, 0, Theme::GLAS.selection));
    assert!(!s.has(7, 0, Theme::GLAS.selection));
    assert!(s.has(0, 2, Theme::GLAS.ansi[1]));

    s.term
        .scroll_display(alacritty_terminal::grid::Scroll::Delta(1));
    s.draw(0.75, true, "");
    assert!(!s.has(0, 2, Theme::GLAS.ansi[1]), "scrolled out of view");
}

#[test]
fn what_was_found_stands_out() {
    let mut s = Screen::new(12, 3);
    s.feed("\x1b[?25lfound \x1b[41mfound\x1b[0m\r\n\r\nfo");
    let at = |line, column| Point::new(Line(line), Column(column));
    s.found = vec![(at(0, 0), at(0, 4)), (at(0, 6), at(0, 10))];
    let mut selection = Selection::new(SelectionType::Simple, at(0, 6), Side::Left);
    selection.update(at(0, 10), Side::Right);
    s.term.selection = Some(selection);
    s.draw(0.5, true, "");
    let (other, chosen) = Theme::GLAS.found();
    assert_ne!(other, chosen);
    assert!(s.has(0, 0, other) && s.has(4, 0, other));
    assert!(!s.has(5, 0, other) && !s.has(5, 0, chosen));
    assert!(s.has(6, 0, chosen) && s.has(10, 0, chosen));
    assert!(!s.has(6, 0, Theme::GLAS.selection));
    assert!(!s.has(0, 2, other), "it goes by the place");
}

#[test]
fn links_are_underlined_under_the_pointer() {
    let mut s = Screen::new(6, 3);
    s.feed("\x1b[?25l\x1b[31m");
    let red = Theme::GLAS.ansi[1];
    // Spaces, so that nothing but the line can be red.
    s.link = Some((
        Point::new(Line(0), Column(4)),
        Point::new(Line(1), Column(1)),
    ));
    s.feed("            ");
    s.draw(0.75, true, "");
    let lined: Vec<_> = (0..12).filter(|i| s.has(i % 6, i / 6, red)).collect();
    assert_eq!(lined, [4, 5, 6, 7]);
}

#[test]
fn dead_keys_show_at_the_cursor() {
    let mut s = Screen::new(10, 3);
    s.draw(0.75, true, "");
    let before = s.cell(0, 0);
    s.draw(0.75, true, "´");
    assert_ne!(before, s.cell(0, 0));
    assert!(s.has(0, 0, Theme::GLAS.fg), "underlined");
}

#[test]
fn code_in_nano_gets_the_colors_of_the_theme() {
    let mut s = Screen::new(50, 8);
    s.feed("\x1b[?1049h\x1b[H\x1b[7m  UW PICO 5.09    File: a.c   \x1b[m\x1b[?25l");
    s.feed("\x1b[3H\"█\x1b[31m█\x1b[m\x1b[7m█\x1b[m\" █");
    s.draw(0.75, true, "");
    assert!(s.has(1, 2, Theme::GLAS.ansi[2]));
    assert!(s.has(2, 2, Theme::GLAS.ansi[1]), "has its own color");
    assert!(!s.has(3, 2, Theme::GLAS.ansi[2]), "selected in nano");
    assert!(s.has(6, 2, Theme::GLAS.fg), "not a string");
    s.color_code = false;
    s.draw(0.75, true, "");
    assert!(s.has(1, 2, Theme::GLAS.fg));
}

#[test]
fn many_different_glyphs_outgrow_the_atlas() {
    let mut s = Screen::new(80, 40);
    let text: String = (0x4e00u32..0x4e00 + 1500)
        .filter_map(char::from_u32)
        .collect();
    s.feed(&format!("\x1b[?25l{text}\x1b[H\x1b[31m█"));
    s.draw(1.0, true, "");
    assert!(s.has(0, 0, Theme::GLAS.ansi[1]));
    for col in [10, 40, 70] {
        assert!(s.cell(col, 30).iter().any(|p| p[0] > 180), "column {col}");
    }
}

#[test]
fn sample_screen() {
    let mut s = Screen::new(84, 17);
    s.feed(concat!(
        "\x1b[94m~/dev/private/crust\x1b[0m \x1b[91m❯\x1b[93m❯\x1b[92m❯\x1b[0m \x1b[33mll\x1b[0m ",
        "\x1b[36m'Grüße, ÄÖÜß €'\x1b[0m\r\n",
        "drwxr-xr-x  8 admin staff  256B \x1b[1;34msrc\x1b[0m  \x1b[1mbold\x1b[0m \x1b[3mitalic\x1b[0m ",
        "\x1b[2mdim\x1b[0m \x1b[7minverse\x1b[0m \x1b[9mstrike\x1b[0m\r\n",
        "\x1b[4msingle\x1b[0m \x1b[4:2mdouble\x1b[0m \x1b[4:3m\x1b[58;5;1mcurly line\x1b[0m ",
        "\x1b[4:4mdotted\x1b[0m \x1b[4:5mdashed\x1b[0m  e\u{301} n\u{303}  漢字 🚀🎉 \u{f07b} \u{e0b0}\u{e0b2}\r\n",
        "╭──────┬──────╮  ┌──┲━━┓  ╔══╦══╗  ╓──╥──╖  ▁▂▃▄▅▆▇█  ░▒▓  ⣿⡇⠁\r\n",
        "│ fzf  │ box  │  │  ┃  ┃  ║  ║  ║  ║  ║  ║  ▏▎▍▌▋▊▉█  ▚▞▙▟  ╱╲╳\r\n",
        "├──────┼──────┤  ┢━━╋━━┪  ╠══╬══╣  ╟──╫──╢  ┄┄┄┅┅┅ ╌╌ ╍╍\r\n",
        "╰──────┴──────╯  ┗━━┻━━┛  ╚══╩══╝  ╙──╨──╜\r\n",
    ));
    for row in 0..2 {
        for i in 0..8 {
            s.feed(&format!(
                "\x1b[{}m████\x1b[0m\x1b[{}m    \x1b[0m",
                30 + i + row * 60,
                40 + i + row * 60
            ));
        }
        s.feed("\r\n");
    }
    for i in 0..80 {
        s.feed(&format!("\x1b[48;2;{};{};200m ", i * 3, 255 - i * 3));
    }
    s.feed("\x1b[0m\r\n$ ");
    s.draw(0.75, true, "");
    assert!(s.has(0, 7, Theme::GLAS.ansi[0]));

    if let Ok(path) = std::env::var("CRUST_SNAPSHOT") {
        let mut out = format!("P6 {} {} 255\n", s.width, s.pixels.len() / 4 / s.width).into_bytes();
        for p in s.pixels.chunks(4) {
            // On top of a medium blue, to make the transparency visible.
            let over =
                |v: u8, back: u32| (v as u32 + back * (255 - p[3] as u32) / 255).min(255) as u8;
            out.extend([over(p[2], 40), over(p[1], 90), over(p[0], 105)]);
        }
        std::fs::write(path, out).unwrap();
    }
}

#[test]
fn programs_can_change_the_background() {
    let mut s = Screen::new(10, 3);
    s.feed("\x1b[?25l\x1b]10;#073642\x07\x1b]11;#fdf6e3\x07a\x1b[7m \x1b[m");
    let (fg, bg) = (Rgb(0x07, 0x36, 0x42), Rgb(0xfd, 0xf6, 0xe3));
    s.draw(1.0, true, "");
    assert!(s.has(5, 1, bg) && !s.has(5, 1, Theme::GLAS.bg));
    assert_eq!(
        s.pixel(0, 0),
        [bg.0, bg.1, bg.2, 255],
        "also around the grid"
    );
    assert!(s.has(1, 0, fg), "the other way round");
    s.feed("\x1b[2;1H\x1b[7m█\x1b[m\x1b[3;1H");
    s.draw(1.0, true, "´");
    assert!(s.has(0, 1, bg), "the letter in a cell like that");
    assert!(s.has(0, 2, bg) && s.has(0, 2, fg), "and unfinished text");

    s.draw(0.5, true, "");
    let half = s.pixel(0, 0);
    assert!(
        half[3].abs_diff(128) <= 1,
        "as transparent as ever: {half:?}"
    );
    assert!(half[0].abs_diff(bg.0 / 2) <= 1);

    s.feed("\x1b]110\x07\x1b]111\x07");
    s.draw(1.0, true, "");
    assert!(s.has(5, 1, Theme::GLAS.bg));
}

#[test]
fn unfinished_text_is_as_wide_as_in_the_grid() {
    let mut s = Screen::new(10, 3);
    s.feed("\x1b[?25l");
    for (text, cells) in [
        ("e", 1),
        ("\u{1ebf}", 1),
        ("e\u{302}\u{301}", 1),
        ("…", 1),
        ("語", 2),
        ("\u{1112}\u{1161}", 2),
        ("ế語x", 4),
    ] {
        s.draw(0.75, true, text);
        let lined: Vec<_> = (0..10).filter(|c| s.has(*c, 0, Theme::GLAS.fg)).collect();
        assert_eq!(lined, Vec::from_iter(0..cells), "{text}");
    }
}

#[test]
fn a_screen_full_of_emoji_has_no_gaps() {
    let mut s = Screen::new(80, 10);
    // Animals and things. Two of them are as narrow as a letter.
    let all = ('\u{1f400}'..='\u{1f4fc}').filter(|c| !"\u{1f43f}\u{1f441}".contains(*c));
    let text = String::from_iter(all);
    s.feed(&format!("\x1b[?25l{text}"));
    s.draw(1.0, true, "");
    let Rgb(r, g, b) = Theme::GLAS.bg;
    let is_blank = |c: &(usize, char)| {
        let (col, row) = (2 * c.0 % 80, 2 * c.0 / 80);
        let cells = [s.cell(col, row), s.cell(col + 1, row)];
        cells.iter().flatten().all(|p| *p == [r, g, b, 255])
    };
    let blank = text.chars().enumerate().filter(is_blank);
    assert_eq!(String::from_iter(blank.map(|(_, c)| c)), "");
}
