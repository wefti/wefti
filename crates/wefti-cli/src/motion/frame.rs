// SPDX-License-Identifier: MIT OR Apache-2.0

use std::time::Duration;

use wefti_host::Host;

use super::canvas::Canvas;
use super::generated_art as art;
use super::{State, TICK, kitten, pixels, scenery, setting, train};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Art {
    Cat,
    Cabin,
    Train,
    Weaver,
    Perch,
}

pub(super) struct Style {
    pub(super) color: bool,
    pub(super) basic: bool,
    pub(super) light: bool,
    pub(super) ascii: bool,
    pub(super) art: Art,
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
            color: host
                .env_get(b"NO_COLOR")
                .is_none_or(|value| value.is_empty()),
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
        state: State,
        width: usize,
    ) -> String {
        let status = state.label();
        let icon = self.art.result(state, self.ascii);
        let result = format!("{task} {status}  {done}/{total}");
        let line = if icon.chars().count() + 2 + result.len() <= width {
            format!("{icon}  {result}")
        } else if result.len() <= width {
            result
        } else if result.len().saturating_sub(task.len() + 2) <= width {
            format!("{status} {done}/{total}")
        } else {
            format!("{task} {status}")
        };
        format!("{}\n", self.paint(state.tone(), &line))
    }
}

impl State {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    pub(super) fn tone(self) -> Tone {
        match self {
            Self::Running => Tone::Ink,
            Self::Done => Tone::Pass,
            Self::Failed => Tone::Fail,
        }
    }
}

pub(super) struct Frame<'a> {
    pub(super) task: &'static str,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) done: usize,
    pub(super) previous: usize,
    pub(super) state: State,
    pub(super) total: usize,
    pub(super) running: usize,
    pub(super) label: &'a str,
    pub(super) elapsed: Duration,
    pub(super) since_added: Option<Duration>,
}

fn fit(text: &str, width: usize, ascii: bool) -> String {
    let mut columns = 0;
    text.chars()
        .map(|c| {
            if (ascii && !c.is_ascii())
                || c.is_control()
                || matches!(
                    c,
                    '\u{061c}'
                        | '\u{200b}'..='\u{200f}'
                        | '\u{2028}'..='\u{202e}'
                        | '\u{2060}'..='\u{2064}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{feff}'
                )
            {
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
    pub(super) fn step(&self) -> usize {
        (self.elapsed.as_millis() / TICK.as_millis()) as usize
    }

    pub(super) fn age(&self) -> usize {
        self.since_added
            .map_or(usize::MAX, |d| (d.as_millis() / TICK.as_millis()) as usize)
    }

    pub(super) fn scale(&self, done: usize, span: usize) -> usize {
        // Round only once, even for spans that do not divide 100.
        (done.min(self.total) as u128 * span as u128)
            .checked_div(self.total as u128)
            .unwrap_or_default() as usize
    }

    pub(super) fn scaled(&self, span: usize) -> usize {
        self.scale(self.done, span)
    }

    pub(super) fn rail(&self, style: &Style, width: usize) -> String {
        let filled = self.scaled(width);
        let (solid, empty) = if style.ascii {
            ("=", ".")
        } else {
            ("━", "┄")
        };
        let tone = if self.state == State::Running {
            Tone::Gold
        } else {
            self.state.tone()
        };
        let mut rail = style.paint(tone, &solid.repeat(filled));
        if filled < width {
            let tip = match self.state {
                State::Failed => "!",
                State::Done => "*",
                State::Running if style.ascii => ">",
                State::Running => "◆",
            };
            rail.push_str(&style.paint(self.state.tone(), tip));
            rail.push_str(
                &style.paint(Tone::Muted, &empty.repeat(width.saturating_sub(filled + 1))),
            );
        }
        rail
    }

    pub(super) fn header(&self, style: &Style, width: usize) -> String {
        let status = self.state.label();
        let count = format!("{}/{}", self.done, self.total);
        let mut text = format!("{} {status}  {count}", self.task);
        if text.len() > width {
            text = format!("{status} {count}");
            if text.len() > width {
                text = format!("{} {status}", self.task);
            }
        }
        if text.len() + 6 <= width && self.total > 0 {
            text.push_str(&format!("  {:>3}%", self.scaled(100)));
        }
        let secs = self.elapsed.as_secs();
        let clock = format!("{}:{:02}", secs / 60, secs % 60);
        if width >= text.len() + clock.len() + 2 {
            text.push_str(&" ".repeat(width.saturating_sub(text.len() + clock.len())));
            text.push_str(&clock);
        }
        style.paint(self.state.tone(), &fit(&text, width, true))
    }

    pub(super) fn detail(&self, style: &Style, width: usize) -> String {
        let active = format!("{} active", self.running);
        let text = match self.state {
            State::Failed | State::Done => style.art.result(self.state, style.ascii).to_owned(),
            State::Running if self.label.is_empty() => active,
            State::Running if self.running > 1 && width >= active.len() + 12 => {
                format!(
                    "{active}  {}",
                    fit(
                        self.label,
                        width.saturating_sub(active.len() + 2),
                        style.ascii,
                    )
                )
            }
            State::Running => fit(self.label, width, style.ascii),
        };
        style.paint(Tone::Muted, &text)
    }

    pub(super) fn render(&self, style: &Style) -> Vec<String> {
        if self.width < super::MIN_WIDTH || self.height == 0 {
            return Vec::new();
        }
        let (cols, rows) = style.art.size();
        let side = self.width.saturating_sub(cols + 3);
        if style.ascii
            || style.art == Art::Perch
            || self.width < cols
            || self.height < rows + if side >= 24 { 0 } else { 3 }
        {
            return self.compact(style);
        }
        let mut lines = self.artwork(style.art, style.color).lines(style);
        let width = if side >= 24 { side } else { self.width };
        let status = [
            self.header(style, width),
            self.rail(style, width),
            self.detail(style, width),
        ];
        if side >= 24 {
            for (line, text) in lines
                .iter_mut()
                .skip(rows.saturating_sub(5) / 2)
                .step_by(2)
                .zip(status)
            {
                line.push_str("   ");
                line.push_str(&text);
            }
        } else {
            lines.extend(status);
        }
        lines
    }

    pub(super) fn artwork(&self, art: Art, color: bool) -> Canvas {
        let mut p = pixels::Pixels::new();
        let tick = i32::try_from(self.step()).unwrap_or(i32::MAX);
        match art {
            Art::Cat => kitten::draw(&mut p, tick, self),
            Art::Cabin => scenery::cabin(&mut p, tick, self),
            Art::Train => train::draw(&mut p, tick, self),
            Art::Weaver => return self.weaver(),
            Art::Perch => return self.perch(),
        }
        p.canvas(color)
    }
}

impl Art {
    pub(super) fn size(self) -> (usize, usize) {
        match self {
            Self::Weaver => (art::SCENE_COLS.into(), art::SCENE_ROWS.into()),
            Self::Perch => (8, 2),
            _ => (pixels::WIDTH, pixels::ROWS),
        }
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
            state: State::Running,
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
            (18, 1),
            (18, 4),
            (18, 6),
            (38, 16),
            (65, 13),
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
                (Art::Cat, true),
                (Art::Cabin, true),
                (Art::Train, true),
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
                        assert!(!ascii || row.is_ascii());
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
        assert_eq!(fit("RUN  混合", 8, false), "RUN  混");
        assert_eq!(
            fit(
                "a\u{202E}b\u{2067}c\u{200F}d\u{200B}e\u{FEFF}f\u{061C}g\u{200E}h\u{2060}i",
                40,
                false
            ),
            "a?b?c?d?e?f?g?h?i"
        );
    }

    #[test]
    fn full_scenes_fit_next_to_or_above_the_status() {
        let host = wefti_host::PureHost::default();
        host.env_set(b"LANG", Some(b"en_US.UTF-8"));
        host.env_set(b"NO_COLOR", Some(b"1"));
        for name in ["cat", "cabin", "train"] {
            host.env_set(b"WEFTI_PROGRESS", Some(name.as_bytes()));
            let style = Style::new(&host);
            for (width, height, lines) in [(79, 10, 10), (78, 12, 6), (52, 13, 13), (51, 13, 6)] {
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
            f.state = State::Failed;
            let error = f.render(&style).join("");
            assert!(error.contains("Build failed") && error.contains("246;136;117"));
            f.state = State::Done;
            let success = f.render(&style).join("");
            assert!(success.contains("Build done") && !success.contains("246;136;117"));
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
        scene.state = State::Failed;
        assert!(!render(&scene).contains('▾'));
        scene.state = State::Done;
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

    #[test]
    fn pictures_change_with_work_even_when_the_clock_stops() {
        for art in [Art::Cat, Art::Train, Art::Cabin, Art::Weaver, Art::Perch] {
            let style = Style {
                art,
                color: false,
                basic: false,
                light: false,
                ascii: false,
            };
            let mut full = std::collections::HashSet::new();
            let mut small = std::collections::HashSet::new();
            for done in [0, 3, 6, 9, 12] {
                let f = frame(80, 24, done, 9);
                assert!(full.insert(f.artwork(art, false).lines(&style)));
                let compact = frame(32, 4, done, 9).render(&style);
                assert!(small.insert(compact[1].clone()), "{compact:?}");
            }
        }
    }

    #[test]
    fn all_layouts_name_the_state_and_preserve_the_count() {
        for art in [Art::Cat, Art::Train, Art::Cabin, Art::Weaver, Art::Perch] {
            for ascii in [true, false] {
                let style = Style {
                    art,
                    color: false,
                    basic: false,
                    light: false,
                    ascii,
                };
                for (width, height) in [(18, 1), (24, 4), (52, 16), (80, 24)] {
                    for state in [State::Running, State::Done, State::Failed] {
                        let done = if state == State::Done { 12 } else { 5 };
                        let mut f = frame(width, height, done, 3);
                        f.state = state;
                        let lines = f.render(&style);
                        assert!(lines.len() <= height);
                        assert!(lines.iter().all(|line| line.chars().count() <= width));
                        let text = lines.join("\n");
                        assert!(text.contains(state.label()), "{text}");
                        assert!(text.contains(&format!("{done}/12")), "{text}");
                        assert!(!text.contains('\x1b'));
                        assert!(!ascii || text.is_ascii());
                        if state == State::Failed {
                            assert!(!text.contains("100%"));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn scaling_is_exact_for_small_and_large_plans() {
        let mut f = frame(80, 24, 1, 0);
        assert_eq!(f.scaled(12), 1);
        f.total = 0;
        assert_eq!(f.scaled(48), 0);
        f.total = usize::MAX;
        f.done = usize::MAX - 1;
        assert_eq!(f.scaled(100), 99);
        f.done = usize::MAX;
        assert_eq!(f.scaled(100), 100);
        f.total = 42;
        assert_eq!(f.scaled(100), 100);
    }

    #[test]
    fn the_yarn_ball_rolls_away_and_shrinks_only_when_work_finishes() {
        let ball = |done, tick| {
            let f = frame(80, 24, done, tick);
            let picture = f.artwork(Art::Cat, true);
            let mut right = 0;
            let mut top = pixels::ROWS;
            for (i, cell) in picture.cells.iter().enumerate() {
                let (x, y) = (i % pixels::WIDTH, i / pixels::WIDTH);
                if x >= 35 && y >= 4 && cell.glyph != ' ' {
                    right = right.max(x);
                    top = top.min(y);
                }
            }
            (right, top)
        };
        let start = ball(0, 7);
        let halfway = ball(6, 7);
        let end = ball(12, 7);
        assert!(start.0 < halfway.0 && halfway.0 < end.0);
        assert!(start.1 < halfway.1 && halfway.1 < end.1);
        for tick in 6..=11 {
            assert_eq!(ball(6, tick), halfway);
        }
    }

    #[test]
    fn both_palettes_reset_each_row_and_respect_the_locale() {
        let host = wefti_host::PureHost::default();
        host.env_set(b"COLORTERM", Some(b"truecolor"));
        host.env_set(b"COLORFGBG", Some(b"0;15"));
        host.env_set(b"LANG", Some(b"en_US.UTF-8"));
        for name in ["cat", "train", "cabin", "weaver", "perch"] {
            host.env_set(b"WEFTI_PROGRESS", Some(name.as_bytes()));
            for (theme, color) in [
                ("auto", "19;23;29"),
                ("dark", "243;239;232"),
                ("light", "19;23;29"),
            ] {
                host.env_set(b"WEFTI_THEME", Some(theme.as_bytes()));
                let lines = frame(100, 24, 6, 2).render(&Style::new(&host));
                assert!(
                    lines
                        .iter()
                        .any(|s| s.contains(&format!("38;2;{color}mBuild running")))
                );
                for line in lines {
                    if line.contains('\x1b') {
                        assert!(line.ends_with("\x1b[0m"));
                    }
                }
            }
        }
        host.env_set(b"LC_CTYPE", Some(b"POSIX"));
        assert!(Style::new(&host).ascii);
        host.env_set(b"LC_ALL", Some(b"C.UTF-8"));
        assert!(!Style::new(&host).ascii);
    }
}
