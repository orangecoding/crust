//! Draws lines, blocks and a few prompt symbols pixel by pixel. Taken from a font they leave gaps
//! between cells, because fonts do not know the exact cell size.

/// Line weight per arm in the order up, right, down, left. 0 none, 1 light, 2 heavy, 3 double.
/// Covers U+2500 to U+257F; "" marks dashes, arcs and diagonals, which are handled separately.
#[rustfmt::skip]
const ARMS: [&str; 128] = [
    "0101", "0202", "1010", "2020", "", "", "", "", "", "", "", "",
    "0110", "0210", "0120", "0220", "0011", "0012", "0021", "0022",
    "1100", "1200", "2100", "2200", "1001", "1002", "2001", "2002",
    "1110", "1210", "2110", "1120", "2120", "2210", "1220", "2220",
    "1011", "1012", "2011", "1021", "2021", "2012", "1022", "2022",
    "0111", "0112", "0211", "0212", "0121", "0122", "0221", "0222",
    "1101", "1102", "1201", "1202", "2101", "2102", "2201", "2202",
    "1111", "1112", "1211", "1212", "2111", "1121", "2121", "2112",
    "2211", "1122", "1221", "2212", "1222", "2122", "2221", "2222",
    "", "", "", "",
    "0303", "3030", "0310", "0130", "0330", "0013", "0031", "0033",
    "1300", "3100", "3300", "1003", "3001", "3003",
    "1310", "3130", "3330", "1013", "3031", "3033",
    "0313", "0131", "0333", "1303", "3101", "3303",
    "1313", "3131", "3333",
    "", "", "", "", "", "", "",
    "0001", "1000", "0100", "0010", "0002", "2000", "0200", "0020",
    "0201", "1020", "0102", "2010",
];

struct Canvas {
    w: i32,
    h: i32,
    data: Vec<u8>,
}

impl Canvas {
    fn rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) {
        for y in y0.max(0)..y1.min(self.h) {
            for x in x0.max(0)..x1.min(self.w) {
                self.data[(y * self.w + x) as usize] = 255;
            }
        }
    }

    /// Fills every pixel with the coverage `f` returns for its center.
    fn shade(&mut self, f: impl Fn(f32, f32) -> f32) {
        for y in 0..self.h {
            for x in 0..self.w {
                let v = (f(x as f32 + 0.5, y as f32 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
                let p = &mut self.data[(y * self.w + x) as usize];
                *p = v.max(*p);
            }
        }
    }
}

/// Coverage bitmap (`w * h` bytes, top row first) for `c`, or `None` if the font should draw it.
pub fn glyph(c: char, w: usize, h: usize) -> Option<Vec<u8>> {
    let mut cv = Canvas {
        w: w as i32,
        h: h as i32,
        data: vec![0; w * h],
    };
    let t = ((h as f32 / 14.0).round() as i32).max(1);
    match c {
        '\u{2500}'..='\u{257f}' => lines(&mut cv, c as usize - 0x2500, t),
        '\u{2580}'..='\u{259f}' => blocks(&mut cv, c),
        '\u{2800}'..='\u{28ff}' => braille(&mut cv, c as u32 - 0x2800),
        '\u{e0b0}'..='\u{e0b3}' => powerline(&mut cv, c, t as f32),
        _ => return None,
    }
    Some(cv.data)
}

fn lines(cv: &mut Canvas, i: usize, t: i32) {
    if !ARMS[i].is_empty() {
        let mut arms = [0; 4];
        for (arm, b) in arms.iter_mut().zip(ARMS[i].bytes()) {
            *arm = (b - b'0') as i32;
        }
        return junction(cv, arms, t);
    }
    match i {
        0x04..=0x0b => dashes(cv, if i < 0x08 { 3 } else { 4 }, i & 2 != 0, t << (i & 1)),
        0x4c..=0x4f => dashes(cv, 2, i & 2 != 0, t << (i & 1)),
        0x6d..=0x70 => arc(cv, i, t),
        _ => {
            let (w, h, half) = (cv.w as f32, cv.h as f32, t as f32 / 2.0);
            let len = w.hypot(h);
            // Distance to the diagonals from bottom left to top right, and top left to bottom right.
            let rising = move |x: f32, y: f32| ((x * h + y * w - w * h) / len).abs();
            let falling = move |x: f32, y: f32| ((x * h - y * w) / len).abs();
            if i != 0x72 {
                cv.shade(|x, y| half - rising(x, y) + 0.5);
            }
            if i != 0x71 {
                cv.shade(|x, y| half - falling(x, y) + 0.5);
            }
        }
    }
}

/// Straight arms that meet in the middle of the cell.
fn junction(cv: &mut Canvas, arms: [i32; 4], t: i32) {
    let (w, h) = (cv.w, cv.h);
    for (d, &weight) in arms.iter().enumerate() {
        if weight == 0 {
            continue;
        }
        let (before, after) = (arms[(d + 3) % 4], arms[(d + 1) % 4]);
        let widest = before.max(after);
        // For each parallel stroke: offset from the middle, thickness, and how far it reaches past
        // the middle (negative stops short of it).
        let strokes: Vec<(i32, i32, i32)> = if weight == 3 {
            // `side` is the direction the stroke is shifted to: clockwise or counterclockwise.
            [(after, before, 1), (before, after, -1)]
                .into_iter()
                .map(|(same, other, side)| {
                    let reach = match (same, other) {
                        (3, _) => -t,
                        (_, 3) => t,
                        _ => 0,
                    };
                    // Clockwise is right, down, left, up: positive axis for up and right arms.
                    let sign = if d < 2 { side } else { -side };
                    (sign * t, t, reach)
                })
                .collect()
        } else {
            let thick = t * weight;
            let reach = match widest {
                3 if before == 3 && after == 3 && arms[(d + 2) % 4] == 0 => -t,
                3 => t,
                2 => t / 2,
                _ => 0,
            };
            vec![(0, thick, reach)]
        };
        for (offset, thick, reach) in strokes {
            let (cx, cy) = ((w - thick) / 2 + offset, (h - thick) / 2 + offset);
            // The far edge of a light stroke through the middle, extended by `reach`.
            let (mx, my) = ((w - t) / 2, (h - t) / 2);
            match d {
                0 => cv.rect(cx, 0, cx + thick, my + t + reach),
                1 => cv.rect(mx - reach, cy, w, cy + thick),
                2 => cv.rect(cx, my - reach, cx + thick, h),
                _ => cv.rect(0, cy, mx + t + reach, cy + thick),
            }
        }
    }
}

fn dashes(cv: &mut Canvas, n: i32, vertical: bool, t: i32) {
    let len = if vertical { cv.h } else { cv.w };
    let gap = (len / (n * 3)).max(1);
    for k in 0..n {
        let (a, b) = (len * k / n + gap / 2, len * (k + 1) / n - (gap - gap / 2));
        if vertical {
            let x = (cv.w - t) / 2;
            cv.rect(x, a, x + t, b);
        } else {
            let y = (cv.h - t) / 2;
            cv.rect(a, y, b, y + t);
        }
    }
}

/// Rounded corners. All four are the "down and right" one, mirrored.
fn arc(cv: &mut Canvas, i: usize, t: i32) {
    let (w, h, half) = (cv.w as f32, cv.h as f32, t as f32 / 2.0);
    let (cx, cy) = (
        ((cv.w - t) / 2) as f32 + half,
        ((cv.h - t) / 2) as f32 + half,
    );
    let r = (w - cx).min(h - cy).min(cx).min(cy);
    let (to_left, to_top) = (matches!(i, 0x6e | 0x6f), matches!(i, 0x6f | 0x70));
    cv.shade(|x, y| {
        let dx = if to_left { cx - x } else { x - cx };
        let dy = if to_top { cy - y } else { y - cy };
        let dist = if dx > r {
            dy.abs()
        } else if dy > r {
            dx.abs()
        } else {
            ((dx - r).hypot(dy - r) - r).abs()
        };
        half - dist + 0.5
    });
}

fn blocks(cv: &mut Canvas, c: char) {
    let (w, h) = (cv.w, cv.h);
    let part = |len: i32, n: i32| (len as f32 * n as f32 / 8.0).round() as i32;
    let n = c as i32;
    match n {
        0x2580 => cv.rect(0, 0, w, part(h, 4)),
        0x2581..=0x2588 => cv.rect(0, h - part(h, n - 0x2580), w, h),
        0x2589..=0x258f => cv.rect(0, 0, part(w, 0x2590 - n), h),
        0x2590 => cv.rect(part(w, 4), 0, w, h),
        0x2591..=0x2593 => cv.shade(|_, _| (n - 0x2590) as f32 / 4.0),
        0x2594 => cv.rect(0, 0, w, part(h, 1)),
        0x2595 => cv.rect(w - part(w, 1), 0, w, h),
        _ => {
            // Bits: 1 upper left, 2 upper right, 4 lower left, 8 lower right.
            let quadrants = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][(n - 0x2596) as usize];
            let (mx, my) = (part(w, 4), part(h, 4));
            for (bit, x0, y0, x1, y1) in [
                (1, 0, 0, mx, my),
                (2, mx, 0, w, my),
                (4, 0, my, mx, h),
                (8, mx, my, w, h),
            ] {
                if quadrants & bit != 0 {
                    cv.rect(x0, y0, x1, y1);
                }
            }
        }
    }
}

fn braille(cv: &mut Canvas, dots: u32) {
    let size = (cv.w / 4).min(cv.h / 8).max(1);
    // Bit number to column and row; the last row was added later and is out of order.
    for (bit, (col, row)) in [
        (0, 0),
        (0, 1),
        (0, 2),
        (1, 0),
        (1, 1),
        (1, 2),
        (0, 3),
        (1, 3),
    ]
    .into_iter()
    .enumerate()
    {
        if dots & (1 << bit) != 0 {
            let x = (cv.w * (2 * col + 1) / 4) - size / 2;
            let y = (cv.h * (2 * row + 1) / 8) - size / 2;
            cv.rect(x, y, x + size, y + size);
        }
    }
}

fn powerline(cv: &mut Canvas, c: char, t: f32) {
    let (w, h) = (cv.w as f32, cv.h as f32);
    let left = matches!(c, '\u{e0b2}' | '\u{e0b3}');
    let filled = matches!(c, '\u{e0b0}' | '\u{e0b2}');
    cv.shade(|x, y| {
        let x = if left { w - x } else { x };
        let edge = w * (1.0 - (2.0 * y / h - 1.0).abs());
        if filled {
            edge - x + 0.5
        } else {
            t / 2.0 - (edge - x).abs() * 0.7 + 0.5
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 13;
    const H: usize = 26;

    fn at(bits: &[u8], x: usize, y: usize) -> u8 {
        bits[y * W + x]
    }

    /// Which cell edges the glyph touches: up, right, down, left.
    fn edges(c: char) -> [bool; 4] {
        let g = glyph(c, W, H).unwrap();
        [
            (0..W).any(|x| at(&g, x, 0) > 127),
            (0..H).any(|y| at(&g, W - 1, y) > 127),
            (0..W).any(|x| at(&g, x, H - 1) > 127),
            (0..H).any(|y| at(&g, 0, y) > 127),
        ]
    }

    #[test]
    fn every_junction_touches_exactly_its_edges() {
        for (i, arms) in ARMS.iter().enumerate().filter(|(_, a)| !a.is_empty()) {
            let c = char::from_u32(0x2500 + i as u32).unwrap();
            let want: Vec<bool> = arms.bytes().map(|b| b != b'0').collect();
            assert_eq!(edges(c).to_vec(), want, "{c}");
        }
    }

    #[test]
    fn rounded_corners_line_up_with_straight_lines() {
        for (corner, square) in [('╭', '┌'), ('╮', '┐'), ('╯', '┘'), ('╰', '└')] {
            assert_eq!(edges(corner), edges(square), "{corner}");
        }
        let (line, corner) = (glyph('─', W, H).unwrap(), glyph('╭', W, H).unwrap());
        for y in 0..H {
            assert_eq!(at(&line, W - 1, y), at(&corner, W - 1, y), "row {y}");
        }
    }

    #[test]
    fn double_corner_is_hollow_and_closed() {
        let g = glyph('╔', W, H).unwrap();
        let (cx, cy) = (W / 2, H / 2);
        assert_eq!(at(&g, cx, cy), 0, "gap between the strokes");
        let filled = |y: usize| (0..W).filter(|&x| at(&g, x, y) > 0).count();
        assert!((0..H).any(|y| filled(y) > W / 2));
        assert_eq!(filled(H - 1), 4, "two strokes of two pixels");
    }

    #[test]
    fn blocks_fill_their_share() {
        let count = |c| {
            glyph(c, W, H)
                .unwrap()
                .iter()
                .filter(|&&v| v == 255)
                .count()
        };
        assert_eq!(count('█'), W * H);
        assert_eq!(count('▀'), W * H / 2);
        assert_eq!(count('▄') + count('▀'), W * H);
        assert_eq!(count('▚') + count('▞'), W * H);
        assert_eq!(count('▙') + count('▝'), W * H);
    }

    #[test]
    fn braille_dots() {
        assert!(glyph('\u{2800}', W, H).unwrap().iter().all(|&v| v == 0));
        let one = glyph('⠁', W, H).unwrap().iter().filter(|&&v| v > 0).count();
        let all = glyph('⣿', W, H).unwrap().iter().filter(|&&v| v > 0).count();
        assert_eq!(all, one * 8);
    }

    #[test]
    fn letters_come_from_the_font() {
        assert!(glyph('a', W, H).is_none());
    }

    #[test]
    fn tiny_cells_do_not_panic() {
        for c in ('\u{2500}'..='\u{259f}')
            .chain('\u{2800}'..='\u{28ff}')
            .chain('\u{e0b0}'..='\u{e0b3}')
        {
            glyph(c, 1, 1);
            glyph(c, 3, 5);
        }
    }
}
