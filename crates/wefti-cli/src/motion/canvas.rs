// SPDX-License-Identifier: MIT OR Apache-2.0

use std::fmt::Write as _;

use super::frame::Style;
use super::generated_art::{Role, Sprite};
use super::pixels;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Color {
    Weaver(Role),
    Pixel(u8),
}

impl Color {
    pub(super) fn rgb(self, light: bool) -> [u8; 3] {
        match self {
            Self::Weaver(role) if light => role.light(),
            Self::Weaver(role) => role.dark(),
            Self::Pixel(index) => pixels::rgb(index, light),
        }
    }

    fn ansi16(self, light: bool) -> Option<u8> {
        match self {
            Self::Weaver(Role::Glint) if light => Some(0),
            Self::Weaver(role) => role.ansi16(),
            Self::Pixel(index) => Some(pixels::ansi16(index, light)),
        }
    }

    fn pixel(index: u8) -> Self {
        if index == 0 {
            CLEAR
        } else {
            Self::Pixel(index)
        }
    }
}

const CLEAR: Color = Color::Weaver(Role::Clear);

#[derive(Clone, Copy)]
pub(super) struct Cell {
    pub(super) glyph: char,
    pub(super) fg: Color,
    pub(super) bg: Color,
}

const EMPTY: Cell = Cell {
    glyph: ' ',
    fg: CLEAR,
    bg: CLEAR,
};

pub(super) struct Canvas {
    pub(super) width: usize,
    pub(super) cells: Vec<Cell>,
}

impl Canvas {
    pub(super) fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            cells: vec![EMPTY; width * height],
        }
    }

    pub(super) fn from_pixels(width: usize, pixels: impl Iterator<Item = (char, u8, u8)>) -> Self {
        let cells = pixels
            .map(|(glyph, fg, bg)| Cell {
                glyph,
                fg: Color::pixel(fg),
                bg: Color::pixel(bg),
            })
            .collect();
        Self { width, cells }
    }

    pub(super) fn put(&mut self, col: usize, row: usize, glyph: char, fg: Role, bg: Role) {
        if col < self.width
            && let Some(cell) = self.cells.get_mut(row * self.width + col)
        {
            *cell = Cell {
                glyph,
                fg: Color::Weaver(fg),
                bg: Color::Weaver(bg),
            };
        }
    }

    pub(super) fn sprite(&mut self, sprite: &Sprite, x: usize, y: usize) {
        let left = x.saturating_sub(usize::from(sprite.ox)) / 2;
        let top = y.saturating_sub(usize::from(sprite.oy)) / 4;
        let width = usize::from(sprite.w);
        let colors = sprite.fg.bytes().zip(sprite.bg.bytes());
        for (i, (glyph, (fg, bg))) in sprite.glyphs.chars().zip(colors).enumerate() {
            let row = i / width;
            if row < usize::from(sprite.h)
                && let Some(fg) = Role::from_code(fg)
            {
                self.put(
                    left + i % width,
                    top + row,
                    glyph,
                    fg,
                    Role::from_code(bg).unwrap_or(Role::Clear),
                );
            }
        }
    }

    pub(super) fn lines(&self, style: &Style) -> Vec<String> {
        self.cells
            .chunks(self.width)
            .map(|row| {
                let mut line = String::new();
                let mut active = (CLEAR, CLEAR);
                for cell in row {
                    if style.color {
                        if cell.fg != CLEAR && active.0 != cell.fg {
                            select(&mut line, style, cell.fg, false);
                            active.0 = cell.fg;
                        }
                        if active.1 != cell.bg {
                            select(&mut line, style, cell.bg, true);
                            active.1 = cell.bg;
                        }
                    }
                    let glyph = match (style.color, cell.fg, cell.glyph) {
                        (false, Color::Weaver(Role::Warp | Role::Hollow), '█') => '░',
                        (false, Color::Weaver(Role::Far | Role::Wing | Role::Leaf), '█') => '▒',
                        (false, Color::Weaver(Role::Mid | Role::Branch), '█') => '▓',
                        _ => cell.glyph,
                    };
                    line.push(glyph);
                }
                if active != (CLEAR, CLEAR) {
                    line.push_str("\x1b[0m");
                }
                line
            })
            .collect()
    }
}

fn select(line: &mut String, style: &Style, color: Color, background: bool) {
    let base = if background { 40 } else { 30 };
    if color == CLEAR {
        let _ = write!(line, "\x1b[{}m", base + 9);
    } else if style.basic {
        let code = match color.ansi16(style.light) {
            Some(i) if i >= 8 => base + 60 + i - 8,
            Some(i) => base + i,
            None => base + 9,
        };
        let _ = write!(line, "\x1b[{code}m");
    } else {
        let [r, g, b] = color.rgb(style.light);
        let _ = write!(line, "\x1b[{};2;{r};{g};{b}m", base + 8);
    }
}
