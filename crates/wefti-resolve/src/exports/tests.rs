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
