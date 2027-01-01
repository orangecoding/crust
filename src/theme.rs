//! Terminal colors.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    const fn hex(v: u32) -> Rgb {
        Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }

    /// Mixes `amount` (0.0 to 1.0) of `other` into this color.
    pub fn mix(self, other: Rgb, amount: f32) -> Rgb {
        let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
        Rgb(m(self.0, other.0), m(self.1, other.1), m(self.2, other.2))
    }

    fn parse(s: &str) -> Option<Rgb> {
        if s.len() != 6 {
            return None;
        }
        u32::from_str_radix(s, 16).ok().map(Rgb::hex)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme {
    pub fg: Rgb,
    pub bg: Rgb,
    pub cursor: Rgb,
    pub selection: Rgb,
    pub ansi: [Rgb; 16],
}

/// For a light ground. All of them can be read there, white as well, which becomes a grey.
const PAPER: [Rgb; 16] = [
    Rgb::hex(0x263238),
    Rgb::hex(0xc62828),
    Rgb::hex(0x2e7d32),
    Rgb::hex(0x8f6200),
    Rgb::hex(0x1565c0),
    Rgb::hex(0xa8327c),
    Rgb::hex(0x00757f),
    Rgb::hex(0x546e7a),
    Rgb::hex(0x607d8b),
    Rgb::hex(0xd84343),
    Rgb::hex(0x388e3c),
    Rgb::hex(0xa87400),
    Rgb::hex(0x1e7fd6),
    Rgb::hex(0xc2488f),
    Rgb::hex(0x00868f),
    Rgb::hex(0x78909c),
];

/// How well one color stands out from another, from 1 to 21, the way the rules for web pages count.
fn contrast(a: Rgb, b: Rgb) -> f32 {
    let light = |c: Rgb| {
        let part = |v: u8| (v as f32 / 255.0).powf(2.2);
        0.2126 * part(c.0) + 0.7152 * part(c.1) + 0.0722 * part(c.2) + 0.05
    };
    let (a, b) = (light(a), light(b));
    a.max(b) / a.min(b)
}

impl Theme {
    /// The built-in theme, used when there is no iTerm2 or Terminal profile to take over.
    pub const GLAS: Theme = Theme {
        fg: Rgb::hex(0xeceff2),
        bg: Rgb::hex(0x1f282e),
        cursor: Rgb::hex(0xf0f0f0),
        selection: Rgb::hex(0x3f5964),
        ansi: [
            Rgb::hex(0x37474f),
            Rgb::hex(0xec5f5f),
            Rgb::hex(0x7fdc9a),
            Rgb::hex(0xf5b83f),
            Rgb::hex(0x5fb0ea),
            Rgb::hex(0xe58fc0),
            Rgb::hex(0x84f0fa),
            Rgb::hex(0xeceff2),
            Rgb::hex(0x8a979e),
            Rgb::hex(0xf09083),
            Rgb::hex(0xc5f5cc),
            Rgb::hex(0xfce58d),
            Rgb::hex(0x7bc0f6),
            Rgb::hex(0xf5b5d8),
            Rgb::hex(0xb2f7fd),
            Rgb::hex(0xffffff),
        ],
    };

    /// The colors on a ground that somebody else has chosen, as far as nothing else is known about
    /// them. Those of the built-in theme are made for a dark one.
    pub fn on(bg: Rgb) -> Theme {
        let text = Theme::text_on(bg);
        if text != Rgb(0, 0, 0) {
            return Theme { bg, ..Theme::GLAS };
        }
        // Some grounds are only just light, and need darker colors than white paper does.
        let readable = |c: Rgb| {
            let mut darker = (0..10).map(|n| c.mix(text, n as f32 / 10.0));
            darker.find(|c| contrast(*c, bg) >= 3.0).unwrap_or(text)
        };
        Theme {
            fg: text,
            bg,
            cursor: text,
            selection: bg.mix(text, 0.2),
            ansi: PAPER.map(readable),
        }
    }

    /// Color for an index of alacritty's table: 0-15 ANSI, 16-231 cube, 232-255 gray ramp,
    /// then the named colors (foreground, background, cursor, dim variants).
    pub fn indexed(&self, i: usize) -> Rgb {
        match i {
            0..=15 => self.ansi[i],
            16..=231 => {
                let level = |n: usize| if n == 0 { 0 } else { (55 + n * 40) as u8 };
                let n = i - 16;
                Rgb(level(n / 36), level(n / 6 % 6), level(n % 6))
            }
            232..=255 => {
                let v = (8 + (i - 232) * 10) as u8;
                Rgb(v, v, v)
            }
            257 => self.bg,
            258 => self.cursor,
            259..=266 => self.dim(self.ansi[i - 259]),
            268 => self.dim(self.fg),
            _ => self.fg,
        }
    }

    /// Behind what a search has found: all of it, and the one on display.
    pub fn found(&self) -> (Rgb, Rgb) {
        (self.bg.mix(self.ansi[3], 0.35), self.ansi[3])
    }

    /// Black or white, whichever is easier to read on a color.
    pub fn text_on(c: Rgb) -> Rgb {
        // How bright the eye takes it to be.
        let bright = 0.299 * c.0 as f32 + 0.587 * c.1 as f32 + 0.114 * c.2 as f32;
        if bright > 127.0 {
            Rgb(0, 0, 0)
        } else {
            Rgb(255, 255, 255)
        }
    }

    /// The "faint" variant of a color.
    pub fn dim(&self, c: Rgb) -> Rgb {
        c.mix(self.bg, 0.4)
    }

    /// One line of comma separated hex values, the form stored in the preferences.
    pub fn serialize(&self) -> String {
        [self.fg, self.bg, self.cursor, self.selection]
            .iter()
            .chain(&self.ansi)
            .map(|c| format!("{:02x}{:02x}{:02x}", c.0, c.1, c.2))
            .collect::<Vec<_>>()
            .join(",")
    }

    pub fn parse(s: &str) -> Option<Theme> {
        let colors: Vec<Rgb> = s.split(',').map(Rgb::parse).collect::<Option<_>>()?;
        let ansi: [Rgb; 16] = colors.get(4..)?.try_into().ok()?;
        Some(Theme {
            fg: colors[0],
            bg: colors[1],
            cursor: colors[2],
            selection: colors[3],
            ansi,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_a_round_trip() {
        assert_eq!(Theme::parse(&Theme::GLAS.serialize()), Some(Theme::GLAS));
    }

    #[test]
    fn rejects_damaged_values() {
        let good = Theme::GLAS.serialize();
        assert_eq!(Theme::parse(""), None);
        assert_eq!(Theme::parse(&good[..good.len() - 7]), None);
        assert_eq!(Theme::parse(&good.replace("1f282e", "zzzzzz")), None);
        assert_eq!(Theme::parse(&format!("{good},000000")), None);
    }

    #[test]
    fn text_can_be_read_on_every_color() {
        let (black, white) = (Rgb(0, 0, 0), Rgb(255, 255, 255));
        assert_eq!(Theme::text_on(Rgb(0xf5, 0xb8, 0x3f)), black);
        assert_eq!(Theme::text_on(Rgb(0xff, 0xff, 0x00)), black);
        assert_eq!(Theme::text_on(Rgb(0x80, 0x60, 0x00)), white);
        assert_eq!(Theme::text_on(Rgb(0x00, 0x00, 0xff)), white);
    }

    #[test]
    fn color_cube_matches_xterm() {
        let t = Theme::GLAS;
        assert_eq!(t.indexed(16), Rgb(0, 0, 0));
        assert_eq!(t.indexed(196), Rgb(255, 0, 0));
        assert_eq!(t.indexed(67), Rgb(95, 135, 175));
        assert_eq!(t.indexed(231), Rgb(255, 255, 255));
        assert_eq!(t.indexed(232), Rgb(8, 8, 8));
        assert_eq!(t.indexed(255), Rgb(238, 238, 238));
    }

    #[test]
    fn named_colors_sit_behind_the_palette() {
        let t = Theme::GLAS;
        assert_eq!(t.indexed(256), t.fg);
        assert_eq!(t.indexed(257), t.bg);
        assert_eq!(t.indexed(258), t.cursor);
        assert_eq!(t.indexed(260), t.dim(t.ansi[1]));
    }

    #[test]
    fn a_light_ground_gets_dark_colors() {
        // White paper, the yellow and the beige one of Terminal, and a grey that is only just light.
        for bg in [0xffffff, 0xfef49c, 0xdfdbc3, 0x929292, 0x808080].map(Rgb::hex) {
            let t = Theme::on(bg);
            assert_eq!((t.bg, t.fg, t.cursor), (bg, Rgb(0, 0, 0), Rgb(0, 0, 0)));
            for c in t.ansi.into_iter().chain([t.fg]) {
                assert!(contrast(c, bg) >= 3.0, "{c:?} on {bg:?}");
            }
            assert!(contrast(t.fg, t.selection) >= 3.0, "{bg:?}");
        }
        assert_eq!(Theme::on(Rgb(255, 255, 255)).ansi, PAPER);
        // Dark ones keep what they have always had.
        assert_eq!(Theme::on(Theme::GLAS.bg), Theme::GLAS);
        let black = Theme::on(Rgb(0, 0, 0));
        assert_eq!((black.fg, black.ansi), (Theme::GLAS.fg, Theme::GLAS.ansi));
    }

    #[test]
    fn contrast_goes_from_1_to_21() {
        let (black, white) = (Rgb(0, 0, 0), Rgb(255, 255, 255));
        assert_eq!(contrast(white, white), 1.0);
        assert!((contrast(black, white) - 21.0).abs() < 0.01);
        assert_eq!(contrast(black, white), contrast(white, black));
    }
}
