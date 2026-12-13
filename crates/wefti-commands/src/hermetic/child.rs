use std::borrow::Cow;
use std::path::{Path, PathBuf};

use wefti_base::{BString, ByteSlice};
use wefti_eval::HermeticMode;
use wefti_eval::hermetic::ViolationKind;
use wefti_host::{HostResult, path};

use super::{HermeticHost, Spawn, require_allowed, transfer};

pub(super) const MODE_SETTING: &str = "WEFTI_HERMETIC";

const ALLOW_SETTINGS: &[&str] = &[
    "WEFTI_HERMETIC_ALLOW_ENV",
    "WEFTI_HERMETIC_ALLOW_PATHS",
    "WEFTI_HERMETIC_ALLOW_WRITE_PATHS",
    "WEFTI_HERMETIC_ALLOW_PROGRAMS",
];

const PURE_TOOLS: &[&[u8]] = &[
    b"capabilities",
    b"echo",
    b"echo_append",
    b"environment",
    b"false",
    b"sleep",
    b"true",
];

/// Tools that read each argument as a file, except a sole `-` for standard
/// input.
const CHECKSUM_TOOLS: &[&[u8]] = &[
    b"md5sum",
    b"sha1sum",
    b"sha224sum",
    b"sha256sum",
    b"sha384sum",
    b"sha512sum",
];

const COPY_TOOLS: &[&[u8]] = &[
    b"copy",
    b"copy_directory",
    b"copy_directory_if_different",
    b"copy_directory_if_newer",
    b"copy_if_different",
    b"copy_if_newer",
];

/// Tools that do not start a process and that take each path as an operand.
/// The fallback check makes the working directory and each operand a write
/// path. `cmake_copy_f90_mod` and `cmake_progress_start` also use paths that
/// they make from an operand, so they have their own checks.
///
/// A tool that reads a path from an option value, a response file, or a list
/// file is not in this list, for example `bin2c` or `cmake_ninja_dyndep`.
/// Strict mode denies it as an unchecked operation.
const GENERATOR_TOOLS: &[&[u8]] = &[
    b"cmake_progress_report",
    b"cmake_symlink_executable",
    b"cmake_symlink_library",
    b"cmake_transform_depfile",
];

const REGISTRY_TOOLS: &[&[u8]] = &[
    b"delete_regv",
    b"env_vs8_wince",
    b"env_vs9_wince",
    b"write_regv",
];

pub(super) fn settings(
    host: &dyn wefti_host::Host,
    mode: HermeticMode,
    source: &Path,
    build: &Path,
) -> Vec<(BString, BString)> {
    let mode = match mode {
        HermeticMode::Off => "off",
        HermeticMode::Warn => "warn",
        HermeticMode::Strict => "strict",
    };
    let mut settings = vec![(BString::from(MODE_SETTING), BString::from(mode))];
    for name in ALLOW_SETTINGS {
        let mut value = host.env_get(name.as_bytes()).unwrap_or_default();
        let roots: &[&Path] = match *name {
            "WEFTI_HERMETIC_ALLOW_PATHS" => &[source, build],
            "WEFTI_HERMETIC_ALLOW_WRITE_PATHS" => &[build],
            _ => &[],
        };
        for root in roots {
            let root = path::from_native(root);
            if root.contains(&b';') {
                continue;
            }
            if !value.is_empty() {
                value.push(b';');
            }
            value.extend_from_slice(&root);
        }
        if !value.is_empty() {
            settings.push(((*name).into(), value));
        }
    }
    settings
}

pub(super) fn is_setting(name: &[u8], windows: bool) -> bool {
    std::iter::once(&MODE_SETTING)
        .chain(ALLOW_SETTINGS)
        .any(|setting| {
            name == setting.as_bytes() || (windows && name.eq_ignore_ascii_case(setting.as_bytes()))
        })
}

/// Return the hermetic settings that a checked `cmake -E` tool gives to its
/// own child processes: strict mode and the allow lists that it received.
pub(super) fn inherited_settings(host: &dyn wefti_host::Host) -> Vec<(BString, BString)> {
    let mut settings = vec![(BString::from(MODE_SETTING), BString::from("strict"))];
    for name in ALLOW_SETTINGS {
        if let Some(value) = host
            .env_get(name.as_bytes())
            .filter(|value| !value.is_empty())
        {
            settings.push(((*name).into(), value));
        }
    }
    settings
}

/// One command line that a process starts, with the environment that the
/// process gets.
struct Command<'a> {
    program: PathBuf,
    executable: PathBuf,
    args: &'a [BString],
    cwd: PathBuf,
    /// The environment after the changes of each earlier `cmake -E env`.
    env: Cow<'a, [(BString, BString)]>,
}

pub(super) fn check(
    host: &HermeticHost,
    [program, executable]: [&Path; 2],
    args: &[BString],
    spawn: &Spawn<'_>,
) -> HostResult<()> {
    let mut command = Command {
        program: program.to_path_buf(),
        executable: executable.to_path_buf(),
        args,
        cwd: spawn.cwd.to_path_buf(),
        env: Cow::Borrowed(spawn.env),
    };
    while let Some(nested) = check_one(host, &command)? {
        let site = host.context.site();
        let search_path = env_value(&nested.env, b"PATH", host.windows);
        let resolved = host
            .resolve_executable(&nested.program, &nested.cwd, search_path)
            .unwrap_or_else(|| nested.program.clone());
        // Warn mode continues after an environment change, so the checks of
        // the nested program use the environment that it gets.
        let spawn = Spawn {
            cwd: &nested.cwd,
            env: &nested.env,
            ..*spawn
        };
        transfer::check_curl(
            host,
            &site,
            [&nested.program, &resolved],
            nested.args,
            &spawn,
        )?;
        let decision =
            host.audit(|audit, site| audit.check_process(host.inner.as_ref(), site, &resolved));
        require_allowed(decision, ViolationKind::UnapprovedProcess)?;
        command = Command {
            executable: resolved,
            ..nested
        };
    }
    Ok(())
}

/// The start of the private `wefti-shim` launcher options, for example
/// `--wefti-internal-shim-tool=cmake` and `--wefti-internal-shim-argv0`.
const SHIM_OPTION_PREFIX: &[u8] = b"--wefti-internal-shim-";

/// The programs that the Wefti binary supplies.
const ENTRY_POINTS: &[&str] = &["wefti", "cmake", "ctest", "cpack", "ccmake", "wefti-lsp"];

/// Return the Wefti entry point that `command` starts, if any. Windows file
/// names do not have case.
fn entry_point(command: &Command<'_>, windows: bool) -> Option<&'static str> {
    [&command.program, &command.executable]
        .into_iter()
        .find_map(|path| {
            let exe = path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
            let name = if exe {
                path.file_stem()
            } else {
                path.file_name()
            };
            let name = name?.to_str()?;
            ENTRY_POINTS
                .iter()
                .copied()
                .find(|entry| *entry == name || (windows && entry.eq_ignore_ascii_case(name)))
        })
}

/// Check one command line of a Wefti entry point.
///
/// Strict mode allows only a sole `--version` or `--help` argument and the
/// audited `cmake -E` tools. Each other command line is unchecked: the child
/// reads options, files, and settings that this check does not parse, for
/// example a configure, `-P`, `--preset`, `--build`, or a native subcommand.
fn check_one<'a>(host: &HermeticHost, command: &Command<'a>) -> HostResult<Option<Command<'a>>> {
    let Some(entry) = entry_point(command, host.windows) else {
        return Ok(None);
    };
    let args = command.args;
    // A launcher option selects another tool and moves the real arguments, so
    // this check cannot read the command line. Only `wefti-shim` uses them.
    if args.iter().any(|arg| arg.starts_with(SHIM_OPTION_PREFIX)) {
        unchecked(
            host,
            ViolationKind::UnapprovedProcess,
            &[entry.as_bytes(), b" ", SHIM_OPTION_PREFIX].concat(),
        )?;
    }
    match (entry, args) {
        (_, [only]) if matches!(only.as_slice(), b"--version" | b"--help") => Ok(None),
        ("wefti" | "cmake", [flag, tool @ ..]) if flag == "-E" => check_tool(host, command, tool),
        _ => {
            unchecked_command(host, command, entry.as_bytes(), args)?;
            Ok(None)
        }
    }
}

/// Record a command that the policy cannot check, and check its working
/// directory and each operand as a write path. Strict mode denies it.
fn unchecked_command(
    host: &HermeticHost,
    command: &Command<'_>,
    operation: &[u8],
    args: &[BString],
) -> HostResult<()> {
    unchecked(host, ViolationKind::UnapprovedProcess, operation)?;
    host.guard_write_path(&command.cwd)?;
    for arg in args.iter().filter(|arg| !arg.starts_with(b"-")) {
        host.guard_write_path(&command.cwd.join(path::to_native(arg)))?;
    }
    Ok(())
}

/// Check the operands of one `cmake -E` tool.
///
/// The option rules of each tool are the rules of `wefti-tool-e`. Most tools
/// read an argument that starts with `-` as a path, so each check names the
/// options that the tool knows and checks every other argument. The child
/// also runs the tool on a strict host, which checks each file operation, for
/// example a symbolic link below a checked directory.
fn check_tool<'a>(
    host: &HermeticHost,
    command: &Command<'a>,
    args: &'a [BString],
) -> HostResult<Option<Command<'a>>> {
    let local = |value: &[u8]| command.cwd.join(path::to_native(value));
    let Some((name, rest)) = args.split_first() else {
        return Ok(None);
    };
    let name = name.as_slice();
    // The tools skip an empty operand or report an error for it.
    let operands = || rest.iter().filter(|arg| !arg.is_empty());
    match name {
        _ if PURE_TOOLS.contains(&name) => {}
        b"cat" => {
            for file in cat_operands(rest) {
                host.guard_path(&local(file))?;
            }
        }
        b"compare_files" => {
            let files = match rest {
                [flag, files @ ..] if flag == "--ignore-eol" => files,
                files => files,
            };
            for file in files {
                host.guard_path(&local(file))?;
            }
        }
        _ if CHECKSUM_TOOLS.contains(&name) => {
            // A sole `-` reads standard input. Each other argument is a file.
            for file in rest.iter().filter(|arg| *arg != "-") {
                host.guard_path(&local(file))?;
            }
        }
        _ if COPY_TOOLS.contains(&name) => {
            let (destinations, sources) = copy_operands(rest);
            for source in sources {
                host.guard_path(&local(source))?;
            }
            for destination in destinations {
                host.guard_write_path(&local(destination))?;
            }
        }
        b"make_directory" | b"touch" | b"touch_nocreate" => {
            for file in operands() {
                host.guard_write_path(&local(file))?;
            }
        }
        b"remove_directory" => {
            for file in operands() {
                guard_removal(host, &local(file), file)?;
            }
        }
        b"remove" => {
            for file in operands().filter(|arg| *arg != "-f") {
                guard_removal(host, &local(file), file)?;
            }
        }
        b"rm" => {
            for file in rm_operands(rest) {
                guard_removal(host, &local(file), file)?;
            }
        }
        b"create_symlink" => {
            if let [_, link] = rest {
                guard_removal(host, &local(link), link)?;
            }
        }
        b"create_hardlink" => {
            if let [source, link] = rest {
                host.guard_write_path(&local(source))?;
                guard_removal(host, &local(link), link)?;
            }
        }
        b"rename" => {
            for file in rest {
                guard_removal(host, &local(file), file)?;
            }
        }
        b"tar" => check_tar(host, &command.cwd, rest)?,
        b"chdir" => {
            if let [dir, program, args @ ..] = rest {
                // The tool reads the directory before it starts the program.
                if dir.is_empty() {
                    return Ok(None);
                }
                let dir = local(dir);
                host.guard_path(&dir)?;
                return Ok(Some(nested(command, dir, program, args)));
            }
        }
        b"time" => {
            if let [program, args @ ..] = rest {
                return Ok(Some(nested(command, command.cwd.clone(), program, args)));
            }
        }
        b"env" => return check_env(host, command, rest),
        _ if REGISTRY_TOOLS.contains(&name) => {
            let decision = host.audit(|audit, site| audit.check_registry(site));
            require_allowed(decision, ViolationKind::RegistryRead)?;
        }
        b"cmake_echo_color" => {
            // The other arguments are text. `--progress-num=` reads
            // `<dir>/Progress/count.txt` and creates files below
            // `<dir>/Progress` for the last `--progress-dir=`.
            let mut progress = None;
            for arg in rest {
                if let Some(dir) = arg.strip_prefix(b"--progress-dir=") {
                    progress = (!dir.is_empty()).then(|| local(dir).join("Progress"));
                    if let Some(progress) = &progress {
                        host.guard_write_path(&local(dir))?;
                        host.guard_write_path(progress)?;
                    }
                } else if let Some(numbers) = arg.strip_prefix(b"--progress-num=")
                    && let Some(progress) = &progress
                {
                    host.guard_path(&progress.join("count.txt"))?;
                    for number in numbers.split(|byte| *byte == b',') {
                        if !number.is_empty() {
                            host.guard_write_path(&progress.join(path::to_native(number)))?;
                        }
                    }
                }
            }
        }
        b"cmake_copy_f90_mod" => {
            if let [module, stamp, _compiler @ ..] = rest {
                for source in f90_module_files(&command.cwd, module) {
                    host.guard_path(&source)?;
                }
                let stamp = local(stamp);
                host.guard_write_entry(&stamp)?;
                host.guard_write_path(&stamp)?;
                if let Some(parent) = stamp.parent() {
                    host.guard_write_path(parent)?;
                }
            }
        }
        b"cmake_progress_start" => {
            host.guard_write_path(&command.cwd)?;
            for file in rest {
                host.guard_write_path(&local(file))?;
            }
            if let [dir, _] = rest {
                // The tool replaces `<dir>/Progress` and writes `count.txt` in it.
                let progress = local(dir).join("Progress");
                host.guard_write_entry(&progress)?;
                host.guard_write_path(&progress)?;
                host.guard_write_path(&progress.join("count.txt"))?;
            }
        }
        _ if GENERATOR_TOOLS.contains(&name) => {
            // These tools read each argument as an operand, also an argument
            // that starts with `-`.
            host.guard_write_path(&command.cwd)?;
            for file in rest {
                host.guard_write_path(&local(file))?;
            }
        }
        // The tool can start a process, for example a compiler or a linker,
        // it can read a path that this check does not parse, or the tool is
        // unknown.
        _ => unchecked_command(host, command, &[b"cmake -E ", name].concat(), rest)?,
    }
    Ok(None)
}

/// Return the files that `cmake -E cat` reads.
///
/// Before `--` or `-`, an argument that starts with `-` is an unknown option.
/// A sole `-` reads standard input and ends the options. Each other argument
/// is a file, also one that starts with `-` after the options.
fn cat_operands(args: &[BString]) -> impl Iterator<Item = &BString> {
    let mut options = true;
    args.iter().filter(move |arg| {
        if *arg == "-" || (options && *arg == "--") {
            options = false;
            false
        } else {
            !(options && arg.starts_with(b"-"))
        }
    })
}

/// Return the paths that `cmake -E rm` removes.
///
/// Before `--`, an argument that starts with `-` is a group of option letters.
/// Each other argument is a path, before `--` and after it.
fn rm_operands(args: &[BString]) -> impl Iterator<Item = &BString> {
    let mut options = true;
    args.iter().filter(move |arg| {
        if options && *arg == "--" {
            options = false;
            false
        } else if options && arg.starts_with(b"-") {
            // An unknown option letter stops the tool, so a guard here is
            // stricter than the tool. It is never weaker.
            !arg.iter().skip(1).all(|letter| b"frR".contains(letter))
        } else {
            !arg.is_empty()
        }
    })
}

/// Return the files that `cmake -E cmake_copy_f90_mod <module>` can read,
/// joined with `cwd` as `copy_f90_mod` joins them.
///
/// The tool reads the file name from `cwd.join(module)` (so `.` uses the name
/// of `cwd`), then replaces the file name of the raw `module` operand with a
/// lowercase and an uppercase module file name before joining with `cwd`. A
/// name with a module suffix keeps the suffix, and other names get `.mod`.
fn f90_module_files(cwd: &Path, module: &[u8]) -> Vec<PathBuf> {
    let module_arg = path::to_native(module);
    let module_path = cwd.join(&module_arg);
    let Some(name) = module_path.file_name() else {
        return Vec::new();
    };
    let name = path::from_native(Path::new(name));
    let (stem, suffix) = [b".mod".as_slice(), b".smod", b".sub"]
        .into_iter()
        .find_map(|suffix| Some((name.strip_suffix(suffix)?, suffix)))
        .unwrap_or((name.as_slice(), b".mod"));
    let names = [
        [stem, suffix].concat(),
        [stem.to_ascii_uppercase().as_slice(), suffix].concat(),
    ];
    names
        .iter()
        .map(|name| cwd.join(module_arg.with_file_name(path::to_native(name))))
        .collect()
}

/// Check an entry that a tool removes, replaces, or renames.
///
/// The system follows a final symbolic link when the path ends with a
/// separator or with a `.` or `..` component, so the check then also follows
/// the link.
fn guard_removal(host: &HermeticHost, path: &Path, arg: &[u8]) -> HostResult<()> {
    host.guard_write_entry(path)?;
    if follows_final_link(arg, host.windows) {
        host.guard_write_path(path)?;
    }
    Ok(())
}

/// Return `true` if the system resolves a symbolic link at the last name of
/// `arg`: `arg` ends with a separator, `.`, or `..`.
fn follows_final_link(arg: &[u8], windows: bool) -> bool {
    let separator = |byte: &u8| *byte == b'/' || (windows && *byte == b'\\');
    arg.last().is_some_and(separator) || matches!(arg.rsplit(separator).next(), Some(b"." | b".."))
}

/// Record an operation that the policy cannot check. Strict mode denies it.
fn unchecked(host: &HermeticHost, kind: ViolationKind, operation: &[u8]) -> HostResult<()> {
    let decision = host.audit(|audit, site| audit.check_unchecked_operation(site, kind, operation));
    require_allowed(decision, kind)
}

/// Split the operands of a copy tool into destinations and sources.
///
/// Each `-t <dir>` at any position names a destination, and the other operands
/// are sources. Without `-t`, the last operand is the destination.
fn copy_operands(args: &[BString]) -> (Vec<&BString>, Vec<&BString>) {
    let mut destinations = Vec::new();
    let mut sources = Vec::new();
    let mut operands = args.iter();
    while let Some(arg) = operands.next() {
        if arg == "-t" {
            destinations.extend(operands.next());
        } else {
            sources.push(arg);
        }
    }
    if destinations.is_empty()
        && let Some(destination) = sources.pop()
    {
        destinations.push(destination);
    }
    (destinations, sources)
}

fn nested<'a>(
    command: &Command<'a>,
    cwd: PathBuf,
    program: &BString,
    args: &'a [BString],
) -> Command<'a> {
    let program = path::to_native(program);
    Command {
        executable: program.clone(),
        program,
        args,
        cwd,
        env: command.env.clone(),
    }
}

fn check_tar(host: &HermeticHost, cwd: &Path, args: &[BString]) -> HostResult<()> {
    let local = |value: &[u8]| cwd.join(path::to_native(value));
    let [flags, archive, rest @ ..] = args else {
        return Ok(());
    };
    let create = flags.contains(&b'c');
    if create {
        host.guard_write_path(&local(archive))?;
    } else {
        host.guard_path(&local(archive))?;
    }
    if flags.contains(&b'x') {
        host.guard_write_path(cwd)?;
    }
    // Parse the options as the tool does: before `--`, each argument that
    // starts with `--` is an option at any position, and each other argument
    // is a member, also one that starts with `-`.
    let mut options = true;
    for arg in rest {
        if options && arg == "--" {
            options = false;
        } else if options && arg.starts_with(b"--") {
            if let Some(list) = arg.strip_prefix(b"--files-from=") {
                // The policy does not check the members that the list file
                // names, and the file can change after a check.
                unchecked(
                    host,
                    ViolationKind::OutOfTreePathRead,
                    b"cmake -E tar --files-from=",
                )?;
                host.guard_path(&local(list))?;
            }
        } else if create {
            host.guard_path(&local(arg))?;
        }
    }
    Ok(())
}

/// Check `cmake -E env`, and return the program that it starts.
///
/// A change of a hermetic setting is a setting violation. Each other change
/// of the environment is unchecked when the tool starts a program: a
/// variable such as `LD_PRELOAD`, `PATH`, or `WEFTI_EXEC_LOG` changes what an
/// approved program does. Warn mode continues with the changed environment.
fn check_env<'a>(
    host: &HermeticHost,
    command: &Command<'a>,
    args: &'a [BString],
) -> HostResult<Option<Command<'a>>> {
    let windows = host.windows;
    let mut env = command.env.clone();
    let mut changed: Vec<&[u8]> = Vec::new();
    let mut rest = args;
    while let Some((arg, after)) = rest.split_first() {
        if arg == "--" {
            rest = after;
            break;
        }
        let (name, value) = if arg == "--modify" {
            let Some((operation, after)) = after.split_first() else {
                return Ok(None);
            };
            rest = after;
            let Some((name, change)) = operation.split_once_str("=") else {
                return Ok(None);
            };
            // The tool rejects an unknown operation and starts no program.
            let Some(value) = modified(&env, &command.env, name, change, windows) else {
                return Ok(None);
            };
            (name, value)
        } else if let Some(name) = arg.strip_prefix(b"--unset=") {
            rest = after;
            (name, None)
        } else if let Some((name, value)) = arg.split_once_str("=") {
            rest = after;
            (name, Some(BString::from(value)))
        } else {
            break;
        };
        changed.push(name);
        env_set(env.to_mut(), name, value, windows);
    }
    for name in &changed {
        if is_setting(name, windows) {
            let decision = host.audit(|audit, site| audit.check_setting_change(site, name));
            require_allowed(decision, ViolationKind::SettingChange)?;
        }
    }
    let Some((program, args)) = rest.split_first() else {
        return Ok(None);
    };
    if changed.iter().any(|name| !is_setting(name, windows)) {
        unchecked(host, ViolationKind::UnapprovedProcess, b"cmake -E env")?;
    }
    Ok(Some(Command {
        env,
        ..nested(command, command.cwd.clone(), program, args)
    }))
}

/// Return the new value of `name` after one `--modify <name>=<change>`, where
/// `<change>` is `<operation>:<value>`. `None` is an unset variable. Return
/// `None` for a change that the tool rejects.
fn modified(
    env: &[(BString, BString)],
    original: &[(BString, BString)],
    name: &[u8],
    change: &[u8],
    windows: bool,
) -> Option<Option<BString>> {
    let (operation, value) = change.split_once_str(":")?;
    let current = env_value(env, name, windows).unwrap_or_default();
    let join = |separator: u8, prepend: bool| {
        let value = if current.is_empty() {
            value.to_vec()
        } else if prepend {
            [value, &[separator], current].concat()
        } else {
            [current, &[separator], value].concat()
        };
        Some(BString::from(value))
    };
    let path_separator = if windows { b';' } else { b':' };
    Some(match operation {
        b"reset" => env_value(original, name, windows).map(BString::from),
        b"set" => Some(BString::from(value)),
        b"unset" => None,
        b"string_append" => Some(BString::from([current, value].concat())),
        b"string_prepend" => Some(BString::from([value, current].concat())),
        b"path_list_append" => join(path_separator, false),
        b"path_list_prepend" => join(path_separator, true),
        b"cmake_list_append" => join(b';', false),
        b"cmake_list_prepend" => join(b';', true),
        _ => return None,
    })
}

/// Return the last value of `name` in `env`. Windows names do not have case.
fn env_value<'e>(env: &'e [(BString, BString)], name: &[u8], windows: bool) -> Option<&'e [u8]> {
    env.iter().rev().find_map(|(key, value)| {
        (key == name || (windows && key.eq_ignore_ascii_case(name))).then_some(value.as_slice())
    })
}

/// Set (`Some`) or remove (`None`) the variable `name` in `env`.
fn env_set(env: &mut Vec<(BString, BString)>, name: &[u8], value: Option<BString>, windows: bool) {
    env.retain(|(key, _)| !(key == name || (windows && key.eq_ignore_ascii_case(name))));
    if let Some(value) = value {
        env.push((BString::from(name), value));
    }
}
