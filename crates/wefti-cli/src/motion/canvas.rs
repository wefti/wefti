// SPDX-License-Identifier: MIT OR Apache-2.0

use std::fmt::Write as _;

use super::frame::Style;
use super::generated_art::{Role, Sprite};

#[derive(Clone, Copy)]
struct Cell {
    glyph: char,
    fg: Role,
    bg: Role,
}

const EMPTY: Cell = Cell {
    glyph: ' ',
    fg: Role::Clear,
    bg: Role::Clear,
};

pub(super) struct Canvas {
    width: usize,
    cells: Vec<Cell>,
}

impl Canvas {
    pub(super) fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            cells: vec![EMPTY; width * height],
        }
    }

    pub(super) fn put(&mut self, col: usize, row: usize, glyph: char, fg: Role, bg: Role) {
        if col < self.width
            && let Some(cell) = self.cells.get_mut(row * self.width + col)
        {
            *cell = Cell { glyph, fg, bg };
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
                let mut active = (Role::Clear, Role::Clear);
                for cell in row {
                    if style.color && active != (cell.fg, cell.bg) {
                        if active.0 != cell.fg {
                            select(&mut line, style, cell.fg, false);
                        }
                        if active.1 != cell.bg {
                            select(&mut line, style, cell.bg, true);
                        }
                        active = (cell.fg, cell.bg);
                    }
                    line.push(cell.glyph);
                }
                if active != (Role::Clear, Role::Clear) {
                    line.push_str("\x1b[0m");
                }
                line
            })
            .collect()
    }
}

fn select(line: &mut String, style: &Style, role: Role, background: bool) {
    let base = if background { 40 } else { 30 };
    if role == Role::Clear {
        let _ = write!(line, "\x1b[{}m", base + 9);
    } else if style.basic {
        let code = match role.ansi16() {
            Some(i) if i >= 8 => base + 60 + i - 8,
            Some(i) => base + i,
            None => base + 9,
        };
        let _ = write!(line, "\x1b[{code}m");
    } else {
        let [r, g, b] = if style.light {
            role.light()
        } else {
            role.dark()
        };
        let _ = write!(line, "\x1b[{};2;{r};{g};{b}m", base + 8);
    }
}
