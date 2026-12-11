// SPDX-License-Identifier: MIT OR Apache-2.0

//! The night cabin and the local train scenes.
//!
//! Both scenes draw one 52x20 frame of palette indices. Index 0 is
//! transparent, and index 17 is the failure colour.

use std::f64::consts::TAU;

use super::pixels::Pixels;

const WIDTH: i32 = super::pixels::WIDTH as i32;
const ALERT: u8 = 17;

const STARS: [(i32, i32); 9] = [
    (3, 6),
    (10, 2),
    (18, 4),
    (27, 2),
    (33, 6),
    (48, 3),
    (41, 1),
    (22, 7),
    (13, 6),
];

/// The base column and the height of each pine.
const PINES: [(i32, i32); 7] = [
    (1, 9),
    (6, 7),
    (13, 8),
    (16, 6),
    (37, 6),
    (43, 10),
    (49, 13),
];

const ENGINE: [&str; 9] = [
    "aaaaaaaa.......",
    "..hhhha....hh..",
    "..h..ha...kkkk.",
    "..h..ha....hh..",
    "..h..ha.aaaaa..",
    "..hhhhahhhhhhh.",
    "..aaaahhhhhhhh.",
    ".kkkkkkhkkkkkhg",
    "aaakkkakkkkkkaa",
];

/// The build state that one frame shows.
struct Frame {
    /// The animation clock. A failure stops it at frame 60.
    t: i32,
    /// The build progress, from 0 to 100.
    progress: i32,
    /// The number of completed twelfths of the build.
    n: i32,
    ending: Option<bool>,
    /// One full turn each second.
    spin: f64,
}

impl Frame {
    fn new(tick: i32, progress: i32, ending: Option<bool>) -> Self {
        let fail = ending == Some(true);
        let t = if fail { 60 } else { tick };
        let progress = progress.clamp(0, 100);
        Self {
            t,
            progress,
            n: progress * 12 / 100,
            ending,
            spin: TAU * f64::from(t) / 10.0,
        }
    }

    fn failed(&self) -> bool {
        self.ending == Some(true)
    }

    fn success(&self) -> bool {
        self.ending == Some(false)
    }
}

/// The cabin lights up as the stars come out.
pub(super) fn cabin(p: &mut Pixels, tick: i32, progress: i32, ending: Option<bool>) {
    let f = Frame::new(tick, progress, ending);
    let t = f.t;

    for (i, (x, y)) in (0u8..).zip(STARS) {
        let k = (t + 9 * i32::from(i)) % 33;
        let color = if k < 5 { 9 } else { 3 + i % 3 };
        p.sparkle(x, y, i32::from(k < 3), color);
    }

    p.oval(40.0, 5.0, 4.0, 4.3, 10);
    p.oval(42.0, 3.0, 3.8, 4.0, 0);

    let meteor = t % 45;
    if meteor < 13 {
        let y = 1.0 + 0.45 * f64::from(meteor);
        for i in 0..=3 {
            p.put(28 - meteor + i, round(y - f64::from(i) / 3.0), 5);
        }
        p.put(28 - meteor, round(y), 10);
    }

    for x in 0..WIDTH {
        let ridge = (97 * (x - 7).abs())
            .min(300 + 64 * (x - 16).abs())
            .min(200 + 64 * (x - 31).abs())
            .min(300 + 70 * (x - 48).abs());
        let high = 5 + (ridge + 50) / 100;
        p.line(x, high, x, 19, 3);
        if high < 9 {
            let snow = if x < 9 { 7 } else { 5 };
            p.line(x, high, x, high + i32::from(x % 4 == 0), snow);
        }
        let xf = f64::from(x);
        let low = round(14.0 + 2.2 * (0.18 * xf - 0.85).sin() + (0.35 * xf).sin());
        p.line(x, low, x, 19, 5);
    }

    for (x, h) in PINES {
        p.line(x, 19 - h, x, 19, 2);
        for i in 1..h - 1 {
            let s = i * 34 / 100 - i32::from(i % 4 == 0);
            p.line(x - s, 19 - h + i, x + s, 19 - h + i, 2);
        }
    }

    for j in 0..7 {
        let r = (f64::from(t) / 3.0 + 1.6 * f64::from(j)) % 10.0;
        let drift = (0.9 * r + 0.21 * f.spin).sin();
        p.put(
            round(28.0 - 0.72 * r + drift),
            round(8.0 - r),
            shade(6.0 - 0.45 * r),
        );
    }

    p.rect(27, 7, 2, 6, 7);
    p.rect(20, 12, 13, 6, 2);
    for i in 0..=5 {
        p.line(24 - i, 8 + i, 28 + i, 8 + i, 6);
        p.put(24 - i, 8 + i, 10);
        p.put(28 + i, 8 + i, 9);
    }

    let lit = |after: i32, on: u8, off: u8| if !f.failed() && f.n > after { on } else { off };
    p.rect(21, 14, 3, 2, lit(1, 15, 3));
    p.rect(29, 14, 3, 2, lit(5, 15, 3));
    p.rect(25, 14, 3, 4, lit(9, 13, 4));
    if !f.failed() {
        p.put(27, 16, 10);
    }

    p.rect(0, 18, WIDTH, 1, 3);
    p.rect(0, 19, WIDTH, 1, 2);
    for i in 0..f.n {
        p.put(2 + 4 * i, 18 + i % 2, 14);
    }

    if f.success() {
        p.sparkle(10, 3, 2, 15);
        p.sparkle(34, 5, 1, 10);
    }
    if f.failed() {
        p.line(16, 2, 13, 6, ALERT);
        p.line(13, 6, 16, 6, ALERT);
        p.line(16, 6, 12, 11, ALERT);
    }
}

/// Each build step lays another section of track.
pub(super) fn train(p: &mut Pixels, tick: i32, progress: i32, ending: Option<bool>) {
    let f = Frame::new(tick, progress, ending);
    let t = f.t;

    // Each hill moves left 0.53 columns a frame and wraps after 61 columns.
    for j in 0..4 {
        let u = (1050 + 1600 * j - 53 * t).div_euclid(100).rem_euclid(61);
        for k in -7..=7 {
            p.line(u + k, 10 + (6 * k.abs() + 5) / 10, u + k, 16, 2);
        }
    }

    p.line(0, 18, WIDTH - 1, 18, 4);
    p.line(0, 17, (51 * f.progress + 50) / 100, 17, 15);
    for j in 0..13 {
        p.put(4 * j - t % 4, 19, 5);
    }

    let x = 20 + (21 * f.progress + 50) / 100;
    let bounce = i32::from(t % 6 == 0 && f.ending.is_none());

    for i in 0..7 {
        let r = (0.45 * f64::from(t) + 2.0 * f64::from(i)) % 13.0;
        p.oval(
            f64::from(x) + 4.0 - 1.8 * r,
            7.0 - 0.53 * r + (0.6 * r).sin(),
            0.8 + 0.1 * r,
            0.9 + 0.075 * r,
            shade(7.0 - 0.42 * r),
        );
    }

    for j in 1..=3 {
        let u = x - 11 * j - 6;
        p.rect(u, 10, 9, 5, 6);
        p.rect(u + 1, 11, 7, 2, 2);
        if 3 * j <= f.n {
            for w in 0..3 {
                p.rect(u + 1 + 3 * w, 11, 1, 2, 16);
            }
        }
        p.rect(u - 1, 9, 11, 1, 8);
        p.rect(u - 1, 15, 11, 1, 3);
        p.rect(u + 1, 16, 2, 1, 9);
        p.rect(u + 6, 16, 2, 1, 9);
    }

    for (y, row) in (6 - bounce..).zip(ENGINE) {
        for (col, cell) in (x - 6..).zip(row.bytes()) {
            let color = match cell {
                b'a' => 10,
                b'h' => 14,
                b'k' => 7,
                b'g' => 16,
                _ => continue,
            };
            p.put(col, y, color);
        }
    }

    let (dx, dy) = (round(f.spin.cos()), round(f.spin.sin()));
    for u in [x - 3, x + 2, x + 6] {
        p.oval(f64::from(u), 15., 2., 2., 3);
        p.put(u, 15, 10);
        p.put(u + dx, 15 + dy, 14);
    }
    p.line(x - 3 + dx, 15 + dy, x + 6 + dx, 15 + dy, 8);

    if f.success() {
        p.sparkle(46, 3, 1, 15);
        p.sparkle(50, 6, 1, 10);
    }
    if f.failed() {
        p.line(49, 5, 49, 17, 8);
        p.rect(47, 2, 5, 5, 3);
        p.oval(49.0, 4.0, 1.5, 1.5, ALERT);
        p.put(49, 4, 10);
    }
}

fn round(v: f64) -> i32 {
    (v + 0.5).floor() as i32
}

/// Rounds a smoke fade to a palette index.
fn shade(v: f64) -> u8 {
    round(v).clamp(0, 10) as u8
}
