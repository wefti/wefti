// SPDX-License-Identifier: MIT OR Apache-2.0

use std::fmt::Write as _;

use super::frame::Style;

pub(super) const WIDTH: usize = 52;
pub(super) const ROWS: usize = 10;

// Each terminal cell contains two square pixels, one above the other.
pub(super) struct Pixels([[u8; WIDTH]; ROWS * 2]);

impl Pixels {
    pub(super) fn new() -> Self {
        Self([[0; WIDTH]; ROWS * 2])
    }

    pub(super) fn put(&mut self, x: i32, y: i32, color: u8) {
        if let Some(pixel) = self
            .0
            .get_mut(y as usize)
            .and_then(|row| row.get_mut(x as usize))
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
            .chunks_exact(2)
            .map(|pair| {
                let mut row = String::new();
                let mut fg = 0;
                let mut bg = 0;
                let [top, bottom] = pair else { return row };
                for (&a, &b) in top.iter().zip(bottom) {
                    if !style.color {
                        row.push(mono(a, b));
                        continue;
                    }
                    let (upper, lower, glyph) = match (a, b) {
                        (0, 0) => (fg, 0, ' '),
                        (0, b) => (b, 0, '▄'),
                        (a, b) if a == b => (a, 0, '█'),
                        (a, b) => (a, b, '▀'),
                    };
                    if fg != upper {
                        select(&mut row, style, upper, false);
                        fg = upper;
                    }
                    if bg != lower {
                        select(&mut row, style, lower, true);
                        bg = lower;
                    }
                    row.push(glyph);
                }
                if fg != 0 || bg != 0 {
                    row.push_str("\x1b[0m");
                }
                row
            })
            .collect()
    }
}

fn mono(a: u8, b: u8) -> char {
    let shade = |c| if c > 10 { c - 6 } else { c };
    let (a, b) = (shade(a), shade(b));
    match (a, b) {
        (0, 0) => ' ',
        (0, _) => '▄',
        (_, 0) => '▀',
        _ if a >= b + 4 => '▀',
        _ if b >= a + 4 => '▄',
        _ => match a + b {
            0..=5 => '░',
            6..=11 => '▒',
            12..=16 => '▓',
            _ => '█',
        },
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
