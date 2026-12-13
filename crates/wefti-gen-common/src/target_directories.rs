//! `CMakeFiles/TargetDirectories.txt` for the Ninja and Makefile generators.
//!
//! The file lists one absolute `<dir>/CMakeFiles/<target>.dir` path for each
//! target of each directory. `ctest_coverage_collect_gcov()` reads it to find
//! the coverage data of each target.

use std::path::Path;

use wefti_base::{BString, truth};
use wefti_host::{FileKind, Follow, Host};
use wefti_model::{DirId, ProjectModel};
use wefti_resolve::GenerationResult;

use crate::GenError;

/// The utility targets that CMake 4.5.1 adds to each directory.
///
/// The conditions are global: each directory gets the same utility targets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GlobalTargets {
    /// `package`: the build tree has `CPackConfig.cmake`.
    pub package: bool,
    /// `package_source`: the build tree has `CPackSourceConfig.cmake`.
    pub package_source: bool,
    /// `test`: the top directory calls `enable_testing()`.
    pub test: bool,
    /// `list_install_components`: the project has install rules and the
    /// generator has one configuration.
    pub list_install_components: bool,
    /// `install` and `install/local`: the project has install rules.
    pub install: bool,
    /// `install/strip`: the project has install rules and `CMAKE_STRIP`.
    pub install_strip: bool,
}

impl GlobalTargets {
    /// Find the utility targets of a configured project.
    ///
    /// `multi_config` is `true` for a generator with more than one
    /// configuration, such as `Ninja Multi-Config`.
    pub fn new(
        result: &GenerationResult,
        model: &ProjectModel,
        build_dir: &Path,
        host: &dyn Host,
        multi_config: bool,
    ) -> Self {
        let definition = |name: &[u8]| model.definition(DirId::ROOT, name);
        let file_exists = |name: &str| {
            host.metadata(&build_dir.join(name), Follow::Yes)
                .is_ok_and(|metadata| metadata.kind == FileKind::File)
        };
        let install = !result.install.actions.is_empty()
            && !definition(b"CMAKE_SKIP_INSTALL_RULES").is_some_and(|value| truth::is_on(value));
        let strip = definition(b"CMAKE_STRIP")
            .is_some_and(|value| !value.is_empty() && !value.ends_with(b"-NOTFOUND"));
        Self {
            package: file_exists("CPackConfig.cmake"),
            package_source: file_exists("CPackSourceConfig.cmake"),
            test: definition(b"CMAKE_TESTING_ENABLED").is_some_and(|value| truth::is_on(value)),
            list_install_components: install && !multi_config,
            install,
            install_strip: install && strip,
        }
    }

    /// Return the utility target names in the order that CMake 4.5.1 creates them.
    fn names(self) -> impl Iterator<Item = &'static str> {
        [
            ("package", self.package),
            ("package_source", self.package_source),
            ("test", self.test),
            ("edit_cache", true),
            ("rebuild_cache", true),
            ("list_install_components", self.list_install_components),
            ("install", self.install),
            ("install/local", self.install),
            ("install/strip", self.install_strip),
        ]
        .into_iter()
        .filter_map(|(name, enabled)| enabled.then_some(name))
    }
}

/// Render `TargetDirectories.txt`.
///
/// For each directory, in the order that the project adds them, the file
/// lists the targets that the directory builds, in the order that the
/// project adds them, and then the utility targets in `global`.
#[must_use]
pub fn render(model: &ProjectModel, global: GlobalTargets) -> BString {
    let mut out = BString::default();
    for (dir, directory) in model.dirs() {
        let mut line = |name: &[u8]| {
            out.extend_from_slice(&directory.binary_dir);
            out.extend_from_slice(b"/CMakeFiles/");
            out.extend_from_slice(name);
            out.extend_from_slice(b".dir\n");
        };
        for (_, target) in model.targets() {
            if target.dir == dir && model.is_in_build_system(target) {
                line(&target.name);
            }
        }
        for name in global.names() {
            line(name.as_bytes());
        }
    }
    out
}

/// Write `CMakeFiles/TargetDirectories.txt` below `build_dir`.
///
/// # Errors
///
/// Return the path and host error if the write fails.
pub fn write(
    model: &ProjectModel,
    global: GlobalTargets,
    build_dir: &Path,
    host: &dyn Host,
) -> Result<(), GenError> {
    crate::write_output(
        host,
        &build_dir.join("CMakeFiles/TargetDirectories.txt"),
        &render(model, global),
    )
}

#[cfg(test)]
mod tests;
