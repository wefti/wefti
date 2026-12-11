// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

/// GNU ld can read a linker script in place of a library. A one-level
/// search stamp cannot verify a script that searches a subdirectory.
pub(super) fn flat_search_input(host: &dyn Host, file: &Path) -> bool {
    let Ok(prefix) = host.read(
        file,
        ReadRange::Slice {
            offset: 0,
            len: Some(8),
        },
    ) else {
        return false;
    };
    if prefix.starts_with(b"\x7fELF") || prefix.starts_with(b"!<arch>\n") {
        return true;
    }
    let Ok(text) = host.read(file, ReadRange::All { limit: 64 * 1024 }) else {
        return false;
    };
    simple_linker_script(&text)
}

fn simple_linker_script(mut input: &[u8]) -> bool {
    let mut group = false;
    while !input.is_empty() {
        if let Some(comment) = input.strip_prefix(b"/*") {
            let Some(end) = comment.windows(2).position(|pair| pair == b"*/") else {
                return false;
            };
            input = comment.get(end + 2..).unwrap_or_default();
            continue;
        }
        let end = input
            .iter()
            .position(|b| b.is_ascii_whitespace() || b"(),;".contains(b))
            .unwrap_or(input.len());
        let (word, rest) = input.split_at(end);
        input = rest.get(1..).unwrap_or_default();
        match word {
            b"INPUT" | b"GROUP" => group = true,
            b"" | b"OUTPUT_FORMAT" | b"AS_NEEDED" => {}
            name if [b"elf".as_slice(), b"lib", b"-l"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
                && flags::library_name(name) => {}
            path if path.starts_with(b"/")
                && path
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || b"/_+.-".contains(b)) => {}
            _ => return false,
        }
    }
    group
}

#[cfg(test)]
#[test]
fn a_gnu_library_script_must_not_add_a_search_path() {
    assert!(simple_linker_script(b"GROUP ( libgcc_s.so.1 -lgcc )"));
    assert!(simple_linker_script(b"/* GNU ld script */\nOUTPUT_FORMAT(elf64-x86-64)\nGROUP ( /lib/libc.so.6 AS_NEEDED ( /lib64/ld.so ) )"));
    for input in [
        "INPUT(sub/library.a)",
        "GROUP(lib/sub/other.so -lgcc)",
        "GROUP(-l:sub/library.a)",
        "SEARCH_DIR(/other) GROUP(/lib/libx.a)",
        "INCLUDE /tmp/script",
        "GROUP(/lib/libx.a) /*",
    ] {
        assert!(!simple_linker_script(input.as_bytes()), "{input}");
    }
}

pub(super) fn link_dependencies(bytes: &[u8], cwd: &Path) -> Option<DependencyClosure> {
    let bytes = bytes.strip_suffix(&[0])?;
    let mut files = BTreeSet::new();
    let mut searches = Vec::new();
    // The version record begins with a zero opcode, which is also the record separator.
    let version = bytes.strip_prefix(&[0])?;
    let mut records = version.split(|&byte| byte == 0);
    records.next()?;
    for record in records {
        match record.split_first()? {
            (0x10, name) => {
                files.insert(cwd.join(path::to_native(name)));
            }
            (0x11, name) => {
                let path = cwd.join(path::to_native(name));
                let parent = path.parent()?.to_owned();
                let name = PathBuf::from(path.file_name()?);
                searches.push(SearchObservation {
                    root: parent,
                    relative: name,
                    found: false,
                });
            }
            (0x40, _) => {}
            _ => return None,
        }
    }
    (!files.is_empty()).then_some(DependencyClosure { files, searches })
}

impl CompilerEvidence {
    pub(super) fn failed_apple_link(
        &self,
        request: &RunRequest,
        flags: &Flags,
        output: &RunOutput,
    ) -> Option<DependencyClosure> {
        let missing_library = [&output.stdout, &output.stderr]
            .into_iter()
            .flat_map(|stream| stream.split(|&byte| byte == b'\n'))
            .find_map(|line| {
                line.strip_prefix(b"ld: library '")?
                    .strip_suffix(b"' not found")
            });
        let Some(name) = missing_library else {
            if unknown_apple_linker_option(output)
                && !flags.inputs.is_empty()
                && has_no_library_search_operands(request, &request.cwd)
            {
                // Apple ld rejected an unknown CLI flag during option parsing with no
                // library search operands in the command; the toolchain binaries and
                // private input objects already bound by preflight + inputs completely
                // determine this failure.
                return Some(DependencyClosure {
                    files: flags.inputs.iter().cloned().collect(),
                    searches: Vec::new(),
                });
            }
            EvidenceStats::count(&self.stats.failed_link_no_evidence);
            return None;
        };
        let library = [b"-l".as_slice(), name].concat();
        let command = request.pipeline.first()?;
        if !command.args.iter().any(|arg| arg.as_slice() == library) {
            return None;
        }
        let mut args = Vec::new();
        let mut original = command.args.iter();
        while let Some(arg) = original.next() {
            if arg == "-o" {
                original.next()?;
            } else if arg.as_slice() != library {
                args.push(arg.clone());
            }
        }
        args.push("-Wl,-undefined,dynamic_lookup".into());
        EvidenceStats::count(&self.stats.failed_link_relink);
        self.evidence_link(request, flags, args)
    }

    /// Return the closure of a GNU link that failed only because GNU ld
    /// found no file for one or more `-l<name>` libraries.
    ///
    /// GNU ld writes no `--dependency-file` after this failure. Two private
    /// links in a new private subdirectory supply the evidence:
    ///
    /// 1. The same link with `-Wl,--verbose`. GNU ld prints each file that it
    ///    tries to open. Each failed attempt becomes a negative search, also
    ///    in the default directories of the linker script, which
    ///    `-print-search-dirs` does not list. This link must report the same
    ///    missing libraries.
    /// 2. The link without the missing libraries, with unresolved symbols
    ///    ignored. Its `--dependency-file` gives the files that GNU ld read.
    ///
    /// Any other diagnostic, for example an undefined reference or a
    /// warning, gives `None`.
    pub(super) fn failed_gnu_link(
        &self,
        request: &RunRequest,
        flags: &Flags,
        output: &RunOutput,
    ) -> Option<DependencyClosure> {
        let missing = (output.results.as_slice() == [ProcessResult::Exited(1)])
            .then(|| gnu_missing_libraries(output))
            .flatten();
        let Some(missing) = missing else {
            EvidenceStats::count(&self.stats.failed_link_no_evidence);
            return None;
        };
        let command = request.pipeline.first()?;
        let missing_library = |arg: &BString| {
            arg.as_slice()
                .strip_prefix(b"-l")
                .is_some_and(|name| missing.contains(name))
        };
        // Each missing library must come from a plain `-l<name>` argument
        // that the relink can leave out.
        for name in &missing {
            let library = [b"-l".as_slice(), name.as_slice()].concat();
            if !command.args.iter().any(|arg| arg.as_slice() == library) {
                return None;
            }
        }
        let mut search = Vec::new();
        let mut relink = Vec::new();
        let mut original = command.args.iter();
        while let Some(arg) = original.next() {
            if arg == "-o" {
                original.next()?;
                continue;
            }
            if !missing_library(arg) {
                relink.push(arg.clone());
            }
            search.push(arg.clone());
        }
        relink.push("-Wl,--unresolved-symbols=ignore-all".into());
        EvidenceStats::count(&self.stats.failed_link_relink);
        let searches = self.timed(|| self.gnu_library_search(request, search, &missing))?;
        let mut closure = self.evidence_link(request, flags, relink)?;
        closure.searches.extend(searches);
        Some(closure)
    }

    /// Run the link of `args` with `-Wl,--verbose` and return each failed
    /// open attempt as a negative search.
    fn gnu_library_search(
        &self,
        request: &RunRequest,
        mut args: Vec<BString>,
        missing: &BTreeSet<Vec<u8>>,
    ) -> Option<Vec<SearchObservation>> {
        let (dir_name, cleanup) = create_evidence_subdir(self.host.as_ref(), &request.cwd)?;
        args.extend([
            "-o".into(),
            format!("{dir_name}/{LINK_EVIDENCE_OUTPUT}").into(),
            "-Wl,--verbose".into(),
        ]);
        let mut searches = Vec::new();
        for prefix in &self.toolchain.prefixes {
            let arguments = prefix.iter().chain(&args).cloned().collect::<Vec<_>>();
            // The C locale keeps the messages of GNU ld in English.
            let (code, output) = query_in_exited(
                self.host.as_ref(),
                &self.toolchain.driver,
                &arguments,
                &request.cwd,
                locale_neutral_environment(&request.env),
            )?;
            let (failed, reported) = gnu_verbose_search(&output);
            if code == 0 || reported != *missing {
                return None;
            }
            // Without a failed attempt for each library, the output format
            // is not the expected one.
            for name in missing {
                let candidates = [".so", ".a"]
                    .map(|suffix| [b"lib".as_slice(), name.as_slice(), suffix.as_bytes()].concat());
                if !failed.iter().any(|attempt| {
                    attempt
                        .rsplit(|&byte| byte == b'/')
                        .next()
                        .is_some_and(|base| {
                            candidates
                                .iter()
                                .any(|candidate| candidate.as_slice() == base)
                        })
                }) {
                    return None;
                }
            }
            for attempt in failed {
                searches.push(self.failed_attempt(&request.cwd, attempt)?);
            }
        }
        drop(cleanup);
        Some(searches)
    }

    /// Return the negative search of a file that GNU ld could not open.
    ///
    /// The journal accepts no `..` in a search directory. GCC gives such
    /// directories to GNU ld, for example
    /// `/usr/lib/gcc/x86_64-linux-gnu/13/../../../x86_64-linux-gnu`. The
    /// system resolves `..` after the links before it, so use the canonical
    /// directory. A directory with `..` that does not exist gives `None`.
    fn failed_attempt(&self, cwd: &Path, attempt: &[u8]) -> Option<SearchObservation> {
        let file = cwd.join(path::to_native(attempt));
        let relative = PathBuf::from(file.file_name()?);
        let mut root = file.parent()?.to_owned();
        if root
            .components()
            .any(|component| component == Component::ParentDir)
        {
            root = self.canonicalize_counted(&root).ok()?;
        }
        Some(SearchObservation {
            root,
            relative,
            found: false,
        })
    }
}

/// The last line of a failed GCC link.
const COLLECT2_FAILURE: &[u8] = b"collect2: error: ld returned 1 exit status";

/// Return the library of a GNU ld `cannot find -l<name>` line.
///
/// The line starts with the linker program, for example
/// `/usr/bin/ld: cannot find -lz`. Newer GNU ld versions add
/// `: No such file or directory`. The program must be `ld`, `ld.bfd`, or a
/// target-prefixed name such as `x86_64-linux-gnu-ld`. Thus gold and lld
/// messages give `None`.
fn gnu_missing_library(line: &[u8]) -> Option<&[u8]> {
    const MARK: &[u8] = b": cannot find -l";
    let at = line.windows(MARK.len()).position(|window| window == MARK)?;
    let linker = line.get(..at)?;
    let program = linker.rsplit(|&byte| byte == b'/').next()?;
    let program = program.strip_suffix(b".bfd").unwrap_or(program);
    if linker.iter().any(u8::is_ascii_whitespace)
        || !(program == b"ld" || program.ends_with(b"-ld"))
    {
        return None;
    }
    let name = line.get(at + MARK.len()..)?;
    let name = name
        .strip_suffix(b": No such file or directory")
        .unwrap_or(name);
    flags::library_name(name).then_some(name)
}

/// Return the missing libraries of a failed GNU link.
///
/// Each non-empty line must be a [`gnu_missing_library`] line or the
/// `collect2` summary. Any other line gives `None`.
fn gnu_missing_libraries(output: &RunOutput) -> Option<BTreeSet<Vec<u8>>> {
    let mut names = BTreeSet::new();
    for stream in [&output.stdout, &output.stderr] {
        for line in stream.split(|&byte| byte == b'\n') {
            let line = line.trim_ascii();
            if line.is_empty() || line == COLLECT2_FAILURE {
                continue;
            }
            names.insert(gnu_missing_library(line)?.to_vec());
        }
    }
    (!names.is_empty()).then_some(names)
}

/// Return the failed open attempts and the missing libraries that a
/// `-Wl,--verbose` GNU link reports.
///
/// GNU ld prints `attempt to open <path> failed` for each candidate file that
/// it cannot open. The other lines, such as the linker script, are ignored.
fn gnu_verbose_search(output: &RunOutput) -> (Vec<&[u8]>, BTreeSet<Vec<u8>>) {
    let mut failed = Vec::new();
    let mut missing = BTreeSet::new();
    for stream in [&output.stdout, &output.stderr] {
        for line in stream.split(|&byte| byte == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if let Some(attempt) = line
                .strip_prefix(b"attempt to open ")
                .and_then(|rest| rest.strip_suffix(b" failed"))
            {
                failed.push(attempt);
            } else if let Some(name) = gnu_missing_library(line.trim_ascii()) {
                missing.insert(name.to_vec());
            }
        }
    }
    (failed, missing)
}

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_LINK_EVIDENCE_DIR: AtomicU64 = AtomicU64::new(0);

const LINK_EVIDENCE_OUTPUT: &str = "output";
const LINK_EVIDENCE_TRACE: &str = "dependencies";

struct EvidenceCleanup<'a> {
    host: &'a dyn Host,
    dir: PathBuf,
}

impl Drop for EvidenceCleanup<'_> {
    fn drop(&mut self) {
        let _ = self.host.remove_dir_all(&self.dir);
    }
}

fn create_evidence_subdir<'a>(
    host: &'a dyn Host,
    cwd: &Path,
) -> Option<(String, EvidenceCleanup<'a>)> {
    let pid = host.system().pid;
    for _ in 0..16 {
        let seq = NEXT_LINK_EVIDENCE_DIR.fetch_add(1, Ordering::Relaxed);
        let nonce = RandomState::new().hash_one((pid, seq));
        let name = format!(".wefti-link-evidence-{pid:x}-{nonce:016x}-{seq:x}");
        let dir = cwd.join(&name);
        match host.create_private_dir(&dir) {
            Ok(()) => return Some((name, EvidenceCleanup { host, dir })),
            Err(error) if error.kind == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

fn verbose_apple_link_args(request: &RunRequest) -> Option<Vec<BString>> {
    let command = request.pipeline.first()?;
    let mut args = Vec::with_capacity(command.args.len());
    let mut original = command.args.iter();
    while let Some(arg) = original.next() {
        match arg.as_slice() {
            b"-o" => {
                original.next()?;
            }
            b"-v" | b"-Wl,-v" => {}
            _ => args.push(arg.clone()),
        }
    }
    Some(args)
}

impl CompilerEvidence {
    /// Prepare a private `-Wl,-dependency_info` Apple link that can execute
    /// concurrently alongside a foreground verbose `-v` link on the same read-only
    /// object inputs, writing only inside a freshly created private subdirectory.
    pub(super) fn prepare_verbose_apple_link(
        &self,
        request: &RunRequest,
        flags: &Flags,
    ) -> Option<Box<dyn FnOnce() -> Option<DependencyClosure> + Send + '_>> {
        if self.toolchain.family != Family::AppleClang
            || !self.toolchain.telemetry.is_empty()
            || self.toolchain.prefixes.len() != 1
        {
            return None;
        }
        let args = verbose_apple_link_args(request)?;
        let cwd = request.cwd.clone();
        let env = request.env.clone();
        let inputs = flags.inputs.clone();
        let timeout = request
            .timeout
            .map_or(std::time::Duration::from_secs(4), |t| {
                t.min(std::time::Duration::from_secs(4))
            });
        Some(Box::new(move || {
            EvidenceStats::count(&self.stats.verbose_link);
            self.evidence_link_with(&cwd, &env, &inputs, args, timeout)
        }))
    }

    /// Read the dependencies of a verbose Apple link from a second link.
    ///
    /// The driver prints the linker command for `-v`, so the visible link must
    /// not carry the private trace option.
    pub(super) fn verbose_apple_link(
        &self,
        request: &RunRequest,
        flags: &Flags,
    ) -> Option<DependencyClosure> {
        let args = verbose_apple_link_args(request)?;
        EvidenceStats::count(&self.stats.verbose_link);
        self.evidence_link(request, flags, args)
    }

    fn evidence_link(
        &self,
        request: &RunRequest,
        flags: &Flags,
        args: Vec<BString>,
    ) -> Option<DependencyClosure> {
        let timeout = request
            .timeout
            .map_or(std::time::Duration::from_secs(4), |t| {
                t.min(std::time::Duration::from_secs(4))
            });
        self.evidence_link_with(&request.cwd, &request.env, &flags.inputs, args, timeout)
    }

    fn evidence_link_with(
        &self,
        cwd: &Path,
        env: &[(BString, BString)],
        inputs: &[PathBuf],
        args: Vec<BString>,
        timeout: std::time::Duration,
    ) -> Option<DependencyClosure> {
        self.timed(|| self.evidence_link_untimed(cwd, env, inputs, args, timeout))
    }

    fn evidence_link_untimed(
        &self,
        cwd: &Path,
        env: &[(BString, BString)],
        inputs: &[PathBuf],
        mut args: Vec<BString>,
        timeout: std::time::Duration,
    ) -> Option<DependencyClosure> {
        let (dir_name, cleanup) = create_evidence_subdir(self.host.as_ref(), cwd)?;
        let output_arg = format!("{dir_name}/{LINK_EVIDENCE_OUTPUT}");
        let trace_arg = format!("{dir_name}/{LINK_EVIDENCE_TRACE}");
        let trace = cleanup.dir.join(LINK_EVIDENCE_TRACE);
        let apple = self.toolchain.family == Family::AppleClang;
        args.extend(["-o".into(), output_arg.into()]);
        if apple {
            args.extend([
                "-Xlinker".into(),
                "-dependency_info".into(),
                "-Xlinker".into(),
                trace_arg.into(),
            ]);
        } else {
            args.push(format!("-Wl,--dependency-file={trace_arg}").into());
        }
        let mut files = inputs.iter().cloned().collect::<BTreeSet<_>>();
        let mut searches = Vec::new();
        for prefix in &self.toolchain.prefixes {
            let arguments = prefix.iter().chain(&args).cloned().collect::<Vec<_>>();
            if self.host.metadata(&trace, Follow::No).is_ok() {
                self.host.remove_file(&trace).ok()?;
            }
            toolchain::query_in_timeout(
                self.host.as_ref(),
                &self.toolchain.driver,
                &arguments,
                cwd,
                env.to_vec(),
                timeout,
            )?;
            let bytes = self
                .host
                .read(&trace, ReadRange::All { limit: 1 << 20 })
                .ok()?;
            let observed = if apple {
                link_dependencies(&bytes, cwd)?
            } else {
                DependencyClosure {
                    files: depfile::make_dependencies(&bytes, cwd)?,
                    searches: Vec::new(),
                }
            };
            files.extend(observed.files);
            searches.extend(observed.searches);
        }
        drop(cleanup);
        Some(DependencyClosure { files, searches })
    }
}

/// Return whether Apple `ld` failed strictly during CLI option parsing due to an
/// unknown option (before opening libraries or writing `-dependency_info`).
fn unknown_apple_linker_option(output: &RunOutput) -> bool {
    let mut saw_unknown = false;
    for stream in [&output.stdout, &output.stderr] {
        for line in stream.split(|&byte| byte == b'\n') {
            let line = line.trim_ascii();
            if line.is_empty() {
                continue;
            }
            if line.starts_with(b"ld: unknown option:") || line.starts_with(b"ld: unknown options:")
            {
                saw_unknown = true;
            } else if line.starts_with(b"ld: warning:") {
                continue;
            } else if line.starts_with(b"ld:") {
                return false;
            }
        }
    }
    saw_unknown
}

/// Return whether a failed Clang compile stopped in the driver, before the
/// compiler read a file.
///
/// Every non-empty line must be a driver warning or one of these driver errors,
/// and at least one error must occur:
///
/// - `clang: error: unknown argument: '<option>'`
/// - `clang: error: unknown argument '<option>'; did you mean '<option>'?`
/// - `clang: error: unsupported option '<option>' for target '<triple>'`
///
/// The driver can also be named `clang++`. Any other line gives `false`.
///
/// A driver warning must be one of the argument-only warnings of
/// [`driver_argument_warning`]. Any other warning gives `false`. For example,
/// `no such sysroot directory` names a path that the closure does not bind.
pub(super) fn driver_only_failure(output: &RunOutput) -> bool {
    let mut saw_error = false;
    for stream in [&output.stdout, &output.stderr] {
        for line in stream.split(|&byte| byte == b'\n') {
            let line = line.trim_ascii();
            if line.is_empty() {
                continue;
            }
            let Some(message) = line
                .strip_prefix(b"clang: ")
                .or_else(|| line.strip_prefix(b"clang++: "))
            else {
                return false;
            };
            if let Some(warning) = message.strip_prefix(b"warning: ") {
                if !driver_argument_warning(warning) {
                    return false;
                }
                continue;
            }
            if !driver_error(message) {
                return false;
            }
            saw_error = true;
        }
    }
    saw_error
}

/// Return whether a Clang driver warning is about a command argument only.
///
/// These warnings depend only on the command line, which the key binds:
///
/// - `argument unused during compilation: '<option>'`
/// - `optimization flag '<option>' is not supported`
/// - `unknown warning option '<option>'`, optionally followed by
///   `; did you mean '<option>'?`
///
/// Each one can end with a bracketed `-W` warning flag. A quoted option must
/// start with `-` and contain no quote or space.
fn driver_argument_warning(warning: &[u8]) -> bool {
    let warning = match warning.iter().rposition(|&byte| byte == b'[') {
        Some(start) if warning.ends_with(b"]") => {
            let flag = warning
                .get(start + 1..warning.len() - 1)
                .unwrap_or_default();
            if !flag.starts_with(b"-W")
                || !flag
                    .iter()
                    .all(|&byte| byte.is_ascii_alphanumeric() || b"-=+_,".contains(&byte))
            {
                return false;
            }
            warning.get(..start).unwrap_or_default().trim_ascii_end()
        }
        _ => warning,
    };
    if let Some(rest) = warning.strip_prefix(b"argument unused during compilation: ") {
        return quoted_option(rest).is_some_and(<[u8]>::is_empty);
    }
    if let Some(rest) = warning.strip_prefix(b"optimization flag ") {
        return quoted_option(rest).is_some_and(|after| after == b" is not supported");
    }
    if let Some(rest) = warning.strip_prefix(b"unknown warning option ") {
        return quoted_option(rest).is_some_and(|after| {
            after.is_empty()
                || after
                    .strip_prefix(b"; did you mean ")
                    .and_then(quoted_option)
                    .is_some_and(|after| after == b"?")
        });
    }
    false
}

/// Like [`quoted`], but the word must be an option: it starts with `-` and
/// has only visible ASCII characters, as in `'-L/x'`.
fn quoted_option(rest: &[u8]) -> Option<&[u8]> {
    let rest = rest.strip_prefix(b"'")?;
    let end = rest.iter().position(|&byte| byte == b'\'')?;
    let (option, after) = (rest.get(..end)?, rest.get(end + 1..)?);
    (option.starts_with(b"-") && option.iter().all(u8::is_ascii_graphic)).then_some(after)
}

/// Return whether `message` is one of the driver errors of [`driver_only_failure`].
fn driver_error(message: &[u8]) -> bool {
    if let Some(rest) = message.strip_prefix(b"error: unknown argument: ") {
        return quoted(rest).is_some_and(|after| after.is_empty());
    }
    if let Some(rest) = message.strip_prefix(b"error: unknown argument ") {
        return quoted(rest)
            .and_then(|after| after.strip_prefix(b"; did you mean "))
            .and_then(quoted)
            .is_some_and(|after| after == b"?");
    }
    if let Some(rest) = message.strip_prefix(b"error: unsupported option ") {
        return quoted(rest)
            .and_then(|after| after.strip_prefix(b" for target "))
            .and_then(quoted)
            .is_some_and(|after| after.is_empty());
    }
    false
}

/// Strip one non-empty `'...'` word from the start of `text` and return the rest.
fn quoted(text: &[u8]) -> Option<&[u8]> {
    let inner = text.strip_prefix(b"'")?;
    let end = inner.iter().position(|&byte| byte == b'\'')?;
    (end > 0).then(|| inner.get(end + 1..)).flatten()
}

/// Return whether a linker option token requests library or framework search.
fn is_library_linker_token(token: &[u8]) -> bool {
    matches!(
        token,
        b"-framework"
            | b"-needed_framework"
            | b"-weak_framework"
            | b"-reexport_framework"
            | b"-upward_framework"
            | b"-l"
            | b"-L"
            | b"-F"
            | b"-iframework"
            | b"-needed_library"
            | b"-weak_library"
            | b"-reexport_library"
            | b"-upward_library"
    ) || token.starts_with(b"-l")
        || token.starts_with(b"-L")
        || token.starts_with(b"-F")
        || token.starts_with(b"-iframework")
        || token.starts_with(b"-needed-l")
        || token.starts_with(b"-weak-l")
        || token.starts_with(b"-reexport-l")
        || token.starts_with(b"-upward-l")
}

/// Return whether the link invocation carries no library-search or external-library
/// operands (so classic `ld64` / `ld-prime` cannot depend on library lookup during
/// option parsing before reporting an unknown linker option).
fn has_no_library_search_operands(request: &RunRequest, cwd: &Path) -> bool {
    let Some(command) = request.pipeline.first() else {
        return false;
    };
    let mut args = command.args.iter();
    while let Some(arg) = args.next() {
        let bytes = arg.as_slice();
        match bytes {
            b"-o" | b"-isysroot" | b"--sysroot" | b"-arch" | b"-D" | b"-U" => {
                if args.next().is_none() {
                    return false;
                }
            }
            b"-Xlinker" => {
                let Some(next) = args.next() else {
                    return false;
                };
                if is_library_linker_token(next.as_slice()) {
                    return false;
                }
            }
            _ if bytes.starts_with(b"-Wl,") => {
                if let Some(rest) = bytes.strip_prefix(b"-Wl,")
                    && rest.split(|&b| b == b',').any(is_library_linker_token)
                {
                    return false;
                }
            }
            _ if is_library_linker_token(bytes) => return false,
            _ if bytes.starts_with(b"-") => {}
            _ => {
                let file = path::to_native(bytes);
                if !(bytes.ends_with(b".o") && private_path(cwd, &file)) {
                    return false;
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_apple_ld_unknown_option_failures_only() {
        let unknown = RunOutput {
            stderr: b"ld: unknown options: --fatal-warnings --enable-new-dtags \nclang: error: linker command failed with exit code 1 (use -v to see invocation)\n".to_vec(),
            ..Default::default()
        };
        assert!(unknown_apple_linker_option(&unknown));

        let with_warning = RunOutput {
            stderr: b"ld: warning: ignoring something\nld: unknown option: --gdb-index\n".to_vec(),
            ..Default::default()
        };
        assert!(unknown_apple_linker_option(&with_warning));

        let missing_lib = RunOutput {
            stderr: b"ld: library 'foo' not found\n".to_vec(),
            ..Default::default()
        };
        assert!(!unknown_apple_linker_option(&missing_lib));

        let mixed = RunOutput {
            stderr: b"ld: unknown option: --foo\nld: library 'bar' not found\n".to_vec(),
            ..Default::default()
        };
        assert!(!unknown_apple_linker_option(&mixed));
    }

    #[test]
    fn gnu_missing_libraries_admit_only_cannot_find_failures() {
        let output = |stderr: &str| RunOutput {
            stderr: stderr.as_bytes().to_vec(),
            ..Default::default()
        };
        let names = |stderr: &str| {
            gnu_missing_libraries(&output(stderr)).map(|names| {
                names
                    .into_iter()
                    .map(|name| String::from_utf8_lossy(&name).into_owned())
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            names(
                "/usr/bin/ld: cannot find -lwefti_probe_archive: No such file or directory\n\
                 collect2: error: ld returned 1 exit status\n"
            ),
            Some(vec!["wefti_probe_archive".to_owned()])
        );
        assert_eq!(
            names(
                "/usr/bin/x86_64-linux-gnu-ld.bfd: cannot find -lz\n\
                 /usr/bin/ld.bfd: cannot find -lm.x\n\
                 collect2: error: ld returned 1 exit status\n"
            ),
            Some(vec!["m.x".to_owned(), "z".to_owned()])
        );
        for stderr in [
            "",
            "collect2: error: ld returned 1 exit status\n",
            // An undefined reference depends on more than the library search.
            "/usr/bin/ld: cannot find -lz\n/usr/bin/ld: probe.o: in function `main':\n",
            "/usr/bin/ld: warning: libx.so, needed by liby.so, not found\n/usr/bin/ld: cannot find -lz\n",
            // Other linkers and other library forms.
            "/usr/bin/ld.gold: error: cannot find -lz\n",
            "ld.lld: error: unable to find library -lz\n",
            "/usr/bin/ld: cannot find -l:libz.a: No such file or directory\n",
            "/usr/bin/ld: cannot find /opt/libz.a: No such file or directory\n",
            "my ld: cannot find -lz\n",
        ] {
            assert_eq!(names(stderr), None, "{stderr}");
        }
    }

    #[test]
    fn gnu_verbose_search_reads_failed_attempts_and_missing_libraries() {
        let output = RunOutput {
            stdout: b"GNU ld (GNU Binutils for Ubuntu) 2.42\n\
                SEARCH_DIR(\"=/usr/local/lib/x86_64-linux-gnu\");\n\
                attempt to open CMakeFiles/cmTC.dir/probe.c.o succeeded\n\
                attempt to open /work/lib/libz.so failed\n\
                attempt to open /usr/local/lib/x86_64-linux-gnu/libz.a failed\r\n"
                .to_vec(),
            stderr: b"/usr/bin/ld: cannot find -lz: No such file or directory\n".to_vec(),
            ..Default::default()
        };
        let (failed, missing) = gnu_verbose_search(&output);
        assert_eq!(
            failed,
            [
                b"/work/lib/libz.so".as_slice(),
                b"/usr/local/lib/x86_64-linux-gnu/libz.a".as_slice(),
            ]
        );
        assert_eq!(missing, BTreeSet::from([b"z".to_vec()]));
    }

    #[test]
    fn unknown_linker_option_rejects_requests_with_library_operands() {
        use wefti_host::{CommandSpec, Input, Output};

        let cwd = PathBuf::from("/work/scratch");
        let make_req = |args: &[&str]| RunRequest {
            pipeline: vec![CommandSpec {
                program: BString::from("/usr/bin/cc"),
                args: args.iter().copied().map(BString::from).collect(),
            }],
            cwd: cwd.clone(),
            env: Vec::new(),
            stdin: Input::Null,
            stdout: Output::Capture,
            stderr: Output::Capture,
            timeout: None,
            tee: false,
            default_error_mode: false,
        };

        assert!(has_no_library_search_operands(
            &make_req(&[
                "probe.o",
                "-o",
                "probe",
                "-isysroot",
                "/SDK",
                "-Wl,--fatal-warnings,--enable-new-dtags",
            ]),
            &cwd
        ));
        assert!(!has_no_library_search_operands(
            &make_req(&["probe.o", "-o", "probe", "-lfoo", "-Wl,--bad-opt"]),
            &cwd
        ));
        assert!(!has_no_library_search_operands(
            &make_req(&[
                "probe.o",
                "-o",
                "probe",
                "-framework",
                "CoreFoundation",
                "-Wl,--bad-opt",
            ]),
            &cwd
        ));
        assert!(!has_no_library_search_operands(
            &make_req(&[
                "probe.o",
                "-o",
                "probe",
                "/usr/lib/libz.dylib",
                "-Wl,--bad-opt"
            ]),
            &cwd
        ));
    }

    #[test]
    fn evidence_cleanup_uses_private_subdir_and_never_collides_with_cwd_files()
    -> wefti_host::HostResult<()> {
        let host = wefti_host::PureHost::default();
        let cwd = Path::new("/work/scratch");
        host.create_dir_all(cwd)?;
        // Pre-existing files in `cwd` with legacy collision-prone names must stay untouched.
        let legacy_out = cwd.join(".wefti-link-evidence-output");
        let legacy_trace = cwd.join(LINK_TRACE);
        let real = cwd.join("cmTC_real");
        host.seed_file(&legacy_out, b"foreground target")?;
        host.seed_file(&legacy_trace, b"existing trace")?;
        host.seed_file(&real, b"keep me")?;

        let (dir_name, subdir) = {
            let (name, cleanup) = create_evidence_subdir(&host, cwd)
                .ok_or_else(|| wefti_host::HostError::unsupported("Expected evidence subdir."))?;
            let dir = cleanup.dir.clone();
            let out = dir.join(LINK_EVIDENCE_OUTPUT);
            let trace = dir.join(LINK_EVIDENCE_TRACE);
            let dsym = dir.join("output.dSYM");
            host.seed_file(&out, b"tmp bin")?;
            host.seed_file(&trace, b"trace")?;
            host.create_dir_all(&dsym)?;
            host.seed_file(&dsym.join("Info.plist"), b"plist")?;
            assert!(host.metadata(&dir, Follow::No).is_ok());
            (name, dir)
        };

        assert!(dir_name.starts_with(".wefti-link-evidence-"));
        assert!(
            host.metadata(&subdir, Follow::No).is_err(),
            "private evidence subdir must be removed on drop"
        );
        assert_eq!(
            host.read(&legacy_out, ReadRange::All { limit: 64 })?,
            b"foreground target",
            "cleanup must never delete foreground output named .wefti-link-evidence-output"
        );
        assert_eq!(
            host.read(&legacy_trace, ReadRange::All { limit: 64 })?,
            b"existing trace"
        );
        assert!(host.metadata(&real, Follow::No).is_ok());
        Ok(())
    }
}
