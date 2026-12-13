use wefti_base::{BString, path_lex::Lexical};
use wefti_host::Host;
use wefti_resolve::{
    Invocation,
    lower::{cmake_posix_quote, custom_shell_operator},
};

use crate::syntax::shell_word;

const LINE_BREAK: &str =
    "an argument or a working directory contains a carriage return, a line feed, or a NUL byte";
const DIRECTORY_QUOTE: &str = "a working directory contains a double quote";
const DIRECTORY_PERCENT: &str = "a working directory contains a percent sign";
const BATCH_ARGUMENT: &str = "an argument of a batch file contains a double quote or a caret";
const BATCH_PERCENT: &str = "an argument of a batch file contains a percent sign";
const ARGUMENT_PERCENT: &str = "an argument contains a percent sign";
const CMD_SPECIAL: &[u8] = b"&|<>()^";

#[derive(Clone)]
pub(crate) struct Commands {
    comspec: Option<BString>,
    pub(crate) posix_limit: usize,
}

impl Default for Commands {
    fn default() -> Self {
        Self {
            comspec: None,
            posix_limit: wefti_gen_common::link_response::command_line_limit(b"Linux"),
        }
    }
}

impl Commands {
    pub(crate) fn new(host: &dyn Host) -> Self {
        let system = host.system().sysname;
        let comspec = (system == b"Windows").then(|| {
            host.env_get(b"COMSPEC")
                .filter(|path| !path.is_empty())
                .unwrap_or_else(|| "cmd.exe".into())
        });
        Self {
            comspec,
            posix_limit: wefti_gen_common::link_response::command_line_limit(&system),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_windows(comspec: &[u8]) -> Self {
        Self {
            comspec: Some(comspec.into()),
            posix_limit: 0,
        }
    }

    pub(crate) fn windows(&self) -> bool {
        self.comspec.is_some()
    }

    pub(crate) fn is_cmd(&self, command: &[u8]) -> bool {
        self.comspec.as_ref().is_some_and(|comspec| {
            let mut prefix = Vec::new();
            self.word(comspec, &mut prefix);
            prefix.extend_from_slice(b" /D /S /V:OFF /C ");
            command.starts_with(&prefix)
        })
    }

    pub(crate) fn word(&self, word: &[u8], out: &mut Vec<u8>) {
        if self.windows() {
            windows_argument(word, out, false);
        } else {
            shell_word(word, out);
        }
    }

    pub(crate) fn argv(&self, argv: &[BString]) -> Vec<u8> {
        let mut out = Vec::new();
        for word in argv {
            if !out.is_empty() {
                out.push(b' ');
            }
            self.word(word, &mut out);
        }
        out
    }

    pub(crate) fn path(&self, path: &[u8]) -> BString {
        if !self.windows() {
            return Lexical::new(path).normalize();
        }
        let (prefix, path) = path
            .strip_prefix(br"\\?\")
            .map_or((b"".as_slice(), path), |path| {
                path.strip_prefix(br"UNC\")
                    .map_or((b"".as_slice(), path), |unc| (b"//".as_slice(), unc))
            });
        let path: BString = prefix
            .iter()
            .chain(path)
            .map(|&byte| if byte == b'\\' { b'/' } else { byte })
            .collect();
        if let Some(unc) = path.strip_prefix(b"//") {
            // Keep the share name when normalization removes a parent component.
            let Some((end, _)) = unc
                .iter()
                .enumerate()
                .filter(|(_, byte)| **byte == b'/')
                .nth(1)
            else {
                return path;
            };
            let (share, body) = path.split_at(end + 2);
            [share, &Lexical::windows(body).normalize()].concat().into()
        } else {
            Lexical::windows(&path).normalize()
        }
    }

    pub(crate) fn absolute(&self, path: &[u8]) -> bool {
        path.starts_with(b"/") || (self.windows() && drive(path))
    }

    pub(crate) fn beneath<'a>(&self, path: &'a [u8], base: &[u8]) -> Option<&'a [u8]> {
        let base = base
            .strip_suffix(b"/")
            .filter(|x| !x.is_empty())
            .unwrap_or(base);
        let (head, tail) = path.split_at_checked(base.len())?;
        let matched = if self.windows() {
            head.eq_ignore_ascii_case(base)
        } else {
            head == base
        };
        if !matched {
            return None;
        }
        if tail.is_empty() || tail == b"/" {
            return Some(b".");
        }
        if base == b"/" {
            return Some(tail);
        }
        tail.strip_prefix(b"/")
    }

    pub(crate) fn in_directory(&self, command: &[u8], directory: &[u8]) -> Vec<u8> {
        if self.windows() {
            let mut script = Vec::new();
            if let Err(reason) = change_directory(&mut script, directory, false) {
                return self.rejection(reason);
            }
            script.extend_from_slice(b" && ");
            script.extend_from_slice(command);
            if directory.contains(&b'%') && expands(&script) {
                return self.rejection(DIRECTORY_PERCENT);
            }
            self.cmd(&script)
        } else {
            let mut out = b"cd -- ".to_vec();
            self.word(directory, &mut out);
            out.extend_from_slice(b" && ");
            out.extend_from_slice(command);
            out
        }
    }

    pub(crate) fn in_cmake_directory(&self, command: &[u8], directory: &[u8]) -> Vec<u8> {
        if self.windows() {
            return self.in_directory(command, directory);
        }
        let mut out = Vec::new();
        posix_cd(&mut out, directory);
        out.extend_from_slice(b" && ");
        out.extend_from_slice(command);
        out
    }

    pub(crate) fn raw_script<'a>(&self, invocation: &'a Invocation) -> Option<&'a [u8]> {
        if !self.windows() {
            return None;
        }
        let [program, d, s, v, c, script] = invocation.argv().fixed::<6>()?;
        let name = program
            .rsplit(|&byte| matches!(byte, b'/' | b'\\'))
            .next()?;
        let configured_shell = self
            .comspec
            .as_ref()
            .is_some_and(|comspec| self.path(program).eq_ignore_ascii_case(&self.path(comspec)));
        ((name.eq_ignore_ascii_case(b"cmd.exe") || configured_shell)
            && d == b"/D"
            && s == b"/S"
            && v == b"/V:OFF"
            && c == b"/C")
            .then_some(script.as_slice())
    }

    pub(crate) fn line(
        &self,
        invocations: &[Invocation],
        custom: bool,
        build_dir: &[u8],
        prefix: bool,
    ) -> Vec<u8> {
        if self.windows() {
            let lowered = lowered_chain(invocations);
            let invocations = lowered.as_deref().unwrap_or(invocations);
            if let [invocation] = invocations
                && !prefix
                && invocation
                    .working_dir
                    .as_ref()
                    .is_none_or(|dir| self.path(dir).eq_ignore_ascii_case(&self.path(build_dir)))
            {
                if let Some(script) = self.raw_script(invocation) {
                    return self.cmd(script);
                }
                if !needs_cmd(invocation, custom) {
                    return self.argv(&invocation.argv().as_slice());
                }
            }
            match self.windows_script(invocations, custom, build_dir, prefix, false) {
                Ok(script) => self.cmd(&script),
                Err(reason) => self.rejection(reason),
            }
        } else if custom {
            posix_custom_line(invocations, build_dir, prefix)
        } else {
            let command = posix_line(invocations);
            if prefix {
                self.in_directory(&command, build_dir)
            } else {
                command
            }
        }
    }

    pub(crate) fn link_line(
        &self,
        invocations: &[Invocation],
        build_dir: &[u8],
        prefix: bool,
    ) -> Vec<u8> {
        if self.windows() {
            return self.line(invocations, false, build_dir, prefix);
        }
        posix_link_line(invocations, build_dir, prefix)
    }

    pub(crate) fn utility_line(
        &self,
        invocations: &[Invocation],
        build_dir: &[u8],
        prefix: bool,
    ) -> Vec<u8> {
        if self.windows() {
            return self.line(invocations, true, build_dir, prefix);
        }
        posix_commands(invocations, build_dir, prefix, true)
    }

    pub(crate) fn symlink_library_line(
        &self,
        invocations: &[Invocation],
        output_count: usize,
        build_dir: &[u8],
        prefix: bool,
    ) -> Vec<u8> {
        if self.windows() {
            return self.line(invocations, true, build_dir, prefix);
        }
        let mut out = Vec::new();
        if prefix {
            posix_cd(&mut out, build_dir);
            out.extend_from_slice(b" && ");
        }
        if let Some((first, rest)) = invocations.split_first() {
            if let Some([cmake, dash_e, helper, real, soname, linker]) = first.argv().fixed::<6>()
                && dash_e == b"-E"
                && helper == b"cmake_symlink_library"
            {
                out.extend_from_slice(&cmake_posix_quote(cmake));
                out.extend_from_slice(b" -E cmake_symlink_library ");
                out.extend_from_slice(&cmake_posix_quote(real));
                if output_count >= 2 {
                    out.extend_from_slice(b"  ");
                } else {
                    out.push(b' ');
                }
                out.extend_from_slice(&cmake_posix_quote(soname));
                out.push(b' ');
                out.extend_from_slice(&cmake_posix_quote(linker));
            } else {
                out.extend(posix_commands(
                    std::slice::from_ref(first),
                    build_dir,
                    false,
                    false,
                ));
            }
            out.extend_from_slice(b" && ");
            if rest.is_empty() {
                out.push(b':');
            } else {
                out.extend(posix_commands(rest, build_dir, false, true));
            }
        } else {
            out.push(b':');
        }
        out
    }

    pub(crate) fn symlink_executable_line(
        &self,
        invocations: &[Invocation],
        build_dir: &[u8],
        prefix: bool,
    ) -> Vec<u8> {
        if self.windows() {
            return self.line(invocations, true, build_dir, prefix);
        }
        let mut out = Vec::new();
        if prefix {
            posix_cd(&mut out, build_dir);
            out.extend_from_slice(b" && ");
        }
        if let Some((first, rest)) = invocations.split_first() {
            out.extend(posix_commands(
                std::slice::from_ref(first),
                build_dir,
                false,
                false,
            ));
            out.extend_from_slice(b" && ");
            if rest.is_empty() {
                out.push(b':');
            } else {
                out.extend(posix_commands(rest, build_dir, false, true));
            }
        } else {
            out.push(b':');
        }
        out
    }

    pub(crate) fn custom_script(
        &self,
        invocations: &[Invocation],
        build_dir: &[u8],
        prefix: bool,
    ) -> Option<Vec<u8>> {
        if !self.windows() {
            return None;
        }
        let command = self.line(invocations, true, build_dir, prefix);
        let shell = invocations.len() != 1
            || invocations.first().is_some_and(|invocation| {
                prefix
                    || invocation.working_dir.is_some()
                    || self.raw_script(invocation).is_some()
                    || needs_cmd(invocation, true)
            });
        let literal_percent = invocations.iter().any(|invocation| {
            invocation.argv().iter().any(|arg| arg.contains(&b'%'))
                || invocation
                    .working_dir
                    .as_ref()
                    .is_some_and(|path| path.contains(&b'%'))
        }) || (prefix && build_dir.contains(&b'%'));
        if !shell || (unicode_length(&command) < 4096 && !literal_percent) {
            return None;
        }
        let body = self
            .windows_script(invocations, true, build_dir, prefix, true)
            .ok()?;
        let mut script = b"@echo off\r\nsetlocal DisableDelayedExpansion\r\n".to_vec();
        script.extend_from_slice(&body);
        script.extend_from_slice(b"exit /b 0\r\n:wefti_fail\r\nexit /b %errorlevel%\r\n");
        Some(script)
    }

    pub(crate) fn cmd(&self, script: &[u8]) -> Vec<u8> {
        let Some(comspec) = &self.comspec else {
            return script.to_vec();
        };
        let mut out = Vec::new();
        windows_argument(comspec, &mut out, false);
        out.extend_from_slice(b" /D /S /V:OFF /C \"");
        out.extend_from_slice(script);
        out.push(b'"');
        out
    }

    fn rejection(&self, reason: &str) -> Vec<u8> {
        self.cmd(
            format!(
                "echo wefti: cmd.exe cannot run this command safely because {reason} 1>&2 && exit /b 1"
            )
            .as_bytes(),
        )
    }

    fn windows_script(
        &self,
        invocations: &[Invocation],
        custom: bool,
        build_dir: &[u8],
        prefix: bool,
        batch: bool,
    ) -> Result<Vec<u8>, &'static str> {
        let mut out = Vec::new();
        let mut percent = None;
        let base = self.path(build_dir);
        let mut current = (!prefix).then_some(base.clone());
        for invocation in invocations {
            if !out.is_empty() && !batch {
                out.extend_from_slice(b" && ");
            }
            let dir = invocation.working_dir.as_ref().map_or_else(
                || base.clone(),
                |dir| {
                    let dir = self.path(dir);
                    if self.absolute(&dir) {
                        dir
                    } else {
                        self.path(&[base.as_slice(), b"/", &dir].concat())
                    }
                },
            );
            if current
                .as_ref()
                .is_none_or(|current| !current.eq_ignore_ascii_case(&dir))
            {
                change_directory(&mut out, &dir, batch)?;
                if dir.contains(&b'%') {
                    percent = percent.or(Some(DIRECTORY_PERCENT));
                }
                finish_command(&mut out, batch);
                current = Some(dir);
            }
            let raw = self.raw_script(invocation);
            let group = raw.is_some()
                || invocation.argv().is_empty()
                || custom && invocation.argv().iter().any(|word| word == b"||");
            if group {
                out.extend_from_slice(b"( ");
            }
            if let Some(raw) = raw {
                out.extend_from_slice(raw);
                current = None;
            } else if let Some((program, arguments)) = invocation.argv().split_first() {
                if is_batch(program) {
                    out.extend_from_slice(b"call ");
                    if invocation.argv().iter().any(|word| word.contains(&b'%')) {
                        percent = percent.or(Some(BATCH_PERCENT));
                    }
                }
                if invocation.argv().iter().any(|word| word.contains(&b'%')) {
                    percent = percent.or(Some(ARGUMENT_PERCENT));
                }
                shell_argument(program, &mut out, batch, is_batch(program))?;
                for arg in arguments {
                    out.push(b' ');
                    if custom && custom_shell_operator(arg) {
                        out.extend_from_slice(arg);
                    } else {
                        shell_argument(arg, &mut out, batch, is_batch(program))?;
                    }
                }
                if builtin(program) {
                    current = None;
                }
            } else if invocation.shell().is_empty() {
                out.extend_from_slice(b"ver >NUL");
            } else {
                out.extend_from_slice(&invocation.shell());
                current = None;
            }
            if group {
                out.extend_from_slice(b" )");
            }
            if batch {
                finish_command(&mut out, true);
            }
        }
        if out.is_empty() {
            out.extend_from_slice(b"ver >NUL");
        }
        if let Some(reason) = percent.filter(|_| !batch && expands(&out)) {
            return Err(reason);
        }
        Ok(out)
    }
}

fn lowered_chain(invocations: &[Invocation]) -> Option<Vec<Invocation>> {
    let chain = |invocation: &Invocation| match invocation.argv().fixed::<3>() {
        Some([program, option, shell])
            if program == b"sh"
                && option == b"-c"
                && shell.as_slice() == invocation.shell().as_ref() =>
        {
            wefti_resolve::lower::rule_command_chain(shell)
        }
        _ => None,
    };
    if !invocations.iter().any(|invocation| {
        matches!(invocation.argv().fixed::<3>(), Some([program, option, _]) if program == b"sh" && option == b"-c")
    }) {
        return None;
    }
    Some(
        invocations
            .iter()
            .flat_map(|invocation| {
                chain(invocation).map_or_else(
                    || vec![invocation.clone()],
                    |commands| {
                        commands
                            .into_iter()
                            .map(|argv| {
                                Invocation::from_argv(argv).in_dir(invocation.working_dir.clone())
                            })
                            .collect()
                    },
                )
            })
            .collect(),
    )
}

fn unicode_length(command: &[u8]) -> usize {
    String::from_utf8_lossy(command).encode_utf16().count()
}

fn drive(path: &[u8]) -> bool {
    matches!(path, [letter, b':', b'/', ..] if letter.is_ascii_alphabetic())
}

fn needs_cmd(invocation: &Invocation, custom: bool) -> bool {
    invocation
        .argv()
        .first()
        .is_none_or(|program| is_batch(program) || builtin(program))
        || custom
            && invocation
                .argv()
                .iter()
                .skip(1)
                .any(|arg| custom_shell_operator(arg))
}

fn is_batch(program: &[u8]) -> bool {
    let mut parts = program.rsplitn(2, |&b| b == b'.');
    parts
        .next()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(b"bat") || ext.eq_ignore_ascii_case(b"cmd"))
        && parts.next().is_some()
}

fn builtin(program: &[u8]) -> bool {
    [
        b"cd".as_slice(),
        b"chdir",
        b"copy",
        b"del",
        b"echo",
        b"exit",
        b"if",
        b"md",
        b"mkdir",
        b"move",
        b"popd",
        b"pushd",
        b"rd",
        b"ren",
        b"rmdir",
        b"set",
        b"type",
        b"ver",
    ]
    .iter()
    .any(|name| program.eq_ignore_ascii_case(name))
}

fn finish_command(out: &mut Vec<u8>, batch: bool) {
    if batch {
        out.extend_from_slice(b" || goto :wefti_fail\r\n");
    } else {
        out.extend_from_slice(b" && ");
    }
}

fn change_directory(out: &mut Vec<u8>, dir: &[u8], batch: bool) -> Result<(), &'static str> {
    if dir.iter().any(|&byte| line_break(byte)) {
        return Err(LINE_BREAK);
    }
    if dir.contains(&b'"') {
        return Err(DIRECTORY_QUOTE);
    }
    if dir.starts_with(b"//") || dir.starts_with(br"\\") {
        out.extend_from_slice(b"pushd \"");
    } else {
        out.extend_from_slice(b"cd /D \"");
    }
    for &byte in dir {
        if batch && byte == b'%' {
            out.push(byte);
        }
        out.push(if byte == b'/' { b'\\' } else { byte });
    }
    out.push(b'"');
    Ok(())
}

fn expands(script: &[u8]) -> bool {
    script.iter().filter(|&&byte| byte == b'%').count() > 1
}

fn line_break(byte: u8) -> bool {
    matches!(byte, b'\r' | b'\n' | 0)
}

fn shell_argument(
    word: &[u8],
    out: &mut Vec<u8>,
    batch: bool,
    called: bool,
) -> Result<(), &'static str> {
    if word.iter().any(|&byte| line_break(byte)) {
        return Err(LINE_BREAK);
    }
    if called && word.iter().any(|&byte| matches!(byte, b'"' | b'^')) {
        return Err(BATCH_ARGUMENT);
    }
    let mut arg = Vec::new();
    windows_argument(word, &mut arg, word.iter().any(|b| CMD_SPECIAL.contains(b)));
    // `cmd.exe` does not read `\"` as an escaped quote, so each `"` opens or
    // closes its quoted region. A caret escapes each special byte outside that
    // region. When the closing quote would open a region that the next argument
    // closes, the caret escapes it also, so the argument always ends outside.
    let last = arg.len().saturating_sub(1);
    let mut quoted = false;
    for (index, byte) in arg.into_iter().enumerate() {
        let closes_outside = byte == b'"' && index == last && !quoted;
        if !quoted && (CMD_SPECIAL.contains(&byte) || closes_outside) {
            out.push(b'^');
        } else if byte == b'"' {
            quoted = !quoted;
        }
        if batch && byte == b'%' {
            out.push(byte);
            if called {
                out.extend_from_slice(b"%%");
            }
        }
        out.push(byte);
    }
    Ok(())
}

pub(crate) use wefti_gen_common::link_response::windows_argument;

fn posix_custom_line(invocations: &[Invocation], build_dir: &[u8], prefix: bool) -> Vec<u8> {
    posix_commands(invocations, build_dir, prefix, false)
}

fn posix_link_line(invocations: &[Invocation], build_dir: &[u8], prefix: bool) -> Vec<u8> {
    // The linker uses the root build directory. Each target event carries its own directory.
    let first = invocations
        .iter()
        .position(|cmd| cmd.working_dir.is_none())
        .unwrap_or(invocations.len());
    let last = invocations
        .iter()
        .rposition(|cmd| cmd.working_dir.is_none())
        .map_or(first, |index| index + 1);
    let (before, rest) = invocations.split_at(first);
    let (link, after) = rest.split_at(last - first);
    let mut line = Vec::new();
    if before.is_empty() && !prefix {
        line.push(b':');
    } else {
        if !before.is_empty() {
            line.extend(posix_commands(before, build_dir, prefix, true));
            line.extend_from_slice(b" && ");
        }
        posix_cd(&mut line, build_dir);
    }
    for invocation in link.iter().filter(|cmd| cmd.shell().as_ref() != b":") {
        line.extend_from_slice(b" && ");
        let command = std::slice::from_ref(invocation);
        line.extend(if invocation.working_dir.is_none() {
            posix_line(command)
        } else {
            posix_commands(command, build_dir, false, true)
        });
    }
    line.extend_from_slice(b" && ");
    line.extend(posix_commands(after, build_dir, false, true));
    line
}

fn posix_commands(
    invocations: &[Invocation],
    build_dir: &[u8],
    prefix: bool,
    reset_directory: bool,
) -> Vec<u8> {
    let mut result = Vec::new();
    let mut current = (!prefix).then_some(build_dir);
    for (index, invocation) in invocations.iter().enumerate() {
        if index != 0 {
            result.extend_from_slice(b" && ");
        }
        let directory = invocation
            .working_dir
            .as_deref()
            .map_or(build_dir, |dir| dir.as_ref());
        if current != Some(directory)
            || ((index == 0 || reset_directory) && invocation.working_dir.is_some())
        {
            posix_cd(&mut result, directory);
            result.extend_from_slice(b" && ");
            current = Some(directory);
        }
        if invocation.shell().is_empty() {
            if let Some((program, args)) = invocation.argv().split_first() {
                result.extend_from_slice(&cmake_posix_quote(program));
                for arg in args {
                    result.push(b' ');
                    if custom_shell_operator(arg) {
                        result.extend_from_slice(arg);
                    } else {
                        result.extend_from_slice(&cmake_posix_quote(arg));
                    }
                }
            } else {
                result.push(b':');
            }
        } else {
            result.extend_from_slice(&invocation.shell());
        }
    }
    trim_trailing_unescaped_spaces(&mut result);
    if result.is_empty() {
        result.push(b':');
    }
    result
}

fn posix_cd(out: &mut Vec<u8>, directory: &[u8]) {
    out.extend_from_slice(b"cd ");
    if directory.starts_with(b"-") {
        out.extend_from_slice(b"./");
    }
    out.extend_from_slice(&cmake_posix_quote(directory));
}

/// Trim trailing unescaped ASCII spaces on the combined POSIX shell line
/// (matching `cmGlobalNinjaGenerator::WriteVariable` trimming trailing
/// whitespace after `&&`-chaining without stripping an escaped `\ `).
fn trim_trailing_unescaped_spaces(bytes: &mut Vec<u8>) {
    while let Some(prefix) = bytes.strip_suffix(b" ") {
        let backslashes = prefix.iter().rev().take_while(|&&b| b == b'\\').count();
        if backslashes & 1 == 1 {
            break;
        }
        bytes.pop();
    }
}

fn posix_line(invocations: &[Invocation]) -> Vec<u8> {
    let mut result = Vec::new();
    for invocation in invocations {
        if !result.is_empty() {
            result.extend_from_slice(b" && ");
        }
        let group = invocations.len() > 1 || invocation.working_dir.is_some();
        if group {
            result.push(b'(');
        }
        if let Some(directory) = &invocation.working_dir {
            result.extend_from_slice(b"cd -- ");
            shell_word(directory, &mut result);
            result.extend_from_slice(b" && ");
        }
        if !invocation.shell().is_empty() {
            result.extend_from_slice(&invocation.shell());
        } else if let Some((first, rest)) = invocation.argv().split_first() {
            shell_word(first, &mut result);
            for arg in rest {
                result.push(b' ');
                shell_word(arg, &mut result);
            }
        } else {
            result.push(b':');
        }
        if group {
            result.push(b')');
        }
    }
    if result.is_empty() {
        result.push(b':');
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_lines_keep_target_events_and_restore_the_link_directory() {
        let command = |shell: &str, dir: Option<&str>| {
            Invocation::from_shell(shell).in_dir(dir.map(BString::from))
        };
        let commands = Commands::default();
        let line = commands.link_line(
            &[
                command("echo before && echo next", Some("/tmp")),
                command("echo again", Some("/tmp")),
                command("cc main.o -o main  lib.a", None),
                command("echo after", Some("/work/build")),
            ],
            b"/work/build",
            false,
        );
        assert_eq!(line, b"cd /tmp && echo before && echo next && cd /tmp && echo again && cd /work/build && cc main.o -o main  lib.a && cd /work/build && echo after");
        let line = commands.link_line(
            &[
                command("cmake -E rm -f libcore.a", None),
                command("ar qc libcore.a  core.o", None),
                command("ranlib libcore.a", None),
                command(":", None),
            ],
            b"/work/build",
            false,
        );
        assert_eq!(
            line,
            b": && cmake -E rm -f libcore.a && ar qc libcore.a  core.o && ranlib libcore.a && :"
        );
    }

    #[test]
    fn custom_commands_share_one_working_directory_change() {
        let command = |shell: &str| {
            Invocation::from_shell(shell).in_dir(Some("/work/build with space".into()))
        };
        let line = Commands::default().line(
            &[
                command(r#"echo -DDET_NAME=\"det\""#),
                command("touch stamp"),
            ],
            true,
            b"/work/build with space",
            false,
        );
        assert_eq!(
            line,
            br#"cd "/work/build with space" && echo -DDET_NAME=\"det\" && touch stamp"#
        );
    }

    #[test]
    fn posix_custom_commands_trim_only_final_trailing_spaces_and_preserve_chained_separators() {
        let command = |shell: &str| Invocation::from_shell(shell);
        // Chained commands keep trailing space before `&&`, while the final
        // trailing space on the combined line (e.g. `btop`) is trimmed.
        let chained = Commands::default().line(
            &[command("echo first "), command("echo last ")],
            true,
            b"/work/build",
            false,
        );
        assert_eq!(chained, b"echo first  && echo last");

        // Interior empty-arg separators stay intact while final trailing spaces are trimmed.
        let single = Commands::default().line(
            &[command("echo first   last  ")],
            true,
            b"/work/build",
            false,
        );
        assert_eq!(single, b"echo first   last");

        // Escaped trailing space `\ ` is preserved.
        let escaped =
            Commands::default().line(&[command(r"echo keep\ ")], true, b"/work/build", false);
        assert_eq!(escaped, br"echo keep\ ");
    }

    #[test]
    fn posix_relative_working_directories_never_start_with_a_dash() {
        let command = |dir: &str| Invocation::from_shell("touch stamp").in_dir(Some(dir.into()));
        let line = Commands::default().line(&[command("-rf")], true, b"/work/build", false);
        assert_eq!(line, b"cd ./-rf && touch stamp");
        let line = Commands::default().line(&[command("/work/-rf")], true, b"/work/build", false);
        assert_eq!(line, b"cd /work/-rf && touch stamp");
    }

    fn windows() -> Commands {
        Commands::for_windows(br"C:\Windows\System32\cmd.exe")
    }

    fn argv(args: &[&str]) -> Invocation {
        Invocation::from_argv(args.iter().copied().map(BString::from).collect())
    }

    fn rejected(line: &[u8], reason: &str) -> bool {
        let expected = format!(
            "C:\\Windows\\System32\\cmd.exe /D /S /V:OFF /C \"echo wefti: cmd.exe cannot run this command safely because {reason} 1>&2 && exit /b 1\""
        );
        line == expected.as_bytes()
    }

    #[test]
    fn windows_batch_arguments_keep_one_argument_through_call() {
        let commands = windows();
        let line = commands.line(
            &[argv(&["tool.bat", "a & b", "(c)|<d>", "plain"])],
            true,
            b"C:/build",
            false,
        );
        assert_eq!(
            line,
            br#"C:\Windows\System32\cmd.exe /D /S /V:OFF /C "call tool.bat "a & b" "(c)|<d>" plain""#
        );
        let script = commands
            .custom_script(&[argv(&["tool.bat", "100%PATH%"])], b"C:/build", false)
            .unwrap_or_default();
        assert!(
            script
                .windows(b"call tool.bat 100%%%%PATH%%%%".len())
                .any(|part| part == b"call tool.bat 100%%%%PATH%%%%"),
            "{}",
            String::from_utf8_lossy(&script)
        );
    }

    #[test]
    fn windows_rejects_batch_arguments_that_call_would_change() {
        let commands = windows();
        for (arg, reason) in [
            (r#"x" & calc & "y"#, BATCH_ARGUMENT),
            ("a^b", BATCH_ARGUMENT),
            ("a\nb", LINE_BREAK),
            ("a\rb", LINE_BREAK),
            ("a\0b", LINE_BREAK),
        ] {
            let invocation = [argv(&["tool.cmd", arg])];
            let line = commands.line(&invocation, true, b"C:/build", false);
            assert!(
                rejected(&line, reason),
                "{}",
                String::from_utf8_lossy(&line)
            );
            assert_eq!(
                commands.custom_script(&invocation, b"C:/build", false),
                None
            );
        }
        let line = commands.line(
            &[argv(&["tool.cmd", "%CMDCMDLINE%"])],
            false,
            b"C:/build",
            false,
        );
        assert!(
            rejected(&line, BATCH_PERCENT),
            "{}",
            String::from_utf8_lossy(&line)
        );
        assert_eq!(
            commands.line(&[argv(&["tool.cmd", "100%"])], false, b"C:/build", false),
            br#"C:\Windows\System32\cmd.exe /D /S /V:OFF /C "call tool.cmd 100%""#
        );
        let line = commands.line(
            &[argv(&["tool.exe", "a\nb", "x"])],
            false,
            b"C:/build",
            true,
        );
        assert!(
            rejected(&line, LINE_BREAK),
            "{}",
            String::from_utf8_lossy(&line)
        );
    }

    #[test]
    fn windows_rejects_working_directories_that_cmd_would_change() {
        let commands = windows();
        for (dir, reason) in [
            (r#"C:/a" & calc & "b"#, DIRECTORY_QUOTE),
            ("C:/a\r\ncalc", LINE_BREAK),
            ("C:/a\0b", LINE_BREAK),
        ] {
            let invocation = [argv(&["tool.exe", "x"]).in_dir(Some(dir.into()))];
            let line = commands.line(&invocation, true, b"C:/build", false);
            assert!(
                rejected(&line, reason),
                "{}",
                String::from_utf8_lossy(&line)
            );
            assert_eq!(
                commands.custom_script(&invocation, b"C:/build", false),
                None
            );
            let line = commands.in_directory(b"tool.exe", dir.as_bytes());
            assert!(
                rejected(&line, reason),
                "{}",
                String::from_utf8_lossy(&line)
            );
        }
        let line = commands.in_directory(b"tool.exe", b"C:/%PATH%");
        assert!(
            rejected(&line, DIRECTORY_PERCENT),
            "{}",
            String::from_utf8_lossy(&line)
        );
        let line = commands.in_directory(b"tool.exe 50%", b"C:/100%");
        assert!(
            rejected(&line, DIRECTORY_PERCENT),
            "{}",
            String::from_utf8_lossy(&line)
        );
        assert_eq!(
            commands.in_directory(b"tool.exe", b"C:/100%/b"),
            br#"C:\Windows\System32\cmd.exe /D /S /V:OFF /C "cd /D "C:\100%\b" && tool.exe""#
        );
        let invocation = [argv(&["tool.exe", "x"]).in_dir(Some("C:/100%/dir".into()))];
        let script = commands
            .custom_script(&invocation, b"C:/build", false)
            .unwrap_or_default();
        assert!(
            script.starts_with(
                b"@echo off\r\nsetlocal DisableDelayedExpansion\r\ncd /D \"C:\\100%%\\dir\""
            ),
            "{}",
            String::from_utf8_lossy(&script)
        );
    }

    #[test]
    fn windows_odd_quote_arguments_end_outside_the_quoted_region() {
        let commands = windows();
        // `a"b` has an odd number of quotes. Without the caret on the closing
        // quote, `cmd.exe` stays in a quoted region and the `&` in the next
        // argument starts a new command.
        let line = commands.line(
            &[argv(&["echo", r#"a"b"#, r#"x" & calc & "y"#])],
            false,
            b"C:/build",
            false,
        );
        assert_eq!(
            line,
            br#"C:\Windows\System32\cmd.exe /D /S /V:OFF /C "echo "a\"b^" "x\" ^& calc ^& \"y"""#,
            "{}",
            String::from_utf8_lossy(&line)
        );
        assert_eq!(unquoted_operators(&line), 0);
        // An unquoted argument after the odd-quote argument stays one argument.
        let line = commands.line(
            &[argv(&["echo", r#"a"b"#, "x & calc"])],
            false,
            b"C:/build",
            false,
        );
        assert_eq!(unquoted_operators(&line), 0);
        let line = commands.line(
            &[argv(&["tool.exe", r#"a"b"#]), argv(&["echo", "x & calc"])],
            false,
            b"C:/build",
            false,
        );
        assert_eq!(
            line,
            br#"C:\Windows\System32\cmd.exe /D /S /V:OFF /C "tool.exe "a\"b^" && echo "x & calc"""#,
            "{}",
            String::from_utf8_lossy(&line)
        );
        // Arguments with an even number of quotes keep the same form.
        assert_eq!(
            commands.line(&[argv(&["echo", "a & b"])], false, b"C:/build", false),
            br#"C:\Windows\System32\cmd.exe /D /S /V:OFF /C "echo "a & b"""#
        );
    }

    /// Count the operator bytes that `cmd.exe` reads outside a quoted region
    /// and without a caret, after the `/C "` prefix.
    fn unquoted_operators(line: &[u8]) -> usize {
        let prefix = br#"C:\Windows\System32\cmd.exe /D /S /V:OFF /C ""#;
        let script = line
            .strip_prefix(prefix.as_slice())
            .and_then(|rest| rest.strip_suffix(b"\""))
            .unwrap_or(line);
        let mut quoted = false;
        let mut escaped = false;
        let mut count = 0;
        for &byte in script {
            if escaped {
                escaped = false;
            } else if !quoted && byte == b'^' {
                escaped = true;
            } else if byte == b'"' {
                quoted = !quoted;
            } else if !quoted && b"&|<>()".contains(&byte) {
                count += 1;
            }
        }
        assert!(!quoted, "{}", String::from_utf8_lossy(line));
        count
    }

    #[test]
    fn windows_rejects_inline_arguments_that_cmd_would_expand() {
        let commands = windows();
        for invocation in [
            vec![argv(&["echo", "%USERPROFILE%"])],
            vec![argv(&["tool.exe", "%PATH%"]), argv(&["echo", "done"])],
            vec![argv(&["echo", "50%", "100%"])],
        ] {
            let line = commands.line(&invocation, false, b"C:/build", false);
            assert!(
                rejected(&line, ARGUMENT_PERCENT),
                "{}",
                String::from_utf8_lossy(&line)
            );
        }
        // A custom command moves to a batch file, where each `%` is doubled.
        let script = commands
            .custom_script(&[argv(&["echo", "%USERPROFILE%"])], b"C:/build", false)
            .unwrap_or_default();
        assert!(
            script
                .windows(b"echo %%USERPROFILE%%".len())
                .any(|part| part == b"echo %%USERPROFILE%%"),
            "{}",
            String::from_utf8_lossy(&script)
        );
        // One `%` cannot expand, and a program that runs without `cmd.exe`
        // receives its arguments unchanged.
        assert_eq!(
            commands.line(&[argv(&["echo", "100%"])], false, b"C:/build", false),
            br#"C:\Windows\System32\cmd.exe /D /S /V:OFF /C "echo 100%""#
        );
        assert_eq!(
            commands.line(&[argv(&["tool.exe", "%PATH%"])], false, b"C:/build", false),
            b"tool.exe %PATH%"
        );
    }
}
