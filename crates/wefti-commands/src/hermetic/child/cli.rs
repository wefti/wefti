//! Read a `cmake` or `wefti` command line as the front end reads it.
//!
//! The child check must split each argument and take each option value with
//! the same rules as the front end. If the two parsers disagree, an argument
//! that the check reads as a value can select a mode or name a file in the
//! child, for example `--component -P/outside/evil.cmake`.
//!
//! The rules are these:
//!
//! - A long option ends at the first `=` or space. A short option has two
//!   bytes. The rest of the argument is the value.
//! - An option takes the next argument as its value only if that argument
//!   does not start with `-`.
//! - Any argument that starts with `-P` selects script mode.
//! - A documentation request (`--help*` or `--version`) at any position
//!   before `--` selects a documentation run, before all other options.

use std::iter::Peekable;

use wefti_base::{BString, ByteSlice};

/// What an option of the configure front end does with its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// The option takes no value.
    Flag,
    /// The value is text that names no file.
    Text,
    /// The value names a file or directory that the child reads.
    Read,
    /// The value names a file or directory that the child writes.
    Write,
    /// The value names the source directory.
    Source,
    /// The value names the build directory, which the child writes.
    Build,
    /// The option selects a mode that runs without the hermetic checks.
    Mode,
    /// The option changes the hermetic mode of the child.
    Setting,
    /// The front end does not know the option.
    Unknown,
}

/// The options that the configure front end knows, by the flag name.
///
/// An option that is not in this table is [`Kind::Unknown`]. `--build`,
/// `--install`, `--open`, and `--workflow` select a mode only as the first
/// argument. At another position, the front end rejects them, and the check
/// denies them as a mode.
const OPTIONS: &[(&[u8], Kind)] = &[
    (b"-A", Kind::Text),
    (b"-B", Kind::Build),
    (b"-C", Kind::Read),
    (b"-D", Kind::Text),
    (b"-G", Kind::Text),
    (b"-H", Kind::Source),
    (b"-S", Kind::Source),
    (b"-T", Kind::Text),
    (b"-U", Kind::Text),
    (b"-W", Kind::Text),
    (b"--build", Kind::Mode),
    (b"--check-stamp-file", Kind::Read),
    (b"--check-stamp-list", Kind::Read),
    (b"--check-system-vars", Kind::Flag),
    (b"--compile-no-warning-as-error", Kind::Flag),
    (b"--debug-find", Kind::Flag),
    (b"--debug-find-pkg", Kind::Text),
    (b"--debug-find-var", Kind::Text),
    (b"--debug-output", Kind::Flag),
    (b"--debug-trycompile", Kind::Flag),
    (b"--debugger", Kind::Flag),
    (b"--debugger-dap-log", Kind::Write),
    (b"--debugger-pipe", Kind::Write),
    (b"--find-package", Kind::Mode),
    (b"--fresh", Kind::Flag),
    (b"--graphviz", Kind::Write),
    (b"--install", Kind::Mode),
    (b"--install-prefix", Kind::Text),
    (b"--link-no-warning-as-error", Kind::Flag),
    (b"--list-presets", Kind::Text),
    (b"--log-context", Kind::Flag),
    (b"--log-level", Kind::Text),
    (b"--loglevel", Kind::Text),
    (b"--no-warn-unused-cli", Kind::Flag),
    (b"--open", Kind::Mode),
    (b"--preset", Kind::Text),
    (b"--presets-file", Kind::Read),
    (b"--print-config-dir", Kind::Flag),
    (b"--profiling-format", Kind::Text),
    (b"--profiling-output", Kind::Write),
    (b"--project-file", Kind::Text),
    (b"--regenerate-during-build", Kind::Flag),
    (b"--sarif-output", Kind::Write),
    (b"--system-information", Kind::Mode),
    (b"--toolchain", Kind::Read),
    (b"--trace", Kind::Flag),
    (b"--trace-expand", Kind::Flag),
    (b"--trace-format", Kind::Text),
    (b"--trace-redirect", Kind::Write),
    (b"--trace-source", Kind::Text),
    (b"--vs-solution-file", Kind::Read),
    (b"--warn-uninitialized", Kind::Flag),
    (b"--warn-unused-vars", Kind::Flag),
    (b"--workflow", Kind::Mode),
];

/// Options that the front end matches only by the whole argument.
const WHOLE_OPTIONS: &[(&[u8], Kind)] = &[
    (b"-i", Kind::Flag),
    (b"-N", Kind::Flag),
    (b"-L", Kind::Flag),
    (b"-LA", Kind::Flag),
    (b"-LH", Kind::Flag),
    (b"-LAH", Kind::Flag),
    (b"-LR", Kind::Text),
    (b"-LRA", Kind::Text),
    (b"-LRH", Kind::Text),
    (b"-LRAH", Kind::Text),
];

/// The native `wefti` extensions. The front end splits them at the first `=`
/// only, and they never take the next argument.
const EXTENSIONS: &[&[u8]] = &[
    b"--diagnostic",
    b"--diagnostics",
    b"--export-compile-commands",
    b"--fetch-lock",
    b"--hermetic",
    b"--no-probe-cache",
    b"--profile",
];

/// One argument of a configure command line.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Arg<'a> {
    /// An argument that does not start with `-`: a source or build directory.
    Positional(&'a [u8]),
    /// An option, its kind, and the value that the front end takes for it.
    Option {
        /// The option name, without the value.
        flag: &'a [u8],
        /// What the option does with its value.
        kind: Kind,
        /// The value. A [`Kind::Flag`] option has no value.
        value: Option<&'a [u8]>,
    },
}

/// The arguments of a configure command line, in the order that the front end
/// reads them.
pub(super) struct ConfigureArgs<'a, I: Iterator<Item = &'a [u8]>> {
    args: Peekable<I>,
}

impl<'a, I: Iterator<Item = &'a [u8]>> ConfigureArgs<'a, I> {
    pub(super) fn new(args: I) -> Self {
        Self {
            args: args.peekable(),
        }
    }
}

impl<'a, I: Iterator<Item = &'a [u8]>> Iterator for ConfigureArgs<'a, I> {
    type Item = Arg<'a>;

    fn next(&mut self) -> Option<Arg<'a>> {
        loop {
            let arg = self.args.next()?;
            // The front end ignores an empty argument.
            if arg.is_empty() {
                continue;
            }
            if !arg.starts_with(b"-") {
                return Some(Arg::Positional(arg));
            }
            return Some(parse_option(arg, &mut self.args));
        }
    }
}

fn parse_option<'a>(arg: &'a [u8], rest: &mut Peekable<impl Iterator<Item = &'a [u8]>>) -> Arg<'a> {
    let (name, extension_value) = split_at_equals(arg);
    if EXTENSIONS.contains(&name) {
        let (kind, value) = match name {
            b"--hermetic" => (Kind::Setting, extension_value),
            // `--profile=<dir>[,keep-cache]` writes below `<dir>`.
            b"--profile" => {
                let dir = extension_value
                    .map(|value| value.strip_suffix(b",keep-cache").unwrap_or(value))
                    .filter(|dir| !dir.is_empty() && *dir != b"keep-cache");
                (Kind::Write, dir)
            }
            _ => (Kind::Flag, None),
        };
        return Arg::Option {
            flag: name,
            kind,
            value,
        };
    }
    if let Some(&(flag, kind)) = WHOLE_OPTIONS.iter().find(|(flag, _)| *flag == arg) {
        let value = (kind != Kind::Flag).then(|| take_value(rest)).flatten();
        return Arg::Option { flag, kind, value };
    }
    let (flag, tail) = split_flag(arg);
    let kind = OPTIONS
        .iter()
        .find(|(name, _)| *name == flag)
        .map_or(Kind::Unknown, |&(_, kind)| kind);
    let value = match kind {
        Kind::Flag | Kind::Unknown => None,
        _ if tail.is_empty() => take_value(rest),
        _ => single_value(tail),
    };
    Arg::Option { flag, kind, value }
}

/// Split `arg` into the flag name and the rest, as `cmCommandLineArgument`
/// does: a long flag ends at the first `=` or space, and a short flag has two
/// bytes.
pub(super) fn split_flag(arg: &[u8]) -> (&[u8], &[u8]) {
    let split = if arg.starts_with(b"--") {
        arg.iter()
            .position(|&byte| matches!(byte, b'=' | b' '))
            .unwrap_or(arg.len())
    } else {
        arg.len().min(2)
    };
    arg.split_at(split)
}

/// The value in the rest of an argument after the flag: remove one optional
/// `=`, then one optional space. A bare `=` has no value.
fn single_value(tail: &[u8]) -> Option<&[u8]> {
    let value = match tail.strip_prefix(b"=") {
        Some(b"") => return None,
        Some(value) => value,
        None => tail,
    };
    Some(value.strip_prefix(b" ").unwrap_or(value))
}

/// Take the next argument as a value if it does not start with `-`.
fn take_value<'a>(rest: &mut Peekable<impl Iterator<Item = &'a [u8]>>) -> Option<&'a [u8]> {
    rest.next_if(|arg| !arg.starts_with(b"-"))
}

fn split_at_equals(arg: &[u8]) -> (&[u8], Option<&[u8]>) {
    match arg.split_once_str("=") {
        Some((name, value)) => (name, Some(value)),
        None => (arg, None),
    }
}

/// Return the script that a `-P` argument names, if any argument selects
/// script mode. The inner `None` means that `-P` has no value.
pub(super) fn script(args: &[BString]) -> Option<Option<&[u8]>> {
    let mut args = args.iter().map(|arg| arg.as_slice()).peekable();
    while let Some(arg) = args.next() {
        if let Some(tail) = arg.strip_prefix(b"-P") {
            let value = if tail.is_empty() {
                take_value(&mut args)
            } else {
                single_value(tail)
            };
            return Some(value);
        }
    }
    None
}

/// The documentation requests of a `cmake` or `wefti` command line.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Documentation<'a> {
    /// The command line has no documentation request.
    None,
    /// The command line is a documentation run that writes these files.
    Outputs(Vec<&'a [u8]>),
    /// The command line has a `--help-` option that the check does not know.
    Unknown(&'a [u8]),
}

/// Options that CMake 4.5.1 no longer supports. The front end stops reading
/// documentation options at one of them.
const REMOVED_DOCUMENTATION: &[&[u8]] = &[
    b"--copyright",
    b"--help-compatcommands",
    b"--help-custom-modules",
    b"--help-html",
    b"--help-man",
];

/// `--help-<topic> [<name> [<file>]]`.
const HELP_TOPICS: &[&[u8]] = &[
    b"command",
    b"diagnostic",
    b"manual",
    b"module",
    b"policy",
    b"property",
    b"variable",
];

/// `--help-<list> [<file>]`.
const HELP_LISTS: &[&[u8]] = &[
    b"full",
    b"command-list",
    b"diagnostic-list",
    b"manual-list",
    b"module-list",
    b"policy-list",
    b"property-list",
    b"variable-list",
    b"commands",
    b"diagnostics",
    b"modules",
    b"policies",
    b"properties",
    b"variables",
];

/// Read the documentation requests in `args` as the front end reads them
/// before all other options. Each request except the usage text takes an
/// optional output file.
pub(super) fn documentation(args: &[BString]) -> Documentation<'_> {
    let mut args = args.iter().map(|arg| arg.as_slice()).peekable();
    let mut outputs = Vec::new();
    let mut found = false;
    while let Some(flag) = args.next() {
        if flag == b"--" {
            break;
        }
        if REMOVED_DOCUMENTATION.contains(&flag) {
            found = true;
            break;
        }
        let has_output = if is_version_request(flag) {
            true
        } else if matches!(
            flag,
            b"--help" | b"-help" | b"-usage" | b"-h" | b"-H" | b"/?"
        ) {
            // A keyword request writes a file. The usage text does not.
            help_argument(&mut args).is_some_and(|keyword| !keyword.is_empty())
        } else if let Some(topic) = flag.strip_prefix(b"--help-") {
            if HELP_TOPICS.contains(&topic) {
                help_argument(&mut args);
            } else if !HELP_LISTS.contains(&topic) {
                return Documentation::Unknown(flag);
            }
            true
        } else {
            continue;
        };
        found = true;
        if has_output {
            outputs.extend(help_argument(&mut args));
        }
    }
    if found {
        Documentation::Outputs(outputs)
    } else {
        Documentation::None
    }
}

fn is_version_request(flag: &[u8]) -> bool {
    let (name, format) = match flag.split_once_str("=") {
        Some((name, format)) => (name, Some(format)),
        None => (flag, None),
    };
    matches!(name, b"--version" | b"-version" | b"/V" | b"/version")
        && matches!(format, None | Some(b"json-v1"))
}

/// The argument of a documentation request: the next argument if it is not an
/// option.
fn help_argument<'a>(args: &mut Peekable<impl Iterator<Item = &'a [u8]>>) -> Option<&'a [u8]> {
    args.next_if(|arg| !arg.starts_with(b"-") && !matches!(*arg, b"/V" | b"/?"))
}
