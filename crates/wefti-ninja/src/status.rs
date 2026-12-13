// SPDX-License-Identifier: MIT OR Apache-2.0

use std::borrow::Cow;
use std::fmt::Write as _;
use std::time::Duration;

use wefti_host::{Host, Stream};

pub(crate) const BUFFER_LIMIT: usize = 32 * 1024 * 1024;

pub(crate) struct Status<'a> {
    host: &'a dyn Host,
    progress: Option<&'a dyn crate::BuildProgress>,
    label: String,
    partial: bool,
    template: String,
    terminal: bool,
    /// Whether standard output is a terminal, so labels must not control it.
    sanitize: bool,
    width: usize,
    origin: Duration,
    pub(crate) total: usize,
    pub(crate) started: usize,
    finished: usize,
    running: usize,
    console: bool,
    live: bool,
    held: Option<(String, bool)>,
    buffered: Vec<u8>,
    overflow: bool,
}

impl<'a> Status<'a> {
    pub(crate) fn new(
        host: &'a dyn Host,
        origin: Duration,
        plain: bool,
        progress: Option<&'a dyn crate::BuildProgress>,
    ) -> Self {
        let sanitize = host.is_terminal(Stream::Stdout);
        let terminal = !plain
            && progress.is_none()
            && sanitize
            && !host
                .env_get(b"TERM")
                .is_some_and(|term| term.as_slice() == b"dumb");
        let template = host.env_get(b"NINJA_STATUS").map_or_else(
            || "[%f/%t] ".into(),
            |value| String::from_utf8_lossy(value.as_slice()).into_owned(),
        );
        Self {
            host,
            progress,
            label: String::new(),
            partial: false,
            template,
            terminal,
            sanitize,
            width: host.terminal_width(Stream::Stdout).unwrap_or(80),
            origin,
            total: 0,
            started: 0,
            finished: 0,
            running: 0,
            console: false,
            live: false,
            held: None,
            buffered: Vec::new(),
            overflow: false,
        }
    }

    pub(crate) fn wait<T>(&self, receive: &std::sync::mpsc::Receiver<T>) -> Option<T> {
        use std::sync::mpsc::RecvTimeoutError;
        if !self.console
            && !self.partial
            && let Some(progress) = self.progress
        {
            while let Some(delay) = progress.tick(
                self.host,
                self.finished,
                self.total,
                self.running,
                &self.label,
            ) {
                match receive.recv_timeout(delay) {
                    Ok(result) => return Some(result),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return None,
                }
            }
        }
        receive.recv().ok()
    }

    fn prefix(&self) -> String {
        let mut output = String::new();
        let mut chars = self.template.chars();
        while let Some(character) = chars.next() {
            if character != '%' {
                output.push(character);
                continue;
            }
            match chars.next() {
                Some('f') => {
                    let _ = write!(output, "{}", self.finished);
                }
                Some('t') => {
                    let _ = write!(output, "{}", self.total);
                }
                Some('r') => {
                    let _ = write!(output, "{}", self.running);
                }
                Some('u') => {
                    let _ = write!(output, "{}", self.total.saturating_sub(self.started));
                }
                Some('e') => {
                    let elapsed = self.host.monotonic().saturating_sub(self.origin);
                    let _ = write!(output, "{:.3}", elapsed.as_secs_f64());
                }
                Some('p') => {
                    let percent = self
                        .finished
                        .saturating_mul(100)
                        .checked_div(self.total)
                        .unwrap_or(0);
                    let _ = write!(output, "{percent:3}%");
                }
                Some('%') => output.push('%'),
                Some(other) => {
                    output.push('%');
                    output.push(other);
                }
                None => output.push('%'),
            }
        }
        output
    }

    pub(crate) fn start(&mut self, label: &str, console: bool) {
        self.started += 1;
        self.running += 1;
        if self.progress.is_some() && !console {
            label.clone_into(&mut self.label);
        }
        self.total = self.total.max(self.started);
        if console {
            self.line(label, false);
            self.console = true;
        } else if self.terminal {
            self.line(label, true);
        }
    }

    pub(crate) fn finish(&mut self, label: &str, console: bool, output: &[u8]) {
        self.running = self.running.saturating_sub(1);
        self.finished += 1;
        if self.label == label {
            self.label.clear();
        }
        if console {
            self.console = false;
            self.flush_buffered();
        } else {
            self.line(label, self.terminal && output.is_empty());
        }
        if !output.is_empty() {
            self.emit(output);
        }
    }

    fn line(&mut self, label: &str, live: bool) {
        let mut line = self.prefix();
        if self.sanitize {
            line.push_str(&terminal_safe(label));
        } else {
            line.push_str(label);
        }
        if self.console {
            self.held = Some((line, live));
        } else {
            self.write_line(line, live);
        }
    }

    fn write_line(&mut self, mut line: String, live: bool) {
        if live {
            let length = line.chars().count();
            let line = if length > self.width {
                let mut short = line
                    .chars()
                    .take(self.width.saturating_sub(1))
                    .collect::<String>();
                if self.width > 0 {
                    short.push('…');
                }
                short
            } else {
                line
            };
            self.host
                .write_out(Stream::Stdout, format!("\r{line}\x1b[K").as_bytes());
            self.live = true;
        } else {
            line.push('\n');
            self.emit(line.as_bytes());
        }
    }

    fn emit(&mut self, bytes: &[u8]) {
        if self.console {
            if let Some((mut line, _)) = self.held.take() {
                line.push('\n');
                self.emit(line.as_bytes());
            }
            if !self.overflow {
                let left = BUFFER_LIMIT.saturating_sub(self.buffered.len());
                if let Some(bytes) = bytes.get(..left.min(bytes.len())) {
                    self.buffered.extend_from_slice(bytes);
                }
                self.overflow = bytes.len() > left;
            }
        } else {
            if self.live {
                self.host.write_out(Stream::Stdout, b"\r\x1b[K");
                self.live = false;
            }
            if let Some(progress) = self.progress {
                progress.clear(self.host);
                self.partial = !bytes.ends_with(b"\n");
            }
            self.host.write_out(Stream::Stdout, bytes);
        }
    }

    fn flush_buffered(&mut self) {
        if !self.buffered.is_empty() {
            let output = std::mem::take(&mut self.buffered);
            self.emit(&output);
        }
        if std::mem::take(&mut self.overflow) {
            self.emit(b"\nninja: warning: The console output buffer reached its size limit.\n");
        }
        if let Some((line, live)) = self.held.take() {
            self.write_line(line, live);
        }
    }

    pub(crate) fn end(&mut self) {
        if let Some(progress) = self.progress {
            progress.clear(self.host);
        }
        if self.live {
            self.host.write_out(Stream::Stdout, b"\n");
            self.live = false;
        }
    }
}

/// Return `true` for a character that can change how a terminal shows text.
///
/// These are the control characters, which include the escape character of
/// ANSI and OSC sequences, and the Unicode bidirectional and format
/// characters, which can change the visible order of text.
fn controls_terminal(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{061C}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

/// Replace each character of `label` that can control a terminal with `?`.
///
/// A `build.ninja` file is untrusted input, so its descriptions must not
/// change the terminal state.
fn terminal_safe(label: &str) -> Cow<'_, str> {
    if label.chars().any(controls_terminal) {
        Cow::Owned(
            label
                .chars()
                .map(|character| {
                    if controls_terminal(character) {
                        '?'
                    } else {
                        character
                    }
                })
                .collect(),
        )
    } else {
        Cow::Borrowed(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wefti_host::PureHost;

    #[test]
    fn expands_status_variables_in_plain_output() {
        let host = PureHost::new("/b".into(), "/wefti".into());
        host.env_set(b"NINJA_STATUS", Some(b"%f/%t %r %u %e %p %% "));
        let mut status = Status::new(&host, Duration::ZERO, false, None);
        status.total = 2;
        status.start("Compile a", false);
        status.finish("Compile a", false, b"");
        assert_eq!(
            host.stream_bytes(Stream::Stdout).as_slice(),
            b"1/2 0 1 0.000  50% % Compile a\n"
        );
    }

    #[test]
    fn terminal_labels_cannot_control_the_terminal() {
        let label = "CC \x1b]8;;https://e.invalid\x07a\x1b[2J\u{202E}b\u{2067}c\u{200F}d\u{200B}e\u{FEFF}f\u{061C}g\u{2028}h\u{2060}i\r\nj";
        let host = PureHost::new("/b".into(), "/wefti".into());
        let mut status = Status::new(&host, Duration::ZERO, false, None);
        // A dumb terminal shows each finished edge on its own line.
        status.sanitize = true;
        status.total = 1;
        status.start(label, false);
        status.finish(label, false, b"");
        assert_eq!(
            host.stream_bytes(Stream::Stdout).to_string(),
            "[1/1] CC ?]8;;https://e.invalid?a?[2J?b?c?d?e?f?g?h?i??j\n"
        );
    }

    #[test]
    fn captured_labels_keep_their_bytes() {
        let host = PureHost::new("/b".into(), "/wefti".into());
        let mut status = Status::new(&host, Duration::ZERO, false, None);
        status.total = 1;
        status.start("a\x1b[1mb\u{202E}c", false);
        status.finish("a\x1b[1mb\u{202E}c", false, b"");
        assert_eq!(
            host.stream_bytes(Stream::Stdout).to_string(),
            "[1/1] a\x1b[1mb\u{202E}c\n"
        );
    }
}
