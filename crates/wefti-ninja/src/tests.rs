// SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(unix)]
use wefti_host::WriteMode;
use wefti_host::{Follow, Host, ProcessResult, PureHost, RunOutput, RunRequest};

use crate::{BuildOptions, NinjaError, run_build};
#[cfg(unix)]
use crate::{invalid, read_optional};

fn sandbox(manifest: &str) -> Result<(PureHost, BuildOptions), NinjaError> {
    let host = PureHost::new("/b".into(), "/wefti".into());
    host.seed_file(Path::new("/b/build.ninja"), manifest.as_bytes())?;
    let options = BuildOptions {
        dir: "/b".into(),
        jobs: Some(1),
        keep_going: 1,
        ..BuildOptions::default()
    };
    Ok((host, options))
}

fn command(request: &RunRequest) -> &str {
    request
        .pipeline
        .first()
        .and_then(|command| command.args.last())
        .and_then(|arg| std::str::from_utf8(arg.as_slice()).ok())
        .unwrap_or_default()
}

fn exited(code: i32) -> RunOutput {
    RunOutput {
        results: vec![ProcessResult::Exited(code)],
        ..RunOutput::default()
    }
}

#[test]
fn restat_cleans_dependents_and_records_input_timestamp() -> Result<(), NinjaError> {
    let (host, options) = sandbox(
        "rule r\n  command = $out\n  restat = 1\nrule n\n  command = $out\nbuild a: r input\nbuild b: n a\ndefault b\n",
    )?;
    host.seed_file(Path::new("/b/input"), b"old")?;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = calls.clone();
    host.set_command_handler(move |host, request, _| {
        let path = request.cwd.join(command(request));
        observed.lock().unwrap().push(command(request).to_owned());
        if host.metadata(&path, Follow::Yes).is_err() {
            host.seed_file(&path, b"stable")?;
        }
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 2);
    host.seed_file(Path::new("/b/input"), b"changed")?;
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    assert_eq!(*calls.lock().unwrap(), ["a", "b", "a"]);
    Ok(())
}

#[test]
fn phony_alias_propagates_input_timestamp_and_missing_phony_is_dirty() -> Result<(), NinjaError> {
    let (host, mut options) = sandbox(
        "rule r\n  command = $out\nbuild marker: phony\nbuild alias: phony source\nbuild a: r alias\nbuild b: r marker\ndefault a b\n",
    )?;
    host.seed_file(Path::new("/b/source"), b"source")?;
    host.set_command_handler(|host, request, _| {
        host.seed_file(&request.cwd.join(command(request)), b"object")?;
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 2);
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    options.targets = vec!["a".into()];
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    host.seed_file(Path::new("/b/source"), b"new")?;
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    Ok(())
}

#[test]
fn validation_does_not_add_an_ordering_dependency() -> Result<(), NinjaError> {
    let (host, options) = sandbox(
        "rule r\n  command = $out\nbuild app: r |@ valid\nbuild valid: r app\ndefault app\n",
    )?;
    host.set_command_handler(|host, request, _| {
        host.seed_file(&request.cwd.join(command(request)), b"file")?;
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 2);
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    Ok(())
}

#[test]
fn dyndep_waits_for_scan_and_schedules_new_dependencies() -> Result<(), NinjaError> {
    let (host, mut options) = sandbox(
        "rule r\n  command = $out\nbuild scan.dd: r\nbuild reader.o: r || scan.dd\n  dyndep = scan.dd\nbuild writer.o: r || scan.dd\n  dyndep = scan.dd\ndefault reader.o\n",
    )?;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = calls.clone();
    options.jobs = Some(4);
    host.set_command_handler(move |host, request, _| {
        let name = command(request);
        observed.lock().unwrap().push(name.to_owned());
        let path = request.cwd.join(name);
        if name == "scan.dd" {
            host.seed_file(&path, b"ninja_dyndep_version = 1\nbuild reader.o: dyndep | writer.mod\nbuild writer.o | writer.mod: dyndep\n")?;
        } else {
            host.seed_file(&path, b"object")?;
            if name == "writer.o" {
                host.seed_file(&request.cwd.join("writer.mod"), b"module")?;
            }
        }
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 3);
    assert_eq!(*calls.lock().unwrap(), ["scan.dd", "writer.o", "reader.o"]);
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    Ok(())
}

#[test]
fn manifest_regenerates_before_selecting_default_targets() -> Result<(), NinjaError> {
    let (host, mut options) = sandbox("")?;
    options.manifest = Some("custom.ninja".into());
    host.seed_file(
        Path::new("/b/custom.ninja"),
        b"rule regen\n  command = regen\n  generator = 1\nbuild custom.ninja: regen source\n",
    )?;
    host.seed_file(Path::new("/b/source"), b"new")?;
    host.set_command_handler(|host, request, _| {
        if command(request) == "regen" {
            host.seed_file(
                &request.cwd.join("custom.ninja"),
                b"rule r\n  command = $out\nbuild new: r\ndefault new\n",
            )?;
        } else {
            host.seed_file(&request.cwd.join("new"), b"target")?;
        }
        Ok(exited(0))
    })?;
    let result = run_build(&options, &host)?;
    assert_eq!(result.reloads, 1);
    assert_eq!(result.edges_built, 2);
    Ok(())
}

#[test]
fn manifest_reload_has_a_limit() -> Result<(), NinjaError> {
    let (host, options) = sandbox(
        "rule regen\n  command = regen\n  generator = 1\nbuild build.ninja: regen force\nbuild force: phony\n",
    )?;
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = count.clone();
    host.set_command_handler(move |host, request, _| {
        observed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = request.cwd.join("build.ninja");
        let bytes = host.read(&path, wefti_host::ReadRange::All { limit: 4096 })?;
        host.seed_file(&path, &bytes)?;
        Ok(exited(0))
    })?;
    let error = run_build(&options, &host).expect_err("regeneration must terminate");
    assert!(error.to_string().contains("100 reloads"));
    assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 101);
    Ok(())
}

#[test]
fn failures_obey_keep_going_and_block_downstream_edges() -> Result<(), NinjaError> {
    let (host, mut options) = sandbox(
        "rule r\n  command = $out\nbuild a: r\nbuild b: r\nbuild downstream: r a\ndefault downstream b\n",
    )?;
    host.set_command_handler(|host, request, _| match command(request) {
        "a" => Ok(exited(2)),
        "b" => {
            host.seed_file(&request.cwd.join("b"), b"independent")?;
            Ok(exited(0))
        }
        _ => panic!("A failed prerequisite must block its dependent"),
    })?;
    let first = run_build(&options, &host)?;
    assert_eq!((first.failed, first.edges_built), (1, 0));
    options.keep_going = 0;
    let second = run_build(&options, &host)?;
    assert_eq!((second.failed, second.edges_built), (1, 1));
    Ok(())
}

#[test]
fn limited_pool_preserves_capacity_and_console_inherits_streams() -> Result<(), NinjaError> {
    let (host, mut options) = sandbox(
        "pool serial\n  depth = 1\nrule r\n  command = $out\n  pool = serial\nbuild a: r\nbuild b: r\nbuild c: r\n  pool = console\ndefault a b c\n",
    )?;
    let rendezvous = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let sync = rendezvous.clone();
    options.jobs = Some(3);
    host.set_command_handler(move |host, request, _| {
        assert_ne!(command(request), "");
        if command(request) == "c" {
            assert_eq!(request.stdout, wefti_host::Output::Inherit);
            assert_eq!(request.stderr, wefti_host::Output::Inherit);
            assert_eq!(request.stdin, wefti_host::Input::Inherit);
            *sync.0.lock().unwrap() = true;
            sync.1.notify_all();
        } else if command(request) == "a" {
            let (_guard, wait) = sync
                .1
                .wait_timeout_while(sync.0.lock().unwrap(), Duration::from_secs(5), |console| {
                    !*console
                })
                .unwrap();
            assert!(
                !wait.timed_out(),
                "The console edge must have a worker while a runs"
            );
        } else {
            assert!(
                host.metadata(&request.cwd.join("a"), Follow::Yes).is_ok(),
                "The serial pool must wait for a"
            );
        }
        host.seed_file(&request.cwd.join(command(request)), b"out")?;
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 3);
    Ok(())
}

#[test]
fn dry_run_and_response_file_lifecycle() -> Result<(), NinjaError> {
    let (host, mut options) = sandbox(
        "rule r\n  command = tool @$out.rsp\n  rspfile = $out.rsp\n  rspfile_content = $in_newline\nbuild a: r first second\n",
    )?;
    host.seed_file(Path::new("/b/first"), b"1")?;
    host.seed_file(Path::new("/b/second"), b"2")?;
    let rsp = Path::new("/b/a.rsp");
    options.dry_run = true;
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    for path in [
        rsp,
        Path::new("/b/.ninja_log"),
        Path::new("/b/.ninja_deps"),
        Path::new("/b/.wefti-ninja.lock"),
    ] {
        assert!(host.metadata(path, Follow::Yes).is_err());
    }
    options.dry_run = false;
    host.set_command_handler(|host, _, _| {
        let bytes = host.read(
            Path::new("/b/a.rsp"),
            wefti_host::ReadRange::All { limit: 4096 },
        )?;
        assert_eq!(bytes, b"first\nsecond");
        Ok(exited(1))
    })?;
    assert_eq!(run_build(&options, &host)?.failed, 1);
    assert!(host.metadata(rsp, Follow::Yes).is_ok());
    host.set_command_handler(|host, _, _| {
        host.seed_file(Path::new("/b/a"), b"out")?;
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    assert!(host.metadata(rsp, Follow::Yes).is_err());
    Ok(())
}

#[test]
fn rejects_cycles_and_missing_sources() -> Result<(), NinjaError> {
    let (host, options) = sandbox("build a: phony b\nbuild b: phony a\n")?;
    assert!(
        run_build(&options, &host)
            .expect_err("cycle")
            .to_string()
            .contains("Dependency cycle")
    );
    host.seed_file(Path::new("/b/build.ninja"), b"build a: phony source\n")?;
    assert!(
        run_build(&options, &host)
            .expect_err("missing")
            .to_string()
            .contains("'source'")
    );
    Ok(())
}

#[test]
fn order_only_changes_do_not_rebuild_the_consumer() -> Result<(), NinjaError> {
    let (host, options) = sandbox(
        "rule r\n  command = $out\nbuild order: r stamp\nbuild app: r input || order\ndefault app\n",
    )?;
    for path in ["input", "stamp"] {
        host.seed_file(&options.dir.join(path), b"in")?;
    }
    host.set_command_handler(|host, request, _| {
        host.seed_file(&request.cwd.join(command(request)), b"out")?;
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 2);
    host.seed_file(&options.dir.join("stamp"), b"new")?;
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    Ok(())
}

#[test]
fn missing_depfile_rebuilds_and_removed_header_dirties_the_edge() -> Result<(), NinjaError> {
    let (host, options) =
        sandbox("rule r\n  command = $out\n  depfile = $out.d\nbuild a: r src\n")?;
    host.seed_file(Path::new("/b/src"), b"source")?;
    host.seed_file(Path::new("/b/header.h"), b"header")?;
    host.set_command_handler(|host, request, _| {
        let deps = if host
            .metadata(&request.cwd.join("header.h"), Follow::Yes)
            .is_ok()
        {
            &b"a: src header.h\n"[..]
        } else {
            &b"a: src\n"[..]
        };
        host.seed_file(&request.cwd.join("a.d"), deps)?;
        host.seed_file(&request.cwd.join("a"), b"output")?;
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    host.remove_file(Path::new("/b/a.d"))?;
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    host.remove_file(Path::new("/b/header.h"))?;
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    Ok(())
}

#[test]
fn changed_command_or_response_content_rebuilds_the_output() -> Result<(), NinjaError> {
    let manifest = |command: &str, content: &str| {
        format!(
            "rule r\n  command = {command} $out\n  rspfile = $out.rsp\n  rspfile_content = {content}\nbuild a: r src\n"
        )
    };
    let (host, options) = sandbox(&manifest("one", "x"))?;
    host.seed_file(Path::new("/b/src"), b"source")?;
    host.set_command_handler(|host, request, _| {
        host.seed_file(&request.cwd.join("a"), b"output")?;
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    host.seed_file(Path::new("/b/build.ninja"), manifest("two", "x").as_bytes())?;
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    host.seed_file(Path::new("/b/build.ninja"), manifest("two", "y").as_bytes())?;
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    Ok(())
}

#[test]
fn deps_log_inputs_rebuild_only_their_dependents() -> Result<(), NinjaError> {
    let (host, options) = sandbox(
        "rule cc\n  command = $out\n  depfile = $out.d\n  deps = gcc\nrule gen\n  command = $out\nbuild gen.h: gen gen.in\nbuild a: cc a.src || gen.h\nbuild b: cc b.src\n",
    )?;
    for path in ["gen.in", "a.src", "b.src", "header.h"] {
        host.seed_file(&options.dir.join(path), b"in")?;
    }
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = calls.clone();
    host.set_command_handler(move |host, request, _| {
        let output = command(request);
        observed.lock().unwrap().push(output.to_owned());
        let deps = match output {
            "a" => &b"a: a.src gen.h header.h\n"[..],
            "b" => &b"b: b.src\n"[..],
            _ => &b""[..],
        };
        if !deps.is_empty() {
            host.seed_file(&request.cwd.join(format!("{output}.d")), deps)?;
        }
        host.seed_file(&request.cwd.join(output), b"out")?;
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 3);
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    calls.lock().unwrap().clear();
    host.seed_file(Path::new("/b/header.h"), b"changed")?;
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    host.seed_file(Path::new("/b/gen.in"), b"changed")?;
    assert_eq!(run_build(&options, &host)?.edges_built, 2);
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    assert_eq!(*calls.lock().unwrap(), ["a", "gen.h", "a"]);
    Ok(())
}

#[cfg(unix)]
#[test]
fn golden_ninja_interop() -> Result<(), NinjaError> {
    use std::io::ErrorKind;
    use wefti_host::{CommandSpec, Input, NativeHost, Output};

    let host = NativeHost::new()?;
    let ninja = host
        .env_get(b"WEFTI_NINJA_TEST_BINARY")
        .unwrap_or_else(|| "ninja".into());
    let run_ninja = |dir: &Path, args: &[&str]| {
        host.run_bounded(
            &RunRequest {
                pipeline: vec![CommandSpec {
                    program: ninja.clone(),
                    args: args.iter().map(|&arg| arg.into()).collect(),
                }],
                cwd: dir.into(),
                env: host.env_all(),
                stdin: Input::Null,
                stdout: Output::Capture,
                stderr: Output::SharedWithStdout,
                timeout: Some(Duration::from_secs(30)),
                tee: false,
                default_error_mode: false,
            },
            1024 * 1024,
        )
    };
    let version = run_ninja(&host.initial_cwd(), &["--version"])?;
    if matches!(version.results.first(), Some(ProcessResult::SpawnFailed(error)) if error.kind == ErrorKind::NotFound)
    {
        return Ok(());
    }
    assert_eq!(version.results, [ProcessResult::Exited(0)]);
    let now = host.now();
    let dir = Path::new("/tmp").join(format!(
        "wefti-ninja-golden-{}-{}-{}",
        host.system().pid,
        now.secs,
        now.nanos
    ));
    host.create_private_dir(&dir)?;
    struct Cleanup<'a>(&'a dyn Host, &'a Path);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = self.0.remove_dir_all(self.1);
        }
    }
    let _cleanup = Cleanup(&host, &dir);
    for (path, bytes) in [
        ("shared.h", &b"#define NUMBER 2\n"[..]),
        ("a.c", &b"#include \"shared.h\"\nint a(void) { return NUMBER; }\n"[..]),
        ("b.cpp", &b"#include \"shared.h\"\nint b() { return NUMBER; }\n"[..]),
        ("main.cpp", &b"extern \"C\" int a(); int b(); int main() { return a() - b(); }\n"[..]),
        ("rules.ninja", &b"rule cc\n  command = cc -MMD -MF $out.d -c $in -o $out\n  deps = gcc\n  depfile = $out.d\nrule cxx\n  command = c++ -MMD -MF $out.d -c $in -o $out\n  deps = gcc\n  depfile = $out.d\nrule link\n  command = c++ $in -o $out\n"[..]),
        ("build.ninja", &b"ninja_required_version = 1.11\ninclude rules.ninja\nbuild a.o: cc a.c\nbuild b.o: cxx b.cpp\nbuild main.o: cxx main.cpp\nbuild app: link a.o b.o main.o\ndefault app\n"[..]),
    ] {
        host.write(&dir.join(path), bytes, WriteMode::CreateNew)?;
    }
    let build_dir = dir.clone();
    let objects = ["a.o", "b.o", "main.o", "app"];
    let initial = run_ninja(&build_dir, &["-j", "2"])?;
    assert_eq!(
        initial.results,
        [ProcessResult::Exited(0)],
        "{}",
        String::from_utf8_lossy(&initial.stdout)
    );
    let options = BuildOptions {
        dir: build_dir.clone(),
        jobs: Some(2),
        keep_going: 1,
        ..BuildOptions::default()
    };
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    let before = objects.map(|path| {
        host.metadata(&build_dir.join(path), Follow::Yes)
            .map(|meta| meta.mtime)
    });
    host.sleep(Duration::from_millis(20));
    host.write(
        &dir.join("shared.h"),
        b"#define NUMBER 3\n",
        WriteMode::Truncate,
    )?;
    let outcome = run_build(&options, &host)?;
    assert_eq!((outcome.edges_built, outcome.failed), (3, 0));
    for (index, (path, before)) in objects.into_iter().zip(before).enumerate() {
        let after = host.metadata(&build_dir.join(path), Follow::Yes)?.mtime;
        let before = before?;
        assert_eq!(after > before, index != 2, "{path}");
    }
    let final_run = run_ninja(&build_dir, &[])?;
    assert_eq!(final_run.results, [ProcessResult::Exited(0)]);
    assert!(
        String::from_utf8_lossy(&final_run.stdout).contains("no work to do"),
        "{}",
        String::from_utf8_lossy(&final_run.stdout)
    );
    let log = read_optional(&host, &build_dir.join(".ninja_log"), 4096)?
        .ok_or_else(|| invalid("Missing build log"))?;
    let version = String::from_utf8_lossy(&version.stdout);
    let expected = if version.starts_with("1.11") {
        Some(5)
    } else if version.starts_with("1.12") {
        Some(6)
    } else if version.starts_with("1.13") {
        Some(7)
    } else {
        None
    };
    if let Some(version) = expected {
        assert!(log.starts_with(format!("# ninja log v{version}\n").as_bytes()));
    }
    Ok(())
}

#[test]
fn persists_dependencies_before_dispatch_and_cleans_interrupted_outputs() -> Result<(), NinjaError>
{
    use std::sync::atomic::{AtomicBool, Ordering};

    let (host, mut options) = sandbox(
        "rule cc\n  command = $out\n  deps = gcc\n  depfile = $out.d\nbuild first: cc\nbuild interrupted: cc first\nbuild last: cc interrupted\ndefault last\n",
    )?;
    let stop = Arc::new(AtomicBool::new(false));
    let observed = stop.clone();
    options.cancel = Some(Arc::new(move || stop.load(Ordering::Relaxed)));
    host.set_command_handler(move |host, request, _| {
        let dir = &request.cwd;
        match command(request) {
            "first" => {
                host.seed_file(&dir.join("first.d"), b"first: header.h\n")?;
                host.seed_file(&dir.join("header.h"), b"header")?;
                host.seed_file(&dir.join("first"), b"output")?;
                Ok(exited(0))
            }
            "interrupted" => {
                let error =
                    |error: NinjaError| wefti_host::HostError::unsupported(error.to_string());
                assert!(
                    crate::build_log::BuildLog::load(host, dir)
                        .map_err(error)?
                        .entries
                        .contains_key("first")
                );
                assert!(
                    crate::deps_log::DepsLog::load(host, dir)
                        .map_err(error)?
                        .get("first")
                        .is_some()
                );
                host.seed_file(&dir.join("interrupted.d"), b"interrupted:")?;
                host.seed_file(&dir.join("interrupted"), b"partial output")?;
                observed.store(true, Ordering::Relaxed);
                Ok(RunOutput {
                    results: vec![ProcessResult::Signaled(2)],
                    ..RunOutput::default()
                })
            }
            unexpected => panic!("Unexpected command {unexpected}"),
        }
    })?;
    let outcome = run_build(&options, &host)?;
    assert!(outcome.interrupted);
    assert_eq!(outcome.edges_built, 1);
    assert!(
        host.metadata(Path::new("/b/interrupted"), Follow::No)
            .is_err()
    );
    assert!(
        host.metadata(Path::new("/b/interrupted.d"), Follow::No)
            .is_err()
    );
    assert!(host.metadata(Path::new("/b/last"), Follow::No).is_err());
    Ok(())
}

#[test]
fn generator_inherits_lock_and_preserves_nested_restat_entries() -> Result<(), NinjaError> {
    use crate::build_log::{BuildLog, Entry};
    use crate::tools::run_tool;

    let (host, options) = sandbox(
        "rule regen\n  command = regen\n  generator = 1\n  restat = 1\nbuild build.ninja | other: regen input\nbuild all: phony\ndefault all\n",
    )?;
    let dir = Path::new("/b");
    let mut log = BuildLog::default();
    for path in ["build.ninja", "other", "untouched-by-parent"] {
        log.record(
            path,
            Entry {
                start: 0,
                end: 0,
                mtime: -1,
                hash: 0,
            },
        );
    }
    log.write(&host, dir)?;
    host.seed_file(&dir.join("other"), b"other")?;
    host.seed_file(&dir.join("untouched-by-parent"), b"file")?;
    host.seed_file(&dir.join("input"), b"new input")?;
    host.set_command_handler(|host, request, _| {
        let token = request
            .env
            .iter()
            .find(|(name, _)| name == "WEFTI_NINJA_LOCK_DIR")
            .map(|(_, value)| value.as_slice());
        assert_eq!(token, Some(b"/b".as_slice()));
        host.env_set(b"WEFTI_NINJA_LOCK_DIR", token);
        let path = request.cwd.join("build.ninja");
        let data = host.read(&path, wefti_host::ReadRange::All { limit: 4096 })?;
        host.seed_file(&path, &data)?;
        host.seed_file(&request.cwd.join("other"), b"regenerated")?;
        let names = ["build.ninja", "other", "untouched-by-parent"].map(String::from);
        let result = run_tool(&request.cwd, None, "restat", &names, host);
        host.env_set(b"WEFTI_NINJA_LOCK_DIR", None);
        result.map_err(|error| wefti_host::HostError::unsupported(error.to_string()))?;
        Ok(exited(0))
    })?;
    let outcome = run_build(&options, &host)?;
    assert_eq!((outcome.edges_built, outcome.reloads), (1, 1));
    let log = BuildLog::load(&host, dir)?;
    for path in ["build.ninja", "other", "untouched-by-parent"] {
        assert_eq!(
            log.entries[path].mtime,
            crate::dirty::mtime(&host, &dir.join(path), false)?.unwrap_or_default()
        );
    }
    Ok(())
}

#[test]
fn loads_ready_dyndep_while_another_command_runs() -> Result<(), NinjaError> {
    let (host, mut options) = sandbox(
        "rule r\n  command = $out\nbuild long: r\nbuild compiled: r || ready.dd\n  dyndep = ready.dd\ndefault long compiled\n",
    )?;
    options.jobs = Some(2);
    host.seed_file(
        Path::new("/b/ready.dd"),
        b"ninja_dyndep_version = 1.0.0\nbuild compiled: dyndep\n",
    )?;
    let sync = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    host.set_command_handler(move |host, request, _| {
        let name = command(request);
        if name == "long" {
            let (_guard, wait) = sync
                .1
                .wait_timeout_while(sync.0.lock().unwrap(), Duration::from_secs(3), |compiled| {
                    !*compiled
                })
                .unwrap();
            assert!(
                !wait.timed_out(),
                "The dependent command needs a worker while long runs"
            );
        } else if name == "compiled" {
            *sync.0.lock().unwrap() = true;
            sync.1.notify_all();
        }
        host.seed_file(&request.cwd.join(name), b"output")?;
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 2);
    Ok(())
}

#[test]
fn builds_successfully_after_both_logs_exceed_the_size_limit() -> Result<(), NinjaError> {
    let (host, options) = sandbox("rule r\n  command = $out\nbuild a: r\n")?;
    let bytes = vec![b'x'; crate::build_log::MAX_LOG as usize + 1];
    for path in ["/b/.ninja_log", "/b/.ninja_deps"] {
        host.seed_file(Path::new(path), &bytes)?;
    }
    drop(bytes);
    host.set_command_handler(|host, request, _| {
        host.seed_file(&request.cwd.join(command(request)), b"output")?;
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    let stderr = host.stream_bytes(wefti_host::Stream::Stderr);
    let warnings = String::from_utf8_lossy(stderr.as_slice());
    assert_eq!(
        warnings.matches("exceeds the size limit").count(),
        2,
        "{warnings}"
    );
    Ok(())
}

#[test]
fn rejects_depfile_that_only_names_a_secondary_output() -> Result<(), NinjaError> {
    let (host, options) =
        sandbox("rule cc\n  command = cc\n  depfile = a.d\nbuild a | b: cc\ndefault a\n")?;
    host.seed_file(Path::new("/b/a.d"), b"b: missing.h\n")?;
    let depfile = options.dir.join("a.d");
    let error = run_build(&options, &host).expect_err("depfile must name the primary output");
    assert!(error.to_string().contains(&format!(
        "depfile {} does not mention output a",
        depfile.display()
    )));
    Ok(())
}

#[test]
fn gcc_depfile_merges_rules_that_name_only_secondary_or_other_outputs() -> Result<(), NinjaError> {
    let (host, options) = sandbox(
        "rule cc\n  command = compile\n  deps = gcc\n  depfile = out.d\nbuild primary | secondary: cc\n",
    )?;
    for path in ["first.h", "second.h"] {
        host.seed_file(&Path::new("/b").join(path), b"header")?;
    }
    host.set_command_handler(|host, request, _| {
        let dir = &request.cwd;
        host.seed_file(
            &dir.join("out.d"),
            b"secondary: first.h\nalternate: second.h first.h\n",
        )?;
        for path in ["primary", "secondary"] {
            host.seed_file(&dir.join(path), b"file")?;
        }
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 1);
    let log = crate::deps_log::DepsLog::load(&host, Path::new("/b"))?;
    for path in ["primary", "secondary"] {
        let entry = log
            .get(path)
            .ok_or_else(|| crate::invalid("Missing dependency record"))?;
        assert_eq!(
            entry
                .inputs
                .iter()
                .map(|&id| log.path(id))
                .collect::<Vec<_>>(),
            ["first.h", "second.h"]
        );
    }
    assert_eq!(run_build(&options, &host)?.edges_built, 0);
    Ok(())
}

#[cfg(unix)]
#[test]
fn drains_large_output_and_keeps_diagnostics_and_dependencies() -> Result<(), NinjaError> {
    let (host, mut options) =
        sandbox("rule cc\n  command = compile\n  deps = msvc\nbuild compiled: cc\n")?;
    options.jobs = Some(256);
    host.set_command_handler(|host, request, emit| {
        use wefti_host::{Output, Stream};
        assert_eq!(request.stdout, Output::Stream);
        host.seed_file(&request.cwd.join("compiled"), b"output")?;
        emit(Stream::Stdout, b"start of diagnostics\n");
        let line = [b'x'; 4096];
        for _ in 0..60 {
            emit(Stream::Stdout, &line);
            emit(Stream::Stdout, b"\n");
        }
        emit(Stream::Stdout, b"Note: including fi");
        emit(Stream::Stdout, b"le: header.h\n");
        for _ in 0..60 {
            emit(Stream::Stdout, &line);
            emit(Stream::Stdout, b"\n");
        }
        emit(Stream::Stdout, b"end of diagnostics\n");
        Ok(exited(0))
    })?;
    let outcome = run_build(&options, &host)?;
    assert_eq!((outcome.edges_built, outcome.failed), (1, 0));
    let stdout = host.stream_bytes(wefti_host::Stream::Stdout);
    let stdout = String::from_utf8_lossy(stdout.as_slice());
    assert!(stdout.contains("start of diagnostics\n"));
    assert!(stdout.contains("end of diagnostics\n"));
    assert_eq!(
        stdout.matches("wefti: command output truncated (").count(),
        1
    );
    let log = crate::deps_log::DepsLog::load(&host, Path::new("/b"))?;
    let entry = log
        .get("compiled")
        .ok_or_else(|| crate::invalid("Missing dependency record"))?;
    assert_eq!(
        entry
            .inputs
            .iter()
            .map(|&id| log.path(id))
            .collect::<Vec<_>>(),
        ["header.h"]
    );
    Ok(())
}

#[test]
fn caret_target_builds_the_first_output_of_the_first_consuming_edge() -> Result<(), NinjaError> {
    let (host, mut options) = sandbox(
        "rule cc\n  command = $out\nbuild v.out: cc x.c |@ chk\nbuild oo.out: cc a.c || h.h\nbuild imp.out | imp2.out: cc b.c | h.h\nbuild first.out: cc h.h\nbuild chk: cc a.c\n",
    )?;
    for source in ["h.h", "a.c", "b.c", "x.c"] {
        host.seed_file(&Path::new("/b").join(source), b"source")?;
    }
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = calls.clone();
    host.set_command_handler(move |host, request, _| {
        observed.lock().unwrap().push(command(request).to_owned());
        host.seed_file(&request.cwd.join(command(request)), b"object")?;
        Ok(exited(0))
    })?;
    for (target, built) in [("h.h^", "oo.out"), ("./b.c^", "imp.out")] {
        options.targets = vec![target.into()];
        assert_eq!(run_build(&options, &host)?.edges_built, 1);
        assert_eq!(calls.lock().unwrap().pop().as_deref(), Some(built));
    }
    for (target, message) in [
        ("chk^", "'chk' has no out edge"),
        ("./missing^", "unknown target 'missing'"),
        ("h.h^^", "unknown target 'h.h^'"),
    ] {
        options.targets = vec![target.into()];
        let error = run_build(&options, &host).unwrap_err();
        assert_eq!(error.to_string(), message);
    }
    Ok(())
}

const DESCRIBED: &str = "rule cc\n  command = touch $out\n  description = CC $out\n";

fn dry_run_output(
    manifest: &str,
    jobs: usize,
    files: &[(&str, &str)],
) -> Result<String, NinjaError> {
    let (host, mut options) = sandbox(&format!("{DESCRIBED}{manifest}"))?;
    for (path, bytes) in files {
        host.seed_file(&Path::new("/b").join(path), bytes.as_bytes())?;
    }
    options.dry_run = true;
    options.jobs = Some(jobs);
    run_build(&options, &host)?;
    let stdout = host.stream_bytes(wefti_host::Stream::Stdout);
    Ok(String::from_utf8_lossy(stdout.as_slice()).into_owned())
}

fn assert_dry_run_order(
    manifest: &str,
    files: &[(&str, &str)],
    expected: &[&str],
) -> Result<(), NinjaError> {
    let total = expected.len();
    let lines = expected
        .iter()
        .enumerate()
        .map(|(index, output)| format!("[{}/{total}] CC {output}\n", index + 1))
        .collect::<String>();
    for jobs in [1, 8] {
        assert_eq!(dry_run_output(manifest, jobs, files)?, lines, "-j {jobs}");
    }
    Ok(())
}

#[test]
fn dry_run_starts_the_edge_with_the_longest_chain_first() -> Result<(), NinjaError> {
    assert_dry_run_order(
        "build b1: cc\nbuild a1: cc\nbuild a2: cc a1\nbuild a3: cc a2\nbuild c1: cc\nbuild c2: cc c1\nbuild all: phony a3 b1 c2\ndefault all\n",
        &[],
        &["a1", "c1", "b1", "a2", "c2", "a3"],
    )
}

#[test]
fn dry_run_breaks_equal_weights_by_manifest_order() -> Result<(), NinjaError> {
    assert_dry_run_order(
        "build z: cc\nbuild y: cc\nbuild x: cc\nbuild w2: cc w1\nbuild w1: cc\n",
        &[],
        &["w1", "z", "y", "x", "w2"],
    )
}

#[test]
fn phony_edges_add_no_weight_to_the_critical_path() -> Result<(), NinjaError> {
    assert_dry_run_order(
        "build a1: cc\nbuild p: phony a1\nbuild a3: cc p\nbuild d1: cc\nbuild d2: cc d1\nbuild d3: cc d2\n",
        &[],
        &["d1", "a1", "d2", "a3", "d3"],
    )
}

#[test]
fn order_only_inputs_extend_the_critical_path() -> Result<(), NinjaError> {
    assert_dry_run_order(
        "build e1: cc\nbuild e2: cc e1\nbuild o1: cc\nbuild o2: cc || o1\nbuild o3: cc o2\n",
        &[],
        &["o1", "e1", "o2", "e2", "o3"],
    )
}

#[test]
fn build_log_durations_do_not_change_the_order() -> Result<(), NinjaError> {
    assert_dry_run_order(
        "build b: cc in\nbuild c: cc in\nbuild a: cc in\nbuild y1: cc in\nbuild y2: cc y1\n",
        &[
            ("in", "source"),
            (
                ".ninja_log",
                "# ninja log v7\n0\t31\t0\ty1\t1\n32\t68\t0\tb\t2\n68\t105\t0\tc\t3\n105\t9737\t0\ta\t4\n9737\t9788\t0\ty2\t5\n",
            ),
        ],
        &["y1", "b", "c", "a", "y2"],
    )
}

#[test]
fn pool_releases_its_highest_priority_waiting_edge() -> Result<(), NinjaError> {
    assert_dry_run_order(
        "pool p\n  depth = 1\nbuild q1: cc\n  pool = p\nbuild q2: cc\n  pool = p\nbuild q3: cc\n  pool = p\nbuild h1: cc q3\nbuild h2: cc h1\nbuild r1: cc\n",
        &[],
        &["q3", "r1", "h1", "q1", "h2", "q2"],
    )
}

#[test]
fn pool_slot_goes_to_the_first_consumer_that_becomes_ready() -> Result<(), NinjaError> {
    assert_dry_run_order(
        "pool p\n  depth = 1\nbuild n: cc\nbuild qa: cc n\n  pool = p\nbuild qb: cc n\n  pool = p\nbuild hb: cc qb\nbuild hb2: cc hb\nbuild s1: cc\nbuild s2: cc s1\nbuild s3: cc s2\n",
        &[],
        &["n", "s1", "qa", "s2", "qb", "s3", "hb", "hb2"],
    )
}

#[test]
fn phony_edge_without_inputs_never_waits_in_the_queue() -> Result<(), NinjaError> {
    assert_dry_run_order(
        "build d: cc p\nbuild x: cc\nbuild p: phony\n",
        &[],
        &["d", "x"],
    )
}

#[test]
fn clean_phony_edge_never_waits_in_the_queue() -> Result<(), NinjaError> {
    assert_dry_run_order(
        "build d: cc || p\nbuild x: cc\nbuild p: phony s\n",
        &[("s", "source")],
        &["d", "x"],
    )
}

#[test]
fn consumers_of_the_first_output_take_the_pool_slot_first() -> Result<(), NinjaError> {
    assert_dry_run_order(
        "pool p1\n  depth = 1\nbuild m | m2: cc\nbuild y: cc m2\n  pool = p1\nbuild z: cc m\n  pool = p1\n",
        &[],
        &["m", "z", "y"],
    )
}

#[test]
fn clean_edge_does_not_hold_a_pool_slot() -> Result<(), NinjaError> {
    let (host, mut options) = sandbox(&format!(
        "{DESCRIBED}pool p1\n  depth = 1\nbuild c: cc s\n  pool = p1\nbuild a: cc c\n  pool = p1\nbuild b: cc\n  pool = p1\nbuild a2: cc a\n"
    ))?;
    host.seed_file(Path::new("/b/s"), b"source")?;
    host.set_command_handler(|host, request, _| {
        let output = command(request).trim_start_matches("touch ");
        host.seed_file(&request.cwd.join(output), b"object")?;
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 4);
    for output in ["a", "b", "a2"] {
        host.remove_file(&Path::new("/b").join(output))?;
    }
    let before = host.stream_bytes(wefti_host::Stream::Stdout).len();
    options.dry_run = true;
    assert_eq!(run_build(&options, &host)?.edges_built, 3);
    let stdout = host.stream_bytes(wefti_host::Stream::Stdout);
    assert_eq!(
        String::from_utf8_lossy(stdout.as_slice().get(before..).unwrap_or_default()),
        "[1/3] CC a\n[2/3] CC b\n[3/3] CC a2\n"
    );
    Ok(())
}

#[test]
fn console_edge_keeps_only_the_last_status_line_while_it_runs() -> Result<(), NinjaError> {
    let manifest = "build a1: cc\nbuild k: cc a0\n  pool = console\nbuild a0: cc\nbuild b1: cc\nbuild b2: cc b1\n";
    for jobs in [1, 8] {
        assert_eq!(
            dry_run_output(manifest, jobs, &[])?,
            "[1/5] CC a0\n[1/5] CC k\n[3/5] CC a1\n[5/5] CC b2\n",
            "-j {jobs}"
        );
    }
    Ok(())
}

#[test]
fn build_runs_the_critical_path_first() -> Result<(), NinjaError> {
    let (host, options) = sandbox(
        "rule r\n  command = $out\nbuild b1: r\nbuild a1: r\nbuild a2: r a1\nbuild a3: r a2\nbuild c1: r\nbuild c2: r c1\n",
    )?;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = calls.clone();
    host.set_command_handler(move |host, request, _| {
        observed.lock().unwrap().push(command(request).to_owned());
        host.seed_file(&request.cwd.join(command(request)), b"object")?;
        Ok(exited(0))
    })?;
    assert_eq!(run_build(&options, &host)?.edges_built, 6);
    assert_eq!(*calls.lock().unwrap(), ["a1", "a2", "c1", "b1", "a3", "c2"]);
    Ok(())
}

#[test]
fn pool_with_depth_two_keeps_two_edges_scheduled() -> Result<(), NinjaError> {
    assert_dry_run_order(
        "pool p\n  depth = 2\nbuild a: cc\n  pool = p\nbuild b: cc\n  pool = p\nbuild c: cc\n  pool = p\nbuild d: cc a\nbuild e: cc d\nbuild f: cc\n",
        &[],
        &["a", "b", "f", "d", "c", "e"],
    )
}

#[test]
fn consumers_of_a_multiple_output_edge_start_by_priority() -> Result<(), NinjaError> {
    assert_dry_run_order(
        "build m1 m2: cc\nbuild c2: cc m2\nbuild c1: cc m1\nbuild z: cc\n",
        &[],
        &["m1 m2", "z", "c2", "c1"],
    )
}

#[test]
fn console_edge_that_starts_first_shows_no_finished_edges() -> Result<(), NinjaError> {
    let manifest = "build k1: cc\n  pool = console\nbuild k2: cc\n  pool = console\nbuild a: cc\nbuild b: cc a\n";
    for jobs in [1, 8] {
        assert_eq!(
            dry_run_output(manifest, jobs, &[])?,
            "[0/4] CC k1\n[1/4] CC a\n[2/4] CC k2\n[3/4] CC b\n",
            "-j {jobs}"
        );
    }
    Ok(())
}

#[test]
fn keep_going_runs_independent_edges_in_priority_order() -> Result<(), NinjaError> {
    let (host, mut options) = sandbox(
        "rule r\n  command = $out\nbuild f: r\nbuild a: r f\nbuild b: r\nbuild c: r b\nbuild d: r c\n",
    )?;
    options.keep_going = 0;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = calls.clone();
    host.set_command_handler(move |host, request, _| {
        let output = command(request).to_owned();
        observed.lock().unwrap().push(output.clone());
        if output == "f" {
            return Ok(exited(1));
        }
        host.seed_file(&request.cwd.join(output), b"object")?;
        Ok(exited(0))
    })?;
    let outcome = run_build(&options, &host)?;
    assert_eq!((outcome.edges_built, outcome.failed), (3, 1));
    assert_eq!(*calls.lock().unwrap(), ["b", "f", "c", "d"]);
    Ok(())
}

#[test]
fn failures_print_the_ninja_failure_lines_and_stop_reason() -> Result<(), NinjaError> {
    // Ninja 1.13.2 lists each output, with a space after each one, after the
    // exit code. It prints no other line about the exit code.
    for (keep_going, reason) in [
        (1, "subcommand failed"),
        (2, "subcommands failed"),
        (3, "cannot make progress due to previous errors"),
        (0, "cannot make progress due to previous errors"),
    ] {
        let (host, mut options) =
            sandbox("rule r\n  command = $out\nbuild a b | c: r\nbuild d: r\nbuild e: r a\n")?;
        options.keep_going = keep_going;
        host.set_command_handler(|_, request, _| {
            Ok(RunOutput {
                results: vec![ProcessResult::Exited(if command(request) == "d" {
                    5
                } else {
                    3
                })],
                stdout: b"diagnostic\n".to_vec(),
                ..RunOutput::default()
            })
        })?;
        let outcome = run_build(&options, &host)?;
        let first = "FAILED: [code=3] a b c \na b\ndiagnostic\n";
        let second = "FAILED: [code=5] d \nd\ndiagnostic\n";
        let expected = if keep_going == 1 {
            format!("[1/3] a b\n{first}ninja: build stopped: {reason}.\n")
        } else {
            format!("[1/3] a b\n{first}[2/3] d\n{second}ninja: build stopped: {reason}.\n")
        };
        assert_eq!(
            host.stream_bytes(wefti_host::Stream::Stdout).to_string(),
            expected,
            "-k {keep_going}"
        );
        assert!(host.stream_bytes(wefti_host::Stream::Stderr).is_empty());
        assert_eq!(outcome.failed, if keep_going == 1 { 1 } else { 2 });
        // Ninja 1.13.2 exits with the code of the last failed command.
        assert_eq!(outcome.exit_code, if keep_going == 1 { 3 } else { 5 });
    }
    Ok(())
}
