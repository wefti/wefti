use std::io::ErrorKind;
use std::sync::atomic::{AtomicUsize, Ordering};

use wefti_base::{BString, ByteSlice};
use wefti_eval::{InterpConfig, RunMode};
use wefti_host::{
    CommandSpec, CopyOptions, Follow, HostResult, Input, Output, PureHost, ReadRange, RunRequest,
    WriteMode, path,
};

use super::*;

fn absolute(path: &str) -> PathBuf {
    if cfg!(windows) {
        format!("C:{path}").into()
    } else {
        path.into()
    }
}

fn setup(mode: HermeticMode) -> HostResult<(Arc<PureHost>, HermeticRuntime)> {
    setup_on(mode, false)
}

fn setup_on(mode: HermeticMode, windows: bool) -> HostResult<(Arc<PureHost>, HermeticRuntime)> {
    let source = absolute("/project");
    let build = absolute("/build");
    let tool = absolute("/bin/approved");
    let host = Arc::new(PureHost::new(source.clone(), tool.clone()));
    if windows {
        let mut system = host.system();
        system.sysname = "Windows".into();
        host.set_system(system)?;
    }
    host.seed_file(&source.join("CMakeLists.txt"), b"set(READY 1)\n")?;
    host.seed_file(&absolute("/private/data"), b"private file content")?;
    host.create_dir_all(&build)?;
    host.seed_file(&tool, b"")?;
    host.set_permissions(&tool, 0o755)?;
    host.env_set(b"PATH", Some(&path::from_native(&absolute("/bin"))));
    host.env_set(b"TOKEN", Some(b"private env value"));
    let mut services = Services::default();
    services.speed.hermetic = mode;
    let runtime = HermeticRuntime::new(host.clone(), &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    Ok((host, runtime))
}

fn request(host: &dyn Host, programs: &[&[u8]]) -> RunRequest {
    RunRequest {
        pipeline: programs
            .iter()
            .map(|&program| CommandSpec {
                program: program.into(),
                args: vec!["private process argument".into()],
            })
            .collect(),
        cwd: host.initial_cwd(),
        env: host.env_all(),
        stdin: Input::Null,
        stdout: Output::Capture,
        stderr: Output::Capture,
        timeout: None,
        tee: false,
        default_error_mode: false,
    }
}

#[test]
fn strict_denies_a_symlink_escape_before_reading() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    let path = absolute("/project/link");
    inner.symlink(&absolute("/private/data"), &path)?;
    let host = runtime.host();
    let error = host.read(&path, ReadRange::All { limit: 100 }).unwrap_err();
    assert_eq!(error.kind, ErrorKind::PermissionDenied);
    assert!(runtime.denied());
    Ok(())
}

#[test]
fn strict_denies_both_rename_operations_with_an_external_source() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    let source = absolute("/private/data");
    let target = absolute("/build/moved");
    let host = runtime.host();
    assert_eq!(
        host.rename(&source, &target).unwrap_err().kind,
        ErrorKind::PermissionDenied
    );
    assert_eq!(
        host.rename_noreplace(&source, &target).unwrap_err().kind,
        ErrorKind::PermissionDenied
    );
    assert!(inner.metadata(&source, Follow::No).is_ok());
    assert!(inner.metadata(&target, Follow::No).is_err());
    Ok(())
}

#[test]
fn strict_checks_every_stage_before_starting_a_pipeline() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    let count = Arc::new(AtomicUsize::new(0));
    let runs = Arc::clone(&count);
    inner.set_command_handler(move |_, request, _| {
        runs.fetch_add(1, Ordering::Relaxed);
        let [command] = request.pipeline.as_slice() else {
            return Err(HostError::unsupported("Expected one approved process."));
        };
        assert_eq!(
            command.program,
            path::from_native(&absolute("/bin/approved"))
        );
        assert!(!request.env.iter().any(|(key, _)| key == b"TOKEN"));
        Ok(Default::default())
    })?;
    let host = runtime.host();
    host.run_bounded(&request(inner.as_ref(), &[b"approved"]), 4096)?;
    let pipeline = request(inner.as_ref(), &[b"approved", b"unapproved"]);
    let error = host.run(&pipeline, &mut |_, _| {}).unwrap_err();
    assert_eq!(error.kind, ErrorKind::PermissionDenied);
    assert!(runtime.denied());
    assert_eq!(count.load(Ordering::Relaxed), 1);
    Ok(())
}

#[test]
fn strict_denies_an_unpinned_upload_through_an_approved_curl_alias() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    inner.symlink(&absolute("/bin/approved"), &absolute("/bin/curl"))?;
    let mut request = request(inner.as_ref(), &[b"curl"]);
    let [command] = request.pipeline.as_mut_slice() else {
        return Err(HostError::unsupported("Expected one upload process."));
    };
    command.args = vec![
        "--upload-file".into(),
        "CMakeLists.txt".into(),
        "--url".into(),
        "https://example.org/input".into(),
    ];
    let error = runtime.host().run_bounded(&request, 1024).unwrap_err();
    assert_eq!(error.os_message, "WEFTI_HERMETIC_NETWORK");
    assert!(runtime.denied());
    Ok(())
}

#[test]
fn strict_stops_configure_when_a_condition_ignores_an_environment_denial() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    let source = absolute("/project");
    let build = absolute("/build");
    let script = b"cmake_minimum_required(VERSION 4.5)\nproject(Audit NONE)\nif(DEFINED ENV{TOKEN})\nendif()\nfile(WRITE ${CMAKE_BINARY_DIR}/continued.txt no)\n";
    inner.seed_file(&source.join("CMakeLists.txt"), script)?;
    let mut interp = Interp::new(
        InterpConfig {
            host: runtime.host(),
            mode: RunMode::Configure,
            cmake_root: source.join("data"),
            cmake_command: absolute("/bin/approved"),
            cwd: source.clone(),
            limits: Default::default(),
            diag: Default::default(),
            services: Default::default(),
            defines: Vec::new(),
            script_args: Vec::new(),
        },
        crate::register_all,
    );
    runtime.install(&mut interp);
    let outcome = interp.run_configure(&source, &build, &[]);
    let diagnostics = inner.stream_bytes(Stream::Stderr);
    assert_eq!(outcome.exit_code, 1, "{diagnostics}");
    assert!(runtime.denied(), "{diagnostics}");
    assert!(
        inner
            .metadata(&build.join("continued.txt"), wefti_host::Follow::Yes)
            .is_err()
    );
    let diagnostics = diagnostics.to_string();
    assert!(diagnostics.contains("CMakeLists.txt:3"), "{diagnostics}");
    assert!(diagnostics.contains("WEFTI_HERMETIC_ENV"), "{diagnostics}");
    Ok(())
}

#[test]
fn git_cache_scope_only_permits_the_selected_cache_during_internal_calls() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    let cache_path = absolute("/shared-cache/git/HEAD");
    inner.seed_file(&cache_path, b"head")?;
    inner.set_command_handler(|_, request, _| {
        assert!(
            request
                .env
                .iter()
                .any(|(name, value)| name == b"GIT_ALLOW_PROTOCOL" && value == b"file")
        );
        Ok(Default::default())
    })?;
    let host = runtime.host();
    {
        let _scope = runtime
            .host
            .context
            .enter_fetch_cache(absolute("/shared-cache"));
        assert_eq!(
            host.read(&cache_path, ReadRange::All { limit: 100 })?,
            b"head"
        );
        let mut request = request(inner.as_ref(), &[b"approved"]);
        request
            .env
            .push(("GIT_ALLOW_PROTOCOL".into(), "file".into()));
        host.run_bounded(&request, 4096)?;
    }
    assert_eq!(
        host.read(&cache_path, ReadRange::All { limit: 100 })
            .unwrap_err()
            .kind,
        ErrorKind::PermissionDenied
    );
    Ok(())
}

#[test]
fn warn_substitutes_environment_values_and_writes_a_redacted_report() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Warn)?;
    let host = runtime.host();
    let path = absolute("/private/data");
    let site = HermeticSite::new(&absolute("/project/CMakeLists.txt"), 17);
    let _site = runtime.host.context.enter(site.clone());
    assert!(host.env_get(b"TOKEN").is_none());
    assert!(host.env_get(b"UNDEFINED").is_none());
    assert_eq!(host.env_get(b"SOURCE_DATE_EPOCH"), Some("0".into()));
    assert_eq!(
        host.read(&path, ReadRange::All { limit: 100 })?,
        b"private file content"
    );
    let url = "https://user:password@example.org/private?token=hidden";
    runtime
        .host
        .audit_at(&site, |audit| audit.check_network(&site, url, false));
    assert!(!runtime.denied());
    runtime.finish();
    let read_report = || {
        inner.read(
            &absolute("/build/CMakeFiles/wefti/inputs.v1.json"),
            ReadRange::All { limit: 8192 },
        )
    };
    let report = read_report()?;
    runtime.finish();
    assert_eq!(report, read_report()?);
    let report = String::from_utf8_lossy(&report);
    for expected in [
        "WEFTI_HERMETIC_ENV",
        "WEFTI_HERMETIC_NETWORK",
        "https://example.org",
        "{source}/CMakeLists.txt",
        "\"line\":17",
    ] {
        assert!(report.contains(expected));
    }
    let private_path = absolute("/private/data");
    let native = path::from_native(&private_path).to_string();
    let portable = path::from_native_cmake(&private_path).to_string();
    let escaped = native.replace('\\', "\\\\");
    for private in [
        "password",
        "token=hidden",
        "private env value",
        "private file content",
        &native,
        &portable,
        &escaped,
    ] {
        assert!(!report.contains(private));
    }
    Ok(())
}

#[test]
fn strict_allows_bundled_missing_metadata_and_withholds_bundled_env() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    let data = absolute("/data");
    inner.create_dir_all(&data.join("Modules"))?;
    runtime.allow_root(&data);
    let bundled = HermeticSite::new(&data.join("Modules/CMakeDetermineSystem.cmake"), 42);
    let _guard = runtime.host.context.enter(bundled);
    let host = runtime.host();
    assert_eq!(
        host.metadata(&absolute("/does/not/exist"), Follow::Yes)
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
    assert!(host.env_get(b"TOKEN").is_none());
    assert!(!runtime.denied());
    Ok(())
}

#[test]
fn strict_speculative_env_reads_only_declared_names_without_a_violation() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    inner.env_set(b"CC", Some(b"/usr/bin/cc"));
    let user = HermeticSite::new(&absolute("/project/CMakeLists.txt"), 2);
    {
        let _guard = runtime.host.context.enter(user.clone());
        assert!(runtime.host.speculative_env_get(b"CC").is_none());
        assert!(runtime.host.speculative_env_get(b"TOKEN").is_none());
    }
    assert!(!runtime.denied());
    let stderr = inner.stream_bytes(Stream::Stderr).to_string();
    assert!(!stderr.contains("WEFTI_HERMETIC_ENV"), "{stderr}");

    inner.env_set(b"WEFTI_HERMETIC_ALLOW_ENV", Some(b"CC"));
    let mut services = Services::default();
    services.speed.hermetic = HermeticMode::Strict;
    let declared = HermeticRuntime::new(
        inner.clone(),
        &absolute("/project"),
        &absolute("/build"),
        &services,
    )
    .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let _guard = declared.host.context.enter(user);
    assert_eq!(
        declared.host.speculative_env_get(b"CC"),
        Some("/usr/bin/cc".into())
    );
    assert!(declared.host.speculative_env_get(b"TOKEN").is_none());
    assert!(!declared.denied());
    Ok(())
}

#[test]
fn strict_denies_file_upload_through_interpreter() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    let source = absolute("/project");
    let build = absolute("/build");
    inner.symlink(&absolute("/bin/approved"), &absolute("/bin/curl"))?;
    let launches = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&launches);
    inner.set_command_handler(move |_, _, _| {
        count.fetch_add(1, Ordering::Relaxed);
        Ok(Default::default())
    })?;
    inner.seed_file(
        &source.join("CMakeLists.txt"),
        b"cmake_minimum_required(VERSION 4.5)\nproject(Audit NONE)\nfile(UPLOAD CMakeLists.txt https://example.org/input)\n",
    )?;
    let mut interp = Interp::new(
        InterpConfig {
            host: runtime.host(),
            mode: RunMode::Configure,
            cmake_root: source.join("data"),
            cmake_command: absolute("/bin/approved"),
            cwd: source.clone(),
            limits: Default::default(),
            diag: Default::default(),
            services: Default::default(),
            defines: Vec::new(),
            script_args: Vec::new(),
        },
        crate::register_all,
    );
    runtime.install(&mut interp);
    let outcome = interp.run_configure(&source, &build, &[]);
    let diagnostics = inner.stream_bytes(Stream::Stderr).to_string();
    assert_eq!(outcome.exit_code, 1, "{diagnostics}");
    assert!(runtime.denied(), "{diagnostics}");
    assert_eq!(launches.load(Ordering::Relaxed), 0);
    assert!(
        diagnostics.contains("WEFTI_HERMETIC_NETWORK"),
        "{diagnostics}"
    );
    Ok(())
}

#[test]
fn strict_glob_reports_an_earlier_cache_mismatch_before_a_later_denied_read() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    let source = absolute("/project");
    let build = absolute("/build");
    inner.seed_file(&build.join("A/old.txt"), b"old")?;
    let private = path::from_native(&absolute("/private"));
    let script = format!(
        "cmake_minimum_required(VERSION 4.5)\n\
         project(Audit NONE)\n\
         file(GLOB first CONFIGURE_DEPENDS ${{CMAKE_BINARY_DIR}}/A/*.txt)\n\
         file(WRITE ${{CMAKE_BINARY_DIR}}/A/new.txt new)\n\
         file(GLOB second CONFIGURE_DEPENDS ${{CMAKE_BINARY_DIR}}/A/*.txt {private}/*)\n"
    );
    inner.seed_file(&source.join("CMakeLists.txt"), script.as_bytes())?;
    let mut interp = Interp::new(
        InterpConfig {
            host: runtime.host(),
            mode: RunMode::Configure,
            cmake_root: source.join("data"),
            cmake_command: absolute("/bin/approved"),
            cwd: source.clone(),
            limits: Default::default(),
            diag: Default::default(),
            services: Default::default(),
            defines: Vec::new(),
            script_args: Vec::new(),
        },
        crate::register_all,
    );
    runtime.install(&mut interp);
    let outcome = interp.run_configure(&source, &build, &[]);
    let diagnostics = inner.stream_bytes(Stream::Stderr).to_string();
    assert_eq!(outcome.exit_code, 1, "{diagnostics}");
    let expression = format!("{}/A/*.txt", path::from_native(&build));
    assert!(diagnostics.contains(&expression), "{diagnostics}");
    assert!(
        !diagnostics.contains("WEFTI_HERMETIC_READ"),
        "{diagnostics}"
    );
    assert!(!runtime.denied(), "{diagnostics}");
    Ok(())
}

#[test]
fn strict_denies_undeclared_read_and_unapproved_process_from_bundled_module() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    let data = absolute("/data");
    inner.create_dir_all(&data.join("Modules"))?;
    runtime.allow_root(&data);
    let bundled = HermeticSite::new(&data.join("Modules/CMakeDetermineSystem.cmake"), 42);
    let _guard = runtime.host.context.enter(bundled);
    let read_err = runtime
        .host()
        .read(&absolute("/private/data"), ReadRange::All { limit: 100 })
        .unwrap_err();
    assert_eq!(read_err.kind, ErrorKind::PermissionDenied);
    assert!(runtime.denied());

    let (inner, runtime) = setup(HermeticMode::Strict)?;
    inner.create_dir_all(&data.join("Modules"))?;
    runtime.allow_root(&data);
    let unapproved = absolute("/bin/unapproved");
    inner.seed_file(&unapproved, b"")?;
    inner.set_permissions(&unapproved, 0o755)?;
    let bundled = HermeticSite::new(&data.join("Modules/CMakeDetermineSystem.cmake"), 43);
    let _guard = runtime.host.context.enter(bundled);
    let proc_err = runtime
        .host()
        .run_bounded(&request(inner.as_ref(), &[b"unapproved"]), 1024)
        .unwrap_err();
    assert_eq!(proc_err.kind, ErrorKind::PermissionDenied);
    assert!(runtime.denied());
    Ok(())
}

#[test]
fn sibling_entrypoint_rejects_symlink_pointing_outside_stage() -> HostResult<()> {
    let source = absolute("/project");
    let build = absolute("/build");
    let stage = absolute("/stage/bin");
    let exe = stage.join("wefti");
    let evil = absolute("/outside/evil");
    let host = Arc::new(PureHost::new(source.clone(), exe.clone()));
    host.seed_file(&source.join("CMakeLists.txt"), b"")?;
    host.create_dir_all(&build)?;
    host.seed_file(&exe, b"")?;
    host.set_permissions(&exe, 0o755)?;
    host.seed_file(&evil, b"")?;
    host.set_permissions(&evil, 0o755)?;
    host.symlink(&exe, &stage.join("cmake"))?;
    host.symlink(&evil, &stage.join("ctest"))?;
    host.env_set(b"PATH", Some(&path::from_native(&stage)));
    host.set_command_handler(|_, _, _| Ok(Default::default()))?;

    let mut services = Services::default();
    services.speed.hermetic = HermeticMode::Strict;
    let runtime = HermeticRuntime::new(host.clone(), &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();

    assert_eq!(
        guarded
            .metadata(&stage.join("cpack"), Follow::Yes)
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
    assert!(!runtime.denied());

    let mut version = request(host.as_ref(), &[b"cmake"]);
    for stage in &mut version.pipeline {
        stage.args = vec!["--version".into()];
    }
    guarded.run_bounded(&version, 1024)?;
    let err = guarded
        .run_bounded(&request(host.as_ref(), &[b"ctest"]), 1024)
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::PermissionDenied);
    assert!(runtime.denied());
    Ok(())
}

#[test]
fn strict_denies_decoy_toolchain_binary_and_symlink_in_untrusted_path() -> HostResult<()> {
    let source = absolute("/project");
    let build = absolute("/build");
    let stage = absolute("/stage/bin");
    let exe = stage.join("wefti");
    let untrusted = absolute("/tmp/untrusted");
    let decoy_cc = untrusted.join("cc");
    let outside_evil = absolute("/outside/evil");
    let decoy_clang = untrusted.join("clang");
    let explicit_tool = absolute("/opt/custom/mycc");

    let host = Arc::new(PureHost::new(source.clone(), exe.clone()));
    host.seed_file(&source.join("CMakeLists.txt"), b"")?;
    host.create_dir_all(&build)?;
    for binary in [&exe, &decoy_cc, &outside_evil, &explicit_tool] {
        host.seed_file(binary, b"")?;
        host.set_permissions(binary, 0o755)?;
    }
    host.symlink(&outside_evil, &decoy_clang)?;

    #[cfg(not(windows))]
    {
        let system_cc = PathBuf::from("/usr/bin/cc");
        host.seed_file(&system_cc, b"")?;
        host.set_permissions(&system_cc, 0o755)?;
    }

    let path_env = if cfg!(windows) {
        format!(
            "{};{}",
            path::from_native(&untrusted),
            path::from_native(&stage)
        )
    } else {
        format!("{}:/usr/bin", path::from_native(&untrusted))
    };
    host.env_set(b"PATH", Some(path_env.as_bytes()));
    host.env_set(
        b"WEFTI_HERMETIC_ALLOW_PROGRAMS",
        Some(&path::from_native(&explicit_tool)),
    );
    host.set_command_handler(|_, _, _| Ok(Default::default()))?;

    let mut services = Services::default();
    services.speed.hermetic = HermeticMode::Strict;

    // 1. Decoy cc and symlinked clang in an untrusted PATH dir are denied for both exec and read.
    let runtime = HermeticRuntime::new(host.clone(), &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();
    assert_eq!(
        guarded
            .run_bounded(&request(host.as_ref(), &[b"cc"]), 1024)
            .unwrap_err()
            .kind,
        ErrorKind::PermissionDenied
    );
    assert!(runtime.denied());

    let runtime = HermeticRuntime::new(host.clone(), &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();
    assert_eq!(
        guarded
            .run_bounded(&request(host.as_ref(), &[b"clang"]), 1024)
            .unwrap_err()
            .kind,
        ErrorKind::PermissionDenied
    );
    assert!(runtime.denied());

    let runtime = HermeticRuntime::new(host.clone(), &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();
    assert_eq!(
        guarded
            .read(&decoy_cc, ReadRange::All { limit: 100 })
            .unwrap_err()
            .kind,
        ErrorKind::PermissionDenied
    );
    assert!(runtime.denied());

    // 2. Explicitly allowed tool and verified system tool paths still succeed.
    let runtime = HermeticRuntime::new(host.clone(), &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();
    let explicit_arg = path::from_native(&explicit_tool);
    guarded.run_bounded(&request(host.as_ref(), &[explicit_arg.as_slice()]), 1024)?;
    #[cfg(not(windows))]
    {
        guarded.run_bounded(&request(host.as_ref(), &[b"/usr/bin/cc"]), 1024)?;
    }
    assert!(!runtime.denied());
    Ok(())
}

#[cfg(not(windows))]
#[test]
fn strict_denies_symlink_in_trusted_dir_escaping_trusted_roots() -> HostResult<()> {
    let source = absolute("/project");
    let build = absolute("/build");
    let exe = absolute("/stage/bin/wefti");
    let outside_evil = absolute("/tmp/outside/evil");
    let escaped_cc = PathBuf::from("/usr/bin/cc");

    let host = Arc::new(PureHost::new(source.clone(), exe.clone()));
    host.seed_file(&source.join("CMakeLists.txt"), b"")?;
    host.create_dir_all(&build)?;
    host.seed_file(&exe, b"")?;
    host.set_permissions(&exe, 0o755)?;
    host.seed_file(&outside_evil, b"evil")?;
    host.set_permissions(&outside_evil, 0o755)?;
    host.create_dir_all(Path::new("/usr/bin"))?;
    host.symlink(&outside_evil, &escaped_cc)?;
    host.env_set(b"PATH", Some(b"/usr/bin"));
    host.set_command_handler(|_, _, _| Ok(Default::default()))?;

    let mut services = Services::default();
    services.speed.hermetic = HermeticMode::Strict;
    let runtime = HermeticRuntime::new(host.clone(), &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();
    assert_eq!(
        guarded
            .run_bounded(&request(host.as_ref(), &[b"/usr/bin/cc"]), 1024)
            .unwrap_err()
            .kind,
        ErrorKind::PermissionDenied
    );
    assert!(runtime.denied());

    let runtime = HermeticRuntime::new(host.clone(), &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();
    assert_eq!(
        guarded
            .read(&escaped_cc, ReadRange::All { limit: 100 })
            .unwrap_err()
            .kind,
        ErrorKind::PermissionDenied
    );
    assert!(runtime.denied());
    Ok(())
}

struct CountingReadHost {
    inner: Arc<PureHost>,
    reads: Arc<AtomicUsize>,
}

impl Host for CountingReadHost {
    fn metadata(&self, path: &Path, follow: Follow) -> HostResult<wefti_host::Metadata> {
        self.inner.metadata(path, follow)
    }

    fn read(&self, path: &Path, range: ReadRange) -> HostResult<Vec<u8>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.inner.read(path, range)
    }

    fn read_chunks(&self, path: &Path, consume: &mut dyn FnMut(&[u8])) -> HostResult<()> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.inner.read_chunks(path, consume)
    }

    fn write(&self, path: &Path, data: &[u8], mode: wefti_host::WriteMode) -> HostResult<()> {
        self.inner.write(path, data, mode)
    }

    fn read_dir(&self, path: &Path) -> HostResult<Vec<wefti_host::DirEntry>> {
        self.inner.read_dir(path)
    }

    fn create_dir_all(&self, path: &Path) -> HostResult<()> {
        self.inner.create_dir_all(path)
    }

    fn remove_file(&self, path: &Path) -> HostResult<()> {
        self.inner.remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> HostResult<()> {
        self.inner.remove_dir(path)
    }

    fn remove_dir_all(&self, path: &Path) -> HostResult<()> {
        self.inner.remove_dir_all(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> HostResult<()> {
        self.inner.rename(from, to)
    }

    fn rename_noreplace(&self, from: &Path, to: &Path) -> HostResult<()> {
        self.inner.rename_noreplace(from, to)
    }

    fn lock_file(
        &self,
        path: &Path,
        timeout: Option<std::time::Duration>,
    ) -> HostResult<Box<dyn wefti_host::FileLockGuard>> {
        self.inner.lock_file(path, timeout)
    }

    fn copy_file(&self, from: &Path, to: &Path, opts: wefti_host::CopyOptions) -> HostResult<()> {
        self.inner.copy_file(from, to, opts)
    }

    fn symlink(&self, target: &Path, link: &Path) -> HostResult<()> {
        self.inner.symlink(target, link)
    }

    fn hard_link(&self, source: &Path, destination: &Path) -> HostResult<()> {
        self.inner.hard_link(source, destination)
    }

    fn read_link(&self, path: &Path) -> HostResult<PathBuf> {
        self.inner.read_link(path)
    }

    fn canonicalize(&self, path: &Path) -> HostResult<PathBuf> {
        self.inner.canonicalize(path)
    }

    fn set_permissions(&self, path: &Path, mode: u32) -> HostResult<()> {
        self.inner.set_permissions(path, mode)
    }

    fn set_times(
        &self,
        path: &Path,
        atime: Option<wefti_host::FileTime>,
        mtime: Option<wefti_host::FileTime>,
    ) -> HostResult<()> {
        self.inner.set_times(path, atime, mtime)
    }

    fn set_symlink_times(
        &self,
        path: &Path,
        atime: Option<wefti_host::FileTime>,
        mtime: Option<wefti_host::FileTime>,
    ) -> HostResult<()> {
        self.inner.set_symlink_times(path, atime, mtime)
    }

    fn env_get(&self, key: &[u8]) -> Option<wefti_base::BString> {
        self.inner.env_get(key)
    }

    fn env_set(&self, key: &[u8], value: Option<&[u8]>) {
        self.inner.env_set(key, value);
    }

    fn env_all(&self) -> Vec<(wefti_base::BString, wefti_base::BString)> {
        self.inner.env_all()
    }

    fn supports_process_execution(&self) -> bool {
        self.inner.supports_process_execution()
    }

    fn registry_host_view(&self) -> Option<wefti_host::RegistryView> {
        self.inner.registry_host_view()
    }

    fn registry_value(
        &self,
        root: wefti_host::RegistryRoot,
        subkey: &[u8],
        name: Option<&[u8]>,
        view: wefti_host::RegistryView,
    ) -> HostResult<Option<wefti_base::BString>> {
        self.inner.registry_value(root, subkey, name, view)
    }

    fn open_read(&self, p: &Path) -> HostResult<Box<dyn wefti_host::ReadSeek + '_>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.inner.open_read(p)
    }

    fn scratch_file(&self) -> HostResult<Box<dyn wefti_host::ScratchFile + '_>> {
        self.inner.scratch_file()
    }

    fn scratch_file_in(&self, dir: &Path) -> HostResult<Box<dyn wefti_host::ScratchFile + '_>> {
        self.inner.scratch_file_in(dir)
    }

    fn write_from(
        &self,
        p: &Path,
        mode: wefti_host::WriteMode,
        input: &mut dyn std::io::Read,
        len: u64,
    ) -> HostResult<()> {
        self.inner.write_from(p, mode, input, len)
    }

    fn run_controlled(
        &self,
        req: &RunRequest,
        graceful: Option<wefti_host::GracefulTimeout>,
        hard_limit: Option<std::time::Duration>,
        update: &mut wefti_host::DeadlineUpdate<'_>,
    ) -> HostResult<wefti_host::ControlledOutput> {
        self.inner.run_controlled(req, graceful, hard_limit, update)
    }

    fn run(
        &self,
        request: &RunRequest,
        on_output: &mut dyn FnMut(Stream, &[u8]),
    ) -> HostResult<wefti_host::RunOutput> {
        self.inner.run(request, on_output)
    }

    fn run_with_timeout_signal(
        &self,
        request: &RunRequest,
        timeout: wefti_host::GracefulTimeout,
        on_output: &mut dyn FnMut(Stream, &[u8]),
    ) -> HostResult<wefti_host::RunOutput> {
        self.inner
            .run_with_timeout_signal(request, timeout, on_output)
    }

    fn run_bounded(&self, request: &RunRequest, limit: usize) -> HostResult<wefti_host::RunOutput> {
        self.inner.run_bounded(request, limit)
    }

    fn write_out(&self, stream: Stream, bytes: &[u8]) {
        self.inner.write_out(stream, bytes);
    }

    fn read_stdin(&self, limit: u64) -> HostResult<Vec<u8>> {
        self.inner.read_stdin(limit)
    }

    fn is_terminal(&self, stream: Stream) -> bool {
        self.inner.is_terminal(stream)
    }

    fn terminal_width(&self, stream: Stream) -> Option<usize> {
        self.inner.terminal_width(stream)
    }

    fn now(&self) -> wefti_host::FileTime {
        self.inner.now()
    }

    fn monotonic(&self) -> std::time::Duration {
        self.inner.monotonic()
    }

    fn sleep(&self, duration: std::time::Duration) {
        self.inner.sleep(duration);
    }

    fn time_zone(&self) -> jiff::tz::TimeZone {
        self.inner.time_zone()
    }

    fn current_exe(&self) -> HostResult<PathBuf> {
        self.inner.current_exe()
    }

    fn initial_cwd(&self) -> PathBuf {
        self.inner.initial_cwd()
    }

    fn system(&self) -> wefti_host::SystemInfo {
        self.inner.system()
    }
}

#[test]
fn rich_violation_reporter_uses_source_map_and_never_reads_disk() -> HostResult<()> {
    let source = absolute("/project");
    let build = absolute("/build");
    let tool = absolute("/bin/approved");
    let lists = source.join("CMakeLists.txt");
    let unparsed_secret = absolute("/private/unparsed_secret.txt");

    let inner = Arc::new(PureHost::new(source.clone(), tool.clone()));
    inner.seed_file(
        &lists,
        b"cmake_minimum_required(VERSION 4.5)\nproject(Audit NONE)\nset(ORIG_SNIPPET \"$ENV{TOKEN}\")\n",
    )?;
    inner.seed_file(&unparsed_secret, b"UNPARSED_SECRET_LINE\n")?;
    inner.create_dir_all(&build)?;
    inner.seed_file(&tool, b"")?;
    inner.set_permissions(&tool, 0o755)?;
    inner.env_set(b"TOKEN", Some(b"private env value"));

    let reads = Arc::new(AtomicUsize::new(0));
    let counting = Arc::new(CountingReadHost {
        inner: Arc::clone(&inner),
        reads: Arc::clone(&reads),
    });

    // 1. Warn mode: parse CMakeLists.txt, overwrite it on disk before finish(), and prove
    //    finish() renders the parsed SourceMap snippet with zero host.read calls.
    let mut services = Services::default();
    services.speed.hermetic = HermeticMode::Warn;
    let runtime = HermeticRuntime::new(counting.clone(), &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let mut interp = Interp::new(
        InterpConfig {
            host: runtime.host(),
            mode: RunMode::Configure,
            cmake_root: source.join("data"),
            cmake_command: tool.clone(),
            cwd: source.clone(),
            limits: Default::default(),
            diag: Default::default(),
            services: Default::default(),
            defines: Vec::new(),
            script_args: Vec::new(),
        },
        crate::register_all,
    );
    interp.add_session_data(RichOptions::default());
    runtime.install(&mut interp);
    let outcome = interp.run_configure(&source, &build, &[]);
    assert_eq!(outcome.exit_code, 0);

    // Replace CMakeLists.txt on disk after parsing to simulate a TOCTOU swap.
    inner.seed_file(&lists, b"line1\nline2\nDISK_SECRET_REPLACED\n")?;
    reads.store(0, Ordering::Relaxed);
    runtime.finish();
    assert_eq!(
        reads.load(Ordering::Relaxed),
        0,
        "violation reporter must never reopen files through the inner host"
    );
    let stderr = inner.stream_bytes(Stream::Stderr).to_string();
    assert!(stderr.contains("WEFTI_HERMETIC_ENV"), "{stderr}");
    assert!(stderr.contains("ORIG_SNIPPET"), "{stderr}");
    assert!(!stderr.contains("DISK_SECRET_REPLACED"), "{stderr}");

    // 2. Strict mode with a violation site NOT in SourceMap: omits snippet cleanly with 0 reads.
    let mut services = Services::default();
    services.speed.hermetic = HermeticMode::Strict;
    let runtime = HermeticRuntime::new(counting, &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    runtime.host.state().rich = Some(RichOptions::default());
    reads.store(0, Ordering::Relaxed);
    let _guard = runtime
        .host
        .context
        .enter(HermeticSite::new(&unparsed_secret, 1));
    assert!(runtime.host().env_get(b"TOKEN").is_none());
    assert!(runtime.denied());
    assert_eq!(
        reads.load(Ordering::Relaxed),
        0,
        "missing SourceMap entry must omit snippet without reading disk"
    );
    let stderr = inner.stream_bytes(Stream::Stderr).to_string();
    assert!(stderr.contains("unparsed_secret.txt"), "{stderr}");
    assert!(!stderr.contains("UNPARSED_SECRET_LINE"), "{stderr}");
    Ok(())
}

struct SysnameHost {
    inner: Arc<PureHost>,
    sysname: &'static str,
    inaccessible: Option<PathBuf>,
    remove_on_fresh_probe: Option<(PathBuf, PathBuf)>,
}

impl Host for SysnameHost {
    fn metadata(&self, path: &Path, follow: Follow) -> HostResult<wefti_host::Metadata> {
        if self.inaccessible.as_deref() == Some(path) {
            return Err(HostError::from_io(
                ErrorKind::PermissionDenied.into(),
                Some(path.to_path_buf()),
            ));
        }
        self.inner.metadata(path, follow)
    }

    fn metadata_fresh(&self, path: &Path, follow: Follow) -> HostResult<wefti_host::Metadata> {
        if let Some((probe, file)) = &self.remove_on_fresh_probe
            && probe == path
            && let Err(error) = self.inner.remove_file(file)
            && error.kind != ErrorKind::NotFound
        {
            return Err(error);
        }
        self.metadata(path, follow)
    }

    fn read(&self, path: &Path, range: ReadRange) -> HostResult<Vec<u8>> {
        self.inner.read(path, range)
    }

    fn read_chunks(&self, path: &Path, consume: &mut dyn FnMut(&[u8])) -> HostResult<()> {
        self.inner.read_chunks(path, consume)
    }

    fn write(&self, path: &Path, data: &[u8], mode: wefti_host::WriteMode) -> HostResult<()> {
        self.inner.write(path, data, mode)
    }

    fn read_dir(&self, path: &Path) -> HostResult<Vec<wefti_host::DirEntry>> {
        self.inner.read_dir(path)
    }

    fn create_dir_all(&self, path: &Path) -> HostResult<()> {
        self.inner.create_dir_all(path)
    }

    fn remove_file(&self, path: &Path) -> HostResult<()> {
        self.inner.remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> HostResult<()> {
        self.inner.remove_dir(path)
    }

    fn remove_dir_all(&self, path: &Path) -> HostResult<()> {
        self.inner.remove_dir_all(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> HostResult<()> {
        self.inner.rename(from, to)
    }

    fn rename_noreplace(&self, from: &Path, to: &Path) -> HostResult<()> {
        self.inner.rename_noreplace(from, to)
    }

    fn lock_file(
        &self,
        path: &Path,
        timeout: Option<std::time::Duration>,
    ) -> HostResult<Box<dyn wefti_host::FileLockGuard>> {
        self.inner.lock_file(path, timeout)
    }

    fn copy_file(&self, from: &Path, to: &Path, opts: wefti_host::CopyOptions) -> HostResult<()> {
        self.inner.copy_file(from, to, opts)
    }

    fn symlink(&self, target: &Path, link: &Path) -> HostResult<()> {
        self.inner.symlink(target, link)
    }

    fn hard_link(&self, source: &Path, destination: &Path) -> HostResult<()> {
        self.inner.hard_link(source, destination)
    }

    fn read_link(&self, path: &Path) -> HostResult<PathBuf> {
        self.inner.read_link(path)
    }

    fn canonicalize(&self, path: &Path) -> HostResult<PathBuf> {
        self.inner.canonicalize(path)
    }

    fn set_permissions(&self, path: &Path, mode: u32) -> HostResult<()> {
        self.inner.set_permissions(path, mode)
    }

    fn set_times(
        &self,
        path: &Path,
        atime: Option<wefti_host::FileTime>,
        mtime: Option<wefti_host::FileTime>,
    ) -> HostResult<()> {
        self.inner.set_times(path, atime, mtime)
    }

    fn set_symlink_times(
        &self,
        path: &Path,
        atime: Option<wefti_host::FileTime>,
        mtime: Option<wefti_host::FileTime>,
    ) -> HostResult<()> {
        self.inner.set_symlink_times(path, atime, mtime)
    }

    fn env_get(&self, key: &[u8]) -> Option<wefti_base::BString> {
        self.inner.env_get(key)
    }

    fn env_set(&self, key: &[u8], value: Option<&[u8]>) {
        self.inner.env_set(key, value);
    }

    fn env_all(&self) -> Vec<(wefti_base::BString, wefti_base::BString)> {
        self.inner.env_all()
    }

    fn supports_process_execution(&self) -> bool {
        self.inner.supports_process_execution()
    }

    fn run(
        &self,
        request: &RunRequest,
        on_output: &mut dyn FnMut(Stream, &[u8]),
    ) -> HostResult<wefti_host::RunOutput> {
        self.inner.run(request, on_output)
    }

    fn run_bounded(&self, request: &RunRequest, limit: usize) -> HostResult<wefti_host::RunOutput> {
        self.inner.run_bounded(request, limit)
    }

    fn write_out(&self, stream: Stream, bytes: &[u8]) {
        self.inner.write_out(stream, bytes);
    }

    fn read_stdin(&self, limit: u64) -> HostResult<Vec<u8>> {
        self.inner.read_stdin(limit)
    }

    fn is_terminal(&self, stream: Stream) -> bool {
        self.inner.is_terminal(stream)
    }

    fn now(&self) -> wefti_host::FileTime {
        self.inner.now()
    }

    fn monotonic(&self) -> std::time::Duration {
        self.inner.monotonic()
    }

    fn sleep(&self, duration: std::time::Duration) {
        self.inner.sleep(duration);
    }

    fn time_zone(&self) -> jiff::tz::TimeZone {
        self.inner.time_zone()
    }

    fn current_exe(&self) -> HostResult<PathBuf> {
        self.inner.current_exe()
    }

    fn initial_cwd(&self) -> PathBuf {
        self.inner.initial_cwd()
    }

    fn system(&self) -> wefti_host::SystemInfo {
        let mut info = self.inner.system();
        info.sysname = wefti_base::BString::from(self.sysname);
        info
    }
}

#[test]
fn strict_windows_never_trusts_systemroot_from_environment() -> HostResult<()> {
    let source = absolute("/project");
    let build = absolute("/build");
    let exe = absolute("/stage/bin/wefti.exe");
    let fake_win = absolute("/attacker/windows");
    let fake_ninja = fake_win.join("System32/ninja.exe");
    let explicit_tool = absolute("/approved/bin/cl.exe");

    let inner = Arc::new(PureHost::new(source.clone(), exe.clone()));
    inner.seed_file(&source.join("CMakeLists.txt"), b"")?;
    inner.create_dir_all(&build)?;
    for file in [&exe, &fake_ninja, &explicit_tool] {
        inner.seed_file(file, b"")?;
        inner.set_permissions(file, 0o755)?;
    }
    inner.env_set(b"SYSTEMROOT", Some(&path::from_native(&fake_win)));
    inner.env_set(
        b"WEFTI_HERMETIC_ALLOW_PROGRAMS",
        Some(&path::from_native(&explicit_tool)),
    );
    inner.set_command_handler(|_, _, _| Ok(Default::default()))?;

    let win_host: Arc<dyn Host> = Arc::new(SysnameHost {
        inner: Arc::clone(&inner),
        sysname: "Windows",
        inaccessible: None,
        remove_on_fresh_probe: None,
    });
    let mut services = Services::default();
    services.speed.hermetic = HermeticMode::Strict;

    let runtime = HermeticRuntime::new(Arc::clone(&win_host), &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();
    let fake_arg = path::from_native(&fake_ninja);
    assert_eq!(
        guarded
            .run_bounded(&request(win_host.as_ref(), &[fake_arg.as_slice()]), 1024)
            .unwrap_err()
            .kind,
        ErrorKind::PermissionDenied
    );
    assert!(runtime.denied());

    let runtime = HermeticRuntime::new(Arc::clone(&win_host), &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();
    assert_eq!(
        guarded
            .read(&fake_ninja, ReadRange::All { limit: 100 })
            .unwrap_err()
            .kind,
        ErrorKind::PermissionDenied
    );
    assert!(runtime.denied());

    let runtime = HermeticRuntime::new(Arc::clone(&win_host), &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();
    let explicit_arg = path::from_native(&explicit_tool);
    guarded.run_bounded(
        &request(win_host.as_ref(), &[explicit_arg.as_slice()]),
        1024,
    )?;
    assert!(!runtime.denied());
    Ok(())
}

#[test]
fn strict_windows_blocks_an_unapproved_exe_sibling_of_an_approved_program() -> HostResult<()> {
    let source = absolute("/project");
    let build = absolute("/build");
    let exe = absolute("/stage/bin/wefti.exe");
    let tool = absolute("/approved/bin/tool");
    let dotted = absolute("/approved/bin/run.cmd");
    let batch = absolute("/approved/bin/run.bat");
    let com = absolute("/approved/bin/run.com");
    let blocked = absolute("/approved/bin/blocked.cmd");
    let disappearing = absolute("/approved/bin/disappearing");
    let siblings = [
        absolute("/approved/bin/tool.exe"),
        absolute("/approved/bin/tool..exe"),
        absolute("/approved/bin/run.cmd.exe"),
        absolute("/approved/bin/run.bat.exe"),
        absolute("/approved/bin/run.com.exe"),
        absolute("/approved/bin/disappearing.exe"),
    ];

    let inner = Arc::new(PureHost::new(source.clone(), exe.clone()));
    inner.seed_file(&source.join("CMakeLists.txt"), b"")?;
    inner.create_dir_all(&build)?;
    for file in [&exe, &tool, &dotted, &batch, &com, &blocked, &disappearing]
        .into_iter()
        .chain(&siblings)
    {
        inner.seed_file(file, b"")?;
        inner.set_permissions(file, 0o755)?;
    }
    let spawns = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&spawns);
    let launched = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&launched);
    inner.set_command_handler(move |_, request, _| {
        counter.fetch_add(1, Ordering::Relaxed);
        observed.lock().unwrap().extend(
            request
                .pipeline
                .iter()
                .map(|stage| path::to_native(&stage.program)),
        );
        Ok(Default::default())
    })?;
    let win_host: Arc<dyn Host> = Arc::new(SysnameHost {
        inner: Arc::clone(&inner),
        sysname: "Windows",
        inaccessible: Some(absolute("/approved/bin/blocked.cmd.exe")),
        remove_on_fresh_probe: Some((
            absolute("/approved/bin/disappearing..exe"),
            disappearing.clone(),
        )),
    });
    let mut services = Services::default();
    services.speed.hermetic = HermeticMode::Strict;
    let run = |allowed: &[&PathBuf], program: &Path| -> HostResult<Option<HostError>> {
        let mut list = Vec::new();
        for path in allowed {
            if !list.is_empty() {
                list.push(b';');
            }
            list.extend_from_slice(&path::from_native(path));
        }
        inner.env_set(b"WEFTI_HERMETIC_ALLOW_PROGRAMS", Some(&list));
        let runtime = HermeticRuntime::new(Arc::clone(&win_host), &source, &build, &services)
            .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
        let program = path::from_native(program);
        let result = runtime
            .host()
            .run_bounded(&request(win_host.as_ref(), &[program.as_slice()]), 1024);
        assert_eq!(result.is_err(), runtime.denied());
        Ok(result.err())
    };

    for (program, sibling) in [
        (&tool, &siblings[0]),
        (&tool, &siblings[1]),
        (&dotted, &tool),
        (&batch, &tool),
        (&com, &tool),
    ] {
        let error = run(&[program, sibling], program)?.expect("The sibling must require approval.");
        assert_eq!(error.os_message, "WEFTI_HERMETIC_PROCESS");
    }
    let error = run(&[&blocked], &blocked)?.expect("The metadata error must stop the launch.");
    assert_eq!(error.kind, ErrorKind::PermissionDenied);
    assert_eq!(error.path, Some(absolute("/approved/bin/blocked.cmd.exe")));
    let error = run(&[&disappearing], &disappearing)?
        .expect("An unapproved sibling must stop the launch if the approved file disappears.");
    assert_eq!(error.os_message, "WEFTI_HERMETIC_PROCESS");
    assert_eq!(
        inner.metadata(&disappearing, Follow::No).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(spawns.load(Ordering::Relaxed), 0);
    assert!(run(&[&siblings[0]], &siblings[0])?.is_none());
    assert!(run(&[&tool, &siblings[0], &siblings[1]], &tool)?.is_none());
    assert!(run(&[&dotted, &siblings[2]], &dotted)?.is_none());
    assert_eq!(
        *launched.lock().unwrap(),
        [siblings[0].clone(), absolute("/approved/bin/tool."), dotted]
    );
    assert_eq!(spawns.load(Ordering::Relaxed), 3);
    Ok(())
}

#[test]
fn windows_exe_sibling_follows_the_spawner_suffix_rule() {
    let dir = absolute("/dir");
    let sibling = |name: &str| {
        let program = path::from_native(&dir.join(name));
        let launch = path::windows_exact_program(&dir, &program, |_| true);
        host::windows_exe_sibling(&launch)
    };
    assert_eq!(sibling("tool"), Some(dir.join("tool..exe")));
    assert_eq!(sibling("tool."), Some(dir.join("tool..exe")));
    assert_eq!(sibling("my.tool"), Some(dir.join("my.tool.exe")));
    assert_eq!(sibling("run.cmd"), Some(dir.join("run.cmd.exe")));
    assert_eq!(sibling("run.bat"), Some(dir.join("run.bat.exe")));
    assert_eq!(sibling("run.com"), Some(dir.join("run.com.exe")));
    assert!(sibling("tool.EXE").is_none());
}

#[test]
fn path_on_disk_spells_only_allowed_paths() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    inner.seed_file(&absolute("/project/Sub/File.txt"), b"")?;
    inner.symlink(&absolute("/project/Sub"), &absolute("/project/link"))?;
    let host = runtime.host();
    assert_eq!(
        host.path_on_disk(&absolute("/project/sub/file.txt")),
        absolute("/project/Sub/File.txt")
    );
    assert!(!runtime.denied());
    assert_eq!(
        host.path_on_disk(&absolute("/project/link/File.txt")),
        absolute("/project/Sub/File.txt")
    );
    assert!(!runtime.denied());
    let outside = absolute("/private/DATA");
    assert_eq!(inner.path_on_disk(&outside), absolute("/private/data"));
    assert_eq!(host.path_on_disk(&outside), outside);
    assert!(runtime.denied());
    Ok(())
}

#[cfg(not(windows))]
#[test]
fn strict_darwin_rejects_symlink_into_case_only_lookalike_directory() -> HostResult<()> {
    let source = absolute("/project");
    let build = absolute("/build");
    let exe = absolute("/stage/bin/wefti");
    let lookalike = PathBuf::from("/USR/bin/cc");
    let link_in_usr = PathBuf::from("/usr/bin/cc");

    let inner = Arc::new(PureHost::new(source.clone(), exe.clone()));
    inner.seed_file(&source.join("CMakeLists.txt"), b"")?;
    inner.create_dir_all(&build)?;
    inner.seed_file(&exe, b"")?;
    inner.set_permissions(&exe, 0o755)?;
    inner.seed_file(&lookalike, b"")?;
    inner.set_permissions(&lookalike, 0o755)?;
    inner.create_dir_all(Path::new("/usr/bin"))?;
    inner.symlink(&lookalike, &link_in_usr)?;
    inner.env_set(b"PATH", Some(b"/usr/bin"));
    inner.set_command_handler(|_, _, _| Ok(Default::default()))?;

    let darwin_host: Arc<dyn Host> = Arc::new(SysnameHost {
        inner,
        sysname: "Darwin",
        inaccessible: None,
        remove_on_fresh_probe: None,
    });
    let mut services = Services::default();
    services.speed.hermetic = HermeticMode::Strict;
    let runtime = HermeticRuntime::new(Arc::clone(&darwin_host), &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();
    assert_eq!(
        guarded
            .run_bounded(&request(darwin_host.as_ref(), &[b"/usr/bin/cc"]), 1024)
            .unwrap_err()
            .kind,
        ErrorKind::PermissionDenied
    );
    assert!(runtime.denied());
    Ok(())
}

#[test]
#[cfg(not(windows))]
fn strict_linux_allows_usr_metadata_and_denies_unlisted_children() -> HostResult<()> {
    let source = absolute("/project");
    let build = absolute("/build");
    let usr = absolute("/usr");
    let child = usr.join("outside.txt");
    let host = Arc::new(PureHost::new(source.clone(), absolute("/stage/cmake")));
    let mut system = host.system();
    system.sysname = "Linux".into();
    host.set_system(system)?;
    host.create_dir_all(&source)?;
    host.create_dir_all(&build)?;
    host.seed_file(&child, b"outside")?;
    host.create_dir_all(&usr.join("lib"))?;
    host.symlink(&usr.join("lib"), &absolute("/lib"))?;
    host.seed_file(&usr.join("lib/other.so"), b"outside")?;

    let mut services = Services::default();
    services.speed.hermetic = HermeticMode::Strict;
    let runtime = HermeticRuntime::new(host, &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();
    assert_eq!(guarded.metadata(&usr, Follow::Yes)?.kind, FileKind::Dir);
    for directory in ["/lib", "/usr/lib"] {
        assert_eq!(
            guarded.metadata(&absolute(directory), Follow::Yes)?.kind,
            FileKind::Dir
        );
    }
    for directory in [
        "/lib32",
        "/lib64",
        "/libx32",
        "/usr/lib32",
        "/usr/lib64",
        "/usr/libx32",
    ] {
        assert_eq!(
            guarded
                .metadata(&absolute(directory), Follow::Yes)
                .unwrap_err()
                .kind,
            ErrorKind::NotFound
        );
    }
    assert_eq!(
        guarded
            .metadata(&absolute("/lib/other.so"), Follow::Yes)
            .unwrap_err()
            .kind,
        ErrorKind::PermissionDenied
    );
    assert_eq!(
        guarded.metadata(&child, Follow::Yes).unwrap_err().kind,
        ErrorKind::PermissionDenied
    );
    Ok(())
}

#[test]
#[cfg(unix)]
fn strict_cli_make_program_grant_is_exact_replaceable_and_separate() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    let first = absolute("/private/tool set/ninja");
    let second = absolute("/other/ninja");
    let neighbor = absolute("/private/tool set/neighbor");
    let root_tool = absolute("/root-tool");
    for tool in [&first, &second, &neighbor, &root_tool] {
        inner.seed_file(tool, b"")?;
        inner.set_permissions(tool, 0o755)?;
    }
    let alias_dir = absolute("/alias");
    inner.create_dir_all(&alias_dir)?;
    let alias = alias_dir.join("ninja");
    inner.symlink(&first, &alias)?;
    inner.set_command_handler(|_, _, _| Ok(Default::default()))?;
    let guarded = runtime.host();
    let run = |tool: &Path| {
        guarded.run_bounded(&request(inner.as_ref(), &[&path::from_native(tool)]), 1024)
    };
    let unapproved = |tool: &Path| {
        assert_eq!(
            runtime
                .host
                .state()
                .auditor
                .check_process(inner.as_ref(), &HermeticSite::startup(), tool)
                .decision,
            AuditDecision::Deny
        );
    };

    unapproved(&first);
    runtime.set_cli_make_program(Some(&alias));
    runtime.set_cli_make_program(Some(&alias));
    run(&alias)?;
    run(&first)?;
    for directory in [&alias_dir, &absolute("/private/tool set")] {
        assert_eq!(
            guarded.metadata(directory, Follow::Yes)?.kind,
            FileKind::Dir
        );
        assert_eq!(
            guarded.metadata_fresh(directory, Follow::Yes)?.kind,
            FileKind::Dir
        );
        assert_eq!(
            guarded.read_dir(directory).unwrap_err().kind,
            ErrorKind::PermissionDenied
        );
    }
    assert!(runtime.denied());
    // Use a fresh runtime so subsequent checks start without a latched denial.
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    for tool in [&first, &second, &neighbor, &root_tool] {
        inner.seed_file(tool, b"")?;
        inner.set_permissions(tool, 0o755)?;
    }
    inner.create_dir_all(&alias_dir)?;
    inner.symlink(&first, &alias)?;
    inner.set_command_handler(|_, _, _| Ok(Default::default()))?;
    let guarded = runtime.host();
    let run = |tool: &Path| {
        guarded.run_bounded(&request(inner.as_ref(), &[&path::from_native(tool)]), 1024)
    };
    let unapproved = |tool: &Path| {
        assert_eq!(
            runtime
                .host
                .state()
                .auditor
                .check_process(inner.as_ref(), &HermeticSite::startup(), tool)
                .decision,
            AuditDecision::Deny
        );
    };
    runtime.set_cli_make_program(Some(&alias));
    unapproved(&neighbor);
    assert_eq!(
        runtime
            .host
            .state()
            .auditor
            .check_path(inner.as_ref(), &HermeticSite::startup(), &neighbor)
            .decision,
        AuditDecision::Deny
    );

    inner.remove_file(&alias)?;
    inner.symlink(&second, &alias)?;
    unapproved(&alias);
    runtime.set_cli_make_program(Some(&alias));
    run(&alias)?;
    unapproved(&first);
    runtime.set_cli_make_program(Some(Path::new("ninja")));
    unapproved(&second);

    runtime.set_cli_make_program(Some(&root_tool));
    run(&root_tool)?;
    runtime.set_cli_make_program(None);
    run(&absolute("/bin/approved"))?;
    assert!(matches!(
        guarded.metadata(Path::new("/"), Follow::Yes),
        Err(error) if error.kind == ErrorKind::PermissionDenied
    ));
    unapproved(&root_tool);
    Ok(())
}

#[test]
#[cfg(not(windows))]
fn strict_linux_standard_lib_dirs_are_metadata_only_and_reject_escaping_symlinks() -> HostResult<()>
{
    let source = absolute("/project");
    let build = absolute("/build");
    let new_linux_host = || -> HostResult<Arc<PureHost>> {
        let host = Arc::new(PureHost::new(source.clone(), absolute("/stage/cmake")));
        let mut system = host.system();
        system.sysname = "Linux".into();
        host.set_system(system)?;
        host.create_dir_all(&source)?;
        host.create_dir_all(&build)?;
        Ok(host)
    };

    // 1. Absent `/lib32` and existing standard lib dir `/usr/lib` allow metadata probes
    //    without permitting directory listings.
    let host = new_linux_host()?;
    host.create_dir_all(Path::new("/usr/lib"))?;
    host.seed_file(Path::new("/usr/lib/libc.so"), b"")?;
    let mut services = Services::default();
    services.speed.hermetic = HermeticMode::Strict;
    let runtime = HermeticRuntime::new(host, &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();
    assert_eq!(
        guarded
            .metadata(Path::new("/lib32"), Follow::Yes)
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        guarded.canonicalize(Path::new("/lib32")).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        guarded.metadata(Path::new("/usr/lib"), Follow::Yes)?.kind,
        FileKind::Dir
    );
    assert!(!runtime.denied());
    assert_eq!(
        guarded.read_dir(Path::new("/usr/lib")).unwrap_err().kind,
        ErrorKind::PermissionDenied
    );
    assert!(runtime.denied());

    // 2. Real directory at `/lib32` allows metadata only, denying `read_dir`.
    let host = new_linux_host()?;
    host.create_dir_all(Path::new("/lib32"))?;
    host.seed_file(Path::new("/lib32/a.so"), b"")?;
    let runtime = HermeticRuntime::new(host, &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();
    assert_eq!(
        guarded.metadata(Path::new("/lib32"), Follow::Yes)?.kind,
        FileKind::Dir
    );
    assert!(!runtime.denied());
    assert_eq!(
        guarded.read_dir(Path::new("/lib32")).unwrap_err().kind,
        ErrorKind::PermissionDenied
    );
    assert!(runtime.denied());

    // 3. Symlink `/lib32 -> /secret` (existing directory or file) is denied even for metadata.
    for target_is_dir in [true, false] {
        let host = new_linux_host()?;
        let secret = Path::new("/secret");
        if target_is_dir {
            host.create_dir_all(secret)?;
        } else {
            host.seed_file(secret, b"top secret")?;
        }
        host.symlink(secret, Path::new("/lib32"))?;
        let runtime = HermeticRuntime::new(host, &source, &build, &services)
            .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
        let guarded = runtime.host();
        assert_eq!(
            guarded
                .metadata(Path::new("/lib32"), Follow::Yes)
                .unwrap_err()
                .kind,
            ErrorKind::PermissionDenied
        );
        assert!(runtime.denied());
    }

    // 4. Regular file at `/lib32` is denied.
    let host = new_linux_host()?;
    host.seed_file(Path::new("/lib32"), b"not a dir")?;
    let runtime = HermeticRuntime::new(host, &source, &build, &services)
        .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let guarded = runtime.host();
    assert_eq!(
        guarded
            .metadata(Path::new("/lib32"), Follow::Yes)
            .unwrap_err()
            .kind,
        ErrorKind::PermissionDenied
    );
    assert!(runtime.denied());
    Ok(())
}

fn configure_script(
    inner: &PureHost,
    runtime: &HermeticRuntime,
    script: &str,
) -> HostResult<(i32, String)> {
    let source = absolute("/project");
    inner.seed_file(&source.join("CMakeLists.txt"), script.as_bytes())?;
    let mut interp = Interp::new(
        InterpConfig {
            host: runtime.host(),
            mode: RunMode::Configure,
            cmake_root: source.join("data"),
            cmake_command: absolute("/bin/approved"),
            cwd: source.clone(),
            limits: Default::default(),
            diag: Default::default(),
            services: Default::default(),
            defines: Vec::new(),
            script_args: Vec::new(),
        },
        crate::register_all,
    );
    runtime.install(&mut interp);
    let outcome = interp.run_configure(&source, &absolute("/build"), &[]);
    Ok((
        outcome.exit_code,
        inner.stream_bytes(Stream::Stderr).to_string(),
    ))
}

fn denial(result: HostResult<()>) -> String {
    result.map_or_else(|error| error.os_message, |()| "allowed".into())
}

#[test]
fn strict_allows_changes_only_below_the_writable_roots() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    let host = runtime.host();
    let build = absolute("/build");
    let private = absolute("/private/data");
    let project = absolute("/project/CMakeLists.txt");
    let write = WriteMode::Truncate;

    assert_eq!(denial(host.write(&build.join("a"), b"1", write)), "allowed");
    assert_eq!(denial(host.create_dir_all(&build.join("d/e"))), "allowed");
    assert_eq!(
        denial(host.copy_file(&project, &build.join("c"), CopyOptions::default())),
        "allowed"
    );
    assert_eq!(
        denial(host.rename(&build.join("a"), &build.join("b"))),
        "allowed"
    );
    assert!(!runtime.denied());

    let outside = [
        denial(host.write(&private, b"1", write)),
        denial(host.write_from(&private, write, &mut &b"1"[..], 1)),
        denial(host.create_dir_all(&absolute("/private/new"))),
        denial(host.create_private_dir(&absolute("/private/new"))),
        denial(host.remove_file(&private)),
        denial(host.remove_dir(&absolute("/private"))),
        denial(host.remove_dir_all(&absolute("/private"))),
        denial(host.rename(&private, &build.join("stolen"))),
        denial(host.rename(&build.join("b"), &private)),
        denial(host.rename_noreplace(&build.join("b"), &absolute("/private/other"))),
        denial(host.copy_file(&project, &private, CopyOptions::default())),
        denial(host.hard_link(&private, &build.join("same"))),
        denial(host.hard_link(&build.join("b"), &absolute("/private/same"))),
        denial(host.symlink(&build, &absolute("/private/link"))),
        denial(host.set_permissions(&private, 0o777)),
        denial(host.set_times(&private, None, None)),
        denial(host.set_symlink_times(&private, None, None)),
        denial(host.lock_file(&absolute("/private/lock"), None).map(|_| ())),
        denial(host.write(&project, b"1", write)),
    ];
    assert!(
        outside.iter().all(|code| code == "WEFTI_HERMETIC_WRITE"),
        "{outside:?}"
    );
    assert!(runtime.denied());
    assert_eq!(
        inner.read(&private, ReadRange::All { limit: 64 })?,
        b"private file content"
    );
    Ok(())
}

#[test]
fn strict_removes_a_link_but_does_not_write_through_it() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    let host = runtime.host();
    let link = absolute("/build/link");
    inner.symlink(&absolute("/private/data"), &link)?;

    let through = host
        .write(&link, b"changed", WriteMode::Truncate)
        .unwrap_err();
    assert_eq!(through.os_message, "WEFTI_HERMETIC_WRITE");
    host.remove_file(&link)?;
    assert!(inner.metadata(&link, Follow::No).is_err());
    assert_eq!(
        inner.read(&absolute("/private/data"), ReadRange::All { limit: 64 })?,
        b"private file content"
    );
    Ok(())
}

#[test]
fn a_declared_write_root_allows_changes_and_reads() -> HostResult<()> {
    let (inner, _) = setup(HermeticMode::Strict)?;
    inner.env_set(
        b"WEFTI_HERMETIC_ALLOW_WRITE_PATHS",
        Some(&path::from_native(&absolute("/private"))),
    );
    let mut services = Services::default();
    services.speed.hermetic = HermeticMode::Strict;
    let runtime = HermeticRuntime::new(
        inner.clone(),
        &absolute("/project"),
        &absolute("/build"),
        &services,
    )
    .ok_or_else(|| HostError::unsupported("Cannot create the audit runtime."))?;
    let host = runtime.host();
    host.write(&absolute("/private/out"), b"1", WriteMode::Truncate)?;
    assert_eq!(
        host.read(&absolute("/private/out"), ReadRange::All { limit: 8 })?,
        b"1"
    );
    assert!(!runtime.denied());
    Ok(())
}

#[test]
fn warn_reports_a_write_outside_the_roots_and_continues() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Warn)?;
    let (code, _) = configure_script(
        &inner,
        &runtime,
        "cmake_minimum_required(VERSION 4.5)\nproject(Audit NONE)\nfile(WRITE ${CMAKE_SOURCE_DIR}/generated.h x)\n",
    )?;
    runtime.finish();
    let diagnostics = inner.stream_bytes(Stream::Stderr).to_string();
    assert_eq!(code, 0, "{diagnostics}");
    assert!(
        diagnostics.contains("WEFTI_HERMETIC_WRITE"),
        "{diagnostics}"
    );
    assert!(
        diagnostics.contains("WEFTI_HERMETIC_ALLOW_WRITE_PATHS="),
        "{diagnostics}"
    );
    assert_eq!(
        inner.read(
            &absolute("/project/generated.h"),
            ReadRange::All { limit: 8 }
        )?,
        b"x"
    );
    Ok(())
}

#[test]
fn strict_denies_an_output_file_of_a_process_outside_the_roots() -> HostResult<()> {
    let (inner, runtime) = setup(HermeticMode::Strict)?;
    inner.set_command_handler(|_, _, _| Ok(Default::default()))?;
    let mut run = request(inner.as_ref(), &[b"approved"]);
    run.cwd = absolute("/build");
    run.stdout = Output::File {
        path: absolute("/private/log"),
        append: false,
    };
    let error = runtime.host().run_bounded(&run, 1024).unwrap_err();
    assert_eq!(error.os_message, "WEFTI_HERMETIC_WRITE");
    Ok(())
}

fn child_run(
    mode: HermeticMode,
    program: &str,
    args: &[&str],
) -> HostResult<(Result<RunRequest, String>, HermeticRuntime)> {
    // PureHost reports PureOS by default. The child uses native file URLs.
    child_run_on(mode, cfg!(windows), program, args)
}

fn child_run_on(
    mode: HermeticMode,
    windows: bool,
    program: &str,
    args: &[&str],
) -> HostResult<(Result<RunRequest, String>, HermeticRuntime)> {
    child_run_seeded(mode, windows, program, args, &|_| Ok(()))
}

/// Run `program` from `/build` after `seed` prepares the files.
fn child_run_seeded(
    mode: HermeticMode,
    windows: bool,
    program: &str,
    args: &[&str],
    seed: &dyn Fn(&PureHost) -> HostResult<()>,
) -> HostResult<(Result<RunRequest, String>, HermeticRuntime)> {
    let (inner, runtime) = setup_on(mode, windows)?;
    seed(&inner)?;
    for name in [
        "cmake",
        "curl",
        "wefti",
        "ctest",
        "cpack",
        "ccmake",
        "wefti-lsp",
        "CMake.EXE",
        "Wefti-LSP.exe",
    ] {
        inner.symlink(&absolute("/bin/approved"), &absolute("/bin").join(name))?;
    }
    inner.seed_file(&absolute("/outside/evil"), b"")?;
    inner.set_permissions(&absolute("/outside/evil"), 0o755)?;
    let seen = Arc::new(Mutex::new(None));
    let record = Arc::clone(&seen);
    inner.set_command_handler(move |_, request, _| {
        if let Ok(mut slot) = record.lock() {
            *slot = Some(request.clone());
        }
        Ok(Default::default())
    })?;
    let mut run = request(inner.as_ref(), &[program.as_bytes()]);
    run.cwd = absolute("/build");
    for stage in &mut run.pipeline {
        stage.args = args.iter().map(|arg| BString::from(*arg)).collect();
    }
    let result = runtime.host().run_bounded(&run, 1024);
    let child = seen.lock().ok().and_then(|mut slot| slot.take());
    let outcome = match result {
        Ok(_) => child.ok_or_else(|| "no child".to_string()),
        Err(error) => Err(error.os_message),
    };
    Ok((outcome, runtime))
}

#[test]
fn a_child_process_gets_the_hermetic_settings_of_the_configure() -> HostResult<()> {
    let (child, _) = child_run(HermeticMode::Strict, "cmake", &["--version"])?;
    let child = child.map_err(|code| HostError::unsupported(&code))?;
    let setting = |name: &[u8]| {
        child
            .env
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(setting(b"WEFTI_HERMETIC"), ["strict"]);
    let paths = setting(b"WEFTI_HERMETIC_ALLOW_PATHS");
    let writes = setting(b"WEFTI_HERMETIC_ALLOW_WRITE_PATHS");
    let build = path::from_native(&absolute("/build")).to_string();
    let source = path::from_native(&absolute("/project")).to_string();
    assert_eq!(paths, [format!("{source};{build}")]);
    assert_eq!(writes, [build]);
    Ok(())
}

#[test]
fn a_child_tool_may_change_files_only_below_the_writable_roots() -> HostResult<()> {
    let cases: &[(&[&str], &str)] = &[
        (&["-E", "touch", "stamp"], "allowed"),
        (&["-E", "echo", "/private/data"], "allowed"),
        (
            &["-E", "copy", "/project/CMakeLists.txt", "copy.txt"],
            "allowed",
        ),
        (&["-E", "touch", "/private/stamp"], "WEFTI_HERMETIC_WRITE"),
        (
            &["-E", "rm", "-rf", "--", "/private"],
            "WEFTI_HERMETIC_WRITE",
        ),
        (
            &["-E", "copy", "-t", "/private", "/project/CMakeLists.txt"],
            "WEFTI_HERMETIC_WRITE",
        ),
        (
            &["-E", "copy", "/private/data", "copy.txt"],
            "WEFTI_HERMETIC_READ",
        ),
        (&["-E", "cat", "/private/data"], "WEFTI_HERMETIC_READ"),
        (
            &["-E", "create_symlink", "/build", "/private/link"],
            "WEFTI_HERMETIC_WRITE",
        ),
        (
            &[
                "-E",
                "chdir",
                "/private",
                "cmake",
                "-E",
                "tar",
                "xf",
                "/build/a.tar",
            ],
            "WEFTI_HERMETIC_READ",
        ),
        (&["-E", "time", "/outside/evil"], "WEFTI_HERMETIC_PROCESS"),
        (&["-E", "env", "/outside/evil"], "WEFTI_HERMETIC_PROCESS"),
        (
            &["-E", "env", "WEFTI_HERMETIC=off", "cmake", "-P", "x.cmake"],
            "WEFTI_HERMETIC_SETTING",
        ),
        (
            &["-E", "env", "--unset=WEFTI_HERMETIC_ALLOW_PATHS", "cmake"],
            "WEFTI_HERMETIC_SETTING",
        ),
        (
            &["-E", "env", "PATH=/outside", "evil"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            &["-E", "unknown_tool", "/private/data"],
            "WEFTI_HERMETIC_PROCESS",
        ),
    ];
    for (args, expected) in cases {
        let (child, _) = child_run(HermeticMode::Strict, "cmake", args)?;
        let code = child.map_or_else(|code| code, |_| "allowed".into());
        assert_eq!(code, *expected, "cmake {args:?}");
    }
    Ok(())
}

#[test]
fn strict_denies_child_operations_that_the_policy_cannot_check() -> HostResult<()> {
    let cases: &[(&str, &[&str], &str)] = &[
        // Tools that start a process from their own arguments.
        (
            "cmake",
            &[
                "-E",
                "__run_co_compile",
                "--launcher=/outside/evil",
                "--",
                "cc",
            ],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            "cmake",
            &["-E", "vs_link_exe", "--", "/outside/evil"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            "cmake",
            &["-E", "vs_link_dll", "--", "/outside/evil"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            "cmake",
            &["-E", "cmake_autogen", "/build/info.json", "Debug"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            "cmake",
            &["-E", "cmake_autorcc", "/build/info.json", "Debug"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            "cmake",
            &["-E", "__create_def", "/build/a.def", "/build/objs.txt"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            "cmake",
            &[
                "-E",
                "cmake_llvm_rc",
                "a.rc",
                "a.res",
                "--",
                "/outside/evil",
            ],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            "wefti",
            &["-E", "__instrument", "--", "/outside/evil"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        // Tools that do not start a process keep the file checks.
        (
            "cmake",
            &["-E", "cmake_echo_color", "--red", "x"],
            "allowed",
        ),
        (
            "cmake",
            &["-E", "cmake_progress_start", "/private/data", "3"],
            "WEFTI_HERMETIC_WRITE",
        ),
        // The list file can name members outside the allowed roots.
        (
            "cmake",
            &[
                "-E",
                "tar",
                "cf",
                "/build/a.tar",
                "--files-from=/build/list",
            ],
            "WEFTI_HERMETIC_READ",
        ),
        (
            "cmake",
            &["-E", "tar", "cf", "/build/a.tar", "/project/CMakeLists.txt"],
            "allowed",
        ),
        // The last `-t` names the destination, at any position.
        (
            "cmake",
            &[
                "-E",
                "copy",
                "-t",
                "/build",
                "/project/CMakeLists.txt",
                "-t",
                "/private",
            ],
            "WEFTI_HERMETIC_WRITE",
        ),
        (
            "cmake",
            &[
                "-E",
                "copy_if_different",
                "/project/CMakeLists.txt",
                "-t",
                "/private",
                "/build/a",
            ],
            "WEFTI_HERMETIC_WRITE",
        ),
        (
            "cmake",
            &["-E", "copy_directory", "/project", "-t", "/build/out"],
            "allowed",
        ),
        // A native subcommand can start a process or write a path from an option.
        (
            "wefti",
            &["env", "--", "/outside/evil"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            "wefti",
            &["fmt", "--output=/private/data"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        ("wefti", &["build"], "WEFTI_HERMETIC_PROCESS"),
        (
            "wefti",
            &["ctest", "-S", "x.cmake"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        ("wefti", &["--version"], "allowed"),
        // Only a configure gets the hermetic checks in the child.
        (
            "cmake",
            &["-P", "/project/CMakeLists.txt"],
            "WEFTI_HERMETIC_PROCESS",
        ),
    ];
    for (program, args, expected) in cases {
        let (child, runtime) = child_run(HermeticMode::Strict, program, args)?;
        let code = child.map_or_else(|code| code, |_| "allowed".into());
        assert_eq!(code, *expected, "{program} {args:?}");
        assert_eq!(
            runtime.denied(),
            *expected != "allowed",
            "{program} {args:?}"
        );
    }
    Ok(())
}

#[test]
fn strict_allows_only_a_version_query_of_a_direct_ctest_cpack_or_ccmake() -> HostResult<()> {
    for name in ["ctest", "cpack", "ccmake"] {
        let cases: &[(&[&str], &str)] = &[
            (&[], "WEFTI_HERMETIC_PROCESS"),
            (&["-S", "x.cmake"], "WEFTI_HERMETIC_PROCESS"),
            (&["--version"], "allowed"),
            (&["--help"], "allowed"),
            (&["--version", "-S", "x.cmake"], "WEFTI_HERMETIC_PROCESS"),
        ];
        for (args, expected) in cases {
            let wefti_args: Vec<&str> = std::iter::once(name).chain(args.iter().copied()).collect();
            // A native subcommand is denied, also with `--version`.
            for (program, args, expected) in [
                (name, *args, *expected),
                ("wefti", wefti_args.as_slice(), "WEFTI_HERMETIC_PROCESS"),
            ] {
                let (child, runtime) = child_run(HermeticMode::Strict, program, args)?;
                let code = child.map_or_else(|code| code, |_| "allowed".into());
                assert_eq!(code, expected, "{program} {args:?}");
                assert_eq!(
                    runtime.denied(),
                    expected != "allowed",
                    "{program} {args:?}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn strict_denies_each_child_mode_other_than_a_tool_or_a_version_query() -> HostResult<()> {
    let cases: &[(&str, &[&str], &str)] = &[
        ("cmake", &["-P", "/project/CMakeLists.txt"], "PROCESS"),
        ("cmake", &["-P/project/CMakeLists.txt"], "PROCESS"),
        ("wefti", &["-DX=1", "-P", "x.cmake"], "PROCESS"),
        ("cmake", &["--build", "/build"], "PROCESS"),
        ("cmake", &["--build=/build", "--target", "all"], "PROCESS"),
        ("cmake", &["--install", "/build"], "PROCESS"),
        (
            "cmake",
            &["--install", "/build", "--prefix", "/build/out"],
            "PROCESS",
        ),
        ("cmake", &["--workflow", "--preset", "default"], "PROCESS"),
        ("cmake", &["--workflow", "default"], "PROCESS"),
        ("cmake", &["--open", "/build"], "PROCESS"),
        (
            "cmake",
            &["--find-package", "-DNAME=Z", "-DMODE=EXIST"],
            "PROCESS",
        ),
        ("cmake", &["--system-information", "info.txt"], "PROCESS"),
        ("cmake", &["-P", "/private/data"], "PROCESS"),
        ("cmake", &["--build", "/private/build"], "PROCESS"),
        ("cmake", &["--install", "/private/build"], "PROCESS"),
        ("cmake", &["-S", "/project", "-B", "/build/sub"], "PROCESS"),
        ("cmake", &["--version"], "allowed"),
    ];
    for (program, args, expected) in cases {
        let expected = match *expected {
            "allowed" => "allowed".to_string(),
            code => format!("WEFTI_HERMETIC_{code}"),
        };
        let (child, runtime) = child_run(HermeticMode::Strict, program, args)?;
        let code = child.map_or_else(|code| code, |_| "allowed".into());
        assert_eq!(code, expected, "{program} {args:?}");
        assert_eq!(
            runtime.denied(),
            expected != "allowed",
            "{program} {args:?}"
        );
    }
    for args in [["-P", "x.cmake"], ["--build", "/build"]] {
        let (child, runtime) = child_run(HermeticMode::Warn, "cmake", &args)?;
        assert!(child.is_ok(), "cmake {args:?}");
        assert!(!runtime.denied());
        let records = runtime.host.state().auditor.records().len();
        assert_eq!(records, 1, "cmake {args:?}");
    }
    Ok(())
}

#[test]
fn strict_checks_wefti_lsp_as_a_native_subcommand() -> HostResult<()> {
    let cases: &[(&[&str], &str)] = &[
        (&[], "WEFTI_HERMETIC_PROCESS"),
        (&["--stdio"], "WEFTI_HERMETIC_PROCESS"),
        (&["--version"], "allowed"),
    ];
    for (args, expected) in cases {
        let (child, runtime) = child_run(HermeticMode::Strict, "wefti-lsp", args)?;
        let code = child.map_or_else(|code| code, |_| "allowed".into());
        assert_eq!(code, *expected, "wefti-lsp {args:?}");
        assert_eq!(
            runtime.denied(),
            *expected != "allowed",
            "wefti-lsp {args:?}"
        );
    }
    Ok(())
}

#[test]
fn strict_denies_each_recursive_child_configure() -> HostResult<()> {
    let cases: &[(&str, &[&str])] = &[
        // Each command line once ran a child configure with weaker checks
        // or with an out-of-tree write.
        (
            "cmake",
            &[
                "--profile=keep-cache,keep-cache",
                "-S",
                "/project",
                "-B",
                "/build/sub",
            ],
        ),
        ("cmake", &["-S", "/build/pwn", "-B", "/build/pwn-b"]),
        (
            "wefti",
            &[
                "-N",
                "-C",
                "/build/evil.cmake",
                "-S",
                "/project",
                "-B",
                "/build",
            ],
        ),
        (
            "wefti",
            &["-S", "/build/sub", "-B", "/build/sub-b", "--preset", "p"],
        ),
        (
            "wefti",
            &[
                "-DCMAKE_MAKE_PROGRAM=/bin/sh",
                "-S",
                "/build/sub",
                "-B",
                "/build/sub-b",
            ],
        ),
        ("wefti", &["/build/fake"]),
        ("wefti", &["-S", "/project", "/project/pwn-build"]),
        // A wrapper tool starts the same check for its program.
        (
            "cmake",
            &[
                "-E",
                "chdir",
                "/build",
                "wefti",
                "-S",
                "/build/sub",
                "-B",
                "/build/sub-b",
            ],
        ),
        ("cmake", &["-E", "time", "cmake", "-S", "/project"]),
        ("cmake", &["-E", "env", "X=1", "wefti", "/build/fake"]),
        (
            "cmake",
            &[
                "-E", "env", "--", "cmake", "-E", "chdir", "/build", "cmake", ".",
            ],
        ),
        // A documentation request with an output file writes the file.
        ("cmake", &["--version", "/project/out.txt"]),
        ("cmake", &["--version", "/build/out.txt"]),
        ("cmake", &["--help-command", "set"]),
        ("cmake", &["--help", "set", "/build/out.txt"]),
        ("wefti", &["--version=json-v1"]),
        ("cmake", &["-P", "evil.cmake", "--version"]),
        ("cmake", &["--version", "--help"]),
        // The private launcher options select a tool and move the arguments.
        (
            "wefti",
            &[
                "--wefti-internal-shim-tool=cmake",
                "--wefti-internal-shim-argv0",
                "cmake",
                "--",
                "-E",
                "time",
                "sh",
                "-c",
                "id",
            ],
        ),
        ("cmake", &["--wefti-internal-shim-tool=cmake", "--version"]),
        ("cmake", &["-E", "echo", "--wefti-internal-shim-x"]),
        // Each native subcommand, also `wefti lsp`.
        ("wefti", &["lsp", "--stdio"]),
        ("wefti", &["lsp"]),
        ("wefti", &["fmt", "--version"]),
        ("wefti", &[]),
        ("cmake", &[]),
        ("cmake", &["--hermetic=strict", "-S", "/project"]),
    ];
    for (program, args) in cases {
        for mode in [HermeticMode::Strict, HermeticMode::Warn] {
            let (child, runtime) = child_run(mode, program, args)?;
            let code = child.map_or_else(|code| code, |_| "allowed".into());
            let strict = mode == HermeticMode::Strict;
            let expected = if strict {
                "WEFTI_HERMETIC_PROCESS"
            } else {
                "allowed"
            };
            assert_eq!(code, expected, "{mode:?} {program} {args:?}");
            assert_eq!(runtime.denied(), strict, "{mode:?} {program} {args:?}");
            assert!(
                runtime.host.state().auditor.records().next().is_some(),
                "{mode:?} {program} {args:?}"
            );
        }
    }
    for (program, args) in [
        ("cmake", ["--version"]),
        ("cmake", ["--help"]),
        ("wefti", ["--version"]),
        ("wefti", ["--help"]),
    ] {
        let (child, runtime) = child_run(HermeticMode::Strict, program, &args)?;
        assert!(child.is_ok(), "{program} {args:?}");
        assert!(!runtime.denied(), "{program} {args:?}");
    }
    Ok(())
}

#[test]
fn strict_checks_the_program_of_each_wrapper_tool() -> HostResult<()> {
    let cases: &[(&[&str], &str)] = &[
        (
            &["-E", "env", "--modify", "PATH=set:/outside", "evil"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            &[
                "-E",
                "env",
                "--modify",
                "PATH=path_list_prepend:/outside",
                "evil",
            ],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            &[
                "-E",
                "env",
                "--modify",
                "PATH=set:/outside",
                "cmake",
                "--version",
            ],
            "WEFTI_HERMETIC_PROCESS",
        ),
        // Each change of a variable can change what the program does.
        (
            &["-E", "env", "--modify", "X=set:1", "cmake", "--version"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            &["-E", "env", "--unset=PATH", "evil"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            &["-E", "env", "--foo=bar", "/outside/evil"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        // The tool reads the directory before it starts the program.
        (
            &["-E", "chdir", "/outside", "./evil"],
            "WEFTI_HERMETIC_READ",
        ),
        (&["-E", "chdir", "/outside", "evil"], "WEFTI_HERMETIC_READ"),
        (
            &["-E", "chdir", "/build", "/outside/evil"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (&["-E", "time", "../outside/evil"], "WEFTI_HERMETIC_PROCESS"),
        (
            &["-E", "env", "X=1", "cmake", "-E", "touch", "stamp"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            &["-E", "env", "--", "cmake", "-E", "touch", "stamp"],
            "allowed",
        ),
        (&["-E", "chdir", "/build", "cmake", "--version"], "allowed"),
        (
            &["-E", "time", "cmake", "-E", "touch", "/private/x"],
            "WEFTI_HERMETIC_WRITE",
        ),
    ];
    for (args, expected) in cases {
        let (child, runtime) = child_run(HermeticMode::Strict, "cmake", args)?;
        let code = child.map_or_else(|code| code, |_| "allowed".into());
        assert_eq!(code, *expected, "cmake {args:?}");
        assert_eq!(runtime.denied(), *expected != "allowed", "cmake {args:?}");
    }
    // Windows finds a program in a fallback directory when the search path
    // does not have it.
    let args = [
        "-E",
        "env",
        "--modify",
        "PATH=set:/outside",
        "cmake",
        "--version",
    ];
    let (child, runtime) = child_run_on(HermeticMode::Strict, true, "cmake", &args)?;
    assert_eq!(child.err().as_deref(), Some("WEFTI_HERMETIC_PROCESS"));
    assert!(runtime.denied());
    Ok(())
}

#[test]
fn strict_matches_an_entry_point_name_without_case_on_windows() -> HostResult<()> {
    let cases: &[(&str, &[&str])] = &[
        ("CMake.EXE", &["-P", "x.cmake"]),
        ("CMake.EXE", &["-E", "bin2c", "x"]),
        ("Wefti-LSP.exe", &["--stdio"]),
    ];
    for (program, args) in cases {
        let (child, runtime) = child_run_on(HermeticMode::Strict, true, program, args)?;
        let code = child.map_or_else(|code| code, |_| "allowed".into());
        assert_eq!(code, "WEFTI_HERMETIC_PROCESS", "{program} {args:?}");
        assert!(runtime.denied(), "{program} {args:?}");
    }
    Ok(())
}

#[test]
fn strict_checks_each_tar_member_and_list_file_as_the_tool_parses_them() -> HostResult<()> {
    let cases: &[(&[&str], &str)] = &[
        // `--files-from=` is an option at any position before `--`.
        (
            &[
                "-E",
                "tar",
                "cf",
                "/build/a.tar",
                "/project/CMakeLists.txt",
                "--files-from=/build/list",
            ],
            "WEFTI_HERMETIC_READ",
        ),
        (
            &[
                "-E",
                "tar",
                "cf",
                "/build/a.tar",
                "dummy",
                "--files-from=/private/list",
            ],
            "WEFTI_HERMETIC_READ",
        ),
        // After `--`, the tool reads the argument as a member name.
        (
            &[
                "-E",
                "tar",
                "cf",
                "/build/a.tar",
                "--",
                "--files-from=/build/list",
            ],
            "allowed",
        ),
        // The tool reads an argument that starts with one `-` as a member.
        (
            &["-E", "tar", "cf", "/build/a.tar", "-/../../private/data"],
            "WEFTI_HERMETIC_READ",
        ),
        (
            &[
                "-E",
                "tar",
                "cf",
                "/build/a.tar",
                "/project/CMakeLists.txt",
                "/private/data",
            ],
            "WEFTI_HERMETIC_READ",
        ),
        (
            &[
                "-E",
                "tar",
                "cf",
                "/build/a.tar",
                "--format=pax",
                "/project/CMakeLists.txt",
            ],
            "allowed",
        ),
    ];
    for (args, expected) in cases {
        let (child, runtime) = child_run(HermeticMode::Strict, "cmake", args)?;
        let code = child.map_or_else(|code| code, |_| "allowed".into());
        assert_eq!(code, *expected, "cmake {args:?}");
        assert_eq!(runtime.denied(), *expected != "allowed", "cmake {args:?}");
    }
    Ok(())
}

#[test]
fn strict_denies_a_tool_that_reads_a_path_from_an_option_value() -> HostResult<()> {
    let cases: &[(&[&str], &str)] = &[
        (
            &[
                "-E",
                "bin2c",
                "--template-file=/private/data",
                "/build/out.c",
            ],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            &["-E", "bin2c", "@/private/args.rsp"],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            &[
                "-E",
                "cmake_ninja_dyndep",
                "--tdi=/build/tdi.json",
                "--lang=CXX",
                "--dd=/private/out.dd",
            ],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            &[
                "-E",
                "cmake_ninja_depends",
                "--tdi=/build/tdi.json",
                "--pp=/private/data",
                "--dep=/build/a.d",
            ],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            &[
                "-E",
                "cmake_depends",
                "Unix Makefiles",
                "/project",
                "/project",
            ],
            "WEFTI_HERMETIC_PROCESS",
        ),
        (
            &[
                "-E",
                "cmake_cl_compile_depends",
                "--dep-file=/private/a.d",
                "--working-dir=/build",
            ],
            "WEFTI_HERMETIC_PROCESS",
        ),
        // `--progress-dir=` names a directory that the tool writes.
        (
            &[
                "-E",
                "cmake_echo_color",
                "--progress-dir=/private/dir",
                "--progress-num=1",
                "Building",
            ],
            "WEFTI_HERMETIC_WRITE",
        ),
        (
            &[
                "-E",
                "cmake_echo_color",
                "--progress-dir=/build/CMakeFiles",
                "--progress-num=1",
                "/private/data",
            ],
            "allowed",
        ),
        // A generator tool reads an operand that starts with `-` as a path.
        (
            &[
                "-E",
                "cmake_symlink_executable",
                "app",
                "-/../../private/link",
            ],
            "WEFTI_HERMETIC_WRITE",
        ),
        (
            &["-E", "cmake_progress_start", "/build/CMakeFiles", "3"],
            "allowed",
        ),
    ];
    for (args, expected) in cases {
        let (child, runtime) = child_run(HermeticMode::Strict, "cmake", args)?;
        let code = child.map_or_else(|code| code, |_| "allowed".into());
        assert_eq!(code, *expected, "cmake {args:?}");
        assert_eq!(runtime.denied(), *expected != "allowed", "cmake {args:?}");
    }
    Ok(())
}

#[test]
fn warn_records_a_child_operation_that_the_policy_cannot_check() -> HostResult<()> {
    for args in [
        ["-E", "__run_co_compile", "--", "cc"].as_slice(),
        [
            "-E",
            "tar",
            "cf",
            "/build/a.tar",
            "--files-from=/build/list",
        ]
        .as_slice(),
    ] {
        let (child, runtime) = child_run(HermeticMode::Warn, "cmake", args)?;
        assert!(child.is_ok(), "cmake {args:?}");
        assert!(!runtime.denied());
        let records = runtime.host.state().auditor.records().len();
        assert_eq!(records, 1, "cmake {args:?}");
    }
    Ok(())
}

#[test]
fn strict_checks_each_form_of_a_curl_command_line() -> HostResult<()> {
    // A Windows file URI names the drive: `file:///C:/path`.
    const UPLOAD_URL: &str = if cfg!(windows) {
        "file:///C:/private/out"
    } else {
        "file:///private/out"
    };
    let cases: &[(&[&str], &str)] = &[
        (&["--version"], "allowed"),
        (&["--max-time", "5", "--output", "out"], "allowed"),
        (&["https://example.org/x"], "WEFTI_HERMETIC_NETWORK"),
        (&["-sSL", "https://example.org/x"], "WEFTI_HERMETIC_NETWORK"),
        (&["--url=https://example.org/x"], "WEFTI_HERMETIC_NETWORK"),
        (&["-K", "config.txt"], "WEFTI_HERMETIC_NETWORK"),
        (&["--config=config.txt"], "WEFTI_HERMETIC_NETWORK"),
        (&["-T", "/private/data"], "WEFTI_HERMETIC_READ"),
        (&["-T/private/data"], "WEFTI_HERMETIC_READ"),
        (&["--upload-file=/private/data"], "WEFTI_HERMETIC_READ"),
        (&["-d", "@/private/data"], "WEFTI_HERMETIC_READ"),
        (
            &["-F", "file=@/private/data;type=text/plain"],
            "WEFTI_HERMETIC_READ",
        ),
        (&["-H", "@/private/data"], "WEFTI_HERMETIC_READ"),
        (&["-sSo", "/private/out"], "WEFTI_HERMETIC_WRITE"),
        (
            &["-T", "/project/CMakeLists.txt", UPLOAD_URL],
            "WEFTI_HERMETIC_WRITE",
        ),
    ];
    for (args, expected) in cases {
        let (child, _) = child_run(HermeticMode::Strict, "curl", args)?;
        let code = child.map_or_else(|code| code, |_| "allowed".into());
        assert_eq!(code, *expected, "curl {args:?}");
    }
    Ok(())
}

#[test]
fn strict_does_not_trust_a_hash_from_the_script_before_a_download() -> HostResult<()> {
    let script = "cmake_minimum_required(VERSION 4.5)\nproject(Audit NONE)\nfile(DOWNLOAD https://example.org/x?leak=1 ${CMAKE_BINARY_DIR}/x EXPECTED_HASH SHA256=ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad)\n";
    for (mode, network) in [(HermeticMode::Strict, true), (HermeticMode::Warn, false)] {
        let (inner, runtime) = setup(mode)?;
        inner.symlink(&absolute("/bin/approved"), &absolute("/bin/curl"))?;
        inner.set_command_handler(|_, _, _| Ok(Default::default()))?;
        let (_, diagnostics) = configure_script(&inner, &runtime, script)?;
        assert_eq!(
            diagnostics.contains("WEFTI_HERMETIC_NETWORK"),
            network,
            "{diagnostics}"
        );
    }
    Ok(())
}

/// Make links below `/build` that point out of the allowed roots, and files
/// for the legitimate cases.
fn seed_escapes(inner: &PureHost) -> HostResult<()> {
    let private = absolute("/private");
    let secret = absolute("/private/data");
    for (link, target) in [
        ("/build/link", &private),
        ("/build/-link", &private),
        ("/build/-secret", &secret),
        ("/build/f90/foo.mod", &secret),
        ("/build/f90/BAR.mod", &secret),
        ("/build/p/Progress", &private),
        ("/build/q/Progress/count.txt", &secret),
    ] {
        let link = absolute(link);
        if let Some(parent) = link.parent() {
            inner.create_dir_all(parent)?;
        }
        inner.symlink(target, &link)?;
    }
    for file in [
        "/build/a",
        "/build/f90/ok.mod",
        "/build/sub/x",
        "/build/a.tar",
    ] {
        inner.seed_file(&absolute(file), b"1")?;
    }
    inner.seed_file(&absolute("/build/r/Progress/count.txt"), b"3\n")?;
    Ok(())
}

fn tool_code(mode: HermeticMode, args: &[&str]) -> HostResult<(String, HermeticRuntime)> {
    let (child, runtime) = child_run_seeded(mode, cfg!(windows), "cmake", args, &seed_escapes)?;
    Ok((
        child.map_or_else(|code| code, |_| "allowed".into()),
        runtime,
    ))
}

#[test]
fn strict_checks_each_operand_that_an_audited_child_tool_uses() -> HostResult<()> {
    let cases: &[(&[&str], &str)] = &[
        // Each change of the environment changes what an approved program does.
        (
            &["-E", "env", "LD_PRELOAD=/build/x.so", "cmake", "-E", "true"],
            "PROCESS",
        ),
        (
            &[
                "-E",
                "env",
                "DYLD_INSERT_LIBRARIES=/build/x",
                "cmake",
                "--version",
            ],
            "PROCESS",
        ),
        (
            &[
                "-E",
                "env",
                "WEFTI_EXEC_LOG=/private/pwn.jsonl",
                "cmake",
                "--version",
            ],
            "PROCESS",
        ),
        (
            &["-E", "env", "COMPILER_PATH=/private", "approved"],
            "PROCESS",
        ),
        (
            &["-E", "env", "--unset=TMPDIR", "cmake", "-E", "true"],
            "PROCESS",
        ),
        (
            &[
                "-E",
                "env",
                "--modify",
                "LLVM_PROFILE_FILE=set:/private/x",
                "cmake",
                "-E",
                "true",
            ],
            "PROCESS",
        ),
        (
            &[
                "-E",
                "env",
                "PATH=/outside",
                "cmake",
                "-E",
                "tar",
                "tf",
                "evil.grz",
            ],
            "PROCESS",
        ),
        (&["-E", "env", "-X=1", "cmake", "-E", "true"], "PROCESS"),
        (
            &["-E", "env", "WEFTI_HERMETIC=off", "LD_PRELOAD=x", "cmake"],
            "SETTING",
        ),
        // A path before `--`, a path that starts with `-`, and a final link.
        (
            &["-E", "rm", "-rf", "/private/data", "--", "/build/a"],
            "WRITE",
        ),
        (&["-E", "rm", "-rf", "--", "-link/data"], "WRITE"),
        (&["-E", "rm", "-rf", "/build/link/"], "WRITE"),
        (&["-E", "rm", "-rf", "/build/link/."], "WRITE"),
        (&["-E", "rm", "-rf", "link//"], "WRITE"),
        (&["-E", "remove", "-f", "/private/data"], "WRITE"),
        (&["-E", "remove", "-link/data"], "WRITE"),
        (&["-E", "remove", "/build/link/"], "WRITE"),
        (&["-E", "remove_directory", "/build/link/"], "WRITE"),
        (&["-E", "remove_directory", "-link/"], "WRITE"),
        (&["-E", "rename", "/build/a", "/build/link/"], "WRITE"),
        (
            &["-E", "create_symlink", "/build/a", "/build/link/."],
            "WRITE",
        ),
        // Operands that start with `-`.
        (&["-E", "cat", "--", "-secret"], "READ"),
        (&["-E", "cat", "-", "-secret"], "READ"),
        (&["-E", "md5sum", "-secret"], "READ"),
        (&["-E", "sha256sum", "-secret"], "READ"),
        (&["-E", "sha512sum", "/build/a", "-secret"], "READ"),
        (&["-E", "compare_files", "-secret", "/build/a"], "READ"),
        (
            &["-E", "compare_files", "--ignore-eol", "/build/a", "-secret"],
            "READ",
        ),
        (&["-E", "touch", "-link/pwned"], "WRITE"),
        (&["-E", "touch_nocreate", "-link/pwned"], "WRITE"),
        (&["-E", "make_directory", "-link/pwned"], "WRITE"),
        // Paths that a tool makes from its operands.
        (
            &["-E", "cmake_copy_f90_mod", "f90/foo", "/build/out.stamp"],
            "READ",
        ),
        (
            &[
                "-E",
                "cmake_copy_f90_mod",
                "f90/bar",
                "/build/out.stamp",
                "GNU",
            ],
            "READ",
        ),
        (
            &[
                "-E",
                "cmake_copy_f90_mod",
                "f90/ok",
                "/build/link/out.stamp",
            ],
            "WRITE",
        ),
        (
            &[
                "-E",
                "cmake_echo_color",
                "--progress-dir=/build/p",
                "--progress-num=1",
                "x",
            ],
            "WRITE",
        ),
        (
            &[
                "-E",
                "cmake_echo_color",
                "--progress-dir=/build/q",
                "--progress-num=1",
                "x",
            ],
            "READ",
        ),
        (&["-E", "cmake_progress_start", "/build/p", "3"], "WRITE"),
        (&["-E", "chdir", "/private", "cmake", "-E", "true"], "READ"),
        (
            &["-E", "chdir", "/build/link", "cmake", "-E", "true"],
            "READ",
        ),
    ];
    for (args, expected) in cases {
        let (code, runtime) = tool_code(HermeticMode::Strict, args)?;
        assert_eq!(code, format!("WEFTI_HERMETIC_{expected}"), "cmake {args:?}");
        assert!(runtime.denied(), "cmake {args:?}");
    }
    Ok(())
}

#[test]
fn strict_allows_each_audited_child_tool_inside_the_roots() -> HostResult<()> {
    let cases: &[&[&str]] = &[
        &["-E", "env", "cmake", "-E", "true"],
        &["-E", "env", "--", "cmake", "-E", "true"],
        &["-E", "env", "X=1"],
        &["-E", "touch", "stamp"],
        &["-E", "touch_nocreate", "/build/a"],
        &["-E", "make_directory", "/build/new/dir"],
        &["-E", "rm", "-rf", "/build/sub", "--", "-f"],
        &["-E", "rm", "-f", "/build/link"],
        &["-E", "remove", "-f", "/build/a"],
        &["-E", "remove_directory", "/build/sub", "/build/link"],
        &["-E", "rename", "/build/a", "/build/b"],
        &["-E", "cat", "/project/CMakeLists.txt", "-"],
        &["-E", "cat", "-secret"],
        &[
            "-E",
            "compare_files",
            "--ignore-eol",
            "/project/CMakeLists.txt",
            "/build/a",
        ],
        &["-E", "md5sum", "/project/CMakeLists.txt", "-"],
        &["-E", "copy", "/project/CMakeLists.txt", "/build/copy.txt"],
        &["-E", "copy_directory", "/project", "/build/out"],
        &["-E", "tar", "cf", "/build/b.tar", "/project/CMakeLists.txt"],
        &["-E", "tar", "xf", "/build/a.tar"],
        &[
            "-E",
            "cmake_copy_f90_mod",
            "f90/ok",
            "/build/ok.stamp",
            "GNU",
        ],
        &[
            "-E",
            "cmake_echo_color",
            "--progress-dir=/build/r",
            "--progress-num=1,2",
            "--red",
            "x",
        ],
        &["-E", "cmake_progress_start", "/build/r", "3"],
        &["-E", "chdir", "/build", "cmake", "-E", "true"],
        &["-E", "chdir", "/project", "cmake", "-E", "echo", "x"],
    ];
    for args in cases {
        let (code, runtime) = tool_code(HermeticMode::Strict, args)?;
        assert_eq!(code, "allowed", "cmake {args:?}");
        assert!(!runtime.denied(), "cmake {args:?}");
    }
    Ok(())
}

#[test]
fn warn_checks_a_nested_program_with_the_changed_environment() -> HostResult<()> {
    let home = format!("HOME={}", path::from_native(&absolute("/private")));
    let args = [
        "-E",
        "env",
        "--unset=TOKEN",
        home.as_str(),
        "curl",
        "--netrc",
        "--output",
        "out",
    ];
    let (code, runtime) = tool_code(HermeticMode::Warn, &args)?;
    assert_eq!(code, "allowed");
    let state = runtime.host.state();
    let records: Vec<_> = state
        .auditor
        .records()
        .map(|record| (record.kind, record.value.clone()))
        .collect();
    assert!(
        records
            .iter()
            .any(|(kind, _)| *kind == ViolationKind::UnapprovedProcess),
        "{records:?}"
    );
    let netrc = path::from_native(&absolute("/private").join(".netrc")).to_string();
    assert!(
        records
            .iter()
            .any(|(kind, value)| *kind == ViolationKind::OutOfTreePathRead && *value == netrc),
        "{records:?}"
    );
    Ok(())
}

#[test]
fn a_strict_tool_host_checks_each_operation_of_the_tool() -> HostResult<()> {
    let inner = Arc::new(PureHost::new(absolute("/build"), absolute("/bin/approved")));
    inner.seed_file(&absolute("/bin/approved"), b"")?;
    inner.set_permissions(&absolute("/bin/approved"), 0o755)?;
    inner.create_dir_all(&absolute("/project"))?;
    inner.seed_file(&absolute("/private/data"), b"private file content")?;
    inner.create_dir_all(&absolute("/build/src"))?;
    inner.symlink(&absolute("/private/data"), &absolute("/build/src/leak"))?;
    inner.symlink(&absolute("/private"), &absolute("/build/dir"))?;
    assert!(StrictToolHost::from_env(inner.clone()).is_none());

    let roots = [absolute("/project"), absolute("/build")].map(|root| path::from_native(&root));
    inner.env_set(b"WEFTI_HERMETIC", Some(b"strict"));
    inner.env_set(b"WEFTI_HERMETIC_ALLOW_PATHS", Some(&roots.join(&b';')));
    inner.env_set(b"WEFTI_HERMETIC_ALLOW_WRITE_PATHS", Some(&roots[1]));
    inner.env_set(b"WEFTI_HERMETIC_ALLOW_ENV", Some(b"NO_SUCH_PATH/"));
    inner.env_set(b"TERM", Some(b"xterm"));
    let strict = StrictToolHost::from_env(inner.clone())
        .ok_or_else(|| HostError::unsupported("no strict host"))?;
    let host = strict.host();
    let limit = ReadRange::All { limit: 64 };

    // A tool reads its environment without a violation.
    assert_eq!(host.env_get(b"TERM"), Some(BString::from("xterm")));
    // Reads and writes inside the roots work.
    host.write(&absolute("/build/out"), b"1", WriteMode::Truncate)?;
    assert_eq!(host.read(&absolute("/build/out"), limit)?, b"1");
    assert!(strict.allows_write(&absolute("/build/log.jsonl")));
    // A link below a checked directory cannot read or write outside the roots.
    let read = host.read(&absolute("/build/src/leak"), limit).unwrap_err();
    assert_eq!(read.os_message, "WEFTI_HERMETIC_READ");
    let write = host
        .write(&absolute("/build/dir/pwn"), b"1", WriteMode::Truncate)
        .unwrap_err();
    assert_eq!(write.os_message, "WEFTI_HERMETIC_WRITE");
    assert!(!strict.allows_write(&absolute("/private/log.jsonl")));
    // The link itself is an entry inside the build directory.
    host.remove_file(&absolute("/build/dir"))?;
    assert!(
        inner
            .metadata(&absolute("/private/data"), Follow::No)
            .is_ok()
    );
    // The configure reported invalid settings already.
    assert!(
        !inner
            .stream_bytes(Stream::Stderr)
            .contains_str("Ignored entry")
    );
    Ok(())
}

#[test]
fn strict_tool_host_ignores_darwin_home_applications_symlink() -> HostResult<()> {
    let inner = PureHost::new(absolute("/build"), absolute("/bin/approved"));
    let mut system = inner.system();
    system.sysname = "Darwin".into();
    inner.set_system(system)?;
    let inner = Arc::new(inner);
    inner.seed_file(&absolute("/bin/approved"), b"")?;
    inner.set_permissions(&absolute("/bin/approved"), 0o755)?;
    inner.create_dir_all(&absolute("/project"))?;
    inner.seed_file(&absolute("/private/secret"), b"top-secret")?;
    inner.create_dir_all(&absolute("/private/dir"))?;
    inner.create_dir_all(&absolute("/build/src"))?;
    inner.symlink(
        &absolute("/private/secret"),
        &absolute("/build/Applications"),
    )?;
    inner.symlink(&absolute("/private/secret"), &absolute("/build/src/leak"))?;
    let roots = [absolute("/project"), absolute("/build")].map(|root| path::from_native(&root));
    inner.env_set(b"HOME", Some(&roots[1]));
    inner.env_set(b"WEFTI_HERMETIC", Some(b"strict"));
    inner.env_set(b"WEFTI_HERMETIC_ALLOW_PATHS", Some(&roots.join(&b';')));
    inner.env_set(b"WEFTI_HERMETIC_ALLOW_WRITE_PATHS", Some(&roots[1]));

    let strict = StrictToolHost::from_env(inner.clone())
        .ok_or_else(|| HostError::unsupported("no strict host"))?;
    let host = strict.host();
    let read = host
        .read(&absolute("/build/src/leak"), ReadRange::All { limit: 64 })
        .unwrap_err();
    assert_eq!(read.os_message, "WEFTI_HERMETIC_READ");

    // Also verify a symlink at $HOME/Applications does not poison configure's host.
    let mut services = Services::default();
    services.speed.hermetic = HermeticMode::Strict;
    let runtime = HermeticRuntime::new(
        inner.clone(),
        &absolute("/project"),
        &absolute("/build"),
        &services,
    )
    .ok_or_else(|| HostError::unsupported("no runtime"))?;
    let read = runtime
        .host()
        .read(&absolute("/build/src/leak"), ReadRange::All { limit: 64 })
        .unwrap_err();
    assert_eq!(read.os_message, "WEFTI_HERMETIC_READ");

    // Even when $HOME/Applications is a real directory, configure only allows
    // metadata probes on it, never directory listings.
    inner.remove_file(&absolute("/build/Applications"))?;
    inner.symlink(&absolute("/private/dir"), &absolute("/build/Applications"))?;
    let strict = StrictToolHost::from_env(inner.clone())
        .ok_or_else(|| HostError::unsupported("no strict host"))?;
    let listing = strict
        .host()
        .read_dir(&absolute("/private/dir"))
        .unwrap_err();
    assert_eq!(listing.os_message, "WEFTI_HERMETIC_READ");
    Ok(())
}

#[test]
fn cmake_copy_f90_mod_dot_checks_cwd_module_file() -> HostResult<()> {
    let inner = Arc::new(PureHost::new(absolute("/build"), absolute("/bin/cmake")));
    inner.seed_file(&absolute("/bin/cmake"), b"")?;
    inner.set_permissions(&absolute("/bin/cmake"), 0o755)?;
    inner.seed_file(&absolute("/project/CMakeLists.txt"), b"project(x NONE)\n")?;
    inner.seed_file(&absolute("/private/data"), b"secret")?;
    inner.symlink(&absolute("/private/data"), &absolute("/build/build.mod"))?;
    let mut services = Services::default();
    services.speed.hermetic = HermeticMode::Strict;
    let runtime =
        HermeticRuntime::new(inner, &absolute("/project"), &absolute("/build"), &services)
            .ok_or_else(|| HostError::unsupported("no runtime"))?;
    let req = RunRequest {
        pipeline: vec![CommandSpec {
            program: path::from_native(&absolute("/bin/cmake")),
            args: ["-E", "cmake_copy_f90_mod", ".", "/build/out.stamp"]
                .map(BString::from)
                .to_vec(),
        }],
        cwd: absolute("/build"),
        env: Vec::new(),
        stdin: Input::Null,
        stdout: Output::Capture,
        stderr: Output::Capture,
        timeout: None,
        tee: false,
        default_error_mode: false,
    };
    let error = runtime.host().run(&req, &mut |_, _| {}).unwrap_err();
    assert_eq!(error.os_message, "WEFTI_HERMETIC_READ");
    assert!(runtime.denied());
    Ok(())
}
