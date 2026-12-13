//! The stale export file removal that `install(EXPORT)` writes.

use wefti_resolve::{InstallAction, InstallActionKind};

use super::*;

fn export_action(destination: &str, plan: usize, configurations: &[&str]) -> InstallAction {
    InstallAction {
        component: "dev".into(),
        all_components: false,
        exclude_from_all: false,
        destination: destination.into(),
        configurations: configurations.iter().map(|&name| name.into()).collect(),
        kind: InstallActionKind::Export { plan },
        optional: false,
        message: BString::default(),
    }
}

fn render_one(
    action: &InstallAction,
    export_files: &[BString],
) -> Result<String, Box<dyn std::error::Error>> {
    let mut out = BString::default();
    render_action(
        &mut out,
        action,
        &InstallScriptOptions {
            export_files,
            ..InstallScriptOptions::default()
        },
    )?;
    Ok(String::from_utf8(out.to_vec())?)
}

#[test]
fn main_export_file_removes_stale_configuration_files() -> Result<(), Box<dyn std::error::Error>> {
    let files: Vec<BString> = vec![
        "/b/CMakeFiles/Export/0/FooTargets.cmake".into(),
        "/b/CMakeFiles/Export/0/FooTargets-noconfig.cmake".into(),
    ];
    let main = render_one(&export_action("lib/cmake/Foo", 0, &[]), &files)?;
    let installed = "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/lib/cmake/Foo/FooTargets.cmake";
    let expected = format!(
        r#"if(CMAKE_INSTALL_COMPONENT STREQUAL "dev" OR NOT CMAKE_INSTALL_COMPONENT)
  if(EXISTS "{installed}")
    file(DIFFERENT _cmake_export_file_changed FILES
         "{installed}"
         "/b/CMakeFiles/Export/0/FooTargets.cmake")
    if(_cmake_export_file_changed)
      file(GLOB _cmake_old_config_files "$ENV{{DESTDIR}}${{CMAKE_INSTALL_PREFIX}}/lib/cmake/Foo/FooTargets-*.cmake")
      if(_cmake_old_config_files)
        string(REPLACE ";" ", " _cmake_old_config_files_text "${{_cmake_old_config_files}}")
        message(STATUS "Old export file \"{installed}\" will be replaced.  Removing files [${{_cmake_old_config_files_text}}].")
        unset(_cmake_old_config_files_text)
        file(REMOVE ${{_cmake_old_config_files}})
      endif()
      unset(_cmake_old_config_files)
    endif()
    unset(_cmake_export_file_changed)
  endif()
  file(INSTALL DESTINATION "${{CMAKE_INSTALL_PREFIX}}/lib/cmake/Foo" TYPE "FILE" FILES "/b/CMakeFiles/Export/0/FooTargets.cmake")
endif()

"#
    );
    assert_eq!(main, expected);

    // The per-configuration file only installs.
    let configuration = render_one(&export_action("lib/cmake/Foo", 1, &[]), &files)?;
    assert!(!configuration.contains("file(DIFFERENT"), "{configuration}");
    assert!(configuration.contains("FooTargets-noconfig.cmake"));
    Ok(())
}

#[test]
fn absolute_guarded_export_nests_the_removal_in_the_configuration_guard()
-> Result<(), Box<dyn std::error::Error>> {
    // A main file name that holds `-` is still a main file.
    let files: Vec<BString> = vec![
        "/b/CMakeFiles/Export/1/Foo-targets.cmake".into(),
        "/b/CMakeFiles/Export/1/Foo-targets-debug.cmake".into(),
    ];
    let main = render_one(&export_action("/abs/x", 0, &["Debug"]), &files)?;
    assert!(main.contains(
        "  if(CMAKE_INSTALL_CONFIG_NAME MATCHES \"^([Dd][Ee][Bb][Uu][Gg])$\")\n    if(EXISTS \"$ENV{DESTDIR}/abs/x/Foo-targets.cmake\")\n      file(DIFFERENT _cmake_export_file_changed FILES\n"
    ));
    assert!(main.contains(
        "\n        file(GLOB _cmake_old_config_files \"$ENV{DESTDIR}/abs/x/Foo-targets-*.cmake\")\n"
    ));
    assert!(main.contains(
        "\n      unset(_cmake_export_file_changed)\n    endif()\n    file(INSTALL DESTINATION \"/abs/x\""
    ));
    let configuration = render_one(&export_action("/abs/x", 1, &["Debug"]), &files)?;
    assert!(!configuration.contains("file(DIFFERENT"), "{configuration}");
    Ok(())
}

#[test]
fn special_characters_in_an_export_path_stay_literal() -> Result<(), Box<dyn std::error::Error>> {
    let files: Vec<BString> = vec![
        r#"/b/$o"q\/F[o]o?*$y.cmake"#.into(),
        r#"/b/$o"q\/F[o]o?*$y-noconfig.cmake"#.into(),
    ];
    let main = render_one(&export_action(r#"lib/d[a]?*"x/${V}"#, 0, &[]), &files)?;
    // `"` and `\` cannot end an argument. `${V}` expands at install time, as
    // in the `file(INSTALL)` line. The stem and the build file are literal.
    let installed = r#"$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/lib/d[a]?*\"x/${V}/F[o]o?*\$y.cmake"#;
    let expected = format!(
        r#"if(CMAKE_INSTALL_COMPONENT STREQUAL "dev" OR NOT CMAKE_INSTALL_COMPONENT)
  if(EXISTS "{installed}")
    file(DIFFERENT _cmake_export_file_changed FILES
         "{installed}"
         "/b/\$o\"q\\/F[o]o?*\$y.cmake")
    if(_cmake_export_file_changed)
      file(GLOB _cmake_old_config_files "$ENV{{DESTDIR}}${{CMAKE_INSTALL_PREFIX}}/lib/d[[]a[]][?][*]\"x/${{V}}/F[[]o[]]o[?][*]\$y-*.cmake")
      if(_cmake_old_config_files)
        string(REPLACE ";" ", " _cmake_old_config_files_text "${{_cmake_old_config_files}}")
        message(STATUS "Old export file \"{installed}\" will be replaced.  Removing files [${{_cmake_old_config_files_text}}].")
        unset(_cmake_old_config_files_text)
        file(REMOVE ${{_cmake_old_config_files}})
      endif()
      unset(_cmake_old_config_files)
    endif()
    unset(_cmake_export_file_changed)
  endif()
  file(INSTALL DESTINATION "${{CMAKE_INSTALL_PREFIX}}/lib/d[a]?*\"x/${{V}}" TYPE "FILE" FILES "/b/$o\"q\/F[o]o?*$y.cmake")
endif()

"#
    );
    assert_eq!(main, expected);
    Ok(())
}

/// Return the script text outside quoted arguments, or `None` if a quoted
/// argument does not end.
fn unquoted_text(script: &str) -> Option<String> {
    let mut out = String::new();
    let mut quoted = false;
    let mut chars = script.chars();
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '\\') => {
                chars.next()?;
            }
            (_, '"') => quoted = !quoted,
            (false, c) => out.push(c),
            (true, _) => {}
        }
    }
    (!quoted).then_some(out)
}

#[test]
fn a_quote_in_an_export_path_cannot_add_script_code() -> Result<(), Box<dyn std::error::Error>> {
    // Each value tries to end its argument and call `file(REMOVE_RECURSE)`.
    let attack = r#"x\") file(REMOVE_RECURSE "/") message("$"#;
    let file = format!("/b/CMakeFiles/Export/0/{attack}.cmake");
    let files: Vec<BString> = vec![file.as_str().into()];
    for destination in [attack, "lib/cmake"] {
        let script = render_one(&export_action(destination, 0, &[]), &files)?;
        let code = unquoted_text(&script).ok_or("a quoted argument does not end")?;
        assert!(!code.contains("REMOVE_RECURSE"), "{script}");
        assert!(
            code.contains("file(REMOVE ${_cmake_old_config_files})"),
            "{script}"
        );
    }
    Ok(())
}

#[test]
fn a_list_separator_in_an_export_path_skips_the_stale_file_removal()
-> Result<(), Box<dyn std::error::Error>> {
    let files: Vec<BString> = vec![
        "/b/CMakeFiles/Export/0/Foo;Targets.cmake".into(),
        "/b/CMakeFiles/Export/0/FooTargets.cmake".into(),
    ];
    // `file(REMOVE)` would split each found path at `;` and remove the parts.
    for (destination, plan) in [("lib;/etc", 1), ("lib/cmake", 0)] {
        let main = render_one(&export_action(destination, plan, &[]), &files)?;
        assert!(!main.contains("file(GLOB"), "{main}");
        assert!(main.starts_with(
            "if(CMAKE_INSTALL_COMPONENT STREQUAL \"dev\" OR NOT CMAKE_INSTALL_COMPONENT)\n  file(INSTALL DESTINATION "
        ), "{main}");
    }
    Ok(())
}

#[test]
fn raw_content_escapes_only_the_bytes_that_end_an_argument() {
    let cases: &[(&[u8], &[u8])] = &[
        (
            b"lib/${CMAKE_INSTALL_CONFIG_NAME}",
            b"lib/${CMAKE_INSTALL_CONFIG_NAME}",
        ),
        (br"q\x.txt", br"q\x.txt"),
        (br"a\\b", br"a\\b"),
        (br#"a"b"#, br#"a\"b"#),
        (br#"a\"b"#, br#"a\\\"b"#),
        (br#"a\\"b"#, br#"a\\\\\"b"#),
        (br"end\", br"end\\"),
        (br"end\\", br"end\\\\"),
    ];
    for (value, expected) in cases {
        let mut out = Vec::new();
        raw_content(&mut out, value);
        assert_eq!(out.as_slice(), *expected, "{}", value.escape_ascii());
        let quoted = format!("\"{}\"", String::from_utf8_lossy(&out));
        assert_eq!(
            unquoted_text(&quoted).as_deref(),
            Some(""),
            "{}",
            value.escape_ascii()
        );
    }
}
