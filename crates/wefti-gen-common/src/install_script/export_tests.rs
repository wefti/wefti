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
