//! `TargetDirectories.txt` contents, as CMake 4.5.1 writes them.

use std::path::Path;

use wefti_host::{Host, PureHost, ReadRange, WriteMode};
use wefti_model::{BT, ImportedVisibility, Target, TargetKind, TargetOrigin};
use wefti_resolve::{InstallAction, InstallActionKind};

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn add(model: &mut ProjectModel, name: &str, kind: TargetKind, origin: TargetOrigin, dir: DirId) {
    let mut target = Target::new(
        name.into(),
        kind,
        origin,
        dir,
        Default::default(),
        Default::default(),
    );
    if name == "iface" {
        target
            .sources
            .push(BT::new("/src/foo.c".into(), Default::default()));
    }
    model.add_target(target).unwrap();
}

/// The project of the oracle probe: a top directory, `sub`, and `sub/deep`.
fn project() -> Result<ProjectModel, Box<dyn std::error::Error>> {
    let mut model = ProjectModel::default();
    model.set_root_dirs("/src".into(), "/b".into());
    let sub = model.add_directory(
        DirId::ROOT,
        "/src/sub".into(),
        "/b/sub".into(),
        Default::default(),
    )?;
    let deep = model.add_directory(
        sub,
        "/src/sub/deep".into(),
        "/b/sub/deep".into(),
        Default::default(),
    )?;
    let normal = TargetOrigin::Normal;
    add(
        &mut model,
        "foo",
        TargetKind::StaticLibrary,
        normal,
        DirId::ROOT,
    );
    add(&mut model, "bar", TargetKind::SharedLibrary, normal, sub);
    add(
        &mut model,
        "zap",
        TargetKind::Executable,
        normal,
        DirId::ROOT,
    );
    // An interface library with sources builds. One without sources and an
    // imported target do not.
    add(
        &mut model,
        "iface",
        TargetKind::InterfaceLibrary,
        normal,
        DirId::ROOT,
    );
    add(
        &mut model,
        "iface2",
        TargetKind::InterfaceLibrary,
        normal,
        DirId::ROOT,
    );
    let imported = TargetOrigin::Imported(ImportedVisibility::Local);
    add(
        &mut model,
        "imp",
        TargetKind::StaticLibrary,
        imported,
        DirId::ROOT,
    );
    add(&mut model, "cust", TargetKind::Utility, normal, DirId::ROOT);
    add(&mut model, "deepc", TargetKind::Utility, normal, deep);
    Ok(model)
}

fn lines(text: &[u8]) -> Vec<&str> {
    std::str::from_utf8(text).unwrap().lines().collect()
}

#[test]
fn lists_built_targets_then_utilities_for_each_directory() -> TestResult {
    let model = project()?;
    let global = GlobalTargets {
        test: true,
        list_install_components: true,
        install: true,
        install_strip: true,
        ..GlobalTargets::default()
    };
    let mut expected = Vec::new();
    for (dir, targets) in [
        ("/b", &["foo", "zap", "iface", "cust"][..]),
        ("/b/sub", &["bar"][..]),
        ("/b/sub/deep", &["deepc"][..]),
    ] {
        for name in targets.iter().chain(&[
            "test",
            "edit_cache",
            "rebuild_cache",
            "list_install_components",
            "install",
            "install/local",
            "install/strip",
        ]) {
            expected.push(format!("{dir}/CMakeFiles/{name}.dir"));
        }
    }
    let text = render(&model, global);
    assert_eq!(lines(&text), expected);
    assert!(text.ends_with(b".dir\n"));
    Ok(())
}

#[test]
fn package_targets_come_first_and_multi_config_has_no_component_list() -> TestResult {
    let mut model = ProjectModel::default();
    model.set_root_dirs("/src".into(), "/b".into());
    add(
        &mut model,
        "zap",
        TargetKind::Executable,
        TargetOrigin::Normal,
        DirId::ROOT,
    );
    let global = GlobalTargets {
        package: true,
        package_source: true,
        install: true,
        ..GlobalTargets::default()
    };
    assert_eq!(
        lines(&render(&model, global)),
        [
            "/b/CMakeFiles/zap.dir",
            "/b/CMakeFiles/package.dir",
            "/b/CMakeFiles/package_source.dir",
            "/b/CMakeFiles/edit_cache.dir",
            "/b/CMakeFiles/rebuild_cache.dir",
            "/b/CMakeFiles/install.dir",
            "/b/CMakeFiles/install/local.dir",
        ]
    );
    Ok(())
}

#[test]
fn global_targets_follow_the_project_settings() -> TestResult {
    let host = PureHost::default();
    let build = Path::new("/b");
    host.create_dir_all(build)?;
    let mut model = project()?;
    let mut result = GenerationResult::default();
    let single = GlobalTargets::new(&result, &model, build, &host, false);
    assert_eq!(single, GlobalTargets::default());

    host.write(&build.join("CPackConfig.cmake"), b"", WriteMode::Truncate)?;
    host.write(
        &build.join("CPackSourceConfig.cmake"),
        b"",
        WriteMode::Truncate,
    )?;
    let root = model.dir_mut(DirId::ROOT);
    root.vars.insert("CMAKE_TESTING_ENABLED".into(), "1".into());
    root.vars
        .insert("CMAKE_STRIP".into(), "/usr/bin/strip".into());
    result.install.actions.push(InstallAction {
        component: "Unspecified".into(),
        all_components: false,
        exclude_from_all: false,
        destination: "share".into(),
        configurations: Vec::new(),
        kind: InstallActionKind::Code("message(hi)".into()),
        optional: false,
        message: BString::default(),
    });
    let all = GlobalTargets {
        package: true,
        package_source: true,
        test: true,
        list_install_components: true,
        install: true,
        install_strip: true,
    };
    assert_eq!(
        GlobalTargets::new(&result, &model, build, &host, false),
        all
    );
    assert_eq!(
        GlobalTargets::new(&result, &model, build, &host, true),
        GlobalTargets {
            list_install_components: false,
            ..all
        }
    );

    // `CMAKE_SKIP_INSTALL_RULES` in the top directory removes all install targets.
    let root = model.dir_mut(DirId::ROOT);
    root.vars
        .insert("CMAKE_SKIP_INSTALL_RULES".into(), "ON".into());
    root.vars.insert("CMAKE_STRIP".into(), "".into());
    let skipped = GlobalTargets::new(&result, &model, build, &host, false);
    assert!(!skipped.install && !skipped.install_strip && !skipped.list_install_components);

    write(&model, skipped, build, &host)?;
    let written = host.read(
        &build.join("CMakeFiles/TargetDirectories.txt"),
        ReadRange::All { limit: 4096 },
    )?;
    assert_eq!(written, render(&model, skipped));
    Ok(())
}
