// SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use wefti_base::BString;
use wefti_ctest::{TestEventInfo, TestEventResult, TestEventStatus, TestEvents};
use wefti_host::{Host, Stream};
use wefti_instrument::interrupt::is_interrupted;

use crate::motion::{Scene, TICK};

const SLOWEST: usize = 10;
const MAX_FAILURE_OUTPUT: usize = 256 * 1024;
const TOTAL_FAILURE_OUTPUT: usize = 16 * 1024 * 1024;

struct Failure {
    index: usize,
    output: Vec<u8>,
    truncated: bool,
}

#[derive(Clone, Copy)]
struct Completion {
    status: TestEventStatus,
    duration: Duration,
}

#[derive(Default)]
struct State {
    total: Option<usize>,
    tests: BTreeMap<usize, TestEventInfo>,
    active: BTreeMap<usize, String>,
    results: BTreeMap<usize, Completion>,
    failures: Vec<Failure>,
    failure_bytes: usize,
    omitted_output: bool,
    scene: Option<Scene>,
    partial: bool,
}

pub(super) struct Reporter {
    host: Arc<dyn Host>,
    stream: Stream,
    terminal: bool,
    slow: bool,
    verbose: bool,
    start: Duration,
    state: Mutex<State>,
}

impl Host for Reporter {
    wefti_host::forward_host!(host, fs, env, process, services_except_output);

    fn write_out(&self, stream: Stream, bytes: &[u8]) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.clear(&mut state);
        self.host.write_out(stream, bytes);
        if !bytes.is_empty() && self.host.is_terminal(stream) {
            state.partial = !bytes.ends_with(b"\n");
        }
    }
}

impl Reporter {
    pub(super) fn new(host: Arc<dyn Host>, slow: bool, verbose: bool, no_motion: bool) -> Self {
        let stream = if host.is_terminal(Stream::Stderr) {
            Stream::Stderr
        } else {
            Stream::Stdout
        };
        let terminal = host.is_terminal(stream);
        Self {
            terminal,
            state: Mutex::new(State {
                scene: Scene::new(host.as_ref(), no_motion, "Test"),
                ..State::default()
            }),
            start: host.monotonic(),
            host,
            stream,
            slow,
            verbose,
        }
    }

    pub(super) fn complete(&self) -> Option<Vec<TestEventInfo>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.clear(&mut state);
        let total = state.total?;
        let elapsed = self.host.monotonic().saturating_sub(self.start);
        for failure in &state.failures {
            if let Some(test) = state.tests.get(&failure.index) {
                self.output_block(
                    &display_name(&test.name),
                    &failure.output,
                    failure.truncated,
                );
            }
        }
        if state.omitted_output {
            self.write("\nAdditional failure output omitted. The run reached the output limit.\n");
        }

        let mut passed = 0;
        let mut failed = 0;
        for result in state.results.values() {
            match result.status {
                TestEventStatus::Passed => passed += 1,
                TestEventStatus::Skipped => {}
                _ => failed += 1,
            }
        }
        let skipped = total.saturating_sub(passed + failed);
        let done = state.results.len();
        if let Some(scene) = &mut state.scene {
            scene.complete(self.host.as_ref(), done, total, failed > 0);
        }
        self.write(&format!(
            "\n{passed} passed, {failed} failed, {skipped} skipped in {:.2}s\n",
            elapsed.as_secs_f64()
        ));
        if self.slow {
            self.slow_report(&state);
        }
        let tests = std::mem::take(&mut state.tests);
        (tests.len() == total).then(|| tests.into_values().collect())
    }

    fn write(&self, text: &str) {
        self.host.write_out(self.stream, text.as_bytes());
    }

    fn output_block(&self, name: &str, output: &[u8], truncated: bool) {
        self.write(&format!("\n--- Output for {name} ---\n"));
        if self.terminal {
            self.write(&clean_text(output, true));
        } else {
            self.host.write_out(self.stream, output);
        }
        if !output.ends_with(b"\n") {
            self.write("\n");
        }
        if truncated {
            self.write("[Output truncated.]\n");
        }
        self.write("--- End of output ---\n");
    }

    fn clear(&self, state: &mut State) {
        if let Some(scene) = &mut state.scene {
            scene.clear(self.host.as_ref());
        }
    }

    pub(super) fn with_progress<T>(&self, run: impl FnOnce() -> T) -> T {
        if self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .scene
            .is_none()
        {
            return run();
        }
        std::thread::scope(|scope| {
            let (stop, cancel) = std::sync::mpsc::channel::<()>();
            let _timer = std::thread::Builder::new()
                .name("wefti-test-progress".into())
                .spawn_scoped(scope, move || {
                    while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                        cancel.recv_timeout(TICK)
                    {
                        if is_interrupted() {
                            break;
                        }
                        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                        let State {
                            scene,
                            active,
                            total,
                            results,
                            partial,
                            ..
                        } = &mut *state;
                        if !*partial
                            && let Some(scene) = scene
                            && let Some(label) = active.values().next()
                        {
                            scene.tick(
                                self.host.as_ref(),
                                results.len(),
                                total.unwrap_or_default(),
                                active.len(),
                                label,
                            );
                        }
                    }
                    self.clear(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner));
                });
            let result = run();
            drop(stop);
            result
        })
    }

    fn slow_report(&self, state: &State) {
        let mut timings: Vec<_> = state
            .results
            .iter()
            .filter(|(_, result)| {
                !matches!(
                    result.status,
                    TestEventStatus::Skipped | TestEventStatus::NotRun
                )
            })
            .filter_map(|(index, result)| Some((result.duration, &state.tests.get(index)?.name)))
            .collect();
        timings.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        let mut text = String::new();
        if !timings.is_empty() {
            text.push_str("\nSlowest tests\n");
            for (duration, name) in timings.iter().take(SLOWEST) {
                let _ = writeln!(text, "  {:>8}  {}", time(*duration), display_name(name));
            }
        }
        text.push_str("\nDuration histogram\n");
        let counts = histogram(timings.iter().map(|(duration, _)| *duration));
        let max = counts.iter().copied().max().unwrap_or(1).max(1);
        for (label, count) in ["<10ms", "10-100ms", "100ms-1s", ">=1s"]
            .into_iter()
            .zip(counts)
        {
            let bar = count.saturating_mul(20).div_ceil(max);
            let _ = writeln!(text, "  {label:>8}  {count:>4} {}", "#".repeat(bar));
        }
        self.write(&text);
    }
}

impl TestEvents for Reporter {
    fn plan(&self, total: usize) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .total = Some(total);
    }

    fn started(&self, test: &TestEventInfo) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .tests
            .entry(test.index)
            .or_insert_with(|| test.clone());
        if let Some(scene) = &mut state.scene {
            scene.start(self.host.as_ref());
            state.active.insert(test.index, display_name(&test.name));
            state.results.remove(&test.index);
        }
    }

    fn finished(&self, test: &TestEventInfo, result: &TestEventResult) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.clear(&mut state);
        state.active.remove(&test.index);
        let name = display_name(&test.name);
        let tag = match result.status {
            TestEventStatus::Passed => "PASS",
            TestEventStatus::Failed | TestEventStatus::NotRun => "FAIL",
            TestEventStatus::Timeout => "TIMEOUT",
            TestEventStatus::Skipped => "SKIP",
        };
        let mut line = format!("{tag} {} {name}", time(result.duration));
        if matches!(
            result.status,
            TestEventStatus::NotRun | TestEventStatus::Failed | TestEventStatus::Timeout
        ) && let Some(detail) = &result.detail
        {
            let _ = write!(line, " - {}", clean_text(detail, false));
        }
        line.push('\n');
        self.write(&line);
        if matches!(
            result.status,
            TestEventStatus::Failed | TestEventStatus::NotRun | TestEventStatus::Timeout
        ) {
            if !result.output.is_empty() {
                let limit = MAX_FAILURE_OUTPUT.min(TOTAL_FAILURE_OUTPUT - state.failure_bytes);
                let length = result.output.len().min(limit);
                if length == 0 {
                    state.omitted_output = true;
                } else if let Some(output) = result.output.get(..length) {
                    state.failures.push(Failure {
                        index: test.index,
                        output: output.to_vec(),
                        truncated: length < result.output.len(),
                    });
                    state.failure_bytes += length;
                }
            }
        } else if self.verbose && !result.output.is_empty() {
            self.output_block(&name, &result.output, false);
        }
        state.results.insert(
            test.index,
            Completion {
                status: result.status,
                duration: result.duration,
            },
        );
        state.partial = false;
    }
}

fn time(duration: Duration) -> String {
    format!("{:.2}ms", duration.as_secs_f64() * 1_000.0)
}

fn display_name(name: &BString) -> String {
    clean_text(name, false)
}

fn clean_text(bytes: &[u8], multiline: bool) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .map(|c| {
            if c.is_control() && !(multiline && matches!(c, '\n' | '\t')) {
                '?'
            } else {
                c
            }
        })
        .collect()
}

fn histogram(durations: impl IntoIterator<Item = Duration>) -> [usize; 4] {
    let mut counts = [0; 4];
    for duration in durations {
        let bucket = match duration.as_millis() {
            0..=9 => &mut counts[0],
            10..=99 => &mut counts[1],
            100..=999 => &mut counts[2],
            _ => &mut counts[3],
        };
        *bucket += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use wefti_host::PureHost;

    use super::*;

    fn test(index: usize, name: &str) -> TestEventInfo {
        TestEventInfo {
            index,
            total: 2,
            name: name.into(),
            labels: Vec::new(),
            command: Vec::new(),
            working_directory: PathBuf::from("/work"),
        }
    }

    fn result(status: TestEventStatus, ms: u64, bytes: &[u8]) -> TestEventResult {
        TestEventResult {
            status,
            duration: Duration::from_millis(ms),
            exit_code: None,
            output: bytes.to_vec(),
            detail: None,
        }
    }

    #[test]
    fn pipe_prints_completion_lines_and_defers_failure_output() -> Result<(), std::str::Utf8Error> {
        let host = Arc::new(PureHost::default());
        let reporter = Reporter::new(host.clone(), true, false, false);
        let fast = test(1, "fast");
        let slow = test(2, "slow");
        reporter.plan(2);
        reporter.started(&fast);
        reporter.started(&slow);
        reporter.finished(
            &slow,
            &result(TestEventStatus::Timeout, 1000, b"test timed out"),
        );
        reporter.finished(&fast, &result(TestEventStatus::Passed, 9, b"hidden"));
        assert_eq!(
            host.stream_bytes(Stream::Stdout),
            b"TIMEOUT 1000.00ms slow\nPASS 9.00ms fast\n"
        );
        assert_eq!(reporter.complete(), Some(vec![fast, slow]));
        let bytes = host.stream_bytes(Stream::Stdout);
        let output = std::str::from_utf8(&bytes)?;
        assert!(
            output.contains("--- Output for slow ---\ntest timed out\n--- End of output ---"),
            "{output}"
        );
        assert!(output.contains("1 passed, 1 failed, 0 skipped"), "{output}");
        assert!(
            output.contains("Slowest tests\n  1000.00ms  slow\n    9.00ms  fast"),
            "{output}"
        );
        assert!(output.contains("Duration histogram"), "{output}");
        assert!(!output.contains("hidden"), "{output}");
        assert!(!output.contains('\x1b'), "{output}");
        Ok(())
    }

    #[test]
    fn a_failed_test_keeps_the_exception_on_the_result_line() {
        let host = Arc::new(PureHost::default());
        let reporter = Reporter::new(host.clone(), false, false, false);
        let case = test(1, "example");
        let mut failure = result(TestEventStatus::Failed, 4, b"");
        failure.detail = Some("Exception: SegFault".into());
        reporter.finished(&case, &failure);
        assert_eq!(
            host.stream_bytes(Stream::Stdout),
            b"FAIL 4.00ms example - Exception: SegFault\n"
        );
    }

    #[test]
    fn a_short_run_keeps_plain_result_lines_in_a_small_terminal() {
        let host = Arc::new(PureHost::default());
        host.env_set(b"LINES", Some(b"3"));
        let mut reporter = Reporter::new(host.clone(), false, true, false);
        reporter.terminal = true;
        reporter.stream = Stream::Stderr;
        reporter.plan(2);
        let first = test(1, "first");
        let second = test(2, "second");
        reporter.started(&first);
        reporter.started(&second);
        assert!(host.stream_bytes(Stream::Stderr).is_empty());
        reporter.finished(&second, &result(TestEventStatus::Skipped, 0, b""));
        reporter.finished(&first, &result(TestEventStatus::Passed, 11, b"one line\n"));
        assert_eq!(reporter.complete(), Some(vec![first, second]));
        assert_eq!(
            host.stream_bytes(Stream::Stderr),
            b"SKIP 0.00ms second\nPASS 11.00ms first\n\n--- Output for first ---\none line\n--- End of output ---\n\n1 passed, 0 failed, 1 skipped in 0.00s\n"
        );
        assert!(host.stream_bytes(Stream::Stdout).is_empty());
    }

    #[test]
    fn a_terminal_without_width_prints_clean_lines_and_decodes_test_output()
    -> Result<(), std::str::Utf8Error> {
        let host = Arc::new(PureHost::default());
        let mut reporter = Reporter::new(host.clone(), false, true, false);
        reporter.terminal = true;
        let entry = test(1, "malformed");
        reporter.plan(1);
        reporter.started(&entry);
        reporter.finished(
            &entry,
            &result(TestEventStatus::Passed, 1, b"\x1b[2J\xff\rtext\t\n"),
        );
        reporter.complete();
        let bytes = host.stream_bytes(Stream::Stdout);
        let output = std::str::from_utf8(&bytes)?;
        assert!(output.contains("PASS 1.00ms malformed\n"));
        assert!(output.contains("?[2J�?text"));
        assert!(output.contains("text\t\n"));
        assert!(!output.contains(['\x1b', '\r']));
        Ok(())
    }

    #[test]
    fn a_test_that_cannot_start_reports_the_execution_diagnostic() {
        let host = Arc::new(PureHost::default());
        let reporter = Reporter::new(host.clone(), false, false, false);
        let entry = test(1, "missing");
        reporter.plan(1);
        reporter.started(&entry);
        reporter.finished(
            &entry,
            &TestEventResult {
                detail: Some("Executable not found.".into()),
                ..result(TestEventStatus::NotRun, 0, b"")
            },
        );
        assert_eq!(
            host.stream_bytes(Stream::Stdout),
            b"FAIL 0.00ms missing - Executable not found.\n"
        );
    }

    #[test]
    fn noisy_failures_respect_both_output_limits() {
        let host = Arc::new(PureHost::default());
        let reporter = Reporter::new(host.clone(), false, false, false);
        let entry = test(1, "noisy");
        reporter.plan(1);
        reporter.started(&entry);
        let noisy = result(
            TestEventStatus::Failed,
            0,
            &vec![b'x'; MAX_FAILURE_OUTPUT + 1],
        );
        for _ in 0..=TOTAL_FAILURE_OUTPUT / MAX_FAILURE_OUTPUT {
            reporter.finished(&entry, &noisy);
        }
        {
            let state = reporter
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            assert_eq!(state.failure_bytes, TOTAL_FAILURE_OUTPUT);
            assert_eq!(
                state.failures.len(),
                TOTAL_FAILURE_OUTPUT / MAX_FAILURE_OUTPUT
            );
            assert!(
                state
                    .failures
                    .iter()
                    .all(|failure| failure.truncated && failure.output.len() == MAX_FAILURE_OUTPUT)
            );
            assert!(state.omitted_output);
        }
        reporter.complete();
        let bytes = host.stream_bytes(Stream::Stdout);
        let output = String::from_utf8_lossy(&bytes);
        assert!(output.contains("[Output truncated.]"));
        assert!(output.contains("Additional failure output omitted."));
    }

    #[test]
    fn histogram_uses_nonoverlapping_boundaries() {
        assert_eq!(
            histogram([0, 9, 10, 99, 100, 999, 1000, 1001, 2000].map(Duration::from_millis)),
            [2, 2, 2, 3]
        );
    }
}
