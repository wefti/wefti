//! `CMakeFiles/TargetDirectories.txt` from the Ninja generators.

use std::path::Path;

use wefti_base::BString;
use wefti_genex::ConfigId;
use wefti_host::PureHost;
use wefti_model::{DirId, ProjectModel, Target, TargetKind, TargetOrigin};
use wefti_resolve::{BuildGraph, GenerationResult, InstallAction, InstallActionKind};

use crate::tests::read;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A top directory with the target `top`, and the subdirectory `sub` with
/// the target `inner`. The project has one install rule and enables testing.
fn project() -> Result<ProjectModel, Box<dyn std::error::Error>> {
    let mut model = ProjectModel::default();
    model.set_root_dirs("/work/src".into(), "/work/build".into());
    model
        .dir_mut(DirId::ROOT)
        .vars
        .insert("CMAKE_TESTING_ENABLED".into(), "1".into());
    let sub = model.add_directory(
        DirId::ROOT,
        "/work/src/sub".into(),
        "/work/build/sub".into(),
        Default::default(),
    )?;
    for (name, dir) in [("top", DirId::ROOT), ("inner", sub)] {
        model.add_target(Target::new(
            name.into(),
            TargetKind::Utility,
            TargetOrigin::Normal,
            dir,
            Default::default(),
            Default::default(),
        ))?;
    }
    Ok(model)
}

fn result(configs: &[&str]) -> GenerationResult {
    let configs: Vec<_> = configs.iter().map(|&name| ConfigId(name.into())).collect();
    let mut result = GenerationResult {
        graphs: configs
            .iter()
            .map(|config| BuildGraph {
                config: config.clone(),
                ..BuildGraph::default()
            })
            .collect(),
        configs,
        ..GenerationResult::default()
    };
    result.install.actions.push(InstallAction {
        all_components: false,
        exclude_from_all: false,
        component: "Unspecified".into(),
        destination: "share".into(),
        configurations: Vec::new(),
        kind: InstallActionKind::Code("message(STATUS installed)".into()),
        optional: false,
        message: BString::default(),
    });
    result
}

fn expected(utilities: &[&str]) -> String {
    let mut text = String::new();
    for (dir, target) in [("/work/build", "top"), ("/work/build/sub", "inner")] {
        for name in std::iter::once(&target).chain(utilities) {
            text.push_str(&format!("{dir}/CMakeFiles/{name}.dir\n"));
        }
    }
    text
}

#[test]
fn ninja_writes_target_directories() -> TestResult {
    let host = PureHost::default();
    let model = project()?;
    crate::generate_single_config_with_model(
        &result(&[""]),
        &host,
        Path::new("/work/build"),
        &model,
    )?;
    assert_eq!(
        read(&host, "CMakeFiles/TargetDirectories.txt"),
        expected(&[
            "test",
            "edit_cache",
            "rebuild_cache",
            "list_install_components",
            "install",
            "install/local",
        ])
    );
    Ok(())
}

#[test]
fn ninja_multi_config_writes_target_directories() -> TestResult {
    let host = PureHost::default();
    let model = project()?;
    crate::generate_multi_config_with_model(
        &result(&["Debug", "Release"]),
        &host,
        Path::new("/work/build"),
        &model,
    )?;
    // Ninja Multi-Config has no `list_install_components` target.
    assert_eq!(
        read(&host, "CMakeFiles/TargetDirectories.txt"),
        expected(&[
            "test",
            "edit_cache",
            "rebuild_cache",
            "install",
            "install/local",
        ])
    );
    Ok(())
}
