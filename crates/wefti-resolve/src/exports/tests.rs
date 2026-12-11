use wefti_genex::PreprocessMode;
use wefti_model::{DirId, ProjectModel};

use super::export_property_items;

#[test]
fn export_items_preserve_selected_interface_content() -> Result<(), Box<dyn std::error::Error>> {
    let value = b"$<BUILD_LOCAL_INTERFACE:LOCAL>;$<BUILD_INTERFACE:$<BUILD_LOCAL_INTERFACE:NESTED>;BUILD>;$<INSTALL_INTERFACE:INSTALL>;$<$<CONFIG:Debug>:$<BUILD_LOCAL_INTERFACE:LOCAL>D>";
    let build = export_property_items(value, PreprocessMode::Build)?;
    assert_eq!(
        build,
        [
            "$<BUILD_LOCAL_INTERFACE:NESTED>",
            "BUILD",
            "$<$<CONFIG:Debug>:D>"
        ]
    );
    let install = export_property_items(value, PreprocessMode::Install)?;
    assert_eq!(install, ["INSTALL", "$<$<CONFIG:Debug>:D>"]);
    Ok(())
}

#[test]
fn export_paths_use_the_model_dialect() {
    let mut model = ProjectModel::default();
    assert_eq!(super::export_windows_paths(&model, DirId::ROOT), None);
    for (system, windows) in [
        ("Linux", false),
        ("WindowsStore", true),
        ("Darwin", false),
        ("CYGWIN", false),
    ] {
        model
            .global
            .props
            .set("CMAKE_SYSTEM_NAME".into(), system.into());
        assert_eq!(
            super::export_windows_paths(&model, DirId::ROOT),
            Some(windows)
        );
    }
    model.generator = Some(wefti_model::GeneratorKind::VisualStudio(
        wefti_model::VsVersion::Vs18,
    ));
    assert_eq!(
        super::export_windows_paths(&model, DirId::ROOT),
        Some(false)
    );
    model.global.props.unset(b"CMAKE_SYSTEM_NAME");
    assert_eq!(super::export_windows_paths(&model, DirId::ROOT), Some(true));
}

#[test]
fn windows_host_paths_stay_absolute_when_targeting_linux() {
    use crate::{sources::SourcePaths, usage::paths::usage_path_is_full};
    use wefti_host::PureHost;

    let host = PureHost::new("C:/src".into(), "C:/bin/cmake".into());
    let paths = SourcePaths::new(&host);
    let mut model = ProjectModel::default();
    model.set_root_dirs("C:/src".into(), "C:/build".into());
    model
        .dir_mut(DirId::ROOT)
        .vars
        .insert("CMAKE_SYSTEM_NAME".into(), "Linux".into());
    let check = |model: &ProjectModel| {
        assert!(usage_path_is_full(
            model,
            &paths,
            DirId::ROOT,
            b"C:/src/include"
        ));
        assert_eq!(super::export_windows_paths(model, DirId::ROOT), Some(true));
    };
    check(&model);

    model
        .dir_mut(DirId::ROOT)
        .vars
        .insert("CMAKE_HOST_SYSTEM_NAME".into(), "Windows".into());
    check(&model);
    model.set_root_dirs("/src".into(), "/build".into());
    check(&model);
}

fn add_target(
    model: &mut ProjectModel,
    name: &str,
    kind: wefti_model::TargetKind,
    props: &[(&str, &str)],
) -> Result<wefti_model::TargetId, Box<dyn std::error::Error>> {
    let mut target = wefti_model::Target::new(
        name.into(),
        kind,
        wefti_model::TargetOrigin::Normal,
        DirId::ROOT,
        Default::default(),
        Default::default(),
    );
    for (key, value) in props {
        target.props.set((*key).into(), (*value).into());
    }
    Ok(model.add_target(target)?)
}

fn exported_properties(
    model: &ProjectModel,
    id: wefti_model::TargetId,
) -> Result<Vec<(String, String)>, Box<dyn std::error::Error>> {
    let target = model.target(id).ok_or("missing test target")?;
    let mut exported = crate::ExportedTarget::default();
    super::export_properties(model, target, &mut exported)?;
    Ok(exported
        .properties
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect())
}

#[test]
fn exports_copy_compatible_interface_properties_verbatim() -> Result<(), Box<dyn std::error::Error>>
{
    let mut model = ProjectModel::default();
    let id = add_target(
        &mut model,
        "lib",
        wefti_model::TargetKind::InterfaceLibrary,
        &[
            ("COMPATIBLE_INTERFACE_BOOL", ""),
            ("COMPATIBLE_INTERFACE_STRING", "$<1:X>;Y"),
            ("COMPATIBLE_INTERFACE_NUMBER_MIN", "MINP"),
            ("COMPATIBLE_INTERFACE_NUMBER_MAX", "MAXP"),
        ],
    )?;
    let mut properties = exported_properties(&model, id)?;
    properties.sort();
    let expected = [
        ("COMPATIBLE_INTERFACE_BOOL", ""),
        ("COMPATIBLE_INTERFACE_NUMBER_MAX", "MAXP"),
        ("COMPATIBLE_INTERFACE_NUMBER_MIN", "MINP"),
        ("COMPATIBLE_INTERFACE_STRING", "$<1:X>;Y"),
    ]
    .map(|(key, value)| (key.to_owned(), value.to_owned()));
    assert_eq!(properties, expected);
    Ok(())
}

#[test]
fn exports_mark_apple_bundles_only_on_apple_platforms() -> Result<(), Box<dyn std::error::Error>> {
    use wefti_model::TargetKind;

    for (system, marked) in [("Darwin", true), ("Linux", false)] {
        let mut model = ProjectModel::default();
        model
            .global
            .props
            .set("CMAKE_SYSTEM_NAME".into(), system.into());
        let cases = [
            (
                "app",
                TargetKind::Executable,
                "MACOSX_BUNDLE",
                "MACOSX_BUNDLE",
            ),
            ("fw", TargetKind::SharedLibrary, "FRAMEWORK", "FRAMEWORK"),
            ("plugin", TargetKind::ModuleLibrary, "BUNDLE", "BUNDLE"),
        ];
        for (name, kind, property, marker) in cases {
            let id = add_target(&mut model, name, kind, &[(property, "yes")])?;
            let expected = if marked {
                vec![(marker.to_owned(), "1".to_owned())]
            } else {
                Vec::new()
            };
            assert_eq!(
                exported_properties(&model, id)?,
                expected,
                "{system} {name}"
            );
        }
        let plain = add_target(&mut model, "tool", TargetKind::Executable, &[])?;
        assert_eq!(exported_properties(&model, plain)?, []);
    }
    Ok(())
}

#[test]
fn legacy_link_interface_names_take_the_export_namespace() -> Result<(), Box<dyn std::error::Error>>
{
    use crate::export_links::{ExportCatalog, ExportScope, qualify};
    use wefti_model::TargetKind;

    let mut model = ProjectModel::default();
    let lib = add_target(&mut model, "lib", TargetKind::SharedLibrary, &[])?;
    let dep = add_target(&mut model, "dep", TargetKind::StaticLibrary, &[])?;
    let mut exported = crate::ExportedTarget::default();
    exported.config_properties.insert(
        "Debug".into(),
        [("IMPORTED_LINK_INTERFACE_LIBRARIES".into(), "dep;m".into())]
            .into_iter()
            .collect(),
    );
    for mode in [PreprocessMode::Build, PreprocessMode::Install] {
        let mut exported = exported.clone();
        qualify(
            &model,
            lib,
            &[lib, dep],
            ExportScope {
                set: b"ex",
                namespace: b"ns::",
                mode,
            },
            &ExportCatalog::new(),
            &mut exported,
        )?;
        let value = exported
            .config_properties
            .get(b"Debug".as_slice())
            .and_then(|properties| properties.get(b"IMPORTED_LINK_INTERFACE_LIBRARIES".as_slice()));
        assert_eq!(
            value.map(|value| value.as_slice()),
            Some(b"ns::dep;m".as_slice())
        );
    }
    Ok(())
}

#[test]
fn exports_record_enable_exports_and_deprecation_as_cmake_does()
-> Result<(), Box<dyn std::error::Error>> {
    use wefti_model::TargetKind;

    let mut model = ProjectModel::default();
    let cases = [
        ("exe", TargetKind::Executable, true),
        ("shared", TargetKind::SharedLibrary, true),
        ("static", TargetKind::StaticLibrary, false),
        ("module", TargetKind::ModuleLibrary, false),
        ("iface", TargetKind::InterfaceLibrary, false),
    ];
    for (name, kind, enable_exports) in cases {
        let id = add_target(
            &mut model,
            name,
            kind,
            &[("ENABLE_EXPORTS", "ON"), ("DEPRECATION", "use \"x\" $y")],
        )?;
        let mut expected = Vec::new();
        if enable_exports {
            expected.push(("ENABLE_EXPORTS".to_owned(), "1".to_owned()));
        }
        expected.push(("DEPRECATION".to_owned(), "use \"x\" $y".to_owned()));
        let mut properties = exported_properties(&model, id)?;
        properties.sort();
        expected.sort();
        assert_eq!(properties, expected, "{name}");
    }
    let empty = add_target(
        &mut model,
        "empty",
        TargetKind::StaticLibrary,
        &[("DEPRECATION", "")],
    )?;
    assert_eq!(exported_properties(&model, empty)?, []);
    Ok(())
}

/// Resolve a Darwin C project in which `Main` exports `lib`, `module`, and `archive`,
/// and `Other` exports `dep`, the private shared dependency of `lib`.
fn resolve_export_project() -> Result<crate::GenerationResult, Box<dyn std::error::Error>> {
    use wefti_base::BString;
    use wefti_model::{
        BT, ExportSet, ImportedVisibility, InstallKind, InstallOptions, InstallRule, LinkItem,
        Target, TargetKind, TargetOrigin, UsageField,
    };

    let mut model = ProjectModel::default();
    model.set_root_dirs("/src".into(), "/out".into());
    model.generator = Some(wefti_model::GeneratorKind::Ninja);
    for (name, value) in [
        ("CMAKE_SYSTEM_NAME", "Darwin"),
        ("CMAKE_C_COMPILER", "/toolchain/cc"),
        ("CMAKE_C_COMPILER_ID", "AppleClang"),
    ] {
        model.global.props.set(name.into(), value.into());
    }
    let item = |name: &str| LinkItem {
        opens_lookup_scope: false,
        closes_lookup_scope: false,
        scope: None,
        text: BT::new(name.into(), Default::default()),
        lookup_dir: DirId::ROOT,
    };
    let new = |name: &str, kind, origin| {
        let mut target = Target::new(
            name.into(),
            kind,
            origin,
            DirId::ROOT,
            Default::default(),
            Default::default(),
        );
        if origin == TargetOrigin::Normal && kind != TargetKind::InterfaceLibrary {
            target
                .sources
                .push(BT::new("/src/a.c".into(), Default::default()));
        }
        target
    };
    let dep = model.add_target(new("dep", TargetKind::SharedLibrary, TargetOrigin::Normal))?;
    let objects = model.add_target(new("objs", TargetKind::ObjectLibrary, TargetOrigin::Normal))?;
    let mut imported = new(
        "imp",
        TargetKind::SharedLibrary,
        TargetOrigin::Imported(ImportedVisibility::Local),
    );
    imported
        .props
        .set("IMPORTED_LOCATION".into(), "/usr/lib/libimp.dylib".into());
    model.add_target(imported)?;
    let mut lib = new("lib", TargetKind::SharedLibrary, TargetOrigin::Normal);
    lib.usage.link_libraries = Some(["dep", "imp", "m", "dep"].map(item).to_vec());
    lib.usage.interface_link_libraries = Some(Vec::new());
    lib.props.set(
        "INTERFACE_COMPILE_DEFINITIONS".into(),
        "$<TARGET_PROPERTY:dep,FOO>".into(),
    );
    let lib = model.add_target(lib)?;
    let module = model.add_target(new(
        "module",
        TargetKind::ModuleLibrary,
        TargetOrigin::Normal,
    ))?;
    let mut archive = new("archive", TargetKind::StaticLibrary, TargetOrigin::Normal);
    for (key, value) in [
        ("LINK_INTERFACE_MULTIPLICITY", "3"),
        ("COMPATIBLE_INTERFACE_STRING", "FOO"),
        ("INTERFACE_FOO", "foo"),
        ("INTERFACE_CUSTOM", "custom"),
        ("COMMON_LANGUAGE_RUNTIME", "pure"),
    ] {
        archive.props.set(key.into(), value.into());
    }
    archive.usage.push(
        UsageField::InterfaceSystemIncludeDirectories,
        BT::new("/usr/include/sys".into(), Default::default()),
    );
    archive.usage.push(
        UsageField::InterfaceSources,
        BT::new("$<BUILD_INTERFACE:/src/a.c>".into(), Default::default()),
    );
    let archive = model.add_target(archive)?;

    for (set, namespace, members) in [
        ("Other", "o::", vec![dep, objects]),
        ("Main", "m::", vec![lib, module, archive]),
    ] {
        let rule = model.add_install(InstallRule {
            dir: DirId::ROOT,
            backtrace: Default::default(),
            kind: InstallKind::Targets {
                targets: members.clone(),
                export: Some(set.into()),
            },
            options: InstallOptions {
                destination: Some("lib".into()),
                ..InstallOptions::default()
            },
        });
        model.exports.insert(
            set.into(),
            ExportSet {
                name: set.into(),
                targets: members,
                install_rules: vec![rule],
            },
        );
        model.add_install(InstallRule {
            dir: DirId::ROOT,
            backtrace: Default::default(),
            kind: InstallKind::Export {
                set: set.into(),
                namespace: namespace.into(),
                file: None,
                cxx_modules_directory: None,
            },
            options: InstallOptions {
                destination: Some("lib/cmake".into()),
                ..InstallOptions::default()
            },
        });
    }
    for (export, (set, namespace)) in [("Main", "m::"), ("Other", "o::")].into_iter().enumerate() {
        let file = format!("{set}.cmake");
        for (index, arg) in ["EXPORT", set, "NAMESPACE", namespace, "FILE", &file]
            .into_iter()
            .enumerate()
        {
            model.global.props.set(
                format!("_WEFTI_BUILD_EXPORT_{export}_ARG{index}").into(),
                BString::from(arg),
            );
        }
        model.global.props.set(
            format!("_WEFTI_BUILD_EXPORT_{export}_DIRECTORY").into(),
            "0".into(),
        );
    }
    model
        .global
        .props
        .set("_WEFTI_BUILD_EXPORT_COUNT".into(), "2".into());
    let host = wefti_host::PureHost::default();
    wefti_host::Host::create_dir_all(&host, std::path::Path::new("/src"))?;
    wefti_host::Host::write(
        &host,
        std::path::Path::new("/src/a.c"),
        b"",
        wefti_host::WriteMode::Truncate,
    )?;
    Ok(crate::resolve(&model, &host, &[])?)
}

fn plan_target<'a>(
    plan: &'a crate::ExportPlan,
    name: &str,
) -> Result<&'a crate::ExportedTarget, Box<dyn std::error::Error>> {
    plan.targets
        .iter()
        .find(|target| target.name == name)
        .ok_or_else(|| format!("missing exported target {name}").into())
}

fn config_property(target: &crate::ExportedTarget, key: &str) -> Option<String> {
    target
        .config_properties
        .get(b"".as_slice())
        .and_then(|properties| properties.get(key.as_bytes()))
        .map(ToString::to_string)
}

#[test]
fn exports_name_private_shared_dependencies_and_runtime_details_as_cmake_does()
-> Result<(), Box<dyn std::error::Error>> {
    let result = resolve_export_project()?;
    let plans: Vec<_> = result
        .exports
        .iter()
        .filter(|plan| plan.set == "Main")
        .collect();
    assert_eq!(plans.len(), 2);
    for plan in plans {
        let lib = plan_target(plan, "lib")?;
        assert_eq!(
            config_property(lib, "IMPORTED_LINK_DEPENDENT_LIBRARIES").as_deref(),
            Some("o::dep;imp")
        );
        assert_eq!(
            config_property(lib, "IMPORTED_COMMON_LANGUAGE_RUNTIME"),
            None
        );
        let module = plan_target(plan, "module")?;
        assert_eq!(
            config_property(module, "IMPORTED_COMMON_LANGUAGE_RUNTIME").as_deref(),
            Some("")
        );
        assert_eq!(
            config_property(module, "IMPORTED_NO_SONAME").as_deref(),
            Some("TRUE")
        );
        let archive = plan_target(plan, "archive")?;
        assert_eq!(
            config_property(archive, "IMPORTED_LINK_INTERFACE_MULTIPLICITY").as_deref(),
            Some("3")
        );
        assert_eq!(
            config_property(archive, "IMPORTED_COMMON_LANGUAGE_RUNTIME").as_deref(),
            Some("pure")
        );
        // The private dependency is not part of the interface, so the file does
        // not check for it. The compile definitions name it.
        assert_eq!(plan.external_targets, ["o::dep"]);
    }
    Ok(())
}

#[test]
fn exports_write_only_known_interface_properties() -> Result<(), Box<dyn std::error::Error>> {
    let result = resolve_export_project()?;
    for plan in result.exports.iter().filter(|plan| plan.set == "Main") {
        let archive = plan_target(plan, "archive")?;
        let mut keys: Vec<_> = archive
            .properties
            .keys()
            .map(ToString::to_string)
            .filter(|key| key.starts_with("INTERFACE_"))
            .collect();
        keys.sort();
        let mut expected = vec!["INTERFACE_FOO"];
        if plan.install {
            expected.push("INTERFACE_SYSTEM_INCLUDE_DIRECTORIES");
        } else {
            expected.push("INTERFACE_SOURCES");
        }
        expected.sort_unstable();
        assert_eq!(keys, expected, "install: {}", plan.install);
        // CMake needs 3.1 for an install export of `INTERFACE_SOURCES`, even when
        // the export removes every entry.
        assert!(archive.has_interface_sources);
    }
    Ok(())
}

#[test]
fn ninja_build_exports_name_objects_in_the_dot_configuration_directory()
-> Result<(), Box<dyn std::error::Error>> {
    let result = resolve_export_project()?;
    let plan = result
        .exports
        .iter()
        .find(|plan| plan.set == "Other" && !plan.install)
        .ok_or("missing build export")?;
    let objects = plan_target(plan, "objs")?;
    assert_eq!(
        config_property(objects, "IMPORTED_OBJECTS").as_deref(),
        Some("/out/CMakeFiles/objs.dir/./a.c.o")
    );
    assert_eq!(
        config_property(objects, "IMPORTED_COMMON_LANGUAGE_RUNTIME").as_deref(),
        Some("")
    );
    Ok(())
}
