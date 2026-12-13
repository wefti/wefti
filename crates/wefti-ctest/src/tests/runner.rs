use std::error::Error;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use wefti_base::BString;
use wefti_host::{Host, HostError, HostResult, ProcessResult, PureHost, RunOutput, Stream, path};
use wefti_json::Value;

use crate::{discovery, main, state};

type TestResult = Result<(), Box<dyn Error>>;

fn tree(script: &str) -> HostResult<Arc<PureHost>> {
    let host = Arc::new(PureHost::default());
    host.seed_file(Path::new("/work/CTestTestfile.cmake"), script.as_bytes())?;
    Ok(host)
}

fn invoke(host: &Arc<PureHost>, args: &[&str]) -> i32 {
    let argv: Vec<_> = std::iter::once("ctest")
        .chain(args.iter().copied())
        .map(BString::from)
        .collect();
    main(&argv, host.clone())
}

fn output(status: ProcessResult, stdout: &[u8]) -> RunOutput {
    RunOutput {
        results: vec![status],
        stdout: stdout.to_vec(),
        stderr: Vec::new(),
    }
}

#[test]
fn reports_the_text_version_after_options() {
    let host = Arc::new(PureHost::default());
    assert_eq!(invoke(&host, &["--quiet", "--version"]), 0);
    assert_eq!(
        host.stream_bytes(Stream::Stdout),
        concat!(
            "ctest version 4.5.1\nwefti ",
            env!("CARGO_PKG_VERSION"),
            "\n"
        )
    );
}

#[test]
fn evaluates_generated_test_includes() -> TestResult {
    let host = tree("include(\"/work/test_include.cmake\")\n")?;
    host.seed_file(
        Path::new("/work/test_include.cmake"),
        br#"
        function(register prefix)
            execute_process(COMMAND list-cases OUTPUT_VARIABLE cases)
            string(STRIP "${cases}" cases)
            foreach(case IN LISTS cases)
                add_test("${prefix}-${case}" run-case "${case}")
                set_tests_properties("${prefix}-${case}" PROPERTIES LABELS included)
            endforeach()
        endfunction()
        register(generated)
    "#,
    )?;
    host.set_command_handler(|_, request, _| {
        assert_eq!(request.pipeline[0].program, "list-cases");
        Ok(output(ProcessResult::Exited(0), b"one;two\n"))
    })?;
    assert_eq!(invoke(&host, &["-N", "-L", "^included$"]), 0);
    let stdout = String::from_utf8(host.stream_bytes(Stream::Stdout).to_vec())?;
    assert!(stdout.contains("Test #1: generated-one"));
    assert!(stdout.contains("Test #2: generated-two"));
    Ok(())
}

#[test]
fn discovers_tests_in_show_only_mode() -> TestResult {
    let host = tree(
        r#"
        discover_tests(
            COMMAND test-binary base
            DISCOVERY_ARGS --list
            DISCOVERY_MATCH "case:([0-9]+)"
            DISCOVERY_PROPERTIES ENVIRONMENT "TYPE=listing"
            TEST_NAME [[case-\1]]
            TEST_ARGS [[--id=\1]] [[\0]]
            TEST_PROPERTIES LABELS [[group-\1]]
            BUILD_DEPENDS /work/bin
            TEST_LIST names
        )
        foreach(test IN LISTS names)
            set_tests_properties("${test}" PROPERTIES RESOURCE_LOCK db)
        endforeach()
    "#,
    )?;
    host.set_command_handler(|_, request, _| {
        assert_eq!(request.pipeline[0].program, "test-binary");
        assert_eq!(request.pipeline[0].args, ["base", "--list"]);
        assert_eq!(request.env, [("TYPE".into(), "listing".into())]);
        Ok(output(
            ProcessResult::Exited(0),
            b"case:3\r\nnoise case:4\ncase:8\n",
        ))
    })?;
    let tests = discovery::load(host.clone(), Path::new("/work"), None)?;
    assert_eq!(tests.len(), 2);
    assert_eq!(tests[0].name, "case-3");
    assert_eq!(tests[0].command.args, ["base", "--id=3", "case:3"]);
    assert_eq!(tests[0].list(b"LABELS"), ["group-3"]);
    assert_eq!(
        tests[0].property(b"_CMAKE_TEST_BUILD_DEPENDS"),
        b"/work/bin"
    );
    assert_eq!(tests[1].property(b"RESOURCE_LOCK"), b"db");
    assert_eq!(invoke(&host, &["--show-only=json-v1"]), 0);
    let stdout = host.stream_bytes(Stream::Stdout);
    let json = wefti_json::parse(&stdout, &Default::default())?;
    assert!(matches!(json, Value::Object(_)));
    Ok(())
}

#[test]
fn reports_missing_executables_before_missing_build_dependencies() -> TestResult {
    let work = Path::new(if cfg!(windows) { "C:/work" } else { "/work" });
    let host = Arc::new(PureHost::new(work.into(), work.join("bin/ctest")));
    host.seed_file(&work.join("present-tool"), b"")?;
    host.seed_file(
        &work.join("CTestTestfile.cmake"),
        br#"
add_test(missing_executable "./missing-tool")
add_test(missing_input "./present-tool")
set_tests_properties(missing_executable missing_input
    PROPERTIES _CMAKE_TEST_BUILD_DEPENDS "missing-input.txt")
"#,
    )?;
    assert_eq!(invoke(&host, &["-V"]), 8);
    let stderr = host.stream_bytes(Stream::Stderr);
    let stderr = std::str::from_utf8(&stderr)?;
    assert!(stderr.contains("Unable to find executable: ./missing-tool\n"));
    assert_eq!(
        stderr
            .matches("Unable to find build dependency: missing-input.txt\n")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn does_not_run_a_test_without_its_required_files() -> TestResult {
    let host = tree(
        r#"
add_test(missing "/work/tool")
set_tests_properties(missing PROPERTIES REQUIRED_FILES "present.txt;/absent/one;/absent/two")
add_test(present "/work/tool")
set_tests_properties(present PROPERTIES REQUIRED_FILES "present.txt;sub")
add_test(relative "/work/tool")
set_tests_properties(relative PROPERTIES REQUIRED_FILES "inner.txt" WORKING_DIRECTORY sub)
add_test(top_relative "/work/tool")
set_tests_properties(top_relative PROPERTIES REQUIRED_FILES "present.txt" WORKING_DIRECTORY sub)
add_test(no_program "/work/absent-tool")
set_tests_properties(no_program PROPERTIES REQUIRED_FILES "/absent/three")
add_test(unavailable NOT_AVAILABLE)
set_tests_properties(unavailable PROPERTIES REQUIRED_FILES "/absent/four")
"#,
    )?;
    host.seed_file(Path::new("/work/tool"), b"")?;
    host.seed_file(Path::new("/work/present.txt"), b"")?;
    host.seed_file(Path::new("/work/sub/inner.txt"), b"")?;
    let runs = Arc::new(AtomicUsize::new(0));
    let counter = runs.clone();
    host.set_command_handler(move |_, _, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(output(ProcessResult::Exited(0), b""))
    })?;
    assert_eq!(invoke(&host, &[]), 8);
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    let stdout = String::from_utf8(host.stream_bytes(Stream::Stdout).to_vec())?;
    let stderr = String::from_utf8(host.stream_bytes(Stream::Stderr).to_vec())?;
    for (name, status) in [
        ("missing", "***Not Run"),
        ("present", "   Passed"),
        ("relative", "   Passed"),
        ("top_relative", "***Not Run"),
        ("no_program", "***Not Run"),
        ("unavailable", "***Not Run"),
    ] {
        assert!(
            stdout
                .lines()
                .any(|line| line.contains(&format!(": {name} ")) && line.contains(status)),
            "{name} is not {status}:\n{stdout}"
        );
    }
    assert!(stdout.contains("Could not find executable /work/absent-tool\n"));
    assert_eq!(
        stderr,
        "Unable to find required file: /absent/one\n\
         Unable to find required file: present.txt\n\
         Unable to find required file: /absent/three\n\
         Test not available without configuration.  (Missing \"-C <config>\"?)\n\
         Errors while running CTest\n\
         Output from these tests are in: /work/Testing/Temporary/LastTest.log\n\
         Use \"--rerun-failed --output-on-failure\" to re-run the failed cases verbosely.\n"
    );
    Ok(())
}

#[test]
fn names_the_signal_or_the_regular_expression_of_a_failure() -> TestResult {
    let host = tree(
        r#"
add_test(segv "/work/tool" segv)
add_test(abort "/work/tool" abort)
add_test(required "/work/tool" hello)
add_test(forbidden "/work/tool" "hello world")
add_test(code "/work/tool" code)
add_test(inverted "/work/tool" segv)
set_tests_properties(required PROPERTIES PASS_REGULAR_EXPRESSION "world;planet")
set_tests_properties(forbidden PROPERTIES FAIL_REGULAR_EXPRESSION "absent;world")
set_tests_properties(inverted PROPERTIES WILL_FAIL ON)
"#,
    )?;
    host.seed_file(Path::new("/work/tool"), b"")?;
    host.set_command_handler(|_, request, _| {
        let argument = request.pipeline[0].args[0].to_string();
        Ok(match argument.as_str() {
            "segv" => output(ProcessResult::Signaled(11), b""),
            "abort" => output(ProcessResult::Signaled(6), b""),
            "code" => output(ProcessResult::Exited(3), b""),
            text => output(ProcessResult::Exited(0), format!("{text}\n").as_bytes()),
        })
    })?;
    assert_eq!(invoke(&host, &["--output-junit", "junit.xml"]), 8);
    // The text that CTest 4.5.1 writes for the same tests on macOS.
    assert_eq!(
        String::from_utf8(host.stream_bytes(Stream::Stdout).to_vec())?,
        "Test project /work
    Start 1: segv
1/6 Test #1: segv .............................***Exception: SegFault  0.00 sec
    Start 2: abort
2/6 Test #2: abort ............................Subprocess aborted***Exception:   0.00 sec
    Start 3: required
3/6 Test #3: required .........................***Failed  Required regular expression not found. Regex=[world
planet
]  0.00 sec
    Start 4: forbidden
4/6 Test #4: forbidden ........................***Failed  Error regular expression found in output. Regex=[world]  0.00 sec
    Start 5: code
5/6 Test #5: code .............................***Failed    0.00 sec
    Start 6: inverted
6/6 Test #6: inverted .........................***Exception: SegFault  0.00 sec

0% tests passed, 6 tests failed out of 6

Total Test time (real) =   0.00 sec

The following tests FAILED:
\t  1 - segv (SEGFAULT)
\t  2 - abort (Subprocess aborted)
\t  3 - required (Failed)
\t  4 - forbidden (Failed)
\t  5 - code (Failed)
\t  6 - inverted (SEGFAULT)
"
    );
    let junit = String::from_utf8(host.read(
        Path::new("/work/junit.xml"),
        wefti_host::ReadRange::All { limit: 16_384 },
    )?)?;
    let messages: Vec<_> = junit
        .lines()
        .filter_map(|line| line.trim().strip_prefix("<failure message=\""))
        .collect();
    assert_eq!(
        messages,
        [
            "SEGFAULT\"/>",
            "Subprocess aborted\"/>",
            "Failed\"/>",
            "Failed\"/>",
            "Failed\"/>",
            "SEGFAULT\"/>"
        ]
    );
    let log = state::last_log(host.as_ref(), Path::new("/work"))?.ok_or("Missing test log")?;
    let log = String::from_utf8(log)?;
    assert_eq!(log.matches("Test Fail Reason:\n").count(), 2);
    assert!(!log.contains("Test Pass Reason:"));
    Ok(())
}

#[test]
fn shows_each_nul_byte_of_test_output_as_a_line_break() -> TestResult {
    let host = tree("add_test(nul \"/work/tool\")\n")?;
    host.seed_file(Path::new("/work/tool"), b"")?;
    host.set_command_handler(|_, _, _| Ok(output(ProcessResult::Exited(0), b"a\0b\nc\0\0d")))?;
    assert_eq!(invoke(&host, &["-V"]), 0);
    let stdout = String::from_utf8(host.stream_bytes(Stream::Stdout).to_vec())?;
    assert!(stdout.contains("1: a\n1: b\n1: c\n1: \n1: d\n"), "{stdout}");
    let log = state::last_log(host.as_ref(), Path::new("/work"))?.ok_or("Missing test log")?;
    assert!(String::from_utf8(log)?.contains("a\nb\nc\n\nd"));
    Ok(())
}

#[test]
fn ends_each_output_line_with_a_newline_before_the_regular_expressions() -> TestResult {
    let host = tree(
        r#"
add_test(nul "/work/tool" nul)
add_test(plain "/work/tool" plain)
add_test(crlf "/work/tool" crlf)
add_test(cr "/work/tool" cr)
add_test(empty "/work/tool" empty)
add_test(only_nul "/work/tool" only_nul)
add_test(stderr "/work/tool" stderr)
set_tests_properties(nul plain PROPERTIES PASS_REGULAR_EXPRESSION "b$")
set_tests_properties(crlf stderr PROPERTIES PASS_REGULAR_EXPRESSION "^a\nb\n$")
set_tests_properties(cr PROPERTIES PASS_REGULAR_EXPRESSION "b\r\n$")
set_tests_properties(empty PROPERTIES PASS_REGULAR_EXPRESSION "^$")
set_tests_properties(only_nul PROPERTIES PASS_REGULAR_EXPRESSION "^\n$")
"#,
    )?;
    host.seed_file(Path::new("/work/tool"), b"")?;
    host.set_command_handler(|_, request, _| {
        let argument = request.pipeline[0].args[0].to_string();
        let stdout: &[u8] = match argument.as_str() {
            "nul" => b"a\0b",
            "plain" => b"ab",
            "crlf" => b"a\r\nb",
            "cr" => b"ab\r",
            "only_nul" => b"\0",
            _ => b"",
        };
        let stderr: &[u8] = if argument == "stderr" { b"a\r\0b" } else { b"" };
        Ok(RunOutput {
            stderr: stderr.to_vec(),
            ..output(ProcessResult::Exited(0), stdout)
        })
    })?;
    assert_eq!(invoke(&host, &[]), 8);
    // CTest 4.5.1 on macOS fails the first two tests and passes the others.
    let stdout = String::from_utf8(host.stream_bytes(Stream::Stdout).to_vec())?;
    let failed: Vec<_> = stdout
        .lines()
        .filter(|line| line.contains("***Failed  Required regular expression not found."))
        .collect();
    assert_eq!(failed.len(), 2, "{stdout}");
    assert!(failed[0].contains("#1: nul "), "{stdout}");
    assert!(failed[1].contains("#2: plain "), "{stdout}");
    assert!(
        stdout.contains("71% tests passed, 2 tests failed out of 7"),
        "{stdout}"
    );
    let log = state::last_log(host.as_ref(), Path::new("/work"))?.ok_or("Missing test log")?;
    let log = String::from_utf8(log)?;
    assert!(log.contains("\na\nb\n<end of output>"), "{log}");
    assert!(log.contains("\nab\n<end of output>"), "{log}");
    assert!(log.contains("\nab\r\n<end of output>"), "{log}");
    assert!(log.contains("----\n<end of output>"), "{log}");
    Ok(())
}

#[test]
fn label_summary_lists_the_labels_of_tests_that_did_not_run() -> TestResult {
    let host = tree(
        r#"
add_test(f "/work/tool" fail)
add_test(g "/work/tool")
add_test(h "/work/tool")
set_tests_properties(g PROPERTIES LABELS lab)
set_tests_properties(h PROPERTIES LABELS "lab;other")
"#,
    )?;
    host.seed_file(Path::new("/work/tool"), b"")?;
    host.set_command_handler(|_, request, _| {
        let code = if request.pipeline[0].args.is_empty() {
            0
        } else {
            1
        };
        Ok(output(ProcessResult::Exited(code), b""))
    })?;
    assert_eq!(invoke(&host, &["--stop-on-failure"]), 8);
    let stdout = String::from_utf8(host.stream_bytes(Stream::Stdout).to_vec())?;
    assert!(
        stdout.contains(
            "\n0% tests passed, 1 tests failed out of 1\n\n\
             Label Time Summary:\n\
             lab      =   0.00 sec*proc (0 test)\n\
             other    =   0.00 sec*proc (0 test)\n"
        ),
        "{stdout}"
    );
    Ok(())
}

#[test]
fn verbose_start_lists_the_environment_properties() -> TestResult {
    let host = tree(
        r#"
add_test(a "/work/tool")
set_tests_properties(a PROPERTIES
    ENVIRONMENT "X=1;Y=2;UNSETME"
    ENVIRONMENT_MODIFICATION "PATH=path_list_prepend:/opt;Z=set:3;X=unset:")
"#,
    )?;
    host.seed_file(Path::new("/work/tool"), b"")?;
    host.set_command_handler(|_, _, _| Ok(output(ProcessResult::Exited(0), b"")))?;
    assert_eq!(invoke(&host, &["-V"]), 0);
    let stdout = String::from_utf8(host.stream_bytes(Stream::Stdout).to_vec())?;
    // The lines that CTest 4.5.1 writes for the same test.
    let expected = "1: Working Directory: /work\n\
                    1: Environment variables: \n\
                    1:  X=1\n\
                    1:  Y=2\n\
                    1:  UNSETME\n\
                    1: Environment variable modifications: \n\
                    1:  PATH=path_list_prepend:/opt\n\
                    1:  Z=set:3\n\
                    1:  X=unset:\n\
                    1: Test timeout computed to be: 10000000\n";
    assert!(stdout.contains(expected), "{stdout}");
    Ok(())
}

#[test]
fn aligns_start_lines_with_the_progress_column() -> TestResult {
    let script: String = (1..=10)
        .map(|index| format!("add_test(t{index} \"/work/tool\")\n"))
        .collect();
    for (args, expected) in [
        (
            &[][..],
            "      Start  1: t1\n 1/10 Test  #1: t1 ...............................   Passed    0.00 sec\n",
        ),
        (
            &["-I", "10,10"][..],
            "    Start 10: t10\n1/1 Test #10: t10 ..............................   Passed    0.00 sec\n",
        ),
    ] {
        let host = tree(&script)?;
        host.seed_file(Path::new("/work/tool"), b"")?;
        host.set_command_handler(|_, _, _| Ok(output(ProcessResult::Exited(0), b"")))?;
        assert_eq!(invoke(&host, args), 0);
        let stdout = String::from_utf8(host.stream_bytes(Stream::Stdout).to_vec())?;
        assert!(stdout.contains(expected), "{expected}\n---\n{stdout}");
    }
    Ok(())
}

#[test]
fn repeats_until_the_selected_result() -> TestResult {
    for (mode, first, second, code) in [
        (
            "until-fail:3",
            ProcessResult::Exited(0),
            ProcessResult::Exited(9),
            8,
        ),
        (
            "until-pass:3",
            ProcessResult::Exited(9),
            ProcessResult::Exited(0),
            0,
        ),
        (
            "after-timeout:3",
            ProcessResult::TimedOut,
            ProcessResult::Exited(0),
            0,
        ),
    ] {
        let host = tree("add_test(test runner)")?;
        let count = Arc::new(AtomicUsize::new(0));
        let requests = count.clone();
        host.set_command_handler(move |_, _, _| {
            let status = if requests.fetch_add(1, Ordering::SeqCst) == 0 {
                &first
            } else {
                &second
            };
            Ok(output(status.clone(), b"attempt output"))
        })?;
        assert_eq!(invoke(&host, &["--repeat", mode]), code);
        assert_eq!(count.load(Ordering::SeqCst), 2);
        let log = state::last_log(host.as_ref(), Path::new("/work"))?.ok_or("Missing test log")?;
        assert_eq!(String::from_utf8(log)?.matches("attempt output").count(), 2);
    }
    Ok(())
}

#[test]
fn repeats_fixture_lifecycles_with_the_selected_mode() -> TestResult {
    for (mode, expected) in [
        (
            "AROUND_EACH_REPEAT",
            &["setup", "run", "clean", "setup", "run", "clean", "after"][..],
        ),
        (
            "AROUND_ALL_REPEATS",
            &["setup", "run", "run", "clean", "after", "after"][..],
        ),
        (
            "EACH_TEST_SEPARATELY",
            &[
                "setup", "setup", "run", "run", "clean", "clean", "after", "after",
            ][..],
        ),
    ] {
        let host = tree(&format!(
            r#"
            add_test(setup runner setup)
            add_test(run runner run)
            add_test(clean runner clean)
            add_test(after runner after)
            set_tests_properties(setup PROPERTIES FIXTURES_SETUP db _CMAKE_DEFAULT_FIXTURE_REPEAT_MODE {mode})
            set_tests_properties(run PROPERTIES FIXTURES_REQUIRED db)
            set_tests_properties(clean PROPERTIES FIXTURES_CLEANUP db)
            set_tests_properties(after PROPERTIES DEPENDS run)
        "#
        ))?;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        host.set_command_handler(move |_, request, _| {
            seen.lock()
                .map_err(|_| HostError::unsupported("Cannot record command."))?
                .push(request.pipeline[0].args[0].clone());
            let code = if mode == "AROUND_EACH_REPEAT" && request.pipeline[0].args == ["after"] {
                1
            } else {
                0
            };
            Ok(output(ProcessResult::Exited(code), b""))
        })?;
        assert_eq!(
            invoke(&host, &["--repeat", "until-fail:2"]),
            i32::from(mode == "AROUND_EACH_REPEAT") * 8
        );
        assert_eq!(
            calls
                .lock()
                .map_err(|_| "Cannot read commands.")?
                .as_slice(),
            expected
        );
    }
    Ok(())
}

#[test]
fn finishes_seeded_fixture_dependency_graphs_with_repeats() -> TestResult {
    use std::collections::BTreeSet;
    use std::fmt::Write as _;

    for seed in 1..=32_u32 {
        let mut state = seed;
        let mut choose = |limit| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state % limit
        };
        let (repeat, first_result) = match seed % 3 {
            0 => ("until-fail", ProcessResult::Exited(0)),
            1 => ("until-pass", ProcessResult::Exited(1)),
            _ => ("after-timeout", ProcessResult::TimedOut),
        };
        let repeat = format!("{repeat}:{}", 2 + choose(3));
        let mut script = String::new();
        let group_count = 2 + choose(3);
        let mut test_count = 0;
        for group in 0..group_count {
            let mode = match choose(3) {
                0 => "AROUND_EACH_REPEAT",
                1 => "AROUND_ALL_REPEATS",
                _ => "EACH_TEST_SEPARATELY",
            };
            writeln!(script, "add_test(s{group} runner s{group})")?;
            writeln!(script, "add_test(c{group} runner c{group})")?;
            writeln!(
                script,
                "set_tests_properties(s{group} PROPERTIES FIXTURES_SETUP f{group} FIXTURE_REPEAT_MODE {mode})\n\
                 set_tests_properties(c{group} PROPERTIES FIXTURES_CLEANUP f{group})"
            )?;
            if group > 0 && choose(2) == 0 {
                writeln!(
                    script,
                    "set_tests_properties(s{group} PROPERTIES DEPENDS c{})",
                    choose(group)
                )?;
            }
            let members = 2 + choose(4);
            let retry_member = choose(members);
            for member in 0..members {
                let name = format!("g{group}t{member}");
                let marker = if member == retry_member { " retry" } else { "" };
                writeln!(script, "add_test({name} runner {name}{marker})")?;
                writeln!(
                    script,
                    "set_tests_properties({name} PROPERTIES FIXTURES_REQUIRED f{group})"
                )?;
                if member > 0 {
                    writeln!(
                        script,
                        "set_tests_properties({name} PROPERTIES DEPENDS g{group}t{})",
                        choose(member)
                    )?;
                }
            }
            test_count += members + 2;
        }
        let host = tree(&script)?;
        let retries = Mutex::new(BTreeSet::new());
        host.set_command_handler(move |_, request, _| {
            let [command] = request.pipeline.as_slice() else {
                return Err(HostError::unsupported("Expected one test command"));
            };
            let result = if let [name, _] = command.args.as_slice()
                && retries
                    .lock()
                    .map_err(|_| HostError::unsupported("Cannot record test attempts"))?
                    .insert(name.clone())
            {
                first_result.clone()
            } else {
                ProcessResult::Exited(0)
            };
            Ok(output(result, b""))
        })?;
        assert_eq!(
            invoke(
                &host,
                &[
                    "--parallel",
                    "4",
                    "--schedule-random",
                    "--schedule-random-seed",
                    &seed.to_string(),
                    "--repeat",
                    &repeat,
                    "--output-junit",
                    "results.xml"
                ],
            ),
            0,
            "seed {seed}, repeat {repeat}: {}",
            host.stream_bytes(Stream::Stderr)
        );
        let report = state::read_optional(host.as_ref(), Path::new("/work/results.xml"))?
            .ok_or("Missing test report")?;
        assert_eq!(
            String::from_utf8(report)?.matches("<testcase ").count(),
            test_count as usize,
            "seed {seed}, repeat {repeat}"
        );
    }
    Ok(())
}

#[test]
fn reruns_all_when_the_failure_log_is_empty_and_keeps_previous_failures() -> TestResult {
    let host = tree("add_test(first runner first)\nadd_test(second runner second)")?;
    let failing = Arc::new(AtomicBool::new(true));
    let fail = failing.clone();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    host.set_command_handler(move |_, request, _| {
        let name = &request.pipeline[0].args[0];
        seen.lock()
            .map_err(|_| HostError::unsupported("Cannot record command."))?
            .push(name.clone());
        let failure = name == "second" && fail.load(Ordering::SeqCst);
        Ok(output(ProcessResult::Exited(i32::from(failure)), b""))
    })?;
    assert_eq!(invoke(&host, &["--rerun-failed", "-R", "no-match"]), 8);
    failing.store(false, Ordering::SeqCst);
    assert_eq!(invoke(&host, &["--rerun-failed"]), 0);
    assert_eq!(invoke(&host, &["--rerun-failed"]), 0);
    assert_eq!(
        calls
            .lock()
            .map_err(|_| "Cannot read commands.")?
            .as_slice(),
        ["first", "second", "second", "second"]
    );
    assert!(state::read_stamp(host.as_ref(), Path::new("/work"), b"second")?.is_some());
    Ok(())
}

#[test]
fn unlimited_parallel_level_starts_all_ready_tests_before_the_first_result() -> TestResult {
    let script: String = (1..=32)
        .map(|number| format!("add_test(t{number} runner)\n"))
        .collect();
    let host = tree(&script)?;
    host.set_command_handler(|_, _, _| Ok(output(ProcessResult::Exited(0), b"")))?;
    assert_eq!(invoke(&host, &["-j0"]), 0);
    let stdout = String::from_utf8(host.stream_bytes(Stream::Stdout).to_vec())?;
    let lines: Vec<_> = stdout.lines().collect();
    let first_result = lines
        .iter()
        .position(|line| line.contains(" Test #"))
        .ok_or("no result line")?;
    let starts = lines[..first_result]
        .iter()
        .filter(|line| line.trim_start().starts_with("Start "))
        .count();
    assert_eq!(starts, 32, "{stdout}");
    Ok(())
}

#[test]
fn limits_workers_by_processor_slots_and_exclusive_properties() -> TestResult {
    let host = tree(
        r#"
        add_test(a runner 2 db)
        add_test(b runner 1 db)
        add_test(c runner 1 serial)
        add_test(d runner 2 free)
        set_tests_properties(a PROPERTIES PROCESSORS 2 RESOURCE_LOCK db)
        set_tests_properties(b PROPERTIES RESOURCE_LOCK db)
        set_tests_properties(c PROPERTIES RUN_SERIAL ON)
        set_tests_properties(d PROPERTIES PROCESSORS 2)
    "#,
    )?;
    let active = Arc::new(Mutex::new((0, false, false)));
    host.set_command_handler(move |_, request, _| {
        let command = &request.pipeline[0];
        let slots: usize = command.args[0].to_string().parse().unwrap_or_default();
        let lock = command.args[1] == "db";
        let serial = command.args[1] == "serial";
        {
            let mut state = active
                .lock()
                .map_err(|_| HostError::unsupported("Cannot record command."))?;
            assert!(state.0 + slots <= 3);
            assert!(!(state.1 && lock));
            assert!(!state.2);
            assert!(!serial || state.0 == 0);
            state.0 += slots;
            state.1 |= lock;
            state.2 |= serial;
        }
        std::thread::sleep(Duration::from_millis(20));
        let mut state = active
            .lock()
            .map_err(|_| HostError::unsupported("Cannot record command."))?;
        state.0 -= slots;
        state.1 &= !lock;
        state.2 &= !serial;
        Ok(output(ProcessResult::Exited(0), b""))
    })?;
    assert_eq!(invoke(&host, &["--parallel", "3"]), 0);
    Ok(())
}

#[test]
fn test_load_waits_until_the_stop_time() -> TestResult {
    let host = tree("add_test(test runner)")?;
    host.seed_file(Path::new("/proc/loadavg"), b"4.1 4.0 4.0 1/2 10\n")?;
    let started = Arc::new(AtomicBool::new(false));
    let seen = started.clone();
    host.set_command_handler(move |_, _, _| {
        seen.store(true, Ordering::SeqCst);
        Ok(output(ProcessResult::Exited(0), b""))
    })?;
    assert_eq!(
        invoke(&host, &["--test-load", "5", "--stop-time", "22:13:22"]),
        0
    );
    assert_eq!(host.monotonic().as_secs(), 2);
    assert!(!started.load(Ordering::SeqCst));
    Ok(())
}

#[test]
fn stop_time_caps_the_process_timeout() -> TestResult {
    let host = tree("add_test(test runner)\nadd_test(late runner)")?;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    host.set_command_handler(move |host, request, _| {
        let timeout = request
            .timeout
            .ok_or_else(|| HostError::unsupported("Missing timeout."))?;
        assert!((Duration::from_millis(1999)..=Duration::from_secs(2)).contains(&timeout));
        seen.fetch_add(1, Ordering::SeqCst);
        host.sleep(timeout);
        Ok(output(ProcessResult::TimedOut, b""))
    })?;
    assert_eq!(
        invoke(
            &host,
            &["--stop-time", "22:13:22", "--repeat", "after-timeout:3"]
        ),
        8
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn calls_post_ctest_after_the_test() -> TestResult {
    let host = tree("add_test(test runner)")?;
    host.seed_file(
        Path::new("/work/.cmake/instrumentation/v1/query/test.json"),
        br#"{"version":1,"hooks":["postCTest"],"callbacks":["callback"]}"#,
    )?;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    host.set_command_handler(move |host, request, _| {
        let command = &request.pipeline[0];
        seen.lock()
            .map_err(|_| HostError::unsupported("Cannot record command."))?
            .push(command.program.clone());
        if command.program == "callback" {
            let file = command
                .args
                .first()
                .ok_or_else(|| HostError::unsupported("Missing index file."))?;
            let index = host.read(
                &path::to_native(file),
                wefti_host::ReadRange::All { limit: 4096 },
            )?;
            assert!(String::from_utf8_lossy(&index).contains("postCTest"));
        }
        Ok(output(ProcessResult::Exited(0), b""))
    })?;
    assert_eq!(invoke(&host, &[]), 0);
    assert_eq!(
        calls
            .lock()
            .map_err(|_| "Cannot read commands.")?
            .as_slice(),
        ["runner", "callback"]
    );
    Ok(())
}

#[test]
fn passes_the_instrumented_command_exit_code_through() -> TestResult {
    let host = tree("add_test(other unexpected)")?;
    host.set_command_handler(|_, request, _| {
        assert_eq!(request.pipeline[0].program, "instrumented");
        assert_eq!(request.pipeline[0].args, ["--flag"]);
        Ok(output(ProcessResult::Exited(23), b""))
    })?;
    assert_eq!(
        invoke(
            &host,
            &[
                "--instrument",
                "--command-type",
                "test",
                "--",
                "instrumented",
                "--flag"
            ]
        ),
        23
    );
    Ok(())
}

#[test]
fn no_arguments_without_a_test_file_prints_the_short_usage() -> TestResult {
    let host = Arc::new(PureHost::default());
    host.create_dir_all(Path::new("/work"))?;
    assert_eq!(invoke(&host, &[]), 1);
    assert_eq!(
        host.stream_bytes(Stream::Stdout),
        BString::from("Usage\n\n  ctest [options]\n\n")
    );
    assert_eq!(
        host.stream_bytes(Stream::Stderr),
        BString::from(
            "*********************************\nNo test configuration file found!\n*********************************\n"
        )
    );
    Ok(())
}

#[test]
fn a_positional_argument_without_a_test_file_runs_an_empty_project() -> TestResult {
    let host = Arc::new(PureHost::default());
    host.create_dir_all(Path::new("/work"))?;
    assert_eq!(invoke(&host, &["foo"]), 0);
    assert_eq!(
        host.stream_bytes(Stream::Stdout),
        BString::from("Test project /work\n")
    );
    assert_eq!(
        host.stream_bytes(Stream::Stderr),
        BString::from("No tests were found!!!\n")
    );
    Ok(())
}

#[test]
fn show_only_json_hides_build_depends_and_gives_each_test_its_own_backtrace() -> TestResult {
    let host = tree(
        r#"
add_test(one a)
set_tests_properties(one PROPERTIES
    _BACKTRACE_TRIPLES "/src/CMakeLists.txt;3;add_test;/src/CMakeLists.txt;0;"
    _CMAKE_TEST_BUILD_DEPENDS "/work/a")
add_test(two a)
set_tests_properties(two PROPERTIES
    _BACKTRACE_TRIPLES "/src/CMakeLists.txt;4;add_test;/src/CMakeLists.txt;0;")
"#,
    )?;
    assert_eq!(invoke(&host, &["--show-only=json-v1"]), 0);
    let stdout = host.stream_bytes(Stream::Stdout);
    assert!(
        !stdout
            .windows(25)
            .any(|w| w == b"_CMAKE_TEST_BUILD_DEPENDS")
    );
    let json = wefti_json::parse(&stdout, &Default::default())?;
    let field = |value: &Value, name: &str| match value {
        Value::Object(map) => map.get(name.as_bytes()).cloned(),
        _ => None,
    };
    let nodes = field(&json, "backtraceGraph").and_then(|graph| field(&graph, "nodes"));
    let Some(Value::Array(nodes)) = nodes else {
        return Err("missing backtrace nodes".into());
    };
    // Two tests, each with a root node and an `add_test` node.
    assert_eq!(nodes.len(), 4);
    let Some(Value::Array(tests)) = field(&json, "tests") else {
        return Err("missing tests".into());
    };
    let backtraces: Vec<_> = tests.iter().map(|test| field(test, "backtrace")).collect();
    assert_eq!(backtraces, [Some(Value::Int(1)), Some(Value::Int(3))]);
    let root_of_second = nodes.get(3).and_then(|node| field(node, "parent"));
    // The parser reads small integers as `Int`.
    assert_eq!(root_of_second, Some(Value::Int(2)));
    Ok(())
}

#[cfg(not(windows))]
#[test]
fn list_presets_hides_test_presets_with_an_unavailable_generator() -> TestResult {
    let presets = br#"{"version": 6,
 "configurePresets": [
   {"name": "vs", "generator": "Visual Studio 17 2022", "binaryDir": "b"},
   {"name": "ninja", "generator": "Ninja", "binaryDir": "c"}],
 "testPresets": [
   {"name": "tvs", "configurePreset": "vs"},
   {"name": "tn", "configurePreset": "ninja"}]}"#;
    let host = Arc::new(PureHost::default());
    host.seed_file(Path::new("/work/CMakePresets.json"), presets)?;
    assert_eq!(invoke(&host, &["--list-presets"]), 0);
    assert_eq!(
        host.stream_bytes(Stream::Stdout),
        BString::from("Available test presets:\n\n  \"tn\"\n")
    );

    let host = Arc::new(PureHost::default());
    host.seed_file(Path::new("/work/CMakePresets.json"), presets)?;
    assert_eq!(invoke(&host, &["--list-presets=defined"]), 0);
    assert_eq!(
        host.stream_bytes(Stream::Stdout),
        BString::from(
            "Defined test presets:\n\n  \"tvs\"\n    Unavailable: configure preset \"vs\": generator \"Visual Studio 17 2022\" is not available\n\n  \"tn\"\n"
        )
    );
    Ok(())
}

#[test]
fn show_only_json_lists_fixture_dependencies_like_ctest() -> TestResult {
    let host = tree(
        r#"
add_test(setup "/bin/echo" "s")
set_tests_properties(setup PROPERTIES FIXTURES_SETUP "fx" _CMAKE_DEFAULT_FIXTURE_REPEAT_MODE "AROUND_EACH_REPEAT")
add_test(use "/bin/echo" "u")
set_tests_properties(use PROPERTIES FIXTURES_REQUIRED "fx" DEPENDS "other" FIXTURE_REPEAT_MODE "AROUND_EACH_REPEAT")
add_test(cleanup "/bin/echo" "c")
set_tests_properties(cleanup PROPERTIES FIXTURES_CLEANUP "fx")
"#,
    )?;
    host.seed_file(Path::new("/bin/echo"), b"")?;
    assert_eq!(invoke(&host, &["--show-only=json-v1"]), 0);
    // The text that CTest 4.5.1 writes for the same tests, in `/work`.
    assert_eq!(
        host.stream_bytes(Stream::Stdout).to_string(),
        r#"{
  "backtraceGraph" : 
  {
    "commands" : [],
    "files" : [],
    "nodes" : []
  },
  "kind" : "ctestInfo",
  "tests" : 
  [
    {
      "command" : 
      [
        "/bin/echo",
        "s"
      ],
      "name" : "setup",
      "properties" : 
      [
        {
          "name" : "FIXTURES_SETUP",
          "value" : 
          [
            "fx"
          ]
        },
        {
          "name" : "WORKING_DIRECTORY",
          "value" : "/work"
        }
      ]
    },
    {
      "command" : 
      [
        "/bin/echo",
        "u"
      ],
      "name" : "use",
      "properties" : 
      [
        {
          "name" : "DEPENDS",
          "value" : 
          [
            "other",
            "setup"
          ]
        },
        {
          "name" : "FIXTURES_REQUIRED",
          "value" : 
          [
            "fx"
          ]
        },
        {
          "name" : "FIXTURE_REPEAT_MODE",
          "value" : "AROUND_EACH_REPEAT"
        },
        {
          "name" : "WORKING_DIRECTORY",
          "value" : "/work"
        }
      ]
    },
    {
      "command" : 
      [
        "/bin/echo",
        "c"
      ],
      "name" : "cleanup",
      "properties" : 
      [
        {
          "name" : "DEPENDS",
          "value" : 
          [
            "use",
            "setup"
          ]
        },
        {
          "name" : "FIXTURES_CLEANUP",
          "value" : 
          [
            "fx"
          ]
        },
        {
          "name" : "WORKING_DIRECTORY",
          "value" : "/work"
        }
      ]
    }
  ],
  "version" : 
  {
    "major" : 1,
    "minor" : 0
  }
}"#
    );
    Ok(())
}

#[test]
fn junit_output_keeps_ctest_output_limits() -> TestResult {
    let host = tree(
        r#"
add_test(pass "/work/tool" pass)
add_test(fail "/work/tool" fail)
"#,
    )?;
    host.seed_file(Path::new("/work/tool"), b"")?;
    host.set_command_handler(|_, request, _| {
        let failed = request.pipeline[0].args[0] == "fail";
        let text = format!("{}\n", "a".repeat(3000));
        let status = ProcessResult::Exited(i32::from(failed));
        Ok(output(status, text.as_bytes()))
    })?;
    let system_out = |host: &PureHost| -> Result<Vec<String>, Box<dyn Error>> {
        let junit = String::from_utf8(host.read(
            Path::new("/work/junit.xml"),
            wefti_host::ReadRange::All { limit: 1 << 20 },
        )?)?;
        Ok(junit
            .split("<system-out>")
            .skip(1)
            .filter_map(|part| part.split_once("</system-out>"))
            .map(|(text, _)| text.to_owned())
            .collect())
    };
    let notice = |limit: usize| {
        format!(
            "...\n[This part of the test output was removed since it exceeds the threshold of {limit} bytes.]\n"
        )
    };
    // CTest keeps 1024 bytes of a passed test and 300 KiB of a failed test.
    assert_eq!(invoke(&host, &["--output-junit", "junit.xml"]), 8);
    let full = format!("{}\n", "a".repeat(3000));
    assert_eq!(
        system_out(&host)?,
        [
            format!("{}{}", "a".repeat(1024), notice(1024)),
            full.clone()
        ]
    );
    let args = [
        "--output-junit",
        "junit.xml",
        "--test-output-size-passed",
        "0",
        "--test-output-size-failed",
        "100",
    ];
    assert_eq!(invoke(&host, &args), 8);
    assert_eq!(
        system_out(&host)?,
        [full, format!("{}{}", "a".repeat(100), notice(100))]
    );
    Ok(())
}

#[test]
fn runs_and_shows_a_program_name_by_its_path_entry() -> TestResult {
    let host = tree("add_test(shell sh -c \"echo hi\")\n")?;
    host.seed_file(Path::new("/usr/local/bin/sh"), b"")?;
    host.set_permissions(Path::new("/usr/local/bin/sh"), 0o755)?;
    host.env_set(b"PATH", Some(b"/missing:/usr/local/bin:/bin"));
    let programs = Arc::new(Mutex::new(Vec::new()));
    let seen = programs.clone();
    host.set_command_handler(move |_, request, _| {
        seen.lock()
            .map_err(|_| HostError::unsupported("Cannot record command."))?
            .push(request.pipeline[0].program.clone());
        Ok(output(ProcessResult::Exited(0), b"hi\n"))
    })?;
    assert_eq!(invoke(&host, &["-V"]), 0);
    assert_eq!(
        *programs.lock().map_err(|_| "lock")?,
        [BString::from("/usr/local/bin/sh")]
    );
    let stdout = host.stream_bytes(Stream::Stdout).to_string();
    assert!(
        stdout.contains("\n1: Test command: /usr/local/bin/sh \"-c\" \"echo hi\"\n"),
        "{stdout}"
    );
    Ok(())
}

#[test]
fn a_path_entry_file_without_an_execute_bit_is_not_the_program() -> TestResult {
    let host = tree("add_test(tool mytool)\n")?;
    host.seed_file(Path::new("/opt/bin/mytool"), b"")?;
    host.seed_file(Path::new("/usr/bin/mytool"), b"")?;
    host.set_permissions(Path::new("/usr/bin/mytool"), 0o755)?;
    host.env_set(b"PATH", Some(b"/opt/bin:/usr/bin"));
    assert_eq!(
        crate::execution::find_in_path(host.as_ref(), Path::new("/work"), b"mytool"),
        Some(Path::new("/usr/bin/mytool").to_path_buf())
    );
    host.env_set(b"PATH", Some(b"/opt/bin"));
    assert_eq!(
        crate::execution::find_in_path(host.as_ref(), Path::new("/work"), b"mytool"),
        None
    );
    Ok(())
}

#[test]
fn an_unset_or_empty_path_does_not_find_a_program_in_the_test_directory() -> TestResult {
    let host = tree(
        "add_test(tool mytool)\nset_tests_properties(tool PROPERTIES WORKING_DIRECTORY \"/work/wd\")\n",
    )?;
    host.create_dir_all(Path::new("/work/wd"))?;
    host.seed_file(Path::new("/work/mytool"), b"")?;
    host.set_permissions(Path::new("/work/mytool"), 0o755)?;
    let programs = Arc::new(Mutex::new(Vec::new()));
    let seen = programs.clone();
    host.set_command_handler(move |_, request, _| {
        seen.lock()
            .map_err(|_| HostError::unsupported("Cannot record command."))?
            .push(request.pipeline[0].program.clone());
        Ok(output(ProcessResult::Exited(0), b""))
    })?;
    for path in [None, Some(b"".as_slice())] {
        host.env_set(b"PATH", path);
        assert_eq!(
            crate::execution::find_in_path(host.as_ref(), Path::new("/work"), b"mytool"),
            None,
            "PATH={path:?}"
        );
        invoke(&host, &["-V"]);
        let programs = programs.lock().map_err(|_| "lock")?;
        assert!(
            !programs.contains(&BString::from("/work/mytool")),
            "PATH={path:?}: {programs:?}"
        );
    }
    // A `PATH` entry that names the directory still finds the program.
    host.env_set(b"PATH", Some(b"/work"));
    assert_eq!(
        crate::execution::find_in_path(host.as_ref(), Path::new("/work"), b"mytool"),
        Some(Path::new("/work/mytool").to_path_buf())
    );
    Ok(())
}

#[test]
fn resolves_windows_path_entries_with_semicolon_and_exe_suffix() -> TestResult {
    let host = tree("add_test(tool mytool --flag)\n")?;
    let mut system = host.system();
    system.sysname = "Windows".into();
    host.set_system(system)?;
    host.seed_file(Path::new("/tools/mytool.exe"), b"")?;
    host.env_set(b"PATH", Some(b"/missing;\"/tools\";/other"));
    let programs = Arc::new(Mutex::new(Vec::new()));
    let seen = programs.clone();
    host.set_command_handler(move |_, request, _| {
        seen.lock()
            .map_err(|_| HostError::unsupported("Cannot record command."))?
            .push(request.pipeline[0].program.clone());
        Ok(output(ProcessResult::Exited(0), b"ok\n"))
    })?;
    assert_eq!(invoke(&host, &["-V"]), 0);
    assert_eq!(
        *programs.lock().map_err(|_| "lock")?,
        [BString::from("/tools/mytool.exe")]
    );
    Ok(())
}

#[test]
fn output_on_failure_writes_no_blank_line_after_a_test_that_did_not_run() -> TestResult {
    let host = tree(
        r#"
add_test(missing "/work/tool")
set_tests_properties(missing PROPERTIES REQUIRED_FILES "/absent")
add_test(next "/work/tool")
"#,
    )?;
    host.seed_file(Path::new("/work/tool"), b"")?;
    host.set_command_handler(|_, _, _| Ok(output(ProcessResult::Exited(0), b"")))?;
    assert_eq!(invoke(&host, &["--output-on-failure"]), 8);
    let stdout = host.stream_bytes(Stream::Stdout).to_string();
    assert!(
        stdout.contains("***Not Run   0.00 sec\n    Start 2: next\n"),
        "{stdout}"
    );
    Ok(())
}

#[test]
fn invalid_output_expressions_stay_in_their_lists_and_match_nothing() -> TestResult {
    let host = tree(
        r#"
add_test(pass "/work/tool")
set_tests_properties(pass PROPERTIES PASS_REGULAR_EXPRESSION "(;x")
add_test(fail "/work/tool")
set_tests_properties(fail PROPERTIES FAIL_REGULAR_EXPRESSION "(;u")
add_test(skip "/work/tool")
set_tests_properties(skip PROPERTIES SKIP_REGULAR_EXPRESSION "(;u")
"#,
    )?;
    host.seed_file(Path::new("/work/tool"), b"")?;
    host.set_command_handler(|_, _, _| Ok(output(ProcessResult::Exited(0), b"u\n")))?;
    assert_eq!(invoke(&host, &[]), 8);
    let stdout = host.stream_bytes(Stream::Stdout).to_string();
    for line in [
        "***Failed  Required regular expression not found. Regex=[(\nx\n]",
        "***Failed  Error regular expression found in output. Regex=[u]",
        "***Skipped",
    ] {
        assert!(stdout.contains(line), "{line}\n{stdout}");
    }
    Ok(())
}

#[test]
fn verbose_mode_writes_regex_messages_inside_the_list_steps() -> TestResult {
    let host = tree(
        r#"
add_test(use "/work/tool")
set_tests_properties(use PROPERTIES PASS_REGULAR_EXPRESSION "(")
"#,
    )?;
    host.seed_file(Path::new("/work/tool"), b"")?;
    host.set_command_handler(|_, _, _| Ok(output(ProcessResult::Exited(0), b"")))?;
    invoke(&host, &["-V", "-N", "-R", "[", "-FA", "+"]);
    let stdout = host.stream_bytes(Stream::Stdout).to_string();
    let error = |message: &str| {
        format!(
            "RegularExpression::compile(): {message}\nRegularExpression::compile(): Error in compile.\n"
        )
    };
    let expected = [
        error("Unmatched []."),
        "Constructing a list of tests\n".to_string(),
        error("Unmatched parentheses."),
        "Done constructing a list of tests\nUpdating test list for fixtures\n".to_string(),
        error("?+* follows nothing.").repeat(2),
        "Added 0 tests to meet fixture requirements\n".to_string(),
    ]
    .concat();
    assert!(stdout.contains(&expected), "{stdout}");
    Ok(())
}
