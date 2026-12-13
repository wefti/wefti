use super::*;

fn assert_generation_finished(host: &PureHost) {
    let stdout = host.stream_bytes(Stream::Stdout);
    assert!(stdout.to_string().contains("-- Generating done"));
    assert!(
        !stdout
            .to_string()
            .contains("-- Build files have been written")
    );
    for path in ["build.ninja", "cmake_install.cmake", "CMakeCache.txt"] {
        assert!(
            host.metadata(
                Path::new("/work/out").join(path).as_path(),
                wefti_host::Follow::Yes
            )
            .is_ok(),
            "{path}"
        );
    }
}

#[test]
fn install_export_errors_follow_directory_order() {
    let host = project_host();
    host.seed_file(
        Path::new("/work/CMakeLists.txt"),
        br#"
cmake_minimum_required(VERSION 4.5)
project(Example NONE)
install(EXPORT Standard DESTINATION lib)
add_subdirectory(child)
install(EXPORT_ANDROID_MK Android DESTINATION lib)
install(PACKAGE_INFO Example EXPORT Package)
install(SBOM Example EXPORTS Document)
"#,
    )
    .unwrap();
    host.seed_file(
        Path::new("/work/child/CMakeLists.txt"),
        b"install(EXPORT Child DESTINATION lib)\n",
    )
    .unwrap();
    assert_eq!(
        invoke(&host, &["cmake", "-S", ".", "-B", "out", "-G", "Ninja"]),
        1
    );
    let stderr = String::from_utf8(host.stream_bytes(Stream::Stderr).to_vec()).unwrap();
    let errors: Vec<_> = stderr
        .lines()
        .filter(|line| line.starts_with("CMake Error:"))
        .collect();
    assert_eq!(
        errors,
        [
            r#"CMake Error: INSTALL(EXPORT) given unknown export "Standard""#,
            r#"CMake Error: INSTALL(EXPORT_ANDROID_MK) given unknown export "Android""#,
            r#"CMake Error: INSTALL(PACKAGE_INFO) given unknown export "Package""#,
            r#"CMake Error: INSTALL(EXPORT) given unknown export "Child""#,
        ]
    );
    assert_generation_finished(&host);
}

/// Seed a fake `CXX` toolchain. `information` is the content of
/// `CMakeCXXInformation.cmake`.
fn seed_fake_cxx(host: &PureHost, information: &str) {
    let modules = Path::new("/usr/local/share/cmake-4.5/Modules");
    for (name, contents) in [
        (
            "CMakeDetermineCXXCompiler.cmake",
            r#"file(WRITE "${CMAKE_PLATFORM_INFO_DIR}/CMakeCXXCompiler.cmake" "set(CMAKE_CXX_COMPILER /bin/c++)\nset(CMAKE_CXX_COMPILER_LOADED 1)\nset(CMAKE_CXX_SOURCE_FILE_EXTENSIONS cxx)\n")"#,
        ),
        ("CMakeCXXInformation.cmake", information),
        (
            "CMakeTestCXXCompiler.cmake",
            "set(CMAKE_CXX_COMPILER_WORKS TRUE)",
        ),
    ] {
        host.seed_file(&modules.join(name), contents.as_bytes())
            .unwrap();
    }
    host.seed_file(Path::new("/bin/c++"), b"").unwrap();
}

#[test]
fn single_config_install_export_guards_the_configuration_file() {
    for (build_type, file, pattern) in [
        (None, "Targets-noconfig.cmake", "^()$"),
        (
            Some("-DCMAKE_BUILD_TYPE=Release"),
            "Targets-release.cmake",
            "^([Rr][Ee][Ll][Ee][Aa][Ss][Ee])$",
        ),
    ] {
        let host = project_host();
        seed_fake_cxx(
            &host,
            r#"set(CMAKE_CXX_INFORMATION_LOADED 1)
set(CMAKE_CXX_COMPILE_OBJECT "<CMAKE_CXX_COMPILER> <FLAGS> -c <SOURCE> -o <OBJECT>")
set(CMAKE_CXX_CREATE_STATIC_LIBRARY "<CMAKE_AR> qc <TARGET> <OBJECTS>")"#,
        );
        for (name, contents) in [
            ("/work/a.cxx", "int f() { return 0; }"),
            (
                "/work/CMakeLists.txt",
                r#"cmake_minimum_required(VERSION 4.5)
project(Guard CXX)
add_library(foo STATIC a.cxx)
install(TARGETS foo EXPORT Targets ARCHIVE DESTINATION lib)
install(EXPORT Targets DESTINATION lib/cmake/Guard)
"#,
            ),
        ] {
            host.seed_file(Path::new(name), contents.as_bytes())
                .unwrap();
        }
        let mut args = vec!["cmake", "-S", ".", "-B", "out", "-G", "Ninja"];
        args.extend(build_type);
        let code = invoke(&host, &args);
        assert_eq!(code, 0, "{}", host.stream_bytes(Stream::Stderr));
        let script = host
            .read(
                Path::new("/work/out/cmake_install.cmake"),
                ReadRange::All { limit: 1 << 20 },
            )
            .unwrap();
        let script = BString::from(script).to_string();
        // CMake installs the configuration file only for its configuration, so
        // `cmake --install out --config Debug` skips `Targets-noconfig.cmake`.
        let lines: Vec<_> = script.lines().collect();
        let install = lines
            .iter()
            .position(|line| line.contains(&format!("/{file}\"")))
            .unwrap();
        assert_eq!(
            lines.get(install - 1..=install + 1).unwrap(),
            [
                format!("  if(CMAKE_INSTALL_CONFIG_NAME MATCHES \"{pattern}\")").as_str(),
                lines[install],
                "  endif()",
            ],
            "{script}"
        );
        assert!(lines[install].starts_with("    file(INSTALL "), "{script}");
    }
}

#[test]
fn ninja_reports_each_target_with_a_missing_scoped_compile_rule() {
    let host = project_host();
    seed_fake_cxx(
        &host,
        r#"set(CMAKE_CXX_INFORMATION_LOADED 1)
set(CMAKE_CXX_COMPILE_OBJECT "<CMAKE_CXX_COMPILER> <FLAGS> -c <SOURCE> -o <OBJECT>")"#,
    );
    for (name, contents) in [
        ("/work/a.cxx", "int main() { return 0; }"),
        ("/work/b.cxx", "void second() {}"),
        ("/work/lang/CMakeLists.txt", "enable_language(CXX)"),
        (
            "/work/CMakeLists.txt",
            r#"
cmake_minimum_required(VERSION 4.5)
cmake_policy(SET CMP0220 OLD)
project(Scoped NONE)
add_subdirectory(lang)
add_executable(first a.cxx b.cxx)
add_executable(second a.cxx)
"#,
        ),
    ] {
        host.seed_file(Path::new(name), contents.as_bytes())
            .unwrap();
    }
    let code = invoke(&host, &["cmake", "-S", ".", "-B", "out", "-G", "Ninja"]);
    let stderr = host.stream_bytes(Stream::Stderr).to_string();
    assert_eq!(code, 1, "{stderr}");
    assert_eq!(
        stderr
            .matches("Missing variable is:\nCMAKE_CXX_COMPILE_OBJECT\n")
            .count(),
        2,
        "{stderr}"
    );
    assert_generation_finished(&host);
}

#[test]
fn configure_saves_a_new_cache_before_a_resolver_error() {
    let host = project_host();
    host.seed_file(
        Path::new("/work/CMakeLists.txt"),
        b"cmake_minimum_required(VERSION 4.5)\nproject(Example NONE)\nset(SAVED yes CACHE STRING \"Saves before generation\")\nadd_executable(app missing.c)\n",
    )
    .unwrap();
    assert_eq!(
        invoke(&host, &["cmake", "-S", ".", "-B", "out", "-G", "Ninja"]),
        1
    );
    let cache = host
        .read(
            Path::new("/work/out/CMakeCache.txt"),
            ReadRange::All { limit: 16384 },
        )
        .unwrap();
    let cache = BString::from(cache).to_string();
    assert!(cache.contains("SAVED:STRING=yes\n"));
    assert!(cache.contains("CMAKE_NUMBER_OF_MAKEFILES:INTERNAL=1\n"));
    assert!(
        host.stream_bytes(Stream::Stderr)
            .to_string()
            .contains("CMake Generate step failed.")
    );
}

#[test]
fn configure_saves_the_cache_when_codegen_name_is_reserved() {
    let host = project_host();
    host.seed_file(
        Path::new("/work/CMakeLists.txt"),
        b"cmake_minimum_required(VERSION 4.5)\nproject(Example NONE)\nadd_custom_target(codegen)\n",
    )
    .unwrap();
    assert_eq!(
        invoke(&host, &["cmake", "-S", ".", "-B", "out", "-G", "Ninja"]),
        1
    );
    let cache = host
        .read(
            Path::new("/work/out/CMakeCache.txt"),
            ReadRange::All { limit: 16384 },
        )
        .unwrap();
    assert!(
        BString::from(cache)
            .to_string()
            .contains("CMAKE_NUMBER_OF_MAKEFILES:INTERNAL=1\n")
    );
    assert!(
        host.stream_bytes(Stream::Stderr)
            .to_string()
            .contains(r#"The target name "codegen" is reserved."#)
    );
}

#[test]
fn reconfigure_preserves_removal_of_extra_generator_cache_entry() {
    let host = project_host();
    host.seed_file(
        Path::new("/work/CMakeLists.txt"),
        b"cmake_minimum_required(VERSION 4.5)\nproject(Example NONE)\n",
    )
    .unwrap();
    let args = ["cmake", "-S", ".", "-B", "out", "-G", "Ninja"];
    let extra_generator = b"CMAKE_EXTRA_GENERATOR";
    let load_cache = || crate::cache::load(host.as_ref(), Path::new("/work/out")).unwrap();
    assert_eq!(invoke(&host, &args), 0);
    assert!(load_cache().contains(extra_generator));

    let mut unset_args = args.to_vec();
    unset_args.push("-UCMAKE_EXTRA_GENERATOR");
    assert_eq!(invoke(&host, &unset_args), 0);
    assert!(!load_cache().contains(extra_generator));

    assert_eq!(invoke(&host, &args), 0);
    assert!(!load_cache().contains(extra_generator));
}

/// Seed fake `C` and `OBJC` toolchains whose compiler files share `m` as the
/// CMake 4.5.1 templates do. Each compiler test loads its compiler file again.
fn seed_fake_c_objc(host: &PureHost) {
    let modules = Path::new("/usr/local/share/cmake-4.5/Modules");
    let compiler_file = |lang: &str, body: &str| {
        format!(
            "file(WRITE \"${{CMAKE_PLATFORM_INFO_DIR}}/CMake{lang}Compiler.cmake\" \"{body}\")\n"
        )
    };
    let retest = |lang: &str| {
        format!(
            "set(CMAKE_{lang}_COMPILER_WORKS TRUE)\n\
             include(\"${{CMAKE_PLATFORM_INFO_DIR}}/CMake{lang}Compiler.cmake\")\n"
        )
    };
    let information = |lang: &str| {
        format!(
            "set(CMAKE_{lang}_INFORMATION_LOADED 1)\n\
             set(CMAKE_{lang}_COMPILE_OBJECT \"<CMAKE_{lang}_COMPILER> <FLAGS> -c <SOURCE> -o <OBJECT>\")\n"
        )
    };
    let c = compiler_file(
        "C",
        r"set(CMAKE_C_COMPILER /bin/cc)\nset(CMAKE_C_COMPILER_LOADED 1)\nset(CMAKE_C_COMPILER_ID_RUN 1)\nset(CMAKE_C_SOURCE_FILE_EXTENSIONS c;m)\n",
    );
    let objc = compiler_file(
        "OBJC",
        r"set(CMAKE_OBJC_COMPILER /bin/cc)\nset(CMAKE_OBJC_COMPILER_LOADED 1)\nset(CMAKE_OBJC_COMPILER_ID_RUN 1)\nset(CMAKE_OBJC_SOURCE_FILE_EXTENSIONS m)\nif(CMAKE_C_COMPILER_ID_RUN)\n  list(REMOVE_ITEM CMAKE_C_SOURCE_FILE_EXTENSIONS m)\nendif()\n",
    );
    for (name, contents) in [
        ("CMakeDetermineCCompiler.cmake", c),
        ("CMakeDetermineOBJCCompiler.cmake", objc),
        ("CMakeCInformation.cmake", information("C")),
        ("CMakeOBJCInformation.cmake", information("OBJC")),
        ("CMakeTestCCompiler.cmake", retest("C")),
        ("CMakeTestOBJCCompiler.cmake", retest("OBJC")),
    ] {
        host.seed_file(&modules.join(name), contents.as_bytes())
            .unwrap();
    }
    host.seed_file(Path::new("/bin/cc"), b"").unwrap();
}

#[test]
fn a_later_language_of_one_call_takes_a_shared_extension() {
    // CMake 4.5.1 reads `CMAKE_<LANG>_SOURCE_FILE_EXTENSIONS` after the
    // information file and before the compiler test, and a later language
    // takes the extension. `project(P C OBJC)` thus compiles `m.m` as `OBJC`,
    // although the C compiler test gives `m` back to `C` for a moment.
    for languages in ["C OBJC", "OBJC C"] {
        let host = project_host();
        seed_fake_c_objc(&host);
        host.seed_file(
            Path::new("/work/CMakeLists.txt"),
            format!(
                "cmake_minimum_required(VERSION 4.5)\nproject(P {languages})\n\
                 add_library(l OBJECT m.m)\n\
                 get_source_file_property(lang m.m LANGUAGE)\n\
                 message(STATUS \"m.m=${{lang}}\")\n"
            )
            .as_bytes(),
        )
        .unwrap();
        host.seed_file(Path::new("/work/m.m"), b"").unwrap();
        let code = invoke(&host, &["cmake", "-S", ".", "-B", "out", "-G", "Ninja"]);
        let stdout = host.stream_bytes(Stream::Stdout).to_string();
        assert_eq!(code, 0, "{}", host.stream_bytes(Stream::Stderr));
        assert!(stdout.contains("-- m.m=OBJC\n"), "{languages}: {stdout}");
    }
}

#[test]
fn a_missing_link_target_fails_after_the_generators_write_their_files() {
    // CMake 4.5.1 reports the missing target in the generate step and goes on.
    // The Ninja generator then writes no `build.ninja`. The Makefile generator
    // writes its files.
    for (generator, written, not_written) in [
        ("Ninja", &["cmake_install.cmake"][..], &["build.ninja"][..]),
        (
            "Unix Makefiles",
            &["cmake_install.cmake", "Makefile"][..],
            &[][..],
        ),
    ] {
        let host = project_host();
        seed_fake_cxx(
            &host,
            r#"set(CMAKE_CXX_INFORMATION_LOADED 1)
set(CMAKE_CXX_COMPILE_OBJECT "<CMAKE_CXX_COMPILER> <FLAGS> -c <SOURCE> -o <OBJECT>")
set(CMAKE_CXX_CREATE_STATIC_LIBRARY "<CMAKE_AR> qc <TARGET> <OBJECTS>")"#,
        );
        for (name, contents) in [
            ("/work/a.cxx", "int f() { return 0; }"),
            (
                "/work/CMakeLists.txt",
                "cmake_minimum_required(VERSION 4.5)\nproject(Missing CXX)\n\
                 add_library(a STATIC a.cxx)\n\
                 target_link_libraries(a PRIVATE Foo::Bar)\n",
            ),
        ] {
            host.seed_file(Path::new(name), contents.as_bytes())
                .unwrap();
        }
        let code = invoke(&host, &["cmake", "-S", ".", "-B", "out", "-G", generator]);
        let stderr = host.stream_bytes(Stream::Stderr).to_string();
        let stdout = host.stream_bytes(Stream::Stdout).to_string();
        assert_eq!(code, 1, "{generator}: {stderr}");
        assert_eq!(
            stderr.matches("but the target was not found.").count(),
            1,
            "{generator}: {stderr}"
        );
        assert!(
            stderr.ends_with(
                "CMake Generate step failed.  Build files cannot be regenerated correctly.\n"
            ),
            "{generator}: {stderr}"
        );
        assert!(
            stdout.contains("-- Generating done ("),
            "{generator}: {stdout}"
        );
        let exists = |path: &str| {
            host.metadata(&Path::new("/work/out").join(path), wefti_host::Follow::Yes)
                .is_ok()
        };
        for path in written {
            assert!(exists(path), "{generator}: {path}");
        }
        for path in not_written {
            assert!(!exists(path), "{generator}: {path}");
        }
    }
}
