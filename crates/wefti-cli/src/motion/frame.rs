// SPDX-License-Identifier: MIT OR Apache-2.0

use std::time::Duration;

use wefti_host::Host;

use super::canvas::Canvas;
use super::generated_art::{self as art, PERCH, Role, TINY};
use super::{TICK, kitten, pixels, scenery, setting, train};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Art {
    Cat,
    Cabin,
    Train,
    Weaver,
    Perch,
}

impl Art {
    fn compact(self, tick: usize, ending: Option<bool>) -> &'static str {
        let phase = tick % 30;
        match (self, ending) {
            (Self::Cat, Some(true)) => "=(O.O)!",
            (Self::Cat, Some(false)) => "=(-.-)z",
            (Self::Cat, None) => match phase {
                3 | 4 => "=(-.-)=",
                12..=15 => "=(o.o)/o",
                16..=19 => "=(o.o) o",
                _ => "=(o.o)=",
            },
            (Self::Cabin, Some(true)) => "*/_\\ !",
            (Self::Cabin, Some(false)) => "*/_\\ *",
            (Self::Cabin, None) => match phase % 10 {
                0..=2 => ". /_\\",
                3..=5 => " o/_\\",
                _ => "  /_\\ .",
            },
            (Self::Train, Some(true)) => "[=]o> !",
            (Self::Train, Some(false)) => "[=]o> *",
            (Self::Train, None) if phase % 6 < 3 => "o [=]o>",
            (Self::Train, None) => " .[=]O>",
            (_, Some(true)) => "=(')?",
            (_, Some(false)) => "=(^)> *",
            _ => match phase {
                0 | 1 => "=(-)>",
                10..=13 => "\\(')>-~",
                14..=17 => "/(')>-~",
                18..=20 => "=(.)>_",
                29 => "=(')> !",
                _ => "=(')>",
            },
        }
    }
}

pub(super) struct Style {
    pub(super) color: bool,
    pub(super) basic: bool,
    pub(super) light: bool,
    pub(super) ascii: bool,
    art: Art,
}

#[derive(Clone, Copy)]
pub(super) enum Tone {
    Ink,
    Muted,
    Gold,
    Pass,
    Fail,
}

impl Style {
    pub(super) fn new(host: &dyn Host) -> Self {
        let light = match setting(host, b"WEFTI_THEME").as_str() {
            "light" => true,
            "dark" => false,
            _ => matches!(
                setting(host, b"COLORFGBG").rsplit(';').next(),
                Some("7" | "15")
            ),
        };
        let progress = setting(host, b"WEFTI_PROGRESS");
        let locale = [b"LC_ALL".as_slice(), b"LC_CTYPE", b"LANG"]
            .into_iter()
            .map(|k| setting(host, k))
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        Self {
            basic: setting(host, b"COLORTERM").is_empty()
                && !setting(host, b"TERM").contains("256color"),
            color: host.env_get(b"NO_COLOR").is_none(),
            light,
            ascii: progress == "ascii" || matches!(locale.as_str(), "c" | "posix"),
            art: match progress.as_str() {
                "cabin" => Art::Cabin,
                "train" => Art::Train,
                "weaver" | "ascii" => Art::Weaver,
                "perch" => Art::Perch,
                _ => Art::Cat,
            },
        }
    }

    pub(super) fn paint(&self, tone: Tone, text: &str) -> String {
        if !self.color || text.is_empty() {
            return text.to_owned();
        }
        if self.basic {
            let code = match tone {
                Tone::Gold => 33,
                Tone::Muted => 90,
                Tone::Pass => 32,
                Tone::Fail => 31,
                Tone::Ink => 39,
            };
            return format!("\x1b[{code}m{text}\x1b[0m");
        }
        let rgb = match (tone, self.light) {
            (Tone::Ink, false) => "243;239;232",
            (Tone::Ink, true) => "19;23;29",
            (Tone::Muted, false) => "171;167;158",
            (Tone::Muted, true) => "74;78;84",
            (Tone::Gold, false) => "217;155;67",
            (Tone::Gold, true) => "154;91;19",
            (Tone::Pass, false) => "94;201;142",
            (Tone::Pass, true) => "22;108;65",
            (Tone::Fail, false) => "232;107;102",
            (Tone::Fail, true) => "185;43;39",
        };
        format!("\x1b[38;2;{rgb}m{text}\x1b[0m")
    }

    pub(super) fn finish(
        &self,
        task: &str,
        done: usize,
        total: usize,
        failed: bool,
        width: usize,
    ) -> String {
        let (tone, status) = if failed {
            (Tone::Fail, "failed")
        } else {
            (Tone::Pass, "done")
        };
        let icon = if matches!(self.art, Art::Weaver | Art::Perch) && !failed && !self.ascii {
            "=(^)> ✦"
        } else {
            self.art.compact(0, Some(failed))
        };
        let result = format!("{task} {status}  {done}/{total}");
        let line = if icon.len() + 2 + result.len() <= width {
            format!("{icon}  {result}")
        } else {
            fit(&result, width)
        };
        format!("{}\n", self.paint(tone, &line))
    }
}

pub(super) struct Frame<'a> {
    pub(super) task: &'static str,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) done: usize,
    pub(super) previous: usize,
    pub(super) ending: Option<(bool, usize)>,
    pub(super) total: usize,
    pub(super) running: usize,
    pub(super) label: &'a str,
    pub(super) elapsed: Duration,
    pub(super) since_added: Option<Duration>,
}

fn fit(text: &str, width: usize) -> String {
    let mut columns = 0;
    text.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                '?'
            } else {
                c
            }
        })
        .take_while(|c| {
            columns += if c.is_ascii() { 1 } else { 2 };
            columns <= width
        })
        .collect()
}

impl Frame<'_> {
    fn step(&self) -> usize {
        (self.elapsed.as_millis() / TICK.as_millis()) as usize
    }

    fn scaled(&self, span: usize) -> usize {
        self.done
            .min(self.total)
            .saturating_mul(span)
            .checked_div(self.total)
            .unwrap_or_default()
    }

    fn rail(&self, style: &Style, width: usize) -> String {
        let filled = self.scaled(width);
        let (solid, empty) = if style.ascii {
            ("=", ".")
        } else {
            ("━", "┄")
        };
        let mut rail = style.paint(Tone::Gold, &solid.repeat(filled));
        if filled < width {
            rail.push_str(&style.paint(Tone::Ink, if style.ascii { ">" } else { "◆" }));
            rail.push_str(&style.paint(Tone::Muted, &empty.repeat(width - filled - 1)));
        }
        rail
    }

    fn header(&self, style: &Style, width: usize) -> String {
        let mut text = format!(
            "{}  {}/{}  {:>3}%",
            self.task,
            self.done,
            self.total,
            self.scaled(100)
        );
        let secs = self.elapsed.as_secs();
        let clock = format!("{}:{:02}", secs / 60, secs % 60);
        if width >= text.len() + clock.len() + 2 {
            text.push_str(&" ".repeat(width - text.len() - clock.len()));
            text.push_str(&clock);
        }
        style.paint(Tone::Ink, &fit(&text, width))
    }

    fn detail(&self, width: usize) -> String {
        if self.ending.is_some() {
            return String::new();
        }
        let active = format!("{} running", self.running);
        if self.label.is_empty() {
            return active;
        }
        if self.running > 1 && width >= active.len() + 12 {
            format!("{active}  {}", fit(self.label, width - active.len() - 2))
        } else {
            fit(self.label, width)
        }
    }

    fn tiny(&self, style: &Style) -> Vec<String> {
        let icon = style
            .art
            .compact(self.step(), self.ending.map(|(failed, _)| failed));
        let start = self.scaled(self.width.saturating_sub(icon.len()));
        vec![
            self.header(style, self.width),
            format!("{}{}", " ".repeat(start), style.paint(Tone::Gold, icon)),
            self.rail(style, self.width),
            self.detail(self.width),
        ]
    }

    pub(super) fn render(&self, style: &Style) -> Vec<String> {
        if style.ascii {
            return self.tiny(style);
        }
        let rows = pixels::ROWS + if self.side_width().is_some() { 0 } else { 3 };
        match style.art {
            Art::Weaver if self.width >= 74 && self.height >= 14 => self.weaver(style),
            Art::Weaver | Art::Perch => self.perch(style),
            _ if self.width >= pixels::WIDTH && self.height >= rows => self.picture(style),
            _ => self.tiny(style),
        }
    }

    fn side_width(&self) -> Option<usize> {
        let width = self.width.saturating_sub(pixels::WIDTH + 3);
        (width >= 24).then_some(width)
    }

    fn picture(&self, style: &Style) -> Vec<String> {
        let mut canvas = pixels::Pixels::new();
        let tick = i32::try_from(self.step()).unwrap_or(i32::MAX);
        let progress = self.scaled(100) as i32;
        let ending = self.ending.map(|(failed, _)| failed);
        match style.art {
            Art::Cat => kitten::draw(&mut canvas, tick, self.ending),
            Art::Cabin => scenery::cabin(&mut canvas, tick, progress, ending),
            Art::Train => train::draw(&mut canvas, tick, progress, ending),
            Art::Weaver | Art::Perch => return self.perch(style),
        }
        let mut rows = canvas.lines(style);
        let detail = |w| match ending {
            Some(true) => style.paint(Tone::Fail, "Failed"),
            Some(false) => style.paint(Tone::Pass, "Done  ✦"),
            None => style.paint(Tone::Muted, &self.detail(w)),
        };
        if let Some(width) = self.side_width() {
            for (i, row) in rows.iter_mut().enumerate() {
                let text = match i {
                    2 => self.header(style, width),
                    4 => self.rail(style, width),
                    6 => detail(width),
                    _ => continue,
                };
                row.push_str("   ");
                row.push_str(&text);
            }
        } else {
            rows.push(self.header(style, pixels::WIDTH));
            rows.push(self.rail(style, pixels::WIDTH));
            rows.push(detail(pixels::WIDTH));
        }
        rows
    }
}

impl Frame<'_> {
    fn age(&self) -> usize {
        self.since_added
            .map_or(usize::MAX, |d| (d.as_millis() / TICK.as_millis()) as usize)
    }

    fn perch(&self, style: &Style) -> Vec<String> {
        let mut sky = Canvas::new(self.width, 2);
        let span = 2 * (self.width - 8);
        let goal = 8 + self.scaled(span);
        let start = 8 + self
            .previous
            .min(self.total)
            .saturating_mul(span)
            .checked_div(self.total)
            .unwrap_or(0);
        let age = self.age();
        let hop = age < 4 && start.abs_diff(goal) >= 2;
        let x = if hop {
            (start * (4 - age) + goal * age) / 4
        } else {
            goal
        };
        let tick = self.step() % 39;
        let poses = match self.ending {
            Some((true, _)) => &TINY.alarm,
            Some((false, 0)) => &TINY.hop_up,
            Some(_) => &TINY.proud,
            None if hop && age < 2 => &TINY.hop_up,
            None if hop => &TINY.hop_down,
            None if age < 6 => &TINY.dip,
            None => match tick {
                5 | 6 => &TINY.blink,
                19 | 20 => &TINY.hop_up,
                21 | 22 => &TINY.hop_down,
                30..=32 => &TINY.dip,
                _ => &TINY.stand,
            },
        };
        if let Some(bird) = poses.get(x % 2) {
            sky.sprite(bird, x, 8);
        }
        if hop || self.ending.is_some() {
            let (glyph, role) = match self.ending {
                Some((true, _)) => ('?', Role::Fail),
                Some(_) => ('✦', Role::Glow),
                _ => ('·', Role::Near),
            };
            sky.put((x / 2).saturating_sub(6), 0, glyph, role, Role::Clear);
        }
        let mut rows = sky.lines(style);
        rows.push(self.rail(style, self.width));
        let header = self.header(style, self.width.min(24));
        let detail = self.detail(self.width.saturating_sub(26));
        rows.push(if self.width >= 40 {
            format!("{header}  {detail}")
        } else {
            header
        });
        rows
    }

    fn weaver(&self, style: &Style) -> Vec<String> {
        let cols = usize::from(art::SCENE_COLS);
        let rows = usize::from(art::SCENE_ROWS);
        let mut canvas = Canvas::new(cols, rows);
        canvas.sprite(&art::SCENE, 0, 0);
        let stage = self.scaled(usize::from(art::NEST_STAGES));
        let age = self.age();
        for step in &art::NEST_STEPS {
            let layer = usize::from(step.stage);
            if layer <= stage {
                let glow = age < 5 && stage - layer <= 1;
                let fg = if glow { Role::Glow } else { step.fg };
                canvas.put(step.col.into(), step.row.into(), step.glyph, fg, step.bg);
            }
        }
        self.bird(&mut canvas, stage);
        let mut lines = canvas.lines(style);
        let width = self.width - cols - 3;
        for (index, line) in lines.iter_mut().enumerate() {
            let detail = match index {
                3 => self.header(style, width),
                5 => self.rail(style, width),
                7 if self.ending.is_none() => style.paint(Tone::Muted, &self.detail(width)),
                7 => match self.ending {
                    Some((true, _)) => style.paint(Tone::Fail, "Failed"),
                    _ => style.paint(Tone::Pass, "Done  ✦"),
                },
                _ => continue,
            };
            line.push_str("   ");
            line.push_str(&detail);
        }
        lines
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
        if let Some((failed, index)) = self.ending {
            if failed {
                let Some(place) = active.or_else(|| art::STATIONS.last()) else {
                    return;
                };
                canvas.sprite(&place.alarm, place.x.into(), place.y.into());
                let (x, y) = art::NEST_FRONT
                    .get(stage)
                    .copied()
                    .filter(|p| *p != (0, 0))
                    .unwrap_or((48, 20));
                if let Some(strand) = art::LOOSE.get(index) {
                    canvas.sprite(strand, x.into(), y.into());
                }
                let col = if place.faces_right {
                    place.x / 2 + 5
                } else {
                    (place.x / 2).saturating_sub(5)
                };
                canvas.put(
                    col.into(),
                    usize::from(place.y / 4).saturating_sub(4),
                    '?',
                    Role::Fail,
                    Role::Clear,
                );
            } else {
                let bird = if index == 1 {
                    &PERCH.proud_blink
                } else {
                    &PERCH.proud
                };
                canvas.sprite(bird, home.0, home.1);
                hatchling(canvas, index);
                canvas.put(14, 1, '✦', Role::Glow, Role::Clear);
                canvas.put(
                    16,
                    2,
                    if index == 1 { '✧' } else { '·' },
                    Role::Glint,
                    Role::Clear,
                );
            }
            return;
        }
        let cycle = tick % 58;
        let previous_stage = self
            .previous
            .saturating_mul(art::NEST_STAGES.into())
            .checked_div(self.total)
            .unwrap_or(0);
        let origin = station(previous_stage).map_or(home, |p| (p.x.into(), p.y.into()));
        if age < 6 && origin != target {
            fly(canvas, origin, target, age, active.is_some());
        } else if stage == 0 && cycle < 10 {
            at_home(canvas, home, tick);
        } else if stage == 0 && cycle < 16 {
            fly(canvas, home, target, cycle - 10, true);
        } else if let Some(place) = active {
            match cycle {
                41..=46 if age > 10 => fly(canvas, target, home, cycle - 41, false),
                47..=51 if age > 10 => at_home(canvas, home, tick),
                52..=57 if age > 10 => fly(canvas, home, target, cycle - 52, true),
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
            at_home(canvas, home, tick);
        }
    }
}

fn hatchling(canvas: &mut Canvas, index: usize) {
    let row = if index == 0 { 10 } else { 9 };
    let tuft = if index == 1 {
        "▗▄▟▄▖"
    } else {
        "▗▄▆▄▖"
    };
    for (x, glyph) in tuft.chars().enumerate() {
        canvas.put(22 + x, row - 1, glyph, Role::Crown, Role::Hollow);
    }
    let eye = if index == 0 { '˘' } else { '•' };
    for x in [23, 25] {
        canvas.put(x, row, eye, Role::Mask, Role::Belly);
    }
    canvas.put(22, row, '▐', Role::Body, Role::Hollow);
    canvas.put(26, row, '▌', Role::Body, Role::Hollow);
    canvas.put(
        24,
        row,
        if index == 1 { '▼' } else { '▾' },
        Role::Wing,
        Role::Belly,
    );
    if index > 0 {
        for (x, glyph) in "▝▀▀▀▘".chars().enumerate() {
            canvas.put(22 + x, row + 1, glyph, Role::Body, Role::Hollow);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: usize, height: usize, done: usize, tick: u32) -> Frame<'static> {
        Frame {
            task: "Build",
            width,
            height,
            done,
            previous: done.saturating_sub(1),
            ending: None,
            total: 12,
            running: 2,
            label: "compile\x1b[2J\r\n\t混合 and a very long command",
            elapsed: TICK * tick,
            since_added: Some(TICK * (tick % 12)),
        }
    }

    #[test]
    fn frames_fit_the_terminal_and_cannot_print_control_bytes_from_labels() {
        for (width, height) in [
            (24, 4),
            (46, 6),
            (51, 13),
            (52, 12),
            (52, 13),
            (78, 13),
            (79, 13),
            (73, 14),
            (74, 14),
            (85, 20),
            (120, 40),
        ] {
            for (art, ascii) in [
                (Art::Cat, false),
                (Art::Cabin, false),
                (Art::Train, false),
                (Art::Weaver, false),
                (Art::Perch, false),
                (Art::Weaver, true),
            ] {
                let style = Style {
                    color: false,
                    basic: false,
                    light: false,
                    ascii,
                    art,
                };
                for tick in 0..96 {
                    let scene = frame(width, height, (tick % 13) as usize, tick);
                    let rows = scene.render(&style);
                    assert!(!rows.is_empty() && rows.len() <= height);
                    for row in &rows {
                        assert!(!row.chars().any(char::is_control), "{row:?}");
                        let columns = row
                            .chars()
                            .map(|ch| if matches!(ch, '混' | '合') { 2 } else { 1 })
                            .sum::<usize>();
                        assert!(columns <= width, "{columns} > {width} in {row:?}");
                    }
                }
            }
        }
        assert_eq!(fit("RUN  混合", 8), "RUN  混");
    }

    #[test]
    fn full_scenes_fit_next_to_or_above_the_status() {
        let host = wefti_host::PureHost::default();
        host.env_set(b"LANG", Some(b"en_US.UTF-8"));
        host.env_set(b"NO_COLOR", Some(b"1"));
        for name in ["cat", "cabin", "train"] {
            host.env_set(b"WEFTI_PROGRESS", Some(name.as_bytes()));
            let style = Style::new(&host);
            for (width, height, lines) in [(79, 10, 10), (78, 12, 4), (52, 13, 13), (51, 13, 4)] {
                let rows = frame(width, height, 4, 3).render(&style);
                assert_eq!(rows.len(), lines);
                assert!(rows.iter().all(|row| !row.contains('\x1b')));
            }
            let mut f = frame(79, 10, 4, 3);
            f.elapsed = Duration::from_secs(360);
            let long = f.render(&style);
            f.elapsed = Duration::ZERO;
            let short = f.render(&style);
            // Row 2 contains the clock.
            assert!(
                long.iter()
                    .zip(&short)
                    .enumerate()
                    .any(|(i, (a, b))| i != 2 && a != b),
                "{name}"
            );
        }
    }

    #[test]
    fn each_picture_moves_without_changing_the_completed_job_count() {
        let host = wefti_host::PureHost::default();
        host.env_set(b"COLORTERM", Some(b"truecolor"));
        host.env_set(b"LANG", Some(b"en_US.UTF-8"));
        let default = frame(80, 24, 4, 2).render(&Style::new(&host));
        let mut pictures = Vec::new();
        for name in ["cat", "cabin", "train"] {
            host.env_set(b"WEFTI_PROGRESS", Some(name.as_bytes()));
            let style = Style::new(&host);
            let mut f = frame(80, 24, 4, 2);
            let rows = f.render(&style);
            assert_eq!(rows.len(), pixels::ROWS);
            assert_eq!(rows == default, name == "cat");
            assert!(rows.join("").contains("4/12"));
            assert!(!pictures.contains(&rows));
            let rail = f.rail(&style, 24);
            f.elapsed += Duration::from_millis(750);
            assert_ne!(rows, f.render(&style));
            assert_eq!(rail, f.rail(&style, 24));
            pictures.push(rows);
            f.ending = Some((true, 2));
            let error = f.render(&style).join("");
            assert!(error.contains("Failed") && error.contains("246;136;117"));
            f.ending = Some((false, 2));
            let success = f.render(&style).join("");
            assert!(success.contains("Done") && !success.contains("246;136;117"));
        }
    }

    #[test]
    fn only_a_successful_build_or_test_hatches_the_chick() {
        let style = Style {
            color: false,
            basic: false,
            light: false,
            ascii: false,
            art: Art::Weaver,
        };
        let mut scene = frame(80, 22, 12, 50);
        let render = |scene: &Frame<'_>| scene.render(&style).join("\n");
        assert!(!render(&scene).contains('▾'));
        scene.ending = Some((true, 2));
        assert!(!render(&scene).contains('▾'));
        scene.ending = Some((false, 2));
        assert!(render(&scene).contains("•▾•"));
    }

    #[test]
    fn elapsed_time_animates_the_bird_but_only_work_advances_the_rail() {
        let style = Style {
            color: false,
            basic: false,
            light: false,
            ascii: false,
            art: Art::Weaver,
        };
        for (w, h) in [(60, 6), (98, 28)] {
            let one = frame(w, h, 3, 0);
            let later = frame(w, h, 3, 12);
            let start = one.render(&style);
            assert!((1..12).any(|t| frame(w, h, 3, t).render(&style) != start));
            assert_eq!(one.rail(&style, 12), later.rail(&style, 12));
            assert_eq!(one.scaled(100), 25);
            assert_eq!(frame(w, h, 12, 12).scaled(100), 100);
        }
    }
}
