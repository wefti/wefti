// SPDX-License-Identifier: MIT OR Apache-2.0

//! Small scenes use the same counts as the full pictures.

use super::State;
use super::frame::{Art, Frame, Style, Tone};

impl Art {
    pub(super) fn result(self, state: State, ascii: bool) -> &'static str {
        match (self, state) {
            (Self::Cat, State::Failed) => "=(O.O)= ~!",
            (Self::Cat, _) => "=(-.-)= z",
            (Self::Cabin, State::Failed) => "/_\\ [!]",
            (Self::Cabin, _) => "/_\\ [*]",
            (Self::Train, State::Failed) => "[=]o> |!",
            (Self::Train, _) => "[=]o> *",
            (Self::Weaver | Self::Perch, State::Failed) => "=(O)> !",
            (Self::Weaver, _) if !ascii => "=(^)> (•▾•)",
            _ => "=(^)> *",
        }
    }
}

impl Frame<'_> {
    pub(super) fn compact(&self, style: &Style) -> Vec<String> {
        let mut lines = vec![self.header(style, self.width)];
        if self.height >= 4 {
            if !style.ascii && matches!(style.art, Art::Perch | Art::Weaver) {
                lines.extend(self.perch().lines(style));
            } else {
                let tone = if self.state == State::Running {
                    Tone::Gold
                } else {
                    self.state.tone()
                };
                lines.extend(
                    self.miniature(style.art)
                        .iter()
                        .map(|s| style.paint(tone, s)),
                );
            }
        }
        if self.height >= 2 {
            lines.push(self.rail(style, self.width));
        }
        if self.state == State::Running && lines.len() < self.height {
            lines.push(self.detail(style, self.width));
        }
        lines
    }

    fn miniature(&self, art: Art) -> Vec<String> {
        let tall = self.height >= 6;
        if self.state != State::Running {
            return vec![art.result(self.state, true).to_owned()];
        }
        let tick = self.step();
        match art {
            Art::Cat => {
                let ball = match self.scaled(4) {
                    0 => "(@)",
                    1 => "(o)",
                    2 => "@",
                    3 => "o",
                    _ => "*",
                };
                let eyes = if matches!(tick % 31, 5 | 6) {
                    "-.-"
                } else {
                    "o.o"
                };
                let paw = if self.age() < 3 || tick % 14 < 4 {
                    "/"
                } else {
                    "_"
                };
                let yarn = "~".repeat(1 + self.scaled(self.width.saturating_sub(12)));
                if tall {
                    vec![
                        " /\\_/\\".into(),
                        format!("( {eyes} )"),
                        format!(" (u){paw}{yarn}{ball}"),
                    ]
                } else {
                    vec![format!("=({eyes})={paw}{yarn}{ball}")]
                }
            }
            Art::Cabin => {
                let smoke = match tick / 4 % 3 {
                    0 => ".o",
                    1 => "o ",
                    _ => " .",
                };
                let road = self.width.saturating_sub(10);
                let lit = self.scaled(road);
                let lamps: String = (0..road)
                    .map(|i| {
                        if i % 3 != 0 {
                            ' '
                        } else if i < lit {
                            '*'
                        } else {
                            '.'
                        }
                    })
                    .collect();
                let pane = |n| if self.scaled(3) >= n { '*' } else { '-' };
                if tall {
                    let margin = " ".repeat(road);
                    vec![
                        format!("{margin}     {smoke}"),
                        format!("{margin}  /\\__||"),
                        format!("{lamps} |{}|[]|{}|", pane(1), pane(2)),
                    ]
                } else {
                    vec![format!("{lamps}{smoke}/_\\[{}]", pane(1))]
                }
            }
            Art::Train => {
                let smoke = if tick % 8 < 4 { "o ." } else { ". o" };
                let wheels = if tick % 4 < 2 { "o-O" } else { "O-o" };
                let margin =
                    " ".repeat(self.scaled(self.width.saturating_sub(if tall { 15 } else { 10 })));
                if tall {
                    let panes: String = (0..3)
                        .map(|i| if i < self.scaled(3) { '*' } else { '-' })
                        .collect();
                    vec![
                        format!("{margin}      {smoke} _"),
                        format!("{margin}[{panes}]-[ ]_|=>"),
                        format!("{margin} o-o   {wheels}-o"),
                    ]
                } else {
                    vec![format!("{margin}{smoke}[=]{wheels}>")]
                }
            }
            Art::Weaver | Art::Perch => {
                let wing = match tick / 3 % 4 {
                    0 => '/',
                    2 => '\\',
                    _ => '=',
                };
                if tall && art == Art::Weaver {
                    let x = self.scaled(self.width.saturating_sub(14));
                    let margin = " ".repeat(x);
                    let weave: String = (0..6)
                        .map(|i| if i < self.scaled(6) { 'x' } else { '.' })
                        .collect();
                    vec![
                        format!("{margin}        _/\\_"),
                        format!("{margin}{wing}(')>-({weave})"),
                        format!("{margin}       \\____/"),
                    ]
                } else {
                    let thread = "~".repeat(self.scaled(self.width.saturating_sub(7)));
                    vec![format!("{thread}{wing}(')>-")]
                }
            }
        }
    }
}
