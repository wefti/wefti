// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{State, frame::Frame, pixels::Pixels};

pub(super) fn cabin(p: &mut Pixels, tick: i32, frame: &Frame<'_>) {
    let storm = frame.state == State::Failed;
    let lit = frame.scaled(12) as i32;
    sky(p, tick, frame);
    for (x, y, w) in [
        (2, 16, 18),
        (24, 5, 25),
        (36, 12, 18),
        (73, 11, 18),
        (97, 14, 20),
    ] {
        peak(p, x, y, w);
    }
    for (x, h) in [
        (1, 13),
        (10, 17),
        (18, 10),
        (24, 14),
        (32, 10),
        (74, 12),
        (82, 10),
        (88, 17),
        (101, 15),
    ] {
        pine(p, x, 33, h, 3, 5);
    }
    for x in 0..104 {
        let y = 34 - (x - 52_i32).abs() / 11;
        p.rect(x, y, 1, 40 - y, 3);
        p.rect(x, y, 1, 2, 7);
    }
    house(p, tick, lit, frame.state);
    for (x, h) in [(4, 17), (16, 26), (84, 16), (96, 24)] {
        pine(p, x, 36, h, 1, 9);
    }
    // Flakes drift in front of the trees. Keep the windows clear.
    if frame.state == State::Running {
        for i in 0..9 {
            let y = (tick % 70 + i * 17) % 70 / 2;
            let x = (i * 29 + y / 4) % 104;
            if y < 12 || !(25..80).contains(&x) {
                p.rect(x, y, 2, 1, 10);
            }
        }
    }
    p.line(28, 35, 75, 35, 9);
    for i in 0..12 {
        let x = 8 + i * 8;
        let y = 38;
        p.rect(x, y, 4, 2, 1);
        if i < lit {
            p.rect(x, y - 1, 4, 3, 15);
            p.rect(x + 1, y - 2, 2, 3, 16);
        } else if i == lit && storm {
            p.rect(x, y - 2, 4, 4, 17);
        }
    }
}

fn sky(p: &mut Pixels, tick: i32, frame: &Frame<'_>) {
    for (x, y) in [
        (4, 7),
        (13, 3),
        (34, 6),
        (47, 2),
        (55, 8),
        (73, 3),
        (94, 9),
        (100, 2),
    ] {
        let pulse = (tick % 31 + x + y) % 31;
        p.sparkle(x, y, i32::from(pulse < 6), if pulse < 6 { 16 } else { 6 });
    }
    if frame.state == State::Failed {
        for d in 0..3 {
            p.line(86 + d, 1, 78 + d, 9, 17);
            p.line(78 + d, 9, 84 + d, 9, 17);
            p.line(84 + d, 9, 78 + d, 16, 17);
        }
    } else {
        let moon = 79. + frame.scaled(16) as f64;
        p.oval(moon, 6., 6., 6., 16);
        if frame.state != State::Done {
            p.oval(moon + 2. + frame.scaled(7) as f64, 4., 5.5, 5.5, 0);
        }
        let age = tick % 78;
        if age < 13 {
            let x = 66 - 2 * age;
            p.line(x, age, x + 6, age - 3, 4);
            p.sparkle(x, age, 0, 10);
        }
    }
}

fn peak(p: &mut Pixels, cx: i32, y: i32, w: i32) {
    for dx in -w..=w {
        let top = y + dx.abs() * 4 / 5;
        let snow = (5 - dx.abs() / 2 + (dx * 5).rem_euclid(4)).max(0);
        let x = cx + dx;
        p.rect(x, top, 1, 33 - top, if dx < 0 { 4 } else { 2 });
        p.rect(x, top, 1, snow, if dx < 0 { 9 } else { 6 });
    }
}

fn pine(p: &mut Pixels, x: i32, y: i32, h: i32, shade: u8, snow: u8) {
    p.rect(x - 1, y - h, 2, h, shade);
    for tier in 0..3 {
        let top = y - h + tier * h / 4;
        let depth = h * (5 + tier) / 14;
        let span = depth * 3 / 4;
        for j in 0..=depth {
            let r = j * span / depth;
            p.rect(x - r - 1, top + j, 2 * r + 2, 1, shade);
            if j < depth - 2 {
                p.rect(x - r - 1, top + j, 2, 1, snow);
                p.rect(x + r - 1, top + j, 2, 1, snow - 3);
            }
        }
    }
}

fn house(p: &mut Pixels, tick: i32, lit: i32, state: State) {
    if state != State::Failed {
        for i in 0..4 {
            let age = f64::from((tick % 32 + 8 * i) % 32) / 32.;
            let x = 64. + age * 8. + 1.7 * (age * 7. + f64::from(tick) * 0.3).sin();
            p.oval(
                x,
                10. - age * 10.,
                1.5 + age * 2.,
                1.4 + age,
                5 - i32::min(4, (age * 5.) as i32) as u8,
            );
        }
    }
    p.rect(60, 10, 7, 10, 2);
    p.rect(60, 10, 2, 8, 6);
    p.rect(59, 9, 9, 3, 4);
    p.rect(59, 8, 9, 2, 10);

    p.rect(28, 21, 46, 14, 11);
    for y in (22..35).step_by(3) {
        p.rect(28, y, 46, 1, 2);
    }
    for x in [28, 55, 72] {
        p.rect(x, 21, 2, 14, 2);
    }
    for dy in 0..=14 {
        let y = 9 + dy;
        p.rect(42 - dy, y, dy * 2 + 1, 1, if dy % 3 == 0 { 2 } else { 12 });
        p.rect(
            42 + dy,
            y,
            22,
            1,
            if dy < 4 {
                10
            } else if dy % 4 == 0 {
                6
            } else {
                4
            },
        );
    }
    for d in -17_i32..=17 {
        let y = 8 + d.abs() * 4 / 5;
        p.rect(42 + d, y, 1, 5, 1);
        p.rect(42 + d, y, 1, 3, 10);
    }
    p.rect(58, 21, 21, 3, 2);
    p.rect(58, 20, 21, 2, 10);
    p.rect(40, 15, 4, 4, if lit >= 11 { 16 } else { 2 });
    p.rect(40, 19, 4, 1, 2);
    window(p, 32, 25, lit);
    window(p, 60, 25, lit - 6);
    p.rect(45, 24, 8, 11, 2);
    p.rect(46, 25, 6, 10, 11);
    p.rect(47, 26, 4, 4, if lit >= 5 { 15 } else { 2 });
    p.rect(50, 31, 2, 2, 16);
    p.rect(44, 34, 10, 2, 7);
    if state == State::Done {
        p.sparkle(42, 6, 2, 16);
    }
}

fn window(p: &mut Pixels, x: i32, y: i32, lit: i32) {
    p.rect(x - 1, y - 1, 12, 10, 1);
    for i in 0..4 {
        let light = if i < lit { 16 } else { 3 };
        p.rect(x + i % 2 * 6, y + i / 2 * 4, 4, 3, light);
    }
    p.rect(x - 1, y + 7, 12, 2, 8);
}
