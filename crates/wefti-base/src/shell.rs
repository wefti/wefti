//! Argument quoting for POSIX shells, Windows command lines, and CMake.

use crate::BString;

/// Quote a POSIX shell word if it is empty or contains bytes that need quoting.
#[must_use]
pub fn quote(arg: &[u8]) -> BString {
    if !arg.is_empty()
        && arg
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(b))
    {
        return arg.into();
    }
    quote_always(arg)
}

/// Put a POSIX shell word in single quotes and escape embedded single quotes.
#[must_use]
pub fn quote_always(arg: &[u8]) -> BString {
    let mut result = BString::from("'");
    for &byte in arg {
        if byte == b'\'' {
            result.extend_from_slice(b"'\\''");
        } else {
            result.push(byte);
        }
    }
    result.push(b'\'');
    result
}

/// Append a double-quoted CMake argument. Escape backslashes, quotes, and dollar signs.
pub fn cmake_quote(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(b'"');
    cmake_quoted_content(out, bytes);
    out.push(b'"');
}

/// Escape bytes for the inside of a double-quoted CMake argument.
pub fn cmake_quoted_content(out: &mut Vec<u8>, bytes: &[u8]) {
    for &byte in bytes {
        if matches!(byte, b'\\' | b'"' | b'$') {
            out.push(b'\\');
        }
        out.push(byte);
    }
}

/// Append one argument using Microsoft command-line quoting.
pub fn windows_argument(word: &[u8], out: &mut Vec<u8>, force_quote: bool) {
    if !force_quote && !word.is_empty() && !word.iter().any(|b| matches!(b, b' ' | b'\t' | b'"')) {
        out.extend_from_slice(word);
        return;
    }
    out.push(b'"');
    let mut slashes = 0;
    for &byte in word {
        if byte == b'\\' {
            slashes += 1;
        } else {
            let count = if byte == b'"' {
                2 * slashes + 1
            } else {
                slashes
            };
            out.extend(std::iter::repeat_n(b'\\', count));
            slashes = 0;
            out.push(byte);
        }
    }
    out.extend(std::iter::repeat_n(b'\\', 2 * slashes));
    out.push(b'"');
}

const CMD_SPECIAL: &[u8] = b"<>&|^()";

/// Append an argument for an external command in `cmd.exe`.
///
/// `cmd.exe` does not read `\"` as an escaped quote, so each `"` opens or closes
/// its quoted region. A caret escapes each special byte outside that region, and
/// the argument ends outside it, so an argument cannot start a new command. A
/// carriage return, line feed, or NUL cannot reach the program through `cmd.exe`,
/// so each one becomes a space.
pub fn cmd_argument(word: &[u8], out: &mut Vec<u8>) {
    let word: Vec<u8> = word
        .iter()
        .map(|&byte| {
            if matches!(byte, b'\r' | b'\n' | 0) {
                b' '
            } else {
                byte
            }
        })
        .collect();
    let mut argument = Vec::new();
    let quote = word.iter().any(|byte| CMD_SPECIAL.contains(byte));
    windows_argument(&word, &mut argument, quote);
    let last = argument.len().saturating_sub(1);
    let mut quoted = false;
    for (index, byte) in argument.into_iter().enumerate() {
        let closes_outside = byte == b'"' && index == last && !quoted;
        if !quoted && (CMD_SPECIAL.contains(&byte) || closes_outside) {
            out.push(b'^');
        } else if byte == b'"' {
            quoted = !quoted;
        }
        out.push(byte);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_cmake_arguments() {
        let mut out = b"set(VAR ".to_vec();
        cmake_quote(&mut out, b"\\\"$\"\xff");
        assert_eq!(out, b"set(VAR \"\\\\\\\"\\$\\\"\xff\"");
    }

    #[test]
    fn quotes_windows_arguments() {
        for (word, forced, expected) in [
            (b"plain".as_slice(), false, b"plain".as_slice()),
            (b"plain", true, br#""plain""#),
            (b"", false, br#""""#),
            (
                br"C:\MSVC Tools\cl.exe",
                false,
                br#""C:\MSVC Tools\cl.exe""#,
            ),
            (br"C:\100% complete\", false, br#""C:\100% complete\\""#),
            (br#"a\"b"#, false, br#""a\\\"b""#),
            (b"a\tb", false, b"\"a\tb\""),
        ] {
            let mut out = b" ".to_vec();
            windows_argument(word, &mut out, forced);
            assert_eq!(out.strip_prefix(b" "), Some(expected));
        }
    }

    fn after_cmd_exe(line: &[u8]) -> Result<Vec<u8>, &'static str> {
        let mut text = Vec::new();
        let mut quoted = false;
        let mut bytes = line.iter();
        while let Some(&byte) = bytes.next() {
            match byte {
                b'\r' | b'\n' | 0 => return Err("line end"),
                b'"' => quoted = !quoted,
                b'^' if !quoted => {
                    text.push(*bytes.next().ok_or("caret at the end")?);
                    continue;
                }
                b'<' | b'>' | b'&' | b'|' if !quoted => return Err("command operator"),
                _ => {}
            }
            text.push(byte);
        }
        if quoted { Err("open quote") } else { Ok(text) }
    }

    #[test]
    fn cmd_arguments_reach_the_program_unchanged() {
        let words: [&[u8]; 14] = [
            b"plain",
            b"a b",
            b"a&b",
            b"",
            br#"a"&calc"#,
            br#"a"b"#,
            br#"a"b"c"#,
            br#"x"|y"z&w"#,
            br#"a"b\"#,
            br#"say "hi" > out & del *"#,
            b"^caret(x)",
            br#""&"#,
            br#"C:\Program Files\"#,
            br#"\"&calc"#,
        ];
        let mut line = b"tool.exe".to_vec();
        for word in words {
            line.push(b' ');
            cmd_argument(word, &mut line);
        }
        let view = after_cmd_exe(&line)
            .unwrap_or_else(|problem| panic!("{problem}: {}", line.escape_ascii()));
        let mut expected = vec![BString::from("tool.exe")];
        expected.extend(words.iter().map(|word| BString::from(*word)));
        assert_eq!(crate::cmdline::split_windows(&view), expected);
    }

    #[test]
    fn cmd_arguments_replace_line_ends() {
        let mut line = b"tool.exe ".to_vec();
        cmd_argument(b"a\r\n&calc\0b", &mut line);
        let view = after_cmd_exe(&line)
            .unwrap_or_else(|problem| panic!("{problem}: {}", line.escape_ascii()));
        let expected: Vec<BString> = ["tool.exe", "a  &calc b"].map(BString::from).into();
        assert_eq!(crate::cmdline::split_windows(&view), expected);
    }

    #[test]
    fn cmd_arguments_without_quotes_keep_cmake_quoting() {
        for (word, expected) in [
            (b"plain".as_slice(), b"plain".as_slice()),
            (b"a b", br#""a b""#),
            (b"a&b", br#""a&b""#),
            (b"(x)|y", br#""(x)|y""#),
            (b"", br#""""#),
        ] {
            let mut out = Vec::new();
            cmd_argument(word, &mut out);
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn quotes_shell_words_without_changing_their_bytes() {
        assert_eq!(quote(b"a@b+z-1:/x"), "a@b+z-1:/x");
        assert_eq!(quote_always(b"a@b"), "'a@b'");
        assert_eq!(quote(b""), "''");
        assert_eq!(quote(b"a'b"), "'a'\\''b'");
        assert_eq!(quote(b"\xff"), BString::from(b"'\xff'".as_slice()));
    }
}
