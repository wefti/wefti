// SPDX-License-Identifier: MIT OR Apache-2.0

use std::fmt::Write as _;

use super::frame::Style;

pub(super) const WIDTH: usize = 52;
pub(super) const ROWS: usize = 10;

// Each terminal cell contains eight samples in two columns and four rows.
pub(super) struct Pixels([[[u8; 8]; WIDTH]; ROWS]);

impl Pixels {
    pub(super) fn new() -> Self {
        Self([[[0; 8]; WIDTH]; ROWS])
    }

    pub(super) fn put(&mut self, x: i32, y: i32, color: u8) {
        let (x, y) = (x as usize, y as usize);
        if let Some(pixel) = self
            .0
            .get_mut(y / 4)
            .and_then(|row| row.get_mut(x / 2))
            .and_then(|samples| samples.get_mut(y % 4 * 2 + x % 2))
        {
            *pixel = color;
        }
    }

    pub(super) fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: u8) {
        for row in y..y + h {
            for col in x..x + w {
                self.put(col, row, color);
            }
        }
    }

    pub(super) fn line(&mut self, x: i32, y: i32, end_x: i32, end_y: i32, color: u8) {
        let dx = end_x - x;
        let dy = end_y - y;
        let steps = dx.abs().max(dy.abs()).max(1);
        let offset = |i: i32, delta: i32| (2 * i * delta + steps).div_euclid(2 * steps);
        for i in 0..=steps {
            self.put(x + offset(i, dx), y + offset(i, dy), color);
        }
    }

    /// Fills an oval with a fractional centre and fractional radii.
    pub(super) fn oval(&mut self, cx: f64, cy: f64, rx: f64, ry: f64, color: u8) {
        let (x, y) = (cx.round() as i32, cy.round() as i32);
        for j in -(ry.ceil() as i32)..=ry.floor() as i32 {
            for i in -(rx.ceil() as i32)..=rx.floor() as i32 {
                let (u, v) = (f64::from(i) / rx, f64::from(j) / ry);
                if u * u + v * v <= 1.05 {
                    self.put(x + i, y + j, color);
                }
            }
        }
    }

    pub(super) fn sparkle(&mut self, x: i32, y: i32, size: i32, color: u8) {
        self.put(x, y, color);
        for sign in [-1, 1] {
            if size > 0 {
                self.put(x + sign, y, color.saturating_sub(2));
                self.put(x, y + sign, color.saturating_sub(2));
            }
            if size > 1 {
                self.put(x, y + sign * 2, color.saturating_sub(4));
            }
        }
    }

    pub(super) fn lines(&self, style: &Style) -> Vec<String> {
        self.0
            .iter()
            .map(|row| {
                let mut line = String::new();
                let mut active = (0, 0);
                for &samples in row {
                    let (glyph, fg, bg) = cell(samples, style.color);
                    if style.color {
                        if fg != 0 && fg != active.0 {
                            select(&mut line, style, fg, false);
                            active.0 = fg;
                        }
                        if bg != active.1 {
                            select(&mut line, style, bg, true);
                            active.1 = bg;
                        }
                    }
                    line.push(glyph);
                }
                if active != (0, 0) {
                    line.push_str("\x1b[0m");
                }
                line
            })
            .collect()
    }
}

// Each block can show two colors. Preserve the silhouette against the terminal
// background. On the inside, choose the pair with the least color error.
fn cell(samples: [u8; 8], color: bool) -> (char, u8, u8) {
    let [first, ..] = samples;
    if samples.iter().all(|&s| s == first) {
        return solid(first, color);
    }
    let mut shades = 0u32;
    for c in samples {
        shades |= 1 << c;
    }
    let mut best = (u16::MAX, 0, 0, 0u8);
    while shades != 0 {
        let bg = shades.trailing_zeros() as u8;
        shades &= shades - 1;
        let mut rest = shades;
        while rest != 0 {
            let fg = rest.trailing_zeros() as u8;
            rest &= rest - 1;
            let mut mask = 0;
            let mut error = 0;
            for (bit, sample) in samples.into_iter().enumerate() {
                let a = distance(sample, bg);
                let b = distance(sample, fg);
                if b < a {
                    mask |= 1 << bit;
                }
                error += a.min(b);
            }
            if error < best.0 {
                best = (error, fg, bg, mask);
            }
        }
        if bg == 0 {
            break;
        }
    }
    let (_, fg, bg, mask) = best;
    if mask == 0 {
        return solid(bg, color);
    }
    if mask == 255 {
        return solid(fg, color);
    }
    if mask == 0b11000000 {
        return ('▂', fg, bg);
    }
    if mask == 0b11111100 {
        return ('▆', fg, bg);
    }
    if bg != 0 && color {
        if mask == 0b00000011 {
            return ('▆', bg, fg);
        }
        if mask == 0b00111111 {
            return ('▂', bg, fg);
        }
    }
    let quadrants = [5, 10, 80, 160];
    let mut bits = 0;
    for (i, pair) in quadrants.into_iter().enumerate() {
        if mask & pair == pair {
            bits |= 1 << i;
        }
    }
    // A dot or a thin stroke would vanish if we rounded it to a quadrant.
    if bits == 0 && (bg == 0 || mask.count_ones() <= 2) {
        let mut dots = 0;
        for (i, bit) in [1, 8, 2, 16, 4, 32, 64, 128].into_iter().enumerate() {
            if mask & (1 << i) != 0 {
                dots |= bit
            }
        }
        return (char::from_u32(0x2800 + dots).unwrap_or('·'), fg, bg);
    }
    if bits == 0 || mask.count_ones() >= 7 {
        for (i, pair) in quadrants.into_iter().enumerate() {
            if mask & pair != 0 {
                bits |= 1 << i;
            }
        }
    }
    const BLOCKS: [char; 16] = [
        ' ', '▘', '▝', '▀', '▖', '▌', '▞', '▛', '▗', '▚', '▐', '▜', '▄', '▙', '▟', '█',
    ];
    let glyph = BLOCKS.get(bits).copied().unwrap_or(' ');
    if !color && bg != 0 && distance(fg, bg) < 12 {
        return solid(fg, color);
    }
    (glyph, fg, bg)
}

fn solid(c: u8, color: bool) -> (char, u8, u8) {
    let glyph = match c {
        0 => ' ',
        _ if color => '█',
        1..=3 => '░',
        4..=5 | 11 => '▒',
        6..=7 | 12..=13 => '▓',
        _ => '█',
    };
    (glyph, c, 0)
}

fn distance(a: u8, b: u8) -> u16 {
    if a == b {
        return 0;
    }
    let level = |c: u8| match c {
        11..=16 => c - 8,
        17 => 7,
        _ => c,
    };
    let delta = level(a).abs_diff(level(b));
    let different_ink = (a > 10) != (b > 10);
    u16::from(delta).pow(2)
        + if a == 17 || b == 17 {
            120
        } else if different_ink {
            22
        } else {
            0
        }
}

fn select(out: &mut String, style: &Style, color: u8, background: bool) {
    let base = if background { 40 } else { 30 };
    if color == 0 {
        let _ = write!(out, "\x1b[{}m", base + 9);
    } else if style.basic {
        let code = match color {
            1..=2 => base + if style.light { 7 } else { 0 },
            3..=6 => base + 60,
            7..=10 => base + if style.light { 0 } else { 7 },
            17 => base + 1,
            _ => base + 3,
        };
        let _ = write!(out, "\x1b[{code}m");
    } else {
        let [r, g, b] = rgb(color, style.light);
        let _ = write!(out, "\x1b[{};2;{r};{g};{b}m", base + 8);
    }
}

fn rgb(c: u8, light: bool) -> [u16; 3] {
    let (paper, ink, gold, alert) = if light {
        ([245, 241, 232], [19, 23, 29], [154, 91, 19], [174, 56, 37])
    } else {
        (
            [12, 15, 18],
            [243, 239, 232],
            [217, 155, 67],
            [246, 136, 117],
        )
    };
    let blend = |from: [u16; 3], to: [u16; 3], pct: u16| {
        let channel = |x: u16, y: u16| (x * (100 - pct) + y * pct + 50) / 100;
        let [r, g, b] = from;
        let [r2, g2, b2] = to;
        [channel(r, r2), channel(g, g2), channel(b, b2)]
    };
    match c {
        0..=10 => blend(paper, ink, u16::from(c) * 10),
        11..=15 => blend(paper, gold, 49 + (u16::from(c - 11) * 51 + 2) / 4),
        16 => blend(gold, ink, 42),
        _ => alert,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fine_strokes_and_solid_edges_use_one_terminal_column() {
        assert_eq!(cell([0, 0, 0, 0, 0, 0, 9, 9], true), ('▂', 9, 0));
        assert_eq!(cell([1, 1, 1, 1, 9, 9, 9, 9], true), ('▄', 9, 1));
        assert_eq!(cell([9, 0, 9, 0, 0, 9, 0, 9], true), ('▚', 9, 0));
        assert_eq!(cell([9, 0, 0, 0, 0, 0, 0, 9], true), ('⢁', 9, 0));
        assert_eq!(cell([4; 8], false).0, '▒');
        assert_eq!(cell([0; 8], false).0, ' ');
    }

    #[test]
    fn clip_parts_outside_the_picture() {
        let mut p = Pixels::new();
        p.rect(-2, -2, 3, 3, 10);
        p.line(103, 39, 108, 45, 9);
        let flat: Vec<_> =
            p.0.into_iter()
                .flatten()
                .flatten()
                .filter(|&c| c != 0)
                .collect();
        assert_eq!(flat, [10, 9]);
    }
}
