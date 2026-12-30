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
}
