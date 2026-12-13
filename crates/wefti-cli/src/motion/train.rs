// SPDX-License-Identifier: MIT OR Apache-2.0

//! The night train scene.

use std::f64::consts::TAU;

use super::{State, frame::Frame, pixels::Pixels};

const WIDTH: i32 = super::pixels::WIDTH as i32 * 2;
const ALERT: u8 = 17;
const IRON: u8 = 5;
const RIM: u8 = 8;
const STEEL: u8 = 7;
const BRONZE: u8 = 11;
const GOLD: u8 = 14;
const SHINE: u8 = 16;
/// The top row of the rails.
const RAIL: i32 = 34;
/// The frame that a failure freezes.
const FROZEN: i32 = 60;
/// The left column of the cab at 0 and at 100 percent progress.
const START: i32 = 32;
const FINISH: i32 = 58;
/// The column of the signal post, right of the engine at 100 percent.
const SIGNAL: i32 = 98;

const STARS: [(i32, i32); 7] = [(6, 4), (19, 9), (37, 2), (52, 7), (67, 3), (81, 9), (95, 5)];

/// Draws the train. A build step lays more gold rail, moves the train
/// forward, and lights another carriage window.
pub(super) fn draw(p: &mut Pixels, tick: i32, frame: &Frame<'_>) {
    let failed = frame.state == State::Failed;
    let t = if failed { FROZEN } else { tick.max(0) };
    let cab = START + 2 * frame.scaled(((FINISH - START) / 2) as usize) as i32;

    sky(p, t);
    land(p, t);
    track(p, frame.scaled(WIDTH as usize) as i32);

    let lit = frame.scaled(6) as i32;
    for car in 0..2 {
        carriage(p, cab - 12 - 22 * (car + 1), car * 3, lit);
    }
    tender(p, cab - 12);
    smoke(p, t, cab + 25);
    engine(p, t, cab, !failed);

    if frame.state == State::Done {
        p.sparkle(10, 6, 2, SHINE);
        p.sparkle(88, 4, 1, 12);
        p.sparkle(70, 10, 1, 10);
    }
    if frame.state != State::Running {
        signal(p, failed);
    }
}

fn sky(p: &mut Pixels, t: i32) {
    for (i, (x, y)) in (0..).zip(STARS) {
        let k = (t % 37 + 11 * i) % 37;
        let color = if k < 4 { 8 } else { 3 + (i % 2) as u8 };
        p.sparkle(x, y, i32::from(k < 2), color);
    }
}

/// The distant hills move more slowly than the poles.
fn land(p: &mut Pixels, t: i32) {
    let drift = t % 256 / 2;
    for x in 0..WIDTH {
        let u = TAU * f64::from(x + drift) / 128.0;
        let h = 7.0 + 3.0 * u.sin() + 2.0 * (3.0 * u + 1.0).sin();
        p.line(x, round(30.0 - h), x, RAIL - 1, 2);
    }
    let shift = 2 * (t % 30);
    for k in 0..3 {
        let x = 60 * k + 44 - shift;
        p.rect(x, 12, 2, RAIL - 12, 3);
        p.rect(x - 4, 12, 10, 2, 3);
        p.put(x - 4, 11, 4);
        p.put(x + 5, 11, 4);
    }
}

fn track(p: &mut Pixels, laid: i32) {
    p.rect(0, RAIL, WIDTH, 2, 5);
    p.rect(0, RAIL, laid, 1, 13);
    p.rect(0, RAIL + 1, laid, 1, 11);
    for x in (0..WIDTH).step_by(8) {
        if x < laid {
            p.rect(x, RAIL + 2, 4, 3, BRONZE);
            p.rect(x, RAIL + 2, 4, 1, SHINE);
        } else {
            p.rect(x + 1, RAIL + 3, 2, 1, 3);
        }
    }
}

/// The windows light up from the engine to the rear of the train.
fn carriage(p: &mut Pixels, x: i32, first: i32, lit: i32) {
    p.rect(x + 1, 12, 18, 2, RIM);
    p.rect(x, 14, 20, 14, 6);
    p.rect(x, 14, 20, 2, 4);
    p.rect(x, 24, 20, 2, BRONZE);
    for w in 0..3 {
        let on = first + 2 - w < lit;
        let wx = x + 2 + 6 * w;
        p.rect(wx, 16, 4, 6, 2);
        if on {
            p.rect(wx, 16, 4, 4, SHINE);
            p.rect(wx, 20, 4, 2, 13);
        }
    }
    p.rect(x + 1, 28, 18, 2, IRON);
    p.line(x - 2, 28, x - 1, 28, STEEL);
    for cx in [x + 4, x + 15] {
        wheel(p, cx, 31, 2, 0.0, false);
    }
}

fn tender(p: &mut Pixels, x: i32) {
    p.oval(f64::from(x) + 4.5, 17.0, 4.5, 2.5, 4);
    p.put(x + 3, 15, 6);
    p.put(x + 6, 16, 6);
    p.rect(x, 18, 10, 10, BRONZE);
    p.rect(x, 18, 10, 2, IRON);
    p.rect(x + 1, 22, 8, 2, 12);
    p.rect(x, 28, 10, 2, IRON);
    p.line(x - 2, 28, x - 1, 28, STEEL);
    for cx in [x + 2, x + 7] {
        wheel(p, cx, 31, 2, 0.0, false);
    }
}

/// The engine faces right. `x` is the left column of its cab.
fn engine(p: &mut Pixels, t: i32, x: i32, running: bool) {
    let drive = TAU * f64::from(t % 16) / 16.0;
    let lead = TAU * f64::from(t % 10) / 10.0;

    // Cab with a lit window and a lined panel.
    p.rect(x - 1, 10, 12, 2, RIM);
    p.rect(x, 12, 10, 14, GOLD);
    p.rect(x, 12, 2, 14, 13);
    p.rect(x + 2, 14, 6, 6, 3);
    if running {
        let flicker = if t % 7 < 2 { 13 } else { SHINE };
        p.rect(x + 2, 16, 6, 4, flicker);
        p.rect(x + 2, 14, 6, 2, 12);
    }
    p.rect(x, 22, 10, 2, BRONZE);

    // Dome and bell sit on top of the boiler.
    p.oval(f64::from(x) + 16.5, 13.0, 2.5, 3.0, GOLD);
    p.put(x + 16, 10, SHINE);
    p.oval(f64::from(x) + 21.5, 13.0, 1.5, 1.5, 12);

    // Boiler, with gold highlight, shade and bronze bands.
    p.rect(x + 10, 14, 16, 12, GOLD);
    p.rect(x + 10, 14, 16, 2, SHINE);
    p.rect(x + 10, 24, 16, 2, 12);
    for band in [12, 18, 24] {
        p.rect(x + band, 14, 2, 12, BRONZE);
    }

    // Tall stack with a flared cap, and the smokebox.
    p.rect(x + 23, 4, 6, 2, RIM);
    p.rect(x + 24, 6, 4, 8, IRON);
    p.rect(x + 26, 12, 4, 14, IRON);
    p.rect(x + 30, 14, 2, 10, 6);
    p.put(x + 29, 18, SHINE);

    // Headlight above the smokebox door.
    p.rect(x + 28, 8, 4, 4, IRON);
    p.rect(x + 30, 8, 2, 2, if running { SHINE } else { 4 });
    if running {
        for (i, glow) in (0..).zip([13, 12, 11, 11]) {
            p.rect(x + 32 + 3 * i, 8, 3, 2, glow);
        }
    }

    // Running board, buffer beam and pilot.
    p.rect(x, 26, 34, 2, RIM);
    p.rect(x + 32, 26, 2, 2, BRONZE);
    for row in 0..6 {
        p.rect(x + 32, 28 + row, 1 + row * 2 / 3, 1, STEEL);
    }

    // Wheels, then the cylinder, crosshead and rods over them.
    let [rear, front] = [x + 6, x + 18];
    for cx in [rear, front] {
        wheel(p, cx, 28, 5, drive, true);
    }
    wheel(p, x + 28, 31, 2, lead, false);
    p.rect(x + 24, 28, 6, 2, IRON);
    p.rect(x + 24, 30, 6, 1, STEEL);

    let pin = |cx: i32| (cx + round(3.0 * drive.cos()), 28 + round(3.0 * drive.sin()));
    let (ax, ay) = pin(rear);
    let (bx, by) = pin(front);
    p.rect(ax, ay, bx - ax + 1, 2, 10);
    let cross = x + 23 + round(2.0 * drive.cos());
    p.line(x + 19, 29, x + 25, 29, 6);
    p.line(cross, 29, bx, by, 12);
    p.rect(cross, 28, 2, 2, 10);
    p.rect(ax - 1, ay, 2, 2, GOLD);
    p.rect(bx - 1, by, 2, 2, GOLD);
}

/// Draws a wheel with a rim, a hub and two spokes at `angle`.
fn wheel(p: &mut Pixels, cx: i32, cy: i32, r: i32, angle: f64, spokes: bool) {
    let (fx, fy, fr) = (f64::from(cx), f64::from(cy), f64::from(r));
    p.oval(fx, fy, fr + 0.4, fr + 0.4, RIM);
    p.oval(fx, fy, fr - 1., fr - 1., 1);
    if spokes {
        for turn in [0.0, TAU / 4.0] {
            let (dx, dy) = (
                round((fr - 1.0) * (angle + turn).cos()),
                round((fr - 1.0) * (angle + turn).sin()),
            );
            p.line(cx - dx, cy - dy, cx + dx, cy + dy, STEEL);
        }
    }
    p.put(cx, cy, 12);
}

/// Puffs leave the stack at `x`, rise, grow and fade toward the back.
fn smoke(p: &mut Pixels, t: i32, x: i32) {
    for i in 0..6 {
        let age = f64::from((t % 260 * 9 + 43 * i) % 260) / 20.0;
        p.oval(
            f64::from(x) - 3.4 * age,
            3.0 - 0.25 * age + 0.8 * (0.6 * age).sin(),
            1.4 + 0.2 * age,
            1.2 + 0.12 * age,
            shade(7.5 - 0.45 * age),
        );
    }
}

/// Raise the signal arm on success. A horizontal arm means stop.
fn signal(p: &mut Pixels, failed: bool) {
    p.rect(SIGNAL, 14, 2, RAIL - 14, 8);
    p.rect(SIGNAL - 2, RAIL - 2, 6, 2, IRON);
    p.rect(SIGNAL - 3, 8, 8, 8, IRON);
    let lamp = if failed { ALERT } else { SHINE };
    for dy in 0..3 {
        let tip = if failed { 10 } else { 1 };
        p.line(SIGNAL - 10, tip + dy, SIGNAL, 10 + dy, lamp);
    }
    p.rect(SIGNAL - 2, 10, 5, 4, lamp);
    p.rect(SIGNAL, 11, 2, 2, 10);
}

fn round(v: f64) -> i32 {
    (v + 0.5).floor() as i32
}

/// Rounds a smoke fade to a palette index.
fn shade(v: f64) -> u8 {
    round(v).clamp(0, 10) as u8
}
