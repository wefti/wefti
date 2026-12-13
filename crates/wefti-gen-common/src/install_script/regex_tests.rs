//! `PATTERN` and `REGEX` values of `install(DIRECTORY)` in `cmake_install.cmake`.

use wefti_resolve::{InstallAction, InstallActionKind};

use super::*;

/// Render one `install(DIRECTORY)` action with `options`.
fn render_directory(options: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    let mut out = BString::default();
    render_action(
        &mut out,
        &InstallAction {
            component: BString::default(),
            all_components: true,
            exclude_from_all: false,
            destination: "share".into(),
            configurations: Vec::new(),
            kind: InstallActionKind::Directory {
                dirs: vec!["/src/d".into()],
                options: options.iter().map(|option| (*option).into()).collect(),
            },
            optional: false,
            message: BString::default(),
        },
        &InstallScriptOptions::default(),
    )?;
    Ok(String::from_utf8(out.to_vec())?)
}

/// Read the double-quoted CMake argument at the start of `text`, and return
/// its value and the rest of `text`.
fn quoted_argument(text: &str) -> Option<(String, &str)> {
    let mut chars = text.strip_prefix('"')?.char_indices();
    let mut value = String::new();
    while let Some((index, char)) = chars.next() {
        match char {
            '"' => return Some((value, text.get(index + 2..)?)),
            '\\' => value.push(chars.next()?.1),
            _ => value.push(char),
        }
    }
    None
}

#[test]
fn a_quote_in_a_pattern_or_regex_cannot_end_the_argument() -> Result<(), Box<dyn std::error::Error>>
{
    let injection = r#"a") execute_process(COMMAND id) message(""#;
    // The option, its value, the argument in the script, and the regular
    // expression that the argument gives.
    let cases = [
        (
            "REGEX",
            injection,
            r#""a\") execute_process(COMMAND id) message(\"""#,
            injection,
        ),
        (
            "REGEX",
            r#"[a") x]\"\"#,
            r#""[a\") x]\\\"\\""#,
            r#"[a") x]\"\"#,
        ),
        (
            "PATTERN",
            injection,
            r#""/a\"\\) execute_process\\(COMMAND id\\) message\\(\"$""#,
            r#"/a"\) execute_process\(COMMAND id\) message\("$"#,
        ),
        (
            "PATTERN",
            r#"[a")]x\"y\\"#,
            r#""/[a\")]x\"y\\\\$""#,
            r#"/[a")]x"y\\$"#,
        ),
    ];
    for (option, value, written, regex) in cases {
        let out = render_directory(&[option, value])?;
        // `PATTERN` becomes an unquoted `REGEX`, as in CMake 4.5.1.
        let keyword = if option == "PATTERN" {
            "REGEX"
        } else {
            "\"REGEX\""
        };
        let head = format!("FILES \"/src/d\" {keyword} ");
        let (_, argument) = out
            .split_once(&head)
            .ok_or_else(|| format!("missing {head} in:\n{out}"))?;
        assert!(argument.starts_with(written), "{option} {value}:\n{out}");
        // The argument ends after the whole value, and so does the command.
        let (parsed, rest) = quoted_argument(argument).ok_or("unterminated argument")?;
        assert_eq!(parsed, regex, "{option} {value}:\n{out}");
        assert_eq!(rest, ")\n", "{option} {value}:\n{out}");
    }
    Ok(())
}
