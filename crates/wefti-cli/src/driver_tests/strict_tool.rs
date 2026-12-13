//! `cmake -E` tools in the child of a strict hermetic configure.
//!
//! The configure checks the operands of a tool before it starts the child.
//! These tests run the child alone, so only the strict host of the child
//! stops each escape.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use wefti_base::{BString, ByteSlice};
use wefti_host::{
    Follow, Host, HostResult, NativeHost, ProcessResult, PureHost, ReadRange, RunOutput, Stream,
    path,
};

use crate::run;

fn abs(path: &str) -> PathBuf {
    if cfg!(windows) {
        format!("C:{path}").into()
    } else {
        path.into()
    }
}

/// Return a host with the settings that a strict configure gives to a child.
fn strict_host() -> HostResult<Arc<PureHost>> {
    let exe = abs("/stage/bin/cmake");
    let host = Arc::new(PureHost::new(abs("/build"), exe.clone()));
    host.seed_file(&exe, b"")?;
    host.set_permissions(&exe, 0o755)?;
    host.seed_file(&abs("/project/CMakeLists.txt"), b"project(x)\n")?;
    host.seed_file(&abs("/private/data"), b"private file content")?;
    host.seed_file(&abs("/private/dir/keep"), b"keep")?;
    host.create_dir_all(&abs("/build"))?;
    let [project, build] = [abs("/project"), abs("/build")].map(|dir| path::from_native(&dir));
    host.env_set(b"WEFTI_HERMETIC", Some(b"strict"));
    host.env_set(
        b"WEFTI_HERMETIC_ALLOW_PATHS",
        Some(&[project.as_slice(), b";", &build].concat()),
    );
    host.env_set(b"WEFTI_HERMETIC_ALLOW_WRITE_PATHS", Some(&build));
    Ok(host)
}

fn link(host: &PureHost, target: &str, link: &str) -> HostResult<()> {
    let link = abs(link);
    if let Some(parent) = link.parent() {
        host.create_dir_all(parent)?;
    }
    host.symlink(&abs(target), &link)
}

/// Run `cmake -E <args>` and return the exit code and the new stderr text.
fn tool(host: &Arc<PureHost>, args: &[&str]) -> (i32, String) {
    let before = host.stream_bytes(Stream::Stderr).len();
    let argv: Vec<BString> = ["cmake", "-E"]
        .iter()
        .chain(args)
        .map(|arg| BString::from(*arg))
        .collect();
    let code = run(&argv, host.clone());
    let stderr = host.stream_bytes(Stream::Stderr);
    let new = stderr.get(before..).unwrap_or_default();
    (code, new.to_str_lossy().into_owned())
}

fn exists(host: &PureHost, file: &str) -> bool {
    host.metadata(&abs(file), Follow::No).is_ok()
}

fn read(host: &PureHost, file: &str) -> HostResult<Vec<u8>> {
    host.read(&abs(file), ReadRange::All { limit: 4096 })
}

#[test]
fn copy_directory_does_not_follow_a_link_out_of_the_roots() -> HostResult<()> {
    let host = strict_host()?;
    host.seed_file(&abs("/build/src/a.txt"), b"a")?;
    link(&host, "/private/data", "/build/src/leak.txt")?;
    host.seed_file(&abs("/build/tree/sub/pwn.txt"), b"pwn")?;
    link(&host, "/private/dir", "/build/out/sub")?;
    for command in [
        "copy_directory",
        "copy_directory_if_different",
        "copy_directory_if_newer",
    ] {
        let destination = format!("/build/{command}");
        let (code, stderr) = tool(&host, &[command, "/build/src", &destination]);
        assert_ne!(code, 0, "{command}");
        assert!(
            stderr.contains("WEFTI_HERMETIC_READ"),
            "{command}: {stderr}"
        );
        assert!(
            !exists(&host, &format!("{destination}/leak.txt")),
            "{command}"
        );

        let (code, stderr) = tool(&host, &[command, "/build/tree", "/build/out"]);
        assert_ne!(code, 0, "{command}");
        assert!(stderr.contains("WEFTI_HERMETIC"), "{command}: {stderr}");
        assert!(!exists(&host, "/private/dir/pwn.txt"), "{command}");
    }
    Ok(())
}

#[test]
fn rm_does_not_remove_a_directory_out_of_the_roots() -> HostResult<()> {
    let host = strict_host()?;
    link(&host, "/private", "/build/-link")?;
    for args in [
        &["rm", "-rf", "/build/link/"][..],
        &["rm", "-rf", "/build/link/."],
        &["rm", "-rf", "--", "-link/dir"],
        &["remove_directory", "/build/link/"],
        &["remove", "-link/data"],
    ] {
        if !exists(&host, "/build/link") {
            link(&host, "/private/dir", "/build/link")?;
        }
        // The host can also remove only the link, for example for `link/.`.
        let (_, stderr) = tool(&host, args);
        assert!(stderr.contains("WEFTI_HERMETIC"), "{args:?}: {stderr}");
        assert_eq!(read(&host, "/private/dir/keep")?, b"keep", "{args:?}");
        assert!(exists(&host, "/private/data"), "{args:?}");
    }
    // The link itself is an entry of the build directory.
    if !exists(&host, "/build/link") {
        link(&host, "/private/dir", "/build/link")?;
    }
    assert_eq!(tool(&host, &["rm", "-f", "/build/link"]).0, 0);
    assert!(!exists(&host, "/build/link"));
    assert!(exists(&host, "/private/dir/keep"));
    Ok(())
}

#[test]
fn tar_does_not_start_an_external_filter() -> HostResult<()> {
    let host = strict_host()?;
    let grzip = abs("/tools/grzip");
    host.seed_file(&grzip, b"")?;
    host.set_permissions(&grzip, 0o755)?;
    // Even an approved filter program does not run.
    host.env_set(
        b"WEFTI_HERMETIC_ALLOW_PROGRAMS",
        Some(&path::from_native(&grzip)),
    );
    host.env_set(b"PATH", Some(&path::from_native(&abs("/tools"))));
    host.seed_file(&abs("/build/evil.grz"), b"GRZipII\0")?;
    let started = Arc::new(AtomicBool::new(false));
    let record = Arc::clone(&started);
    host.set_command_handler(move |_, _, _| {
        record.store(true, Ordering::SeqCst);
        Ok(RunOutput::default())
    })?;
    for flags in ["tf", "xf", "tvf"] {
        let (code, stderr) = tool(&host, &["tar", flags, "/build/evil.grz"]);
        assert_ne!(code, 0, "{flags}");
        assert!(
            stderr.contains("external grzip filter"),
            "{flags}: {stderr}"
        );
    }
    assert!(!started.load(Ordering::SeqCst));
    Ok(())
}

#[test]
fn derived_paths_of_a_generator_tool_stay_in_the_roots() -> HostResult<()> {
    let host = strict_host()?;
    link(&host, "/private/data", "/build/f90/foo.mod")?;
    link(&host, "/private/data", "/build/f90/BAR.mod")?;
    for module in ["f90/foo", "f90/bar"] {
        let (code, stderr) = tool(&host, &["cmake_copy_f90_mod", module, "/build/out.stamp"]);
        assert_ne!(code, 0, "{module}");
        assert!(stderr.contains("WEFTI_HERMETIC_READ"), "{module}: {stderr}");
        assert!(!exists(&host, "/build/out.stamp"), "{module}");
    }
    link(&host, "/private/dir", "/build/p/Progress")?;
    host.seed_file(&abs("/private/dir/count.txt"), b"3\n")?;
    let (code, stderr) = tool(
        &host,
        &[
            "cmake_echo_color",
            "--progress-dir=/build/p",
            "--progress-num=1",
            "x",
        ],
    );
    assert_eq!(code, 0);
    assert!(stderr.contains("WEFTI_HERMETIC_READ"), "{stderr}");
    assert!(!exists(&host, "/private/dir/1"));
    Ok(())
}

#[test]
fn legitimate_tools_work_inside_the_roots() -> HostResult<()> {
    let host = strict_host()?;
    host.seed_file(&abs("/build/f90/ok.mod"), b"module\n")?;
    host.seed_file(&abs("/build/r/Progress/count.txt"), b"2\n")?;
    host.set_command_handler(|_, _, _| {
        Ok(RunOutput {
            results: vec![ProcessResult::Exited(0)],
            ..RunOutput::default()
        })
    })?;
    let cmake = path::from_native(&abs("/stage/bin/cmake")).to_string();
    let cases: &[&[&str]] = &[
        &["copy", "/project/CMakeLists.txt", "/build/copy.txt"],
        &["copy_directory", "/project", "/build/out"],
        &[
            "compare_files",
            "/project/CMakeLists.txt",
            "/build/out/CMakeLists.txt",
        ],
        &["md5sum", "/project/CMakeLists.txt"],
        &["cat", "/project/CMakeLists.txt"],
        &["touch", "stamp"],
        &["make_directory", "/build/new/dir"],
        &["tar", "cf", "/build/a.tar", "copy.txt"],
        &["rm", "-f", "/build/copy.txt"],
        &["tar", "xf", "/build/a.tar"],
        &["tar", "tf", "/build/a.tar"],
        &["cmake_copy_f90_mod", "f90/ok", "/build/ok.stamp", "GNU"],
        &[
            "cmake_echo_color",
            "--progress-dir=/build/r",
            "--progress-num=1",
            "x",
        ],
        &["rm", "-rf", "/build/out"],
        &["remove_directory", "/build/new"],
        &["chdir", "/build", &cmake, "-E", "true"],
    ];
    for args in cases {
        let (code, stderr) = tool(&host, args);
        assert_eq!(code, 0, "{args:?}: {stderr}");
        assert!(!stderr.contains("WEFTI_HERMETIC"), "{args:?}: {stderr}");
    }
    assert_eq!(read(&host, "/build/copy.txt")?, b"project(x)\n");
    assert_eq!(read(&host, "/build/ok.stamp")?, b"module\n");
    assert!(exists(&host, "/build/r/Progress/1"));
    assert!(!exists(&host, "/build/out") && !exists(&host, "/build/new"));
    let stdout = host
        .stream_bytes(Stream::Stdout)
        .to_str_lossy()
        .into_owned();
    assert!(
        stdout.contains("project(x)") && stdout.contains("copy.txt"),
        "{stdout}"
    );
    Ok(())
}

#[test]
fn the_exec_log_of_a_strict_child_stays_in_the_writable_roots() -> HostResult<()> {
    let host = NativeHost::new()?;
    let now = host.now();
    let temp = [b"TMPDIR".as_slice(), b"TEMP", b"TMP"]
        .into_iter()
        .find_map(|key| {
            host.env_get(key)
                .map(|value| path::to_native(&value))
                .filter(|path| path.is_absolute())
        })
        .unwrap_or_else(|| host.initial_cwd());
    let root = temp.join(format!(
        "wefti-strict-log-{}-{}-{}",
        host.system().pid,
        now.secs,
        now.nanos
    ));
    let result = check_exec_log(host, &root);
    let cleanup = NativeHost::new()?.remove_dir_all(&root);
    result.and(cleanup)
}

fn check_exec_log(host: NativeHost, root: &Path) -> HostResult<()> {
    let build = root.join("build");
    let outside = root.join("outside");
    host.create_dir_all(&build)?;
    host.create_dir_all(&outside)?;
    host.env_set(b"WEFTI_HERMETIC", Some(b"strict"));
    host.env_set(
        b"WEFTI_HERMETIC_ALLOW_WRITE_PATHS",
        Some(&path::from_native(&build)),
    );
    let host: Arc<dyn Host> = Arc::new(host);
    let argv: Vec<BString> = ["cmake", "-E", "true"].map(BString::from).to_vec();
    for (log, written) in [
        (outside.join("pwn.jsonl"), false),
        (build.join("calls.jsonl"), true),
    ] {
        host.env_set(b"WEFTI_EXEC_LOG", Some(&path::from_native(&log)));
        assert_eq!(run(&argv, Arc::clone(&host)), 0);
        assert_eq!(host.metadata(&log, Follow::No).is_ok(), written, "{log:?}");
    }
    // A tool cannot create a symlinked parent directory during the run and
    // redirect WEFTI_EXEC_LOG outside the writable root after it exits.
    let escape = build.join("escape");
    let escaped_log = escape.join("pwn.jsonl");
    host.env_set(b"WEFTI_EXEC_LOG", Some(&path::from_native(&escaped_log)));
    let link_argv = vec![
        BString::from("cmake"),
        BString::from("-E"),
        BString::from("create_symlink"),
        path::from_native(&outside),
        path::from_native(&escape),
    ];
    let code = run(&link_argv, Arc::clone(&host));
    if !cfg!(windows) {
        assert_eq!(code, 0);
    }
    assert!(
        host.metadata(&outside.join("pwn.jsonl"), Follow::No)
            .is_err()
    );
    assert!(
        host.metadata(&outside.join("pwn.jsonl.lock"), Follow::No)
            .is_err()
    );
    Ok(())
}
