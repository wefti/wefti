// SPDX-License-Identifier: MIT OR Apache-2.0

use super::pixels::Pixels;

pub(super) fn draw(p: &mut Pixels, tick: i32, ending: Option<(bool, usize)>) {
    let failed = matches!(ending, Some((true, _)));
    let resting = matches!(ending, Some((false, 1..)));
    let t = f64::from(tick) * std::f64::consts::TAU / 10.;
    let swing = (t * 0.42 + 1.).sin();
    let x = 46
        + if ending.is_some() {
            0
        } else {
            2 * swing.round() as i32
        };
    let y = if resting { 22 } else { 16 };

    p.oval(37., 36., 28., 1.6, 2);
    tail(p, t);
    p.oval(32., 25., 19., 11., 6);
    p.oval(33., 25., 18., 10., 8);
    p.oval(34., 30., 15., 5., 9);
    for (u, h) in [(22, 5), (27, 7), (32, 5)] {
        p.line(u, 17, u + 2, 17 + h, 5);
        p.line(u + 1, 17, u + 3, 17 + h - 2, 5);
    }
    p.oval(25., 29., 8., 6., 7);
    paw(p, 31, 34);
    p.oval(45., 28., 10., 7., 10);
    p.rect(44, 26, 13, 3, 13);
    p.oval(52., 29., 2., 2., 16);
    p.put(52, 30, 12);

    let reach = if ending.is_some() {
        57
    } else {
        58 + ((1. - swing) * 4.).round() as i32
    };
    for j in 0..5 {
        p.line(52, 28 + j, reach, 30 + j, if j == 4 { 6 } else { 9 });
    }
    paw(p, reach, 32);
    paw(p, 42, 34);
    head(p, x, y, resting || matches!(tick % 33, 4 | 5), failed);
    let bx = if ending.is_some() {
        79
    } else {
        82 + (9. * swing).round() as i32
    };
    let by = if ending.is_some() {
        29
    } else {
        29 - (2. * (1. - swing * swing)).round() as i32
    };
    yarn(p, bx, by, t);
    match ending {
        Some((false, step)) => {
            let top = 8 - step.min(2) as i32;
            for (row, width) in [3, 5, 5, 4, 3, 2, 1].into_iter().enumerate() {
                let y = top + row as i32;
                p.line(70 - width, y, 70 + width, y, 15);
            }
            p.rect(69, top, 3, 2, 0);
            p.put(67, top + 1, 16);
        }
        Some((true, _)) => {
            p.rect(70, 4, 3, 8, 17);
            p.rect(70, 14, 3, 3, 17);
        }
        None => {
            p.sparkle(15, 7, 1 + i32::from(tick % 21 < 5), 8);
            p.sparkle(84, 10, 1 + i32::from(tick % 23 < 4), 16);
            p.put(78, 5, 6);
            p.put(7, 12, 6);
        }
    }
}

fn tail(p: &mut Pixels, t: f64) {
    for i in 0..=21 {
        let u = f64::from(i) / 21.;
        let x = 20. - 15. * (u * 2.).sin() + 2.5 * u * (t * 0.38 + u).sin();
        let y = 30. - u * u * 18. - 2. * u * (t * 0.32).sin();
        let color = match i {
            19.. => 10,
            6..=9 | 14..=15 => 5,
            _ => 8,
        };
        p.oval(x, y, 2.8, 2.8, color);
    }
}

fn paw(p: &mut Pixels, x: i32, y: i32) {
    p.oval(x.into(), y.into(), 5., 2.8, 10);
    p.rect(x - 2, y, 1, 2, 6);
    p.rect(x + 1, y, 1, 2, 6);
}

fn head(p: &mut Pixels, x: i32, y: i32, blink: bool, wide: bool) {
    for side in [-1, 1] {
        for j in 0..13 {
            let outer = x + side * 14;
            p.line(outer, y - 15 + j, outer - side * (1 + j), y - 15 + j, 9);
            if j >= 4 {
                p.line(
                    outer - side * 2,
                    y - 15 + j,
                    outer - side * (j - 2),
                    y - 15 + j,
                    13,
                );
            }
        }
    }
    p.oval(x.into(), y.into(), 16., 11.5, 9);
    p.oval(x.into(), f64::from(y + 5), 12., 6.2, 10);
    for side in [-1, 1] {
        let eye = x + side * 7;
        p.line(x + side * 5, y - 10, x + side * 3, y - 6, 5);
        p.line(x + side * 6, y - 10, x + side * 4, y - 6, 5);
        p.line(x + side * 15, y - 3, x + side * 11, y - 2, 5);
        p.line(x + side * 15, y - 2, x + side * 11, y - 1, 5);
        p.line(x + side * 15, y + 1, x + side * 12, y + 2, 5);
        if blink {
            p.rect(eye - 3, y, 6, 2, 1);
            p.rect(eye - 4, y - 2, 2, 2, 1);
            p.rect(eye + 2, y - 2, 2, 2, 1);
        } else {
            let radius = if wide { 4. } else { 3.4 };
            p.oval(f64::from(eye) - 0.5, y.into(), radius, radius + 0.5, 1);
            p.rect(eye - 1, y - 2, 2, 2, 10);
        }
        p.rect(x + side * 11 - 1, y + 4, 3, 1, 14);
        for (j, slope) in [(3, -2), (5, 1), (7, 3)] {
            p.line(
                x + side * 12,
                y + j,
                x + side * 21,
                y + j + slope,
                if j == 5 { 6 } else { 5 },
            );
        }
        p.rect(x + side * 2 - 1, y + 6, 3, 2, 3);
        p.rect(x + side * 4 - 1, y + 5, 2, 2, 3);
    }
    p.rect(x - 1, y - 11, 3, 5, 6);
    p.rect(x - 2, y + 2, 4, 2, 13);
    p.rect(x - 1, y + 4, 2, 2, 12);
}

fn yarn(p: &mut Pixels, x: i32, y: i32, t: f64) {
    for col in x..103 {
        let wave = (f64::from(col - x) * 0.48 - t * 0.18).sin();
        p.put(col, 36 + (wave * 1.8).round() as i32, 14);
    }
    p.oval(x.into(), y.into(), 8., 8., 12);
    p.oval(x.into(), f64::from(y - 1), 7., 6.8, 15);
    for offset in [-4, 0, 4] {
        for i in -7..=7 {
            let j = i + offset;
            if i * i + j * j < 56 {
                p.put(x + i, y + j, 11);
                p.put(x + i, y + j - 1, 16);
            }
        }
    }
    for i in -6..=6 {
        let d = (i * i + 4) / 9;
        p.line(x + i, y - d, x + i, y - d + 3, 13);
        p.put(x + i, y - d, 16);
        p.put(x + i, y - d + 3, 11);
    }
}
