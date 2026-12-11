// SPDX-License-Identifier: MIT OR Apache-2.0

//! Live progress for the native build and test commands.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use wefti_host::{Host, Stream};
use wefti_instrument::interrupt::is_interrupted;

mod canvas;
mod frame;
mod generated_art;
mod kitten;
mod pixels;
mod scenery;
mod train;

const GRACE: Duration = Duration::from_millis(150);
pub(crate) const TICK: Duration = Duration::from_millis(100);
const STDERR: Stream = Stream::Stderr;

pub(crate) struct Build(Mutex<Scene>);

impl Build {
    pub(crate) fn new(host: &dyn Host, disabled: bool) -> Option<Self> {
        Scene::new(host, disabled, "Build").map(|scene| Self(Mutex::new(scene)))
    }

    pub(crate) fn complete(&self, host: &dyn Host, built: usize, failed: usize) {
        let mut scene = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let done = built.saturating_add(failed);
        let total = if failed == 0 { done } else { scene.total };
        scene.complete(host, done, total, failed != 0);
    }
}

impl wefti_ninja::BuildProgress for Build {
    fn tick(
        &self,
        host: &dyn Host,
        done: usize,
        total: usize,
        running: usize,
        label: &str,
    ) -> Option<Duration> {
        if is_interrupted() {
            return None;
        }
        let mut scene = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Some(scene.tick(host, done, total, running, label))
    }

    fn clear(&self, host: &dyn Host) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear(host);
    }
}

pub(crate) struct Scene {
    task: &'static str,
    style: frame::Style,
    start: Option<Duration>,
    next: Duration,
    rows: usize,
    shown: bool,
    done: usize,
    previous: usize,
    total: usize,
    added: Option<Duration>,
}

fn setting(host: &dyn Host, key: &[u8]) -> String {
    host.env_get(key)
        .map(|s| String::from_utf8_lossy(&s).to_ascii_lowercase())
        .unwrap_or_default()
}

fn size(host: &dyn Host) -> (usize, usize) {
    let (cols, rows) = host.terminal_size(STDERR).unwrap_or_default();
    let cols = if cols > 0 {
        cols
    } else {
        host.terminal_width(STDERR)
            .or_else(|| setting(host, b"COLUMNS").parse().ok())
            .unwrap_or(60)
    };
    let rows = if rows > 0 {
        rows
    } else {
        setting(host, b"LINES").parse().unwrap_or(8)
    };
    (cols.saturating_sub(1).min(120), rows.saturating_sub(2))
}

impl Scene {
    pub(crate) fn new(host: &dyn Host, disabled: bool, task: &'static str) -> Option<Self> {
        if disabled || !host.is_terminal(STDERR) {
            return None;
        }
        Self::for_terminal(host, task)
    }

    fn for_terminal(host: &dyn Host, task: &'static str) -> Option<Self> {
        if host.env_get(b"CI").is_some()
            || setting(host, b"TERM") == "dumb"
            || setting(host, b"WEFTI_PROGRESS") == "off"
            || matches!(
                setting(host, b"WEFTI_NO_MOTION").as_str(),
                "1" | "yes" | "on" | "true"
            )
        {
            return None;
        }
        Some(Self {
            task,
            style: frame::Style::new(host),
            start: None,
            next: Duration::ZERO,
            rows: 0,
            shown: false,
            done: 0,
            previous: 0,
            total: 0,
            added: None,
        })
    }

    pub(crate) fn start(&mut self, host: &dyn Host) {
        if self.start.is_none() {
            let now = host.monotonic();
            self.start = Some(now);
            self.next = now.saturating_add(GRACE);
        }
    }

    pub(crate) fn tick(
        &mut self,
        host: &dyn Host,
        done: usize,
        total: usize,
        running: usize,
        label: &str,
    ) -> Duration {
        self.start(host);
        let now = host.monotonic();
        if self.done != done {
            self.previous = self.done;
            self.done = done;
            self.added = Some(now);
        }
        self.total = total;
        if now < self.next {
            return self.next - now;
        }
        self.next = now.saturating_add(TICK);
        let (width, height) = size(host);
        if width < 24 || height < 4 {
            self.clear(host);
            return TICK;
        }
        let frame = frame::Frame {
            task: self.task,
            width,
            height,
            previous: self.previous,
            ending: None,
            done,
            total,
            running,
            label,
            elapsed: now.saturating_sub(self.start.unwrap_or_default()),
            since_added: self.added.map(|t| now.saturating_sub(t)),
        };
        let rows = frame.render(&self.style);
        self.paint(host, &rows);
        self.shown = true;
        TICK
    }

    fn erase(&mut self, text: &mut String) {
        if self.rows != 0 {
            text.push_str("\r\x1b[2K");
            for _ in 1..self.rows {
                text.push_str("\x1b[1A\r\x1b[2K");
            }
            self.rows = 0;
        }
    }

    fn paint(&mut self, host: &dyn Host, rows: &[String]) {
        let mut text = String::new();
        self.erase(&mut text);
        text.push_str(&rows.join("\r\n"));
        self.rows = rows.len();
        host.write_out(STDERR, text.as_bytes());
    }

    pub(crate) fn clear(&mut self, host: &dyn Host) {
        if self.rows != 0 {
            let mut text = String::new();
            self.erase(&mut text);
            host.write_out(STDERR, text.as_bytes());
        }
    }

    pub(crate) fn complete(&mut self, host: &dyn Host, done: usize, total: usize, failed: bool) {
        self.clear(host);
        if !self.shown || is_interrupted() {
            return;
        }
        let (width, height) = size(host);
        let elapsed = host
            .monotonic()
            .saturating_sub(self.start.unwrap_or_default());
        if width >= 24 && height >= 4 && !self.style.ascii && elapsed >= Duration::from_secs(2) {
            for index in 0..3 {
                if is_interrupted() || size(host) != (width, height) {
                    break;
                }
                let frame = frame::Frame {
                    task: self.task,
                    width,
                    height,
                    done,
                    previous: self.done,
                    total,
                    running: 0,
                    label: "",
                    elapsed,
                    since_added: None,
                    ending: Some((failed, index)),
                };
                self.paint(host, &frame.render(&self.style));
                host.sleep(TICK);
            }
            self.clear(host);
        }
        let (width, _) = size(host);
        if !is_interrupted() && width >= 24 {
            let line = self.style.finish(self.task, done, total, failed, width);
            host.write_out(STDERR, line.as_bytes());
            self.shown = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wefti_host::PureHost;

    #[test]
    fn fast_jobs_and_noninteractive_runs_do_not_draw() {
        let host = PureHost::default();
        assert!(Build::new(&host, false).is_none());
        assert!(Build::new(&host, true).is_none());
        let mut scene = Scene::for_terminal(&host, "Build").unwrap();
        assert_eq!(scene.tick(&host, 0, 1, 1, "compile"), GRACE);
        host.sleep(GRACE - Duration::from_millis(1));
        scene.tick(&host, 0, 1, 1, "compile");
        scene.complete(&host, 1, 1, false);
        assert!(host.stream_bytes(STDERR).is_empty());
        for (name, value) in [
            ("CI", ""),
            ("TERM", "dumb"),
            ("WEFTI_NO_MOTION", "1"),
            ("WEFTI_PROGRESS", "off"),
        ] {
            host.env_set(name.as_bytes(), Some(value.as_bytes()));
            assert!(Scene::for_terminal(&host, "Test").is_none(), "{name}");
            host.env_set(name.as_bytes(), None);
        }
    }

    #[test]
    fn resizing_pauses_and_resumes_without_losing_progress() {
        let host = PureHost::default();
        host.env_set(b"NO_COLOR", Some(b"1"));
        host.env_set(b"WEFTI_PROGRESS", Some(b"ascii"));
        let mut scene = Scene::for_terminal(&host, "Test").unwrap();
        scene.start(&host);
        host.sleep(GRACE);
        scene.tick(&host, 0, 3, 1, "one");
        assert_eq!(scene.rows, 4);
        host.env_set(b"COLUMNS", Some(b"16"));
        host.sleep(TICK);
        scene.tick(&host, 1, 3, 1, "two");
        assert_eq!(scene.rows, 0);
        host.env_set(b"COLUMNS", Some(b"72"));
        host.sleep(TICK);
        scene.tick(&host, 2, 4, 1, "three");
        scene.complete(&host, 3, 4, true);
        let log = String::from_utf8(host.stream_bytes(STDERR).to_vec()).unwrap();
        assert!(log.contains("0/3") && log.contains("2/4"));
        assert!(!log.contains("1/3") && !log.contains("100%"));
        assert!(log.contains("Test failed  3/4"));
        assert!(!log.contains("\x1b[38") && !log.contains("\x1b[?25"));
        assert!(host.stream_bytes(Stream::Stdout).is_empty());
    }
}
