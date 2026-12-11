// SPDX-License-Identifier: MIT OR Apache-2.0

use super::pixels::Pixels;

pub(super) fn draw(p: &mut Pixels, tick: i32, ending: Option<(bool, usize)>) {
    let failed = matches!(ending, Some((true, _)));
    let asleep = matches!(ending, Some((false, 1..)));
    let t = f64::from(tick) * std::f64::consts::TAU / 10.;
    let swing = (t * 0.42 + 1.).sin();
    let x = if failed {
        23
    } else {
        23 + (2. * (t * 0.35).sin()).round() as i32
    };
    let y = if asleep { 4 } else { 1 };
    for i in 0..17 {
        let wave = 0.38 + 0.2 * (0.62 * f64::from(i) + t * 0.45).sin();
        let height = (f64::from(16 - i) * wave).round() as i32;
        let shade = if i < 3 {
            10
        } else if i % 5 < 2 {
            6
        } else {
            8
        };
        p.rect(i + 4, 15 - height, 2, 3, shade);
    }
    p.oval(16., 13., 9., 5.4, 8);
    p.oval(16., 15., 8., 3.3, 9);
    for stripe in [11, 14, 17] {
        p.line(stripe, if stripe == 11 { 9 } else { 8 }, stripe + 1, 11, 5);
    }
    head(p, x, y, asleep || matches!(tick % 29, 4 | 5), failed);
    p.rect(x - 5, 16, 4, 2, 10);
    let paw = if ending.is_some() {
        x + 4
    } else {
        x + 6 + ((1. - swing) * 2.2).round() as i32
    };
    for j in [14, 15] {
        p.line(x + 3, j, paw, j + 2, 9);
    }
    p.rect(paw - 1, 16, 3, 2, 10);
    let bx = 37 + (6. * swing).round() as i32;
    let by = if ending.is_some() {
        16
    } else {
        16 - (2 - tick % 5).max(0)
    };
    for i in bx..51 {
        let wave = (f64::from(i) * 0.68 - t * 0.5).sin().round() as i32;
        p.put(i, 18 + wave, 12);
    }
    p.oval(f64::from(bx), f64::from(by), 3.5, 3.45, 13);
    p.line(bx - 2, by - 2, bx + 2, by + 2, 15);
    p.line(bx - 2, by, bx, by + 2, 11);
    p.line(bx + 1, by - 2, bx - 2, by + 1, 16);

    match ending {
        Some((false, step)) => {
            let top = 5 - step.min(2) as i32;
            p.put(x + 10, top, 15);
            p.put(x + 12, top, 15);
            p.rect(x + 9, top + 1, 5, 2, 15);
            p.rect(x + 10, top + 3, 3, 1, 15);
            p.put(x + 11, top + 4, 15);
        }
        Some((true, _)) => {
            p.rect(36, 2, 2, 4, 17);
            p.rect(36, 7, 2, 1, 17);
        }
        None => {
            p.sparkle(6, 3, i32::from(tick % 21 < 5), 6);
            p.sparkle(41, 5, i32::from(tick % 23 < 4), 8);
        }
    }
}

fn head(p: &mut Pixels, x: i32, y: i32, blink: bool, wide: bool) {
    let rows = [
        "a.............a",
        "aa...........aa",
        "aba.........aba",
        "abbaawwwwwaabba",
        "abbwwswswswwbba",
        "awwawswswswawwa",
        "wwwwwwwwwwwwwww",
        "wwwwwwwwwwwwwww",
        "wwwwwwwwwwwwwww",
        "wwwwwhhhhhwwwww",
        ".wwwhhhhhhhwww.",
        "..wwhhhhhhhww..",
        "....whhhhhw....",
    ];
    for (j, row) in rows.iter().enumerate() {
        for (i, glyph) in row.bytes().enumerate() {
            let color = match glyph {
                b'a' => 8,
                b'b' => 12,
                b'w' => 9,
                b's' => 6,
                b'h' => 10,
                _ => continue,
            };
            p.put(x + i as i32 - 7, y + j as i32, color);
        }
    }
    for side in [-1, 1] {
        let eye = x + side * 3;
        p.rect(eye - 1, y + 8, 3, 1, 1);
        if wide {
            p.rect(eye - 1, y + 6, 3, 3, 1);
            p.put(eye, y + 6, 10);
        } else if !blink {
            p.rect(eye, y + 7, 2, 2, 1);
            p.put(eye + 1, y + 7, 10);
        }
        p.put(x + side * 8, y + 9, 6);
        p.put(x + side * 9, y + 8, 5);
        p.put(x + side * 8, y + 10, 5);
        p.put(x + side, y + 10, 4);
    }
    p.put(x, y + 9, 13);
}
