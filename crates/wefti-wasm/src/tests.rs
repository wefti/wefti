use std::collections::BTreeMap;

use wefti_json::{JsonError, ReadOptions, ToJson, Value, parse, write_compact};

use super::dispatch;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const STRICT_JSON: ReadOptions = ReadOptions {
    allow_comments: false,
    dup_keys_last_wins: true,
};

fn call(request: Value) -> Result<Value, JsonError> {
    parse(&dispatch(write_compact(&request).as_slice()), &STRICT_JSON)
}

fn call_raw(input: &[u8]) -> Result<Value, JsonError> {
    parse(&dispatch(input), &STRICT_JSON)
}

fn example(id: &str) -> Result<BTreeMap<String, String>, Box<dyn std::error::Error>> {
    let adapter = include_str!("../../../site/wasm-adapter.js");
    let (_, definition) = adapter
        .split_once(&format!("  \"{id}\": {{"))
        .ok_or("Example is missing.")?;
    let (_, definition) = definition
        .split_once("files: {")
        .ok_or("Example files are missing.")?;
    let mut files = BTreeMap::new();
    let mut remaining = definition.trim_start();
    while let Some(file) = remaining.strip_prefix('"') {
        let (name, content) = file
            .split_once("\": `")
            .ok_or("Example filename is missing.")?;
        let (content, rest) = content
            .split_once('`')
            .ok_or("Example contents are missing.")?;
        files.insert(name.to_owned(), content.replace("\\${", "${"));
        remaining = rest.trim_start().trim_start_matches(',').trim_start();
    }
    Ok(files)
}

fn diag_text(response: &Value) -> String {
    response
        .get("diagnostics")
        .map(|value| String::from_utf8_lossy(write_compact(value).as_slice()).into_owned())
        .unwrap_or_default()
}

#[test]
fn configure_playground_examples() -> TestResult {
    for (id, target, expected) in [
        ("hello-cpp20", "hello", "HELLO_TRACE=1"),
        ("library-export", "demo_cli", "GEOM_API_VERSION=2"),
        ("genex", "codec_app", "CODEC_ASSERTIONS=1"),
        ("presets-v13", "bench", "runner"),
        ("policy-block", "scope_check", "propagated-from-block"),
    ] {
        let response = call(Value::object_from([
            ("op", Value::string("configure")),
            ("files", example(id)?.to_json()),
        ]))?;
        assert_eq!(
            response.get("ok").and_then(Value::as_bool),
            Some(true),
            "{id}: {}",
            diag_text(&response)
        );
        let targets = response
            .get("targets")
            .and_then(Value::as_array)
            .ok_or("Targets are missing.")?;
        assert!(
            targets
                .iter()
                .any(|item| item.get("name").and_then(Value::as_str) == Some(target)),
            "{id}: {targets:?}"
        );
        let files = response
            .get("files")
            .and_then(Value::as_object)
            .ok_or("Build files are missing.")?;
        assert!(files.contains_key(b"build.ninja".as_slice()), "{id}");
        assert!(
            files
                .values()
                .filter_map(Value::as_str)
                .any(|file| file.contains(expected)),
            "{id}: {files:?}"
        );
    }
    Ok(())
}

#[test]
fn apply_preset_and_explicit_overrides() -> TestResult {
    let response = call(Value::object_from([
        ("op", Value::string("configure")),
        ("files", example("presets-v13")?.to_json()),
        ("preset", Value::string("ci-release")),
        ("generator", Value::string("Ninja")),
        ("buildType", Value::string("Release")),
        (
            "defines",
            Value::object_from([("DEMO_ENABLE_BENCH", Value::string("OFF"))]),
        ),
    ]))?;
    assert_eq!(
        response.get("ok").and_then(Value::as_bool),
        Some(true),
        "{}",
        diag_text(&response)
    );
    let files = response.get("files").ok_or("Build files are missing.")?;
    let ninja = files
        .get("build.ninja")
        .and_then(Value::as_str)
        .ok_or("Ninja file is missing.")?;
    assert!(ninja.contains("runner") && ninja.contains("-O3") && !ninja.contains("bench"));
    assert!(files.get("build-Release.ninja").is_none());
    assert!(
        files
            .get("compile_commands.json")
            .and_then(Value::as_str)
            .is_some()
    );
    Ok(())
}

#[test]
fn configure_custom_project_and_explain_provenance() -> TestResult {
    let files = Value::object_from([(
        "CMakeLists.txt",
        Value::string(
            r#"
cmake_minimum_required(VERSION 4.5)
project(Custom LANGUAGES CXX)
set(TOKEN before)
set(TOKEN after)
add_library(settings INTERFACE)
target_compile_definitions(settings INTERFACE FOO=${EXTRA})
add_executable(my_custom_tool foo.cpp)
target_link_libraries(my_custom_tool PRIVATE settings)
"#,
        ),
    )]);
    let defines = Value::object_from([("EXTRA", Value::string("42"))]);
    let response = call(Value::object_from([
        ("op", Value::string("configure")),
        ("files", files.clone()),
        ("defines", defines.clone()),
    ]))?;
    assert_eq!(
        response.get("ok").and_then(Value::as_bool),
        Some(true),
        "{}",
        diag_text(&response)
    );
    let ninja = response
        .get("files")
        .and_then(|files| files.get("build.ninja"))
        .and_then(Value::as_str)
        .ok_or("Ninja file is missing.")?;
    for part in ["my_custom_tool", "FOO=42", "/src/foo.cpp"] {
        assert!(ninja.contains(part), "{ninja}");
    }

    let provenance = call(Value::object_from([
        ("op", Value::string("explain")),
        ("files", files.clone()),
        ("defines", defines.clone()),
        ("symbol", Value::string("my_custom_tool")),
        ("config", Value::string("Debug")),
    ]))?;
    assert_eq!(
        provenance.get("schema").and_then(Value::as_str),
        Some("wefti-explain-v1")
    );
    assert_eq!(
        provenance.get("kind").and_then(Value::as_str),
        Some("target")
    );
    let proof = String::from_utf8_lossy(write_compact(&provenance).as_slice()).into_owned();
    assert!(
        proof.contains("FOO=42") && proof.contains("\"chain\":[{"),
        "{proof}"
    );

    let history = call(Value::object_from([
        ("op", Value::string("explain")),
        ("files", files),
        ("defines", defines),
        ("symbol", Value::string("TOKEN")),
    ]))?;
    assert_eq!(
        history.get("kind").and_then(Value::as_str),
        Some("variable")
    );
    let proof = String::from_utf8_lossy(write_compact(&history).as_slice()).into_owned();
    assert!(
        proof.contains("before") && proof.contains("after"),
        "{proof}"
    );
    Ok(())
}

#[test]
fn return_syntax_diagnostic_with_location() -> TestResult {
    let response = call(Value::object_from([
        ("op", Value::string("configure")),
        (
            "files",
            Value::object_from([(
                "CMakeLists.txt",
                Value::string(
                    "cmake_minimum_required(VERSION 4.5)\nadd_executable(broken missing.cpp\n",
                ),
            )]),
        ),
    ]))?;
    assert_eq!(response.get("ok").and_then(Value::as_bool), Some(false));
    let diagnostic = response
        .get("diagnostics")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .ok_or("Diagnostic is missing.")?;
    assert_eq!(
        diagnostic.get("severity").and_then(Value::as_str),
        Some("error")
    );
    assert_eq!(
        diagnostic.get("file").and_then(Value::as_str),
        Some("CMakeLists.txt")
    );
    assert!(
        diagnostic
            .get("line")
            .and_then(Value::as_u64)
            .is_some_and(|line| line >= 2)
    );
    assert!(
        diagnostic
            .get("message")
            .and_then(Value::as_str)
            .is_some_and(|message| message.contains("Parse error"))
    );
    assert_eq!(response.get("files"), Some(&Value::object()));
    Ok(())
}

#[test]
fn reject_paths_outside_the_project() -> TestResult {
    let response = call(Value::object_from([
        ("op", Value::string("configure")),
        (
            "files",
            Value::object_from([("../CMakeLists.txt", Value::string("project(Test)"))]),
        ),
    ]))?;
    assert_eq!(response.get("ok").and_then(Value::as_bool), Some(false));
    let category = response
        .get("diagnostics")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("category"))
        .and_then(Value::as_str);
    assert_eq!(category, Some("INPUT"));
    Ok(())
}

#[test]
fn reject_comments_and_non_utf8_and_keep_last_duplicate_key() -> TestResult {
    let commented = call_raw(b"/* comment */ {\"op\":\"configure\",\"files\":{}}")?;
    assert_eq!(commented.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        commented
            .get("diagnostics")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("category"))
            .and_then(Value::as_str),
        Some("INPUT")
    );

    let non_utf8 = call_raw(b"{\"op\":\"configure\",\"files\":{\"CMakeLists.txt\":\"\xff\"}}")?;
    assert_eq!(non_utf8.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        non_utf8
            .get("diagnostics")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("category"))
            .and_then(Value::as_str),
        Some("INPUT")
    );

    let dup_key = call_raw(
        br#"{"op":"unknown","op":"configure","files":{"CMakeLists.txt":"cmake_minimum_required(VERSION 4.5)\nproject(Dup NONE)\nadd_custom_target(ok)\n"}}"#,
    )?;
    assert_eq!(
        dup_key.get("ok").and_then(Value::as_bool),
        Some(true),
        "{}",
        diag_text(&dup_key)
    );
    Ok(())
}

#[test]
fn reject_non_utf8_in_every_string_field() -> TestResult {
    for (op, field) in [
        ("configure", "buildType"),
        ("configure", "generator"),
        ("configure", "preset"),
        ("explain", "symbol"),
        ("explain", "config"),
    ] {
        let mut input = format!(r#"{{"op":"{op}","files":{{}},"{field}":"bad-"#).into_bytes();
        let position = input.len();
        input.extend_from_slice(b"\xff\"}");
        let response = call_raw(&input)?;
        assert_eq!(
            response.get("ok").and_then(Value::as_bool),
            Some(false),
            "{field}"
        );
        let diagnostic = response
            .get("diagnostics")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .ok_or("Diagnostic is missing.")?;
        assert_eq!(
            diagnostic.get("category").and_then(Value::as_str),
            Some("INPUT"),
            "{field}"
        );
        assert_eq!(
            diagnostic.get("message").and_then(Value::as_str),
            Some(format!("The request is not valid UTF-8 at byte {position}.").as_str()),
            "{field}"
        );
    }
    Ok(())
}

#[test]
fn configure_nested_file_with_posix_preset_paths() -> TestResult {
    let response = call(Value::object_from([
        ("op", Value::string("configure")),
        ("preset", Value::string("virtual")),
        (
            "files",
            Value::object_from([
                (
                    "CMakeLists.txt",
                    Value::string(
                        "cmake_minimum_required(VERSION 4.5)\nproject(Virtual NONE)\nadd_subdirectory(nested)",
                    ),
                ),
                (
                    "nested/CMakeLists.txt",
                    Value::string("add_custom_target(virtual)"),
                ),
                (
                    "CMakePresets.json",
                    Value::string(
                        r#"{"version": 3, "configurePresets": [
                {"name": "virtual", "generator": "Ninja", "binaryDir": "/output/build"}
            ]}"#,
                    ),
                ),
            ]),
        ),
    ]))?;
    assert_eq!(
        response.get("ok").and_then(Value::as_bool),
        Some(true),
        "{}",
        diag_text(&response)
    );
    assert!(
        response
            .get("files")
            .and_then(|files| files.get("build.ninja"))
            .and_then(Value::as_str)
            .is_some()
    );
    assert_eq!(
        response
            .get("targets")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("name"))
            .and_then(Value::as_str),
        Some("virtual")
    );
    Ok(())
}

#[test]
fn recursion_stops_at_the_wasm_ceiling_even_with_a_higher_override() -> TestResult {
    let request = Value::object_from([
        ("op", Value::string("configure")),
        (
            "files",
            Value::object_from([(
                "CMakeLists.txt",
                Value::string(
                    "cmake_minimum_required(VERSION 4.5)\nset(CMAKE_MAXIMUM_RECURSION_DEPTH 5000)\nfunction(f)\n  f()\nendfunction()\nf()\n",
                ),
            )]),
        ),
    ]);
    // On a native test host the API stack guard applies. Give it a known 8 MiB stack and
    // a 4 MiB budget, so that debug frames (about 5.2 KB each on Windows) reach depth 200.
    let response = std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || wefti_api::with_stack_budget(4 * 1024 * 1024, || call(request)))?
        .join()
        .map_err(|_| "The configure thread panicked.")??;
    assert_eq!(response.get("ok").and_then(Value::as_bool), Some(false));
    let text = diag_text(&response);
    assert!(
        text.contains(&format!(
            "Maximum recursion depth of {} exceeded",
            crate::project::WASM_MAX_RECURSION
        )),
        "{text}"
    );
    Ok(())
}

fn configure(lists: &str) -> Result<Value, JsonError> {
    call(Value::object_from([
        ("op", Value::string("configure")),
        (
            "files",
            Value::object_from([
                ("CMakeLists.txt", Value::string(lists)),
                ("main.cpp", Value::string("int main() { return 0; }\n")),
            ]),
        ),
    ]))
}

fn generated_file<'a>(response: &'a Value, name: &str) -> Option<&'a str> {
    response.get("files")?.get(name)?.as_str()
}

fn errors(response: &Value) -> Vec<(String, u64, String)> {
    response
        .get("diagnostics")
        .and_then(Value::as_array)
        .unwrap_or_default()
        .iter()
        .filter(|diag| diag.get("severity").and_then(Value::as_str) == Some("error"))
        .map(|diag| {
            let field = |name| diag.get(name).and_then(Value::as_str).unwrap_or_default();
            let line = diag.get("line").and_then(Value::as_u64).unwrap_or_default();
            (field("file").to_owned(), line, field("message").to_owned())
        })
        .collect()
}

#[test]
fn file_generate_outputs_are_written_and_returned() -> TestResult {
    let response = configure(concat!(
        "cmake_minimum_required(VERSION 4.5)\n",
        "project(Generated LANGUAGES CXX)\n",
        "add_executable(app main.cpp)\n",
        "file(GENERATE OUTPUT info.txt CONTENT \"$<TARGET_FILE_NAME:app> $<CONFIG>\\n\")\n",
        "string(ASCII 255 byte)\n",
        "file(WRITE ${CMAKE_BINARY_DIR}/raw.bin \"a${byte}b\")\n",
    ))?;
    assert_eq!(
        response.get("ok").and_then(Value::as_bool),
        Some(true),
        "{}",
        diag_text(&response)
    );
    let expected = if cfg!(windows) {
        "app Debug\r\n"
    } else {
        "app Debug\n"
    };
    assert_eq!(generated_file(&response, "info.txt"), Some(expected));
    assert_eq!(generated_file(&response, "raw.bin"), Some("a\u{fffd}b"));
    Ok(())
}

#[test]
fn file_generate_errors_fail_at_the_call_site() -> TestResult {
    let response = configure(concat!(
        "cmake_minimum_required(VERSION 4.5)\n",
        "project(Generated LANGUAGES NONE)\n",
        "file(GENERATE OUTPUT bad.txt CONTENT \"$<BOGUS:1>\")\n",
    ))?;
    assert_eq!(response.get("ok").and_then(Value::as_bool), Some(false));
    let errors = errors(&response);
    assert_eq!(errors.len(), 1, "{errors:?}");
    let (file, line, message) = &errors[0];
    assert_eq!((file.as_str(), *line), ("CMakeLists.txt", 3));
    assert!(
        message.starts_with("Error evaluating generator expression:")
            && message.contains("$<BOGUS:1>"),
        "{message}"
    );
    Ok(())
}

#[test]
fn a_generate_error_is_reported_once_with_its_location() -> TestResult {
    let response = configure(concat!(
        "cmake_minimum_required(VERSION 4.5)\n",
        "project(Generated LANGUAGES CXX)\n",
        "add_executable(app main.cpp)\n",
        "target_compile_definitions(app PRIVATE $<BOGUS:1>)\n",
    ))?;
    assert_eq!(response.get("ok").and_then(Value::as_bool), Some(false));
    let errors = errors(&response);
    assert_eq!(errors.len(), 1, "{errors:?}");
    let (file, line, message) = &errors[0];
    assert_eq!((file.as_str(), *line), ("CMakeLists.txt", 4), "{message}");
    assert!(message.contains("$<BOGUS:1>"), "{message}");
    Ok(())
}

#[test]
fn the_playground_platform_is_linux() -> TestResult {
    let response = configure(concat!(
        "cmake_minimum_required(VERSION 4.5)\n",
        "project(Platform LANGUAGES NONE)\n",
        "if(NOT LINUX OR NOT UNIX OR APPLE OR WIN32)\n",
        "  message(FATAL_ERROR \"LINUX=${LINUX} UNIX=${UNIX}\")\n",
        "endif()\n",
    ))?;
    assert_eq!(
        response.get("ok").and_then(Value::as_bool),
        Some(true),
        "{}",
        diag_text(&response)
    );
    Ok(())
}

#[test]
fn shared_scripts_stop_at_small_memory_and_regex_limits() -> TestResult {
    let limits = crate::project::wasm_limits();
    for (script, expected) in [
        (
            format!("string(REPEAT x {} big)\n", limits.max_value_bytes + 1),
            "string result exceeds the value size limit.",
        ),
        (
            format!(
                "string(REGEX MATCH \"(a|aa)*c\" out \"{}\")\n",
                "a".repeat(64)
            ),
            "Regular expression matching exceeded step limit",
        ),
        (
            "foreach(i RANGE 1000000)\nendforeach()\n".to_owned(),
            "Configure reached its limit of 100000 commands.",
        ),
    ] {
        let response = configure(&format!(
            "cmake_minimum_required(VERSION 4.5)\nproject(Limits LANGUAGES NONE)\n{script}"
        ))?;
        assert_eq!(
            response.get("ok").and_then(Value::as_bool),
            Some(false),
            "{script}"
        );
        let text = diag_text(&response);
        assert!(text.contains(expected), "{script}: {text}");
    }
    Ok(())
}

#[test]
fn reject_a_request_over_the_size_limit_before_parsing() -> TestResult {
    let limit = super::MAX_REQUEST_BYTES;
    let mut input = br#"{"op":"configure","files":{"CMakeLists.txt":""#.to_vec();
    input.resize(limit + 1, b'x');
    let response = call_raw(&input)?;
    assert_eq!(response.get("ok").and_then(Value::as_bool), Some(false));
    let text = diag_text(&response);
    assert!(text.contains("The request is larger than"), "{text}");
    Ok(())
}

#[test]
fn reject_a_request_that_nests_too_deep() -> TestResult {
    let depth = 200;
    let input = format!(
        r#"{{"op":"configure","extra":{}{}}}"#,
        "[".repeat(depth),
        "]".repeat(depth)
    );
    let response = call_raw(input.as_bytes())?;
    assert_eq!(response.get("ok").and_then(Value::as_bool), Some(false));
    let text = diag_text(&response);
    assert!(text.contains("INPUT"), "{text}");
    Ok(())
}

#[test]
fn a_configure_has_a_finite_wall_clock_budget() {
    let budget = crate::project::wasm_limits().wall_budget;
    assert_eq!(budget, Some(std::time::Duration::from_secs(5)));
}

#[test]
fn a_configure_stops_when_the_real_wall_clock_budget_expires() -> TestResult {
    let mut files = BTreeMap::new();
    files.insert(
        "CMakeLists.txt".to_owned(),
        "cmake_minimum_required(VERSION 3.25)\nproject(Loop NONE)\nforeach(i RANGE 50000)\n  set(v \"${i}\")\nendforeach()\n".to_owned(),
    );
    let mut request = BTreeMap::new();
    request.insert("op".to_owned(), "configure".to_json());
    request.insert("files".to_owned(), files.to_json());
    let request = Value::Object(
        request
            .into_iter()
            .map(|(k, v)| (wefti_base::BString::from(k), v))
            .collect(),
    );
    let project = crate::project::Project::from_json(&request)
        .map_err(|err| format!("parse project: {}", diag_text(&err)))?;
    let error = match project.evaluate_with_budget(std::time::Duration::ZERO) {
        Ok(_) => return Err("Expected the zero wall-clock budget to expire.".into()),
        Err(error) => error,
    };
    let text = diag_text(&error);
    assert!(
        text.contains("Execution exceeded the configured wall-clock budget."),
        "{text}"
    );
    Ok(())
}

#[test]
fn ninja_multi_config_install_export_guards_each_configuration() -> TestResult {
    let mut request = BTreeMap::new();
    request.insert("op".to_owned(), "configure".to_json());
    request.insert("generator".to_owned(), "Ninja Multi-Config".to_json());
    request.insert("files".to_owned(), example("library-export")?.to_json());
    let response = call(request.to_json())?;
    assert_eq!(
        response.get("ok").and_then(Value::as_bool),
        Some(true),
        "{}",
        diag_text(&response)
    );
    let script = response
        .get("files")
        .and_then(|files| files.get("cmake_install.cmake"))
        .and_then(Value::as_str)
        .ok_or("Missing cmake_install.cmake")?;
    for (guard, filename) in [
        (
            "if(CMAKE_INSTALL_CONFIG_NAME MATCHES \"^([Dd][Ee][Bb][Uu][Gg])$\")",
            "-debug.cmake",
        ),
        (
            "if(CMAKE_INSTALL_CONFIG_NAME MATCHES \"^([Rr][Ee][Ll][Ee][Aa][Ss][Ee])$\")",
            "-release.cmake",
        ),
        (
            "if(CMAKE_INSTALL_CONFIG_NAME MATCHES \"^([Rr][Ee][Ll][Ww][Ii][Tt][Hh][Dd][Ee][Bb][Ii][Nn][Ff][Oo])$\")",
            "-relwithdebinfo.cmake",
        ),
    ] {
        let guard_pos = script
            .find(guard)
            .ok_or_else(|| format!("Missing guard {guard} in:\n{script}"))?;
        let file_pos = script
            .find(filename)
            .ok_or_else(|| format!("Missing {filename} in:\n{script}"))?;
        assert!(
            guard_pos < file_pos,
            "Expected {guard} before {filename} in:\n{script}"
        );
    }
    Ok(())
}

#[test]
fn build_files_stop_at_the_size_and_entry_limits() -> TestResult {
    use std::path::Path;
    use wefti_host::{Host, PureHost};

    use crate::response::{
        MAX_BUILD_ENTRIES, MAX_BUILD_FILE_BYTES, MAX_BUILD_TOTAL_BYTES, build_files,
    };

    let build = Path::new(if cfg!(windows) { "C:/build" } else { "/build" });
    let file_limit = usize::try_from(MAX_BUILD_FILE_BYTES)?;
    let fresh = || -> Result<PureHost, Box<dyn std::error::Error>> {
        let host = PureHost::default();
        host.create_dir_all(&build.join("sub"))?;
        host.seed_file(&build.join("build.ninja"), b"rule cc\n")?;
        host.seed_file(&build.join("sub/a.txt"), b"a")?;
        Ok(host)
    };

    let host = fresh()?;
    let files = build_files(&host, build)?;
    assert_eq!(
        files.get("build.ninja").map(String::as_str),
        Some("rule cc\n")
    );
    assert_eq!(files.get("sub/a.txt").map(String::as_str), Some("a"));

    // One file at the limit is returned. One byte more is an error.
    let host = fresh()?;
    host.seed_file(&build.join("full.bin"), &vec![b'x'; file_limit])?;
    assert!(build_files(&host, build).is_ok());
    host.seed_file(&build.join("full.bin"), &vec![b'x'; file_limit + 1])?;
    let error = build_files(&host, build).err().unwrap_or_default();
    assert!(error.contains("full.bin"), "{error}");

    // Files under the per-file limit can exceed the total limit together.
    let host = fresh()?;
    let count = MAX_BUILD_TOTAL_BYTES / MAX_BUILD_FILE_BYTES + 1;
    for index in 0..count {
        host.seed_file(&build.join(format!("part{index}")), &vec![b'y'; file_limit])?;
    }
    let error = build_files(&host, build).err().unwrap_or_default();
    assert!(error.contains("together"), "{error}");

    // Many small entries stop at the entry limit.
    let host = fresh()?;
    for index in 0..MAX_BUILD_ENTRIES {
        host.seed_file(&build.join(format!("sub/f{index}")), b"")?;
    }
    let error = build_files(&host, build).err().unwrap_or_default();
    assert!(error.contains("files and directories"), "{error}");
    Ok(())
}
