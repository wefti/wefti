use std::collections::BTreeMap;
use std::time::Duration;

use wefti_base::{BString, truth};
use wefti_host::path::{from_native, to_native};
use wefti_host::{CommandSpec, FileKind, Follow, Host, Input, Output, ProcessResult, RunRequest};

use crate::CtestOptions;
use crate::discovery::Test;
use crate::selection::{OutputChecks, PlannedTest, first_match};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10_000_000);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Passed,
    Failed,
    Timeout,
    Disabled,
    Skipped,
    NotRun,
}

impl Status {
    pub(crate) fn failed(self) -> bool {
        matches!(self, Self::Failed | Self::Timeout | Self::NotRun)
    }

    pub(crate) fn fixture_ready(self) -> bool {
        matches!(self, Self::Passed | Self::Skipped | Self::Disabled)
    }
}

pub(crate) struct ResultLine {
    pub(crate) status: Status,
    pub(crate) elapsed: Duration,
    pub(crate) output: Vec<u8>,
    pub(crate) detail: Option<String>,
    pub(crate) exit_code: Option<i32>,
    pub(crate) timeout_signal: Option<wefti_host::TimeoutSignal>,
    pub(crate) skip_reason: Option<SkipReason>,
    pub(crate) regex_reason: Option<Box<str>>,
    pub(crate) snippet: Option<Box<std::path::PathBuf>>,
    /// The reason that the result line shows after `***Failed`.
    pub(crate) failure_reason: Option<FailureReason>,
    /// The signal that ended the test process.
    pub(crate) signal: Option<i32>,
}

impl ResultLine {
    pub(crate) fn new(status: Status) -> Self {
        Self {
            status,
            elapsed: Duration::ZERO,
            output: Vec::new(),
            detail: None,
            exit_code: None,
            timeout_signal: None,
            skip_reason: None,
            regex_reason: None,
            snippet: None,
            failure_reason: None,
            signal: None,
        }
    }

    pub(crate) fn not_run(detail: impl Into<String>) -> Self {
        Self {
            detail: Some(detail.into()),
            ..Self::new(Status::NotRun)
        }
    }
}

/// A reason that a test fails although its process exited normally.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FailureReason {
    /// The test wrote a `GENERATED_RESOURCE_SPEC_FILE` that does not parse.
    InvalidResourceSpec,
}

impl FailureReason {
    /// Returns the text that the result line shows after `***Failed`.
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::InvalidResourceSpec => "Invalid resource spec file",
        }
    }
}

/// How CTest reports a signal that ended a test.
///
/// CTest gives four signals a category. For each other signal, it shows a
/// description in front of an empty category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Exception {
    /// The text in front of `***Exception: ` on the result line.
    pub(crate) description: &'static str,
    /// The text after `***Exception: ` on the result line.
    pub(crate) category: &'static str,
    /// The status in the failed-test list, in JUnit, and in `Test.xml`.
    pub(crate) status: &'static str,
}

impl Exception {
    /// Returns how CTest reports `signal`.
    pub(crate) fn from_signal(signal: i32) -> Self {
        let category = |category, status| Self {
            description: "",
            category,
            status,
        };
        match signal {
            2 => category("Interrupt", "INTERRUPT"),
            4 => category("Illegal", "ILLEGAL"),
            8 => category("Numerical", "NUMERICAL"),
            11 => category("SegFault", "SEGFAULT"),
            _ => {
                let description = signal_description(signal);
                Self {
                    description,
                    category: "",
                    status: description,
                }
            }
        }
    }

    /// Returns the status column of the result line.
    pub(crate) fn result_text(self) -> String {
        format!("{}***Exception: {}", self.description, self.category)
    }

    /// Returns a short explanation for clients of the test events.
    pub(crate) fn summary(self) -> String {
        let name = if self.category.is_empty() {
            self.description
        } else {
            self.category
        };
        format!("Exception: {name}")
    }
}

/// Returns the CTest description of a signal that has no category.
fn signal_description(signal: i32) -> &'static str {
    // BSD and Linux use different numbers for some POSIX signals.
    let bsd = cfg!(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ));
    let platform = if bsd {
        match signal {
            7 => Some("SIGEMT"),
            10 => Some("Bus error"),
            12 => Some("SIGSYS"),
            16 => Some("SIGURG"),
            17 => Some("SIGSTOP"),
            18 => Some("SIGTSTP"),
            19 => Some("SIGCONT"),
            23 => Some("SIGIO"),
            29 => Some("SIGINFO"),
            30 => Some("SIGUSR1"),
            31 => Some("SIGUSR2"),
            _ => None,
        }
    } else {
        match signal {
            7 => Some("Bus error"),
            10 => Some("SIGUSR1"),
            12 => Some("SIGUSR2"),
            16 => Some("SIGSTKFLT"),
            17 => Some("SIGCHLD"),
            18 => Some("SIGCONT"),
            19 => Some("SIGSTOP"),
            20 => Some("SIGTSTP"),
            21 => Some("SIGTTIN"),
            22 => Some("SIGTTOU"),
            23 => Some("SIGURG"),
            29 => Some("SIGIO"),
            30 => Some("SIGPWR"),
            31 => Some("SIGSYS"),
            _ => None,
        }
    };
    platform.unwrap_or(match signal {
        1 => "SIGHUP",
        3 => "SIGQUIT",
        5 => "SIGTRAP",
        6 => "Subprocess aborted",
        9 => "Subprocess killed",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "Subprocess terminated",
        20 => "SIGCHLD",
        21 => "SIGTTIN",
        22 => "SIGTTOU",
        24 => "SIGXCPU",
        25 => "SIGXFSZ",
        26 => "SIGVTALRM",
        27 => "SIGPROF",
        28 => "SIGWINCH",
        _ => "Unknown signal",
    })
}

#[derive(Clone, Copy)]
pub(crate) enum SkipReason {
    ReturnCode(i32),
    RegularExpression,
    /// The test can never get its resources. With the `FAIL` action, the
    /// status is not-run; with the `SKIP` action, the status is skipped.
    Resources,
}

pub(crate) type Environment = BTreeMap<BString, BString>;

pub(crate) fn request(
    host: &dyn Host,
    test: &PlannedTest,
    options: &CtestOptions,
    default_error_mode: bool,
) -> Result<RunRequest, String> {
    let mut command = test.command.clone();
    resolve_program(host, test, &mut command, options);
    // CTest runs and reports a program name without a directory part by its full path.
    if let Some(found) = find_in_path(host, &test.directory, &command.program) {
        command.program = wefti_host::path::from_native_cmake(&found);
    }
    let cwd = test.working_directory();
    let timeout = parse_timeout(test.property(b"TIMEOUT")).or(options.timeout);
    Ok(RunRequest {
        pipeline: vec![command],
        cwd,
        env: environment(host, test)?.into_iter().collect(),
        stdin: Input::Inherit,
        stdout: Output::Capture,
        stderr: Output::SharedWithStdout,
        timeout: Some(
            timeout
                .filter(|timeout| !timeout.is_zero())
                .unwrap_or(DEFAULT_TIMEOUT),
        ),
        tee: false,
        default_error_mode,
    })
}

pub(crate) fn resolve_program(
    host: &dyn Host,
    test: &Test,
    command: &mut CommandSpec,
    options: &CtestOptions,
) {
    resolve_program_at(
        host,
        &mut command.program,
        &test.working_directory(),
        options.config.as_ref(),
    );
}

/// Return the file that a relative `program` names in a directory of `PATH`.
///
/// A relative `PATH` directory is relative to `base`. The result is `None` for an
/// absolute `program`, for an unset or empty `PATH`, and for a program that no
/// `PATH` directory holds. On a host other than Windows, the file must have an
/// execute bit, as in CTest 4.5.1.
pub(crate) fn find_in_path(
    host: &dyn Host,
    base: &std::path::Path,
    program: &[u8],
) -> Option<std::path::PathBuf> {
    if program.is_empty() || program == b"NOT_AVAILABLE" {
        return None;
    }
    let program = to_native(program);
    if program.is_absolute() {
        return None;
    }
    let windows = host.system().sysname.starts_with(b"Windows");
    let raw = host.env_get(b"PATH").filter(|value| !value.is_empty())?;
    let is_file = |file: &std::path::Path| {
        host.metadata(file, Follow::Yes).is_ok_and(|metadata| {
            metadata.kind == FileKind::File && (windows || metadata.mode & 0o111 != 0)
        })
    };
    let separator = if windows { b';' } else { b':' };
    for entry in raw.as_slice().split(|byte| *byte == separator) {
        let entry = if windows {
            entry
                .strip_prefix(b"\"")
                .and_then(|rest| rest.strip_suffix(b"\""))
                .unwrap_or(entry)
        } else {
            entry
        };
        if windows && entry.is_empty() {
            continue;
        }
        let dir = to_native(entry);
        let file = base.join(dir).join(&program);
        if is_file(&file) {
            return Some(file);
        }
        if windows && file.extension().is_none() {
            let mut executable = file.into_os_string();
            executable.push(".exe");
            let executable = std::path::PathBuf::from(executable);
            if is_file(&executable) {
                return Some(executable);
            }
        }
    }
    None
}

pub(crate) fn resolve_program_at(
    host: &dyn Host,
    command: &mut BString,
    directory: &std::path::Path,
    config: Option<&BString>,
) {
    if command.is_empty() || command.as_slice() == b"NOT_AVAILABLE" {
        return;
    }
    let program = to_native(command);
    let local = directory.join(&program);
    let windows = host.system().sysname.starts_with(b"Windows");
    if let Some(path) = find_local_program(host, &program, directory, config, windows) {
        *command = from_native(&path);
    } else if program.components().count() > 1 {
        *command = from_native(&local);
    }
}

fn find_local_program(
    host: &dyn Host,
    original: &std::path::Path,
    directory: &std::path::Path,
    config: Option<&BString>,
    windows: bool,
) -> Option<std::path::PathBuf> {
    let spelling = wefti_host::path::from_native_cmake(original);
    let mut candidates = Vec::new();
    let config = config.filter(|value| !value.is_empty());
    for spelling in [Some(spelling.as_slice()), spelling.strip_prefix(b"/")]
        .into_iter()
        .flatten()
    {
        let path = to_native(spelling);
        candidates.push(directory.join(&path));
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            continue;
        };
        if let Some(config) = config {
            candidates.push(directory.join(parent).join(to_native(config)).join(name));
            candidates
                .push(directory.join(to_native(&[config.as_slice(), b"/", spelling].concat())));
        } else {
            for config in [
                "Release",
                "Debug",
                "MinSizeRel",
                "RelWithDebInfo",
                "Deployment",
                "Development",
            ] {
                candidates.push(directory.join(parent).join(config).join(name));
            }
        }
    }
    let is_file = |path: &std::path::Path| {
        host.metadata(path, Follow::Yes)
            .is_ok_and(|metadata| metadata.kind == FileKind::File)
    };
    for path in &candidates {
        if is_file(path) {
            return Some(path.to_path_buf());
        }
        if windows {
            let mut executable = path.to_path_buf();
            executable.as_mut_os_string().push(".exe");
            if is_file(&executable) {
                return Some(executable);
            }
        }
    }
    None
}

/// The start of the not-run detail for a missing `REQUIRED_FILES` entry.
pub(crate) const MISSING_REQUIRED_FILE: &str = "Unable to find required file: ";

/// Returns the first `REQUIRED_FILES` entry that does not exist.
///
/// CTest resolves a relative entry against the working directory of the test.
/// A directory satisfies the requirement.
pub(crate) fn missing_required_file(host: &dyn Host, test: &Test) -> Option<BString> {
    let directory = test.working_directory();
    test.list(b"REQUIRED_FILES").into_iter().find(|file| {
        host.metadata(&directory.join(to_native(file)), Follow::Yes)
            .is_err()
    })
}

pub(crate) fn parse_timeout(value: &[u8]) -> Option<Duration> {
    let seconds: f64 = std::str::from_utf8(value).ok()?.trim().parse().ok()?;
    Duration::try_from_secs_f64(seconds).ok()
}

fn split(value: &[u8], separator: u8) -> Option<(&[u8], &[u8])> {
    let index = value.iter().position(|&byte| byte == separator)?;
    Some((value.get(..index)?, value.get(index + 1..)?))
}

pub(crate) fn environment(host: &dyn Host, test: &Test) -> Result<Environment, String> {
    environment_for_system(host, test, host.system().sysname == "Windows")
}

fn environment_for_system(
    host: &dyn Host,
    test: &Test,
    windows: bool,
) -> Result<Environment, String> {
    let key = |key: &[u8]| -> BString {
        if windows {
            key.to_ascii_uppercase().into()
        } else {
            key.into()
        }
    };
    let path_separator = if windows { b";" } else { b":" };
    let mut env: Environment = host
        .env_all()
        .into_iter()
        .map(|(name, value)| (key(&name), value))
        .collect();
    for assignment in test.list(b"ENVIRONMENT") {
        if let Some((name, value)) = split(&assignment, b'=') {
            env.insert(key(name), value.into());
        } else {
            env.remove(&key(&assignment));
        }
    }
    let modifications = test.list(b"ENVIRONMENT_MODIFICATION");
    if modifications.is_empty() {
        return Ok(env);
    }
    let initial = env.clone();
    for entry in modifications {
        let fields = split(&entry, b'=').and_then(|(key, action)| {
            let (op, value) = split(action, b':')?;
            (!key.is_empty()).then_some((key, op, value))
        });
        let Some((name, op, value)) = fields else {
            return Err(format!("Invalid environment modification: {entry}"));
        };
        modify_env(&mut env, &initial, &key(name), op, value, path_separator)?;
    }
    Ok(env)
}

fn modify_env(
    env: &mut Environment,
    initial: &Environment,
    key: &[u8],
    op: &[u8],
    value: &[u8],
    path_separator: &[u8],
) -> Result<(), String> {
    let old = env
        .get(key)
        .map_or(b"".as_slice(), |value| value.as_slice());
    let value = match op {
        b"reset" => initial.get(key).cloned(),
        b"set" => Some(value.into()),
        b"unset" => None,
        b"string_append" => Some(join(old, b"", value)),
        b"string_prepend" => Some(join(value, b"", old)),
        b"path_list_append" => Some(join(old, path_separator, value)),
        b"path_list_prepend" => Some(join(value, path_separator, old)),
        b"cmake_list_append" => Some(join(old, b";", value)),
        b"cmake_list_prepend" => Some(join(value, b";", old)),
        _ => {
            return Err(format!(
                "Unknown environment modification operation: {}",
                BString::from(op)
            ));
        }
    };
    if let Some(value) = value {
        env.insert(key.into(), value);
    } else {
        env.remove(key);
    }
    Ok(())
}

fn join(left: &[u8], separator: &[u8], right: &[u8]) -> BString {
    if left.is_empty() || right.is_empty() {
        return [left, right].concat().into();
    }
    [left, separator, right].concat().into()
}

pub(crate) fn execute(
    host: &dyn Host,
    test: &PlannedTest,
    request: &RunRequest,
    instrument: Option<&crate::instrumentation::Recorder<'_>>,
    hard_limit: Option<Duration>,
) -> ResultLine {
    if test.command.program == "NOT_AVAILABLE" {
        return ResultLine::not_run("The test is unavailable in this configuration.");
    }
    let sample = instrument.map(crate::instrumentation::Recorder::start_test);
    let started = host.monotonic();
    let mut matched_at = None;
    let mut matcher = test.timeout.matcher();
    let graceful = test.timeout.graceful();
    let run = if graceful.is_some() || matcher.is_some() {
        host.run_controlled(request, graceful, hard_limit, &mut |stream, bytes| {
            if matched_at.is_some() {
                return None;
            }
            let delay = matcher.as_mut()?.update(stream, bytes)?;
            matched_at = Some(host.monotonic());
            Some(delay)
        })
        .map(|outcome| (outcome.output, None, outcome.timeout_signal))
    } else if let Some(instrument) = instrument {
        instrument
            .run_test(request)
            .map(|(output, metrics)| (output, metrics, None))
    } else {
        host.run(request, &mut |_, _| {})
            .map(|output| (output, None, None))
    };
    let elapsed = host.monotonic().saturating_sub(started);
    let mut result = match run {
        Ok((run, metrics, timeout_signal)) => {
            let snippet = instrument.zip(sample).and_then(|(instrument, sample)| {
                instrument.test(test, request, (&run, metrics), sample, elapsed)
            });
            let mut raw = run.stdout;
            raw.extend(run.stderr);
            let output = test_output_lines(&raw);
            let mut result = match run.results.first() {
                Some(ProcessResult::Exited(code)) => ResultLine {
                    exit_code: Some(*code),
                    ..exited(test, *code, &output)
                },
                Some(ProcessResult::TimedOut) => ResultLine::new(Status::Timeout),
                Some(ProcessResult::Signaled(signal)) => ResultLine {
                    signal: Some(*signal),
                    ..ResultLine::new(Status::Failed)
                },
                Some(ProcessResult::SpawnFailed(error)) => ResultLine::not_run(error.to_string()),
                None => ResultLine::not_run("The host returned no process status."),
            };
            result.output = output;
            result.timeout_signal = timeout_signal;
            result.snippet = snippet.map(Box::new);
            result
        }
        Err(error) => ResultLine::not_run(error.to_string()),
    };
    result.elapsed =
        elapsed.saturating_sub(matched_at.map_or(Duration::ZERO, |at| at.saturating_sub(started)));
    result
}

/// Reads test output the way CTest does: as lines that end at a newline or a NUL byte.
/// A CR before the line end is dropped, and each line, the last one included, gets a newline.
fn test_output_lines(raw: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(raw.len() + 1);
    let mut lines = raw.split(|&byte| byte == b'\n' || byte == 0).peekable();
    while let Some(line) = lines.next() {
        if lines.peek().is_some() {
            output.extend_from_slice(line.strip_suffix(b"\r").unwrap_or(line));
        } else if line.is_empty() {
            break;
        } else {
            output.extend_from_slice(line);
        }
        output.push(b'\n');
    }
    output
}

fn exited(test: &PlannedTest, code: i32, output: &[u8]) -> ResultLine {
    let skip_code = std::str::from_utf8(test.property(b"SKIP_RETURN_CODE"))
        .ok()
        .and_then(|value| value.trim().parse::<i32>().ok())
        .filter(|code| (0..=255).contains(code));
    if skip_code == Some(code) {
        return ResultLine {
            skip_reason: Some(SkipReason::ReturnCode(code)),
            ..ResultLine::new(Status::Skipped)
        };
    }
    let OutputChecks { pass, fail, skip } = &test.checks;
    let reason = |message: &str, property: &[u8], matched: Option<usize>| {
        let values = test.list(property);
        let patterns = if let Some(index) = matched {
            values
                .get(index)
                .map_or_else(String::new, ToString::to_string)
        } else {
            values
                .iter()
                .map(|value| format!("{value}\n"))
                .collect::<String>()
        };
        format!("{message} Regex=[{patterns}]").into_boxed_str()
    };
    let result = (|| {
        if let Some(index) = first_match(skip, output)? {
            return Ok(ResultLine {
                skip_reason: Some(SkipReason::RegularExpression),
                regex_reason: Some(reason(
                    "Skip regular expression found in output.",
                    b"SKIP_REGULAR_EXPRESSION",
                    Some(index),
                )),
                ..ResultLine::new(Status::Skipped)
            });
        }
        let required = first_match(pass, output)?;
        let rejected = first_match(fail, output)?;
        let passed = if pass.is_empty() {
            code == 0
        } else {
            required.is_some()
        };
        let status = if (passed && rejected.is_none()) != truth::is_on(test.property(b"WILL_FAIL"))
        {
            Status::Passed
        } else {
            Status::Failed
        };
        let regex_reason = if rejected.is_some() {
            Some(reason(
                "Error regular expression found in output.",
                b"FAIL_REGULAR_EXPRESSION",
                rejected,
            ))
        } else if !pass.is_empty() {
            let message = if required.is_some() {
                "Required regular expression found."
            } else {
                "Required regular expression not found."
            };
            Some(reason(message, b"PASS_REGULAR_EXPRESSION", required))
        } else {
            None
        };
        Ok::<_, crate::CtestError>(ResultLine {
            regex_reason,
            ..ResultLine::new(status)
        })
    })();
    result.unwrap_or_else(|error| ResultLine {
        detail: Some(error.to_string()),
        ..ResultLine::new(Status::Failed)
    })
}

#[cfg(test)]
mod tests {
    use super::{environment_for_system, find_local_program};
    use crate::discovery::Test;
    use wefti_host::{CommandSpec, Host};

    #[test]
    fn environment_uses_host_case_and_path_list_rules() -> Result<(), String> {
        let host = PureHost::default();
        host.env_set(b"PATH", Some(b"original"));
        let mut test = Test {
            name: "env".into(),
            command: CommandSpec {
                program: "tool".into(),
                args: Vec::new(),
            },
            directory: host.initial_cwd(),
            properties: [
                ("ENVIRONMENT".into(), "Path=declared".into()),
                (
                    "ENVIRONMENT_MODIFICATION".into(),
                    "path=unset:;Path=set:local;PATH=reset:;path=path_list_prepend:prefix".into(),
                ),
            ]
            .into_iter()
            .collect(),
            timeout: Default::default(),
        };
        let env = environment_for_system(&host, &test, true)?;
        assert_eq!(env.len(), 1);
        assert_eq!(
            env.get(b"PATH".as_slice()).map(|value| value.as_slice()),
            Some(&b"prefix;declared"[..])
        );
        test.properties.insert(
            "ENVIRONMENT_MODIFICATION".into(),
            "PATH=path_list_prepend:prefix;path=set:local".into(),
        );
        let env = environment_for_system(&host, &test, false)?;
        assert_eq!(
            env.get(b"PATH".as_slice()).map(|value| value.as_slice()),
            Some(&b"prefix:original"[..])
        );
        assert_eq!(
            env.get(b"Path".as_slice()).map(|value| value.as_slice()),
            Some(&b"declared"[..])
        );
        assert_eq!(
            env.get(b"path".as_slice()).map(|value| value.as_slice()),
            Some(&b"local"[..])
        );
        Ok(())
    }

    use std::path::Path;
    use wefti_host::{HostResult, PureHost};

    #[test]
    fn windows_test_program_suffix_and_config_order() -> HostResult<()> {
        let host = PureHost::default();
        let program = Path::new("/work/sub/parse.number");
        let local = Path::new("/work/sub/parse.number.exe");
        let configured = Path::new("/work/sub/Release/parse.number.exe");
        let release = "Release".into();
        host.seed_file(configured, b"")?;
        assert_eq!(
            find_local_program(
                &host,
                program,
                std::path::Path::new("/work"),
                Some(&release),
                false
            ),
            None
        );
        assert_eq!(
            find_local_program(
                &host,
                program,
                std::path::Path::new("/work"),
                Some(&release),
                true
            )
            .as_deref(),
            Some(configured)
        );

        host.seed_file(local, b"")?;
        assert_eq!(
            find_local_program(
                &host,
                program,
                std::path::Path::new("/work"),
                Some(&release),
                true
            )
            .as_deref(),
            Some(local)
        );

        host.seed_file(program, b"")?;
        assert_eq!(
            find_local_program(
                &host,
                program,
                std::path::Path::new("/work"),
                Some(&release),
                true
            )
            .as_deref(),
            Some(program)
        );
        Ok(())
    }
}
