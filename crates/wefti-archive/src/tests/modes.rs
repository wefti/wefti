use super::*;

fn add_entry(
    builder: &mut Builder<Vec<u8>>,
    name: &str,
    kind: EntryType,
    mode: u32,
) -> std::io::Result<()> {
    let body: &[u8] = if kind == EntryType::Regular {
        b"x"
    } else {
        b""
    };
    let mut header = Header::new_gnu();
    header.set_entry_type(kind);
    header.set_size(body.len() as u64);
    header.set_mode(mode);
    header.set_mtime(0);
    builder.append_data(&mut header, name, body)
}

fn entry_names(host: &dyn Host, directory: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let mut entries: Vec<String> = host
        .read_dir(directory)?
        .into_iter()
        .map(|entry| String::from_utf8_lossy(&entry.name).into_owned())
        .collect();
    entries.sort();
    Ok(entries)
}

#[test]
fn restored_modes_apply_the_umask_and_keep_existing_directories() -> TestResult {
    let host = test_host();
    host.create_dir_all(Path::new("/extract/old"))?;
    host.set_permissions(Path::new("/extract/old"), 0o700)?;
    let archive = Path::new("/archive");
    let mut builder = Builder::new(Vec::new());
    add_entry(&mut builder, "old/", EntryType::Directory, 0o777)?;
    add_entry(&mut builder, "new/", EntryType::Directory, 0o1777)?;
    add_entry(&mut builder, "new/run", EntryType::Regular, 0o4777)?;
    add_entry(&mut builder, "new/private", EntryType::Regular, 0o600)?;
    add_entry(&mut builder, "implicit/data", EntryType::Regular, 0o666)?;
    add_entry(&mut builder, "implicit/", EntryType::Directory, 0o700)?;
    host.seed_file(archive, &builder.into_inner()?)?;
    extract_archive(&host, archive, &extract_options())?;
    // Extraction applies no umask on Windows. `PureHost` creates the implicit directory as 0o755.
    let umask = if cfg!(windows) { 0 } else { 0o022 };
    for (path, mode) in [
        ("/extract/old", 0o700),
        ("/extract/new", 0o777 & !umask),
        ("/extract/new/run", 0o777 & !umask),
        ("/extract/new/private", 0o600),
        ("/extract/implicit", 0o755),
        ("/extract/implicit/data", 0o666 & !umask),
    ] {
        assert_eq!(
            host.metadata(Path::new(path), Follow::No)?.mode,
            mode,
            "{path}"
        );
    }
    assert_eq!(
        entry_names(&host, Path::new("/extract"))?,
        ["implicit", "new", "old"]
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn native_extraction_applies_the_process_umask() -> TestResult {
    use wefti_host::{CommandSpec, Input, NativeHost, Output, ProcessResult, RunRequest};

    let host = NativeHost::new()?;
    let run = |program: &str, args: &[&str]| -> Result<Vec<u8>, Box<dyn Error>> {
        let output = host.run(
            &RunRequest {
                pipeline: vec![CommandSpec {
                    program: program.into(),
                    args: names(args),
                }],
                cwd: host.initial_cwd(),
                env: host.env_all(),
                stdin: Input::Null,
                stdout: Output::Capture,
                stderr: Output::Null,
                timeout: Some(std::time::Duration::from_secs(15)),
                tee: false,
                default_error_mode: false,
            },
            &mut |_, _| {},
        )?;
        assert_eq!(output.results, [ProcessResult::Exited(0)]);
        Ok(output.stdout)
    };
    let umask = u32::from_str_radix(String::from_utf8(run("sh", &["-c", "umask"])?)?.trim(), 8)?;
    let temporary = run("mktemp", &["-d"])?;
    let root = to_native(temporary.trim_ascii_end());
    let archive = root.join("modes.tar");
    let destination = root.join("extract");
    let mut builder = Builder::new(Vec::new());
    let entries = [
        ("open/", EntryType::Directory, 0o777),
        ("open/run", EntryType::Regular, 0o4777),
        ("open/data", EntryType::Regular, 0o666),
        ("private", EntryType::Regular, 0o600),
    ];
    for (name, kind, mode) in entries {
        add_entry(&mut builder, name, kind, mode)?;
    }
    host.write(&archive, &builder.into_inner()?, WriteMode::CreateNew)?;
    let extracted = extract_archive(
        &host,
        &archive,
        &ExtractOptions {
            destination: destination.clone(),
            ..Default::default()
        },
    );
    let modes = entries.map(|(name, _, _)| {
        host.metadata(&destination.join(name.trim_end_matches('/')), Follow::No)
            .map(|metadata| metadata.mode)
    });
    let listed = entry_names(&host, &destination);
    host.remove_dir_all(&root)?;
    extracted?;
    for ((name, _, mode), actual) in entries.into_iter().zip(modes) {
        assert_eq!(
            actual?,
            mode & 0o777 & !umask,
            "{name} with umask {umask:o}"
        );
    }
    assert_eq!(listed?, ["open", "private"]);
    Ok(())
}
