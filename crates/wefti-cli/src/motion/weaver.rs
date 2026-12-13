// SPDX-License-Identifier: MIT OR Apache-2.0

use super::State;
use super::canvas::Canvas;
use super::frame::Frame;
use super::generated_art::{self as art, PERCH, Role, TINY};

impl Frame<'_> {
    pub(super) fn perch(&self) -> Canvas {
        let mut sky = Canvas::new(self.width, 2);
        let span = 2 * self.width.saturating_sub(8);
        let goal = 8 + self.scaled(span);
        let start = 8 + self.scale(self.previous, span);
        let age = self.age();
        let hop = self.state == State::Running && age < 4 && start.abs_diff(goal) >= 2;
        let x = if hop {
            (start * (4 - age) + goal * age) / 4
        } else {
            goal
        };
        let tick = self.step() % 39;
        let poses = match self.state {
            State::Failed => &TINY.alarm,
            State::Done => &TINY.proud,
            State::Running if hop && age < 2 => &TINY.hop_up,
            State::Running if hop => &TINY.hop_down,
            State::Running if age < 6 => &TINY.dip,
            State::Running => match tick {
                5 | 6 => &TINY.blink,
                19 | 20 => &TINY.hop_up,
                21 | 22 => &TINY.hop_down,
                30..=32 => &TINY.dip,
                _ => &TINY.stand,
            },
        };
        // Leave a stitch at each completed section of the perch.
        for col in (1..(x / 2).saturating_sub(4)).step_by(3) {
            sky.put(col, 1, '⠶', Role::Coverts, Role::Clear);
        }
        if let Some(bird) = poses.get(x % 2) {
            sky.sprite(bird, x, 8);
        }
        if hop || self.state != State::Running {
            let (glyph, role) = match self.state {
                State::Failed => ('!', Role::Fail),
                State::Done => ('✦', Role::Glow),
                _ => ('·', Role::Near),
            };
            sky.put((x / 2).saturating_sub(6), 0, glyph, role, Role::Clear);
        }
        sky
    }

    pub(super) fn weaver(&self) -> Canvas {
        let cols = usize::from(art::SCENE_COLS);
        let rows = usize::from(art::SCENE_ROWS);
        let mut canvas = Canvas::new(cols, rows);
        canvas.sprite(&art::SCENE, 0, 0);
        let stage = self.scaled(usize::from(art::NEST_STAGES));
        let age = self.age();
        for step in &art::NEST_STEPS {
            let layer = usize::from(step.stage);
            if layer <= stage {
                let glow =
                    self.state == State::Running && age < 5 && stage.saturating_sub(layer) <= 1;
                let fg = if glow { Role::Glow } else { step.fg };
                canvas.put(step.col.into(), step.row.into(), step.glyph, fg, step.bg);
            }
        }
        rim(&mut canvas, stage);
        self.bird(&mut canvas, stage);
        canvas
    }

    fn bird(&self, canvas: &mut Canvas, stage: usize) {
        let tick = self.step();
        let age = self.age();
        let home = (usize::from(PERCH.x), usize::from(PERCH.y));
        let station = |s: usize| {
            art::STATIONS
                .iter()
                .find(|p| (usize::from(p.first_stage)..usize::from(p.end_stage)).contains(&s))
        };
        let active = station(stage);
        let target = active.map_or(home, |p| (p.x.into(), p.y.into()));
        if self.state != State::Running {
            if self.state == State::Failed {
                let Some(place) = active.or_else(|| art::STATIONS.last()) else {
                    return;
                };
                canvas.sprite(&place.alarm, place.x.into(), place.y.into());
                let (x, y) = art::NEST_FRONT
                    .get(stage)
                    .copied()
                    .filter(|p| *p != (0, 0))
                    .unwrap_or((48, 20));
                if let Some(strand) = art::LOOSE.last() {
                    canvas.sprite(strand, x.into(), usize::from(y.min(40)));
                }
                let col = if place.faces_right {
                    place.x / 2 + 5
                } else {
                    (place.x / 2).saturating_sub(5)
                };
                canvas.put(
                    col.into(),
                    usize::from(place.y / 4).saturating_sub(4),
                    '!',
                    Role::Fail,
                    Role::Clear,
                );
            } else {
                canvas.sprite(&PERCH.proud, home.0, home.1);
                hatchling(canvas);
                canvas.put(14, 1, '✦', Role::Glow, Role::Clear);
                canvas.put(16, 2, '✧', Role::Glint, Role::Clear);
            }
            return;
        }
        let cycle = tick % 58;
        let previous_stage = self.scale(self.previous, art::NEST_STAGES.into());
        let origin = if previous_stage == 0 && cycle.saturating_sub(age) < 10 {
            home
        } else {
            station(previous_stage).map_or(home, |p| (p.x.into(), p.y.into()))
        };
        if age < 6 && stage != previous_stage && origin != target {
            fly(canvas, origin, target, age, active.is_some());
        } else if stage == 0 && cycle < 10 {
            at_home(canvas, home, tick);
        } else if stage == 0 && cycle < 16 {
            fly(canvas, home, target, cycle.saturating_sub(10), true);
        } else if let Some(place) = active {
            match cycle {
                41..=46 if age > 10 => fly(canvas, target, home, cycle.saturating_sub(41), false),
                47..=51 if age > 10 => at_home(canvas, home, tick),
                52..=57 if age > 10 => fly(canvas, home, target, cycle.saturating_sub(52), true),
                _ => {
                    let phase = if age < 5 { age } else { tick % 14 };
                    let pose = match phase {
                        1 | 4 => place.dip.first(),
                        2 | 3 => place.dip.last(),
                        _ => None,
                    }
                    .unwrap_or(&place.rest);
                    canvas.sprite(pose, target.0, target.1);
                }
            }
        } else {
            let pose = if tick % 24 < 2 {
                &PERCH.proud_blink
            } else {
                &PERCH.proud
            };
            canvas.sprite(pose, home.0, home.1);
        }
        // A new stitch catches the light only when a job finishes.
        if age < 4
            && stage > previous_stage
            && let Some(&(x, y)) = art::NEST_FRONT.get(stage)
            && (x, y) != (0, 0)
        {
            let glint = if age < 2 { '✦' } else { '·' };
            canvas.put(
                usize::from(x / 2),
                usize::from(y / 4),
                glint,
                Role::Glow,
                Role::Clear,
            );
        }
    }
}

// The bird binds the opening after the last strand of the shell.
// The two sides meet above the chick on the last job.
fn rim(canvas: &mut Canvas, stage: usize) {
    let Some(last) = art::NEST_STEPS.last() else {
        return;
    };
    let ties = stage.saturating_sub(last.stage.into());
    for (i, (x, y, left, right)) in [
        (22, 11, '▀', '▀'),
        (21, 10, '▚', '▞'),
        (21, 8, '▞', '▚'),
        (22, 7, '▄', '▄'),
    ]
    .into_iter()
    .take(ties)
    .enumerate()
    {
        let role = if i % 2 == 0 {
            Role::Coverts
        } else {
            Role::Body
        };
        canvas.put(x, y, left, role, Role::Hollow);
        canvas.put(48 - x, y, right, role, Role::Hollow);
    }
    if stage == art::NEST_STAGES.into() {
        for col in 23..=25 {
            canvas.put(col, 7, '▂', Role::Glow, Role::Hollow);
        }
    }
}

fn hatchling(canvas: &mut Canvas) {
    let row = 9;
    for (x, glyph) in "▗▄▆▄▖".chars().enumerate() {
        canvas.put(22 + x, row - 1, glyph, Role::Crown, Role::Hollow);
    }
    for x in [23, 25] {
        canvas.put(x, row, '•', Role::Mask, Role::Belly);
    }
    canvas.put(22, row, '▐', Role::Body, Role::Hollow);
    canvas.put(26, row, '▌', Role::Body, Role::Hollow);
    canvas.put(24, row, '▾', Role::Wing, Role::Belly);
    for (x, glyph) in "▝▀▀▀▘".chars().enumerate() {
        canvas.put(22 + x, row + 1, glyph, Role::Body, Role::Hollow);
    }
}

fn at_home(canvas: &mut Canvas, home: (usize, usize), tick: usize) {
    let bird = match tick % 12 {
        3..=5 => &PERCH.bob,
        8 => &PERCH.blink,
        _ => &PERCH.rest,
    };
    canvas.sprite(bird, home.0, home.1);
    if matches!(tick % 12, 6 | 7) {
        canvas.put(14, 1, '♪', Role::Glow, Role::Clear);
    }
}

fn fly(canvas: &mut Canvas, from: (usize, usize), to: (usize, usize), tick: usize, carry: bool) {
    let t = tick + 1;
    let blend = t * t * (21 - 2 * t);
    let lerp = |a: usize, b: usize| (a * (343 - blend) + b * blend + 171) / 343;
    let x = lerp(from.0, to.0);
    let y = lerp(from.1, to.1).saturating_sub(t * (7 - t));
    let wings = if to.0 >= from.0 {
        &art::FLY_RIGHT_CARRY
    } else if carry {
        &art::FLY_LEFT_CARRY
    } else {
        &art::FLY_LEFT
    };
    let wing = 3 - usize::abs_diff(tick, 3);
    if let Some(sprite) = wings.get((y / 2) % 2).and_then(|poses| poses.get(wing)) {
        canvas.sprite(sprite, x, y);
    }
}
