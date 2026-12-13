use std::path::{Path, PathBuf};

use wefti_base::{BString, ByteSlice};
use wefti_eval::HermeticMode;
use wefti_eval::hermetic::ViolationKind;
use wefti_host::{Follow, HostResult, path};

use super::{HermeticHost, Spawn, require_allowed, transfer};

const MODE_SETTING: &str = "WEFTI_HERMETIC";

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

const READ_TOOLS: &[&[u8]] = &[
    b"cat",
    b"compare_files",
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

/// Tools that do not start a process. The fallback check makes the working
/// directory and each operand a write path.
const GENERATOR_TOOLS: &[&[u8]] = &[
    b"bin2c",
    b"cmake_cl_compile_depends",
    b"cmake_copy_f90_mod",
    b"cmake_depends",
    b"cmake_echo_color",
    b"cmake_ninja_depends",
    b"cmake_ninja_dyndep",
    b"cmake_progress_report",
    b"cmake_progress_start",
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

const SUBCOMMANDS: &[&[u8]] = &[
    b"add",
    b"audit",
    b"build",
    b"cache",
    b"ccmake",
    b"cpack",
    b"ctest",
    b"diff-config",
    b"doctor",
    b"env",
    b"explain",
    b"fmt",
    b"graph",
    b"init",
    b"lint",
    b"modernize",
    b"new",
    b"preset",
    b"remove",
    b"sbom",
    b"self-update",
    b"shim",
    b"test",
    b"unused",
    b"verify",
    b"watch",
];

const PLAIN_VALUE_OPTIONS: &[&[u8]] = &[
    b"-A",
    b"-D",
    b"-G",
    b"-T",
    b"-U",
    b"--component",
    b"--config",
    b"--default-directory-permissions",
    b"--log-level",
    b"--preset",
    b"--workflow",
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

struct Command<'a> {
    program: PathBuf,
    executable: PathBuf,
    args: &'a [BString],
    cwd: PathBuf,
    search_path: Option<BString>,
}

pub(super) fn check(
    host: &HermeticHost,
    [program, executable]: [&Path; 2],
    args: &[BString],
    spawn: &Spawn<'_>,
    search_path: Option<&[u8]>,
) -> HostResult<()> {
    let mut command = Command {
        program: program.to_path_buf(),
        executable: executable.to_path_buf(),
        args,
        cwd: spawn.cwd.to_path_buf(),
        search_path: search_path.map(BString::from),
    };
    while let Some(nested) = check_one(host, &command)? {
        let site = host.context.site();
        let resolved = host
            .resolve_executable(
                &nested.program,
                &nested.cwd,
                nested.search_path.as_ref().map(|path| path.as_slice()),
            )
            .unwrap_or_else(|| nested.program.clone());
        let spawn = Spawn {
            cwd: &nested.cwd,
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

fn entry_point(command: &Command<'_>) -> Option<&'static str> {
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
            ["wefti", "cmake", "ctest", "cpack", "ccmake"]
                .into_iter()
                .find(|entry| *entry == name)
        })
}

fn check_one<'a>(host: &HermeticHost, command: &Command<'a>) -> HostResult<Option<Command<'a>>> {
    let Some(entry) = entry_point(command) else {
        return Ok(None);
    };
    let args = command.args;
    match (entry, args.first().map(|arg| arg.as_slice())) {
        ("wefti" | "cmake", Some(b"-E")) => {
            check_tool(host, command, args.get(1..).unwrap_or_default())
        }
        ("wefti", Some(name)) if SUBCOMMANDS.contains(&name) => {
            check_subcommand(
                host,
                command,
                &[b"wefti ", name].concat(),
                args.get(1..).unwrap_or_default(),
            )?;
            if matches!(name, b"self-update" | b"shim") {
                host.guard_write_path(&command.executable)?;
            }
            Ok(None)
        }
        ("wefti" | "cmake", _) => {
            check_options(host, command)?;
            Ok(None)
        }
        // A direct `ctest`, `cpack`, or `ccmake` is the same program as
        // `wefti ctest`, `wefti cpack`, or `wefti ccmake`.
        (name, _) => {
            check_subcommand(host, command, name.as_bytes(), args)?;
            Ok(None)
        }
    }
}

/// Check a native subcommand, for example `wefti ctest` or a direct `ctest`.
///
/// A native subcommand reads options and files that this check does not parse,
/// and it can start other processes. Only a sole `--version` or `--help`
/// argument is safe.
fn check_subcommand(
    host: &HermeticHost,
    command: &Command<'_>,
    operation: &[u8],
    args: &[BString],
) -> HostResult<()> {
    if let [only] = args
        && matches!(only.as_slice(), b"--version" | b"--help")
    {
        return Ok(());
    }
    unchecked(host, ViolationKind::UnapprovedProcess, operation)?;
    host.guard_write_path(&command.cwd)?;
    for arg in args.iter().filter(|arg| !arg.starts_with(b"-")) {
        host.guard_write_path(&command.cwd.join(path::to_native(arg)))?;
    }
    Ok(())
}

fn check_options(host: &HermeticHost, command: &Command<'_>) -> HostResult<()> {
    let local = |value: &[u8]| command.cwd.join(path::to_native(value));
    let mut args = command.args.iter().map(|arg| arg.as_slice());
    let mut configure = false;
    let mut build_dir = false;
    while let Some(arg) = args.next() {
        let (option, attached) = split_option(arg);
        let mut value = || attached.or_else(|| args.next());
        match option {
            b"-P" => {
                if let Some(script) = value() {
                    host.guard_path(&local(script))?;
                }
                return Ok(());
            }
            b"--build" => {
                if let Some(dir) = value() {
                    host.guard_write_path(&local(dir))?;
                }
                return Ok(());
            }
            b"-B" | b"--prefix" | b"--graphviz" | b"--profiling-output" | b"--trace-redirect" => {
                build_dir |= option == b"-B";
                if let Some(dir) = value() {
                    host.guard_write_path(&local(dir))?;
                }
            }
            b"-S" | b"-C" | b"--install" | b"--toolchain" => {
                configure |= option == b"-S";
                if let Some(file) = value() {
                    host.guard_path(&local(file))?;
                }
            }
            _ if PLAIN_VALUE_OPTIONS.contains(&option) => {
                value();
            }
            _ if arg.starts_with(b"-") => {}
            _ => {
                let dir = local(arg);
                if host
                    .inner
                    .metadata(&dir.join("CMakeCache.txt"), Follow::No)
                    .is_ok()
                {
                    host.guard_write_path(&dir)?;
                    build_dir = true;
                } else {
                    host.guard_path(&dir)?;
                    configure = true;
                }
            }
        }
    }
    if configure && !build_dir {
        host.guard_write_path(&command.cwd)?;
    }
    Ok(())
}

fn split_option(arg: &[u8]) -> (&[u8], Option<&[u8]>) {
    if arg.starts_with(b"--") {
        return match arg.split_once_str("=") {
            Some((option, value)) => (option, Some(value)),
            None => (arg, None),
        };
    }
    match (arg.get(..2), arg.get(2..)) {
        (Some(option @ (b"-B" | b"-S" | b"-C" | b"-P" | b"-D" | b"-U")), Some(value))
            if !value.is_empty() =>
        {
            (option, Some(value))
        }
        _ => (arg, None),
    }
}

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
    let files = || rest.iter().filter(|arg| !arg.starts_with(b"-"));
    match name {
        _ if PURE_TOOLS.contains(&name) => {}
        _ if READ_TOOLS.contains(&name) => {
            for file in files() {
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
            for file in files() {
                host.guard_write_path(&local(file))?;
            }
        }
        b"remove" | b"remove_directory" | b"rm" => {
            let operands = match rest.iter().position(|arg| arg == "--") {
                Some(end) => rest.get(end + 1..).unwrap_or_default(),
                None => rest,
            };
            for file in operands.iter().filter(|arg| !arg.starts_with(b"-")) {
                host.guard_write_entry(&local(file))?;
            }
        }
        b"create_symlink" => {
            if let [_, link] = rest {
                host.guard_write_entry(&local(link))?;
            }
        }
        b"create_hardlink" => {
            if let [source, link] = rest {
                host.guard_write_path(&local(source))?;
                host.guard_write_entry(&local(link))?;
            }
        }
        b"rename" => {
            for file in rest {
                host.guard_write_entry(&local(file))?;
            }
        }
        b"tar" => check_tar(host, &command.cwd, rest)?,
        b"chdir" => {
            if let [dir, program, args @ ..] = rest {
                return Ok(Some(nested(command, local(dir), program, args)));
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
        _ => {
            if !GENERATOR_TOOLS.contains(&name) {
                // The tool can start a process, for example a compiler or a
                // linker, or the tool is unknown.
                unchecked(
                    host,
                    ViolationKind::UnapprovedProcess,
                    &[b"cmake -E ", name].concat(),
                )?;
            }
            host.guard_write_path(&command.cwd)?;
            for file in files() {
                host.guard_write_path(&local(file))?;
            }
        }
    }
    Ok(None)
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
        search_path: command.search_path.clone(),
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
    let mut members = false;
    for arg in rest {
        if !members && arg == "--" {
            members = true;
        } else if !members && arg.starts_with(b"-") {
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
        } else {
            members = true;
            if create {
                host.guard_path(&local(arg))?;
            }
        }
    }
    Ok(())
}

fn check_env<'a>(
    host: &HermeticHost,
    command: &Command<'a>,
    args: &'a [BString],
) -> HostResult<Option<Command<'a>>> {
    let mut search_path = command.search_path.clone();
    let mut changed: Vec<&[u8]> = Vec::new();
    let mut rest = args;
    while let Some((arg, after)) = rest.split_first() {
        if arg == "--" {
            rest = after;
            break;
        }
        let (name, value, after) = if arg == "--modify" {
            let Some((operation, after)) = after.split_first() else {
                return Ok(None);
            };
            let name = operation
                .split_once_str("=")
                .map_or(operation.as_slice(), |(name, _)| name);
            (name, None, after)
        } else if let Some(name) = arg.strip_prefix(b"--unset=") {
            (name, None, after)
        } else if let Some((name, value)) = arg.split_once_str("=") {
            (name, Some(BString::from(value)), after)
        } else {
            break;
        };
        changed.push(name);
        if name == b"PATH" || (host.windows && name.eq_ignore_ascii_case(b"PATH")) {
            search_path = value;
        }
        rest = after;
    }
    for name in changed {
        if is_setting(name, host.windows) {
            let decision = host.audit(|audit, site| audit.check_setting_change(site, name));
            require_allowed(decision, ViolationKind::SettingChange)?;
        }
    }
    Ok(rest
        .split_first()
        .map(|(program, args)| nested(command, command.cwd.clone(), program, args))
        .map(|nested| Command {
            search_path,
            ..nested
        }))
}
