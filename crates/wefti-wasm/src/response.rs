use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use wefti_api::{
    ApiError, CompletionKind, ConfigureResult, ResolvedEntry, SourceLocation, file_generate,
};
use wefti_base::{list, truth};
use wefti_diag::{Diagnostic, Location, MessageKind, SourceMap};
use wefti_gen_common::{compile_commands, write_if_changed};
use wefti_host::{FileKind, Host, ReadRange, Stream, path, pure::IoEvent};
use wefti_json::{ToJson, Value};
use wefti_model::{DirId, GeneratorKind, Target, UsageField};
use wefti_resolve::ChainKind;

use crate::{display_source, project::Evaluated, text};

pub(super) fn failure(category: &str, message: &str) -> Value {
    let diagnostics = vec![Value::object_from([
        ("severity", Value::string("error")),
        ("category", Value::string(category)),
        ("file", Value::string("CMakeLists.txt")),
        ("line", Value::UInt(1)),
        ("column", Value::UInt(1)),
        ("message", Value::string(message)),
    ])];
    reply(
        false,
        diagnostics,
        Vec::new(),
        BTreeMap::new(),
        BTreeSet::new(),
    )
}

fn reply(
    ok: bool,
    diagnostics: Vec<Value>,
    targets: Vec<Value>,
    files: BTreeMap<String, String>,
    symbols: BTreeSet<String>,
) -> Value {
    Value::object_from([
        ("ok", Value::Bool(ok)),
        ("diagnostics", Value::Array(diagnostics)),
        ("targets", Value::Array(targets)),
        ("files", files.to_json()),
        ("explainSymbols", symbols.to_json()),
    ])
}

pub(super) fn api_error(error: &ApiError, events: &[IoEvent]) -> Value {
    let (reported, sources) = match error {
        ApiError::ConfigureFailed {
            diagnostics,
            sources,
            ..
        }
        | ApiError::GenerateFailed {
            diagnostics,
            sources,
            ..
        } => (diagnostics, sources),
        _ => return failure("CONFIGURE", &error.to_string()),
    };
    let mut diagnostics = Vec::new();
    for diag in reported {
        push_unique(&mut diagnostics, diagnostic(diag, sources.as_deref()));
    }
    if diagnostics.is_empty() || matches!(error, ApiError::GenerateFailed { .. }) {
        for event in events.iter().filter(|event| event.stream == Stream::Stderr) {
            let message = text(&event.bytes);
            if message.trim_start().starts_with("CMake Error") {
                push_unique(&mut diagnostics, message_diagnostic(&message));
            }
        }
    }
    if diagnostics.is_empty() {
        return failure("CONFIGURE", &error.to_string());
    }
    reply(
        false,
        diagnostics,
        Vec::new(),
        BTreeMap::new(),
        BTreeSet::new(),
    )
}

fn push_unique(diagnostics: &mut Vec<Value>, diagnostic: Value) {
    fn message(value: &Value) -> Option<&str> {
        value.get("message").and_then(Value::as_str).map(str::trim)
    }
    if let Some(existing) = diagnostics
        .iter_mut()
        .find(|existing| message(existing) == message(&diagnostic))
    {
        let located = |value: &Value| value.get("line").and_then(Value::as_u64).unwrap_or(0) > 0;
        if !located(existing) && located(&diagnostic) {
            *existing = diagnostic;
        }
        return;
    }
    diagnostics.push(diagnostic);
}

/// Convert one CMake error block to a generate diagnostic. The header gives the
/// location, for example `CMake Error at CMakeLists.txt:4 (file):` or
/// `CMake Error in CMakeLists.txt:`. The indented lines after it are the message.
fn message_diagnostic(block: &str) -> Value {
    let block = block.trim_matches('\n');
    let (header, body) = block.split_once('\n').unwrap_or((block, ""));
    let rest = header.strip_prefix("CMake Error").unwrap_or(header);
    let (file, line, inline) = if let Some(site) = rest.strip_prefix(" at ") {
        let site = site.strip_suffix(':').unwrap_or(site);
        let site = site.rsplit_once(" (").map_or(site, |(site, _)| site);
        match site.rsplit_once(':') {
            Some((file, line)) => (file, line.parse().unwrap_or(0), ""),
            None => (site, 0, ""),
        }
    } else if let Some(file) = rest.strip_prefix(" in ") {
        (file.strip_suffix(':').unwrap_or(file), 0, "")
    } else {
        ("", 0, rest.strip_prefix(':').unwrap_or(rest).trim())
    };
    let body = body
        .lines()
        .map(|line| line.strip_prefix("  ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    let message = format!("{inline}\n{body}");
    Value::object_from([
        ("severity", Value::string("error")),
        ("category", Value::string("GENERATE")),
        ("file", Value::string(display_source(file.as_bytes()))),
        ("line", Value::UInt(line)),
        ("column", Value::UInt(u64::from(line > 0))),
        ("message", Value::string(message.trim())),
    ])
}

fn diagnostic(diagnostic: &Diagnostic, sources: Option<&SourceMap>) -> Value {
    if matches!(diagnostic.location, Location::None) && diagnostic.annotations.is_none() {
        let body = text(&diagnostic.body);
        if body.trim_start().starts_with("CMake Error") {
            return message_diagnostic(&body);
        }
    }
    let severity = match diagnostic.kind {
        MessageKind::Error
        | MessageKind::InternalError
        | MessageKind::AuthorError
        | MessageKind::DeprecationError => "error",
        MessageKind::Warning | MessageKind::AuthorWarning | MessageKind::DeprecationWarning => {
            "warning"
        }
        MessageKind::Log => "info",
    };
    let (file, line, column) = diagnostic
        .annotations
        .as_ref()
        .and_then(|labels| labels.labels.iter().find(|label| label.primary))
        .and_then(|label| {
            let source = sources?.get(label.span.source)?;
            let (line, column) = source.line_col(label.span.start as usize);
            Some((display_source(&source.path), line, column))
        })
        .unwrap_or_else(|| match &diagnostic.location {
            Location::None => (String::new(), 0, 0),
            Location::FileLine { file, line } => (display_source(file), *line, 1),
            Location::Backtrace(trace) => SourceLocation::from_backtrace(trace).map_or_else(
                || (String::new(), 0, 0),
                |site| (display_source(&site.path), site.line, 1),
            ),
        });
    Value::object_from([
        ("severity", Value::string(severity)),
        (
            "category",
            diagnostic
                .category
                .map(|category| category.as_str())
                .to_json(),
        ),
        ("file", Value::string(file)),
        ("line", line.to_json()),
        ("column", column.to_json()),
        ("message", Value::string(text(&diagnostic.body))),
    ])
}

pub(super) fn configure(project: &mut Evaluated) -> Value {
    let mut diagnostics: Vec<_> = project
        .result
        .diagnostics
        .iter()
        .map(|diag| diagnostic(diag, project.result.facts.source_map.as_deref()))
        .collect();
    let files = match generate(project) {
        Ok(files) => files,
        Err(message) => {
            push_unique(&mut diagnostics, message_diagnostic(&message));
            BTreeMap::new()
        }
    };
    let result = &project.result;
    let ok = files.contains_key("build.ninja")
        && !diagnostics
            .iter()
            .any(|diag| diag.get("severity").and_then(Value::as_str) == Some("error"));
    let mut targets = Vec::new();
    let mut symbols = BTreeSet::new();
    let config = result.generation.as_ref().and_then(|generation| {
        generation
            .configs
            .iter()
            .find(|config| config.matches(project.build_type.as_bytes()))
            .or_else(|| generation.configs.first())
    });
    let mut entries = BTreeMap::<_, Vec<_>>::new();
    for entry in &result.facts.resolved_entries {
        if config == Some(&entry.key.config) {
            entries.entry(entry.key.target).or_default().push(entry);
        }
    }
    for (id, target) in result.model.targets() {
        let site = SourceLocation::from_backtrace(&target.backtrace);
        targets.push(target_json(
            &target.name,
            target.kind.as_str(),
            target,
            site.as_ref(),
            entries.get(&id).map_or(&[], Vec::as_slice),
            result,
        ));
        symbols.insert(text(&target.name));
    }
    if let Some(index) = &result.index {
        for alias in &result.facts.aliases {
            if let Some(definition) = index.lookup_target(alias.dir, &alias.name)
                && let Some(target) = result.model.target(definition.id)
            {
                targets.push(target_json(
                    &alias.name,
                    "ALIAS",
                    target,
                    Some(&alias.location),
                    entries.get(&definition.id).map_or(&[], Vec::as_slice),
                    result,
                ));
                symbols.insert(text(&alias.name));
            }
        }
        symbols.extend(
            index
                .completions_for_scope(DirId::ROOT, b"")
                .into_iter()
                .filter(|completion| {
                    completion.kind == CompletionKind::Variable
                        && index
                            .lookup_variable(DirId::ROOT, completion.name)
                            .is_some_and(|var| var.location.is_some())
                })
                .map(|completion| text(completion.name)),
        );
    }
    reply(ok, diagnostics, targets, files, symbols)
}

fn target_json(
    name: &[u8],
    kind: &str,
    target: &Target,
    site: Option<&SourceLocation>,
    resolved: &[&ResolvedEntry],
    result: &ConfigureResult,
) -> Value {
    use UsageField as Field;
    let source_values = target
        .sources
        .iter()
        .chain(
            target
                .file_sets
                .iter()
                .filter_map(|&id| result.model.file_set(id))
                .flat_map(|set| &set.files),
        )
        .flat_map(|entry| list_text(&entry.value, true))
        .collect::<Vec<_>>();
    let usage = |own, interface| -> Vec<String> {
        let values = resolved
            .iter()
            .filter(|entry| entry.key.kind == ChainKind::Usage(own))
            .map(|entry| display_source(&entry.value.value))
            .collect::<Vec<_>>();
        if !values.is_empty() {
            let mut seen = BTreeSet::new();
            return values
                .into_iter()
                .filter(|value| seen.insert(value.clone()))
                .collect();
        }
        let field = if target.kind == wefti_model::TargetKind::InterfaceLibrary {
            interface
        } else {
            own
        };
        target
            .usage
            .entries(field)
            .iter()
            .flat_map(|entry| list_text(&entry.value, true))
            .collect()
    };
    let links = target
        .usage
        .link_libraries
        .as_ref()
        .or(target.usage.interface_link_libraries.as_ref());
    let links = links
        .into_iter()
        .flatten()
        .flat_map(|item| list_text(&item.text.value, false))
        .collect::<Vec<_>>();
    Value::object_from([
        ("name", Value::string(text(name))),
        ("kind", Value::string(kind)),
        (
            "definedAt",
            site.map(|site| format!("{}:{}", display_source(&site.path), site.line))
                .to_json(),
        ),
        ("sources", source_values.to_json()),
        (
            "compileFeatures",
            usage(Field::CompileFeatures, Field::InterfaceCompileFeatures).to_json(),
        ),
        (
            "compileDefinitions",
            usage(
                Field::CompileDefinitions,
                Field::InterfaceCompileDefinitions,
            )
            .to_json(),
        ),
        (
            "compileOptions",
            usage(Field::CompileOptions, Field::InterfaceCompileOptions).to_json(),
        ),
        (
            "includeDirectories",
            usage(
                Field::IncludeDirectories,
                Field::InterfaceIncludeDirectories,
            )
            .to_json(),
        ),
        ("linkLibraries", links.to_json()),
    ])
}

fn list_text(value: &[u8], source_relative: bool) -> impl Iterator<Item = String> {
    list::split(value, list::Empty::Drop)
        .into_iter()
        .map(move |value| {
            if source_relative {
                display_source(&value)
            } else {
                text(&value)
            }
        })
}

fn generate(project: &mut Evaluated) -> Result<BTreeMap<String, String>, String> {
    let result = &project.result;
    let host = project.host.as_ref();
    let build = &project.build;
    let model = &result.model;
    if result.completion.is_partial() {
        return Err("Configure stopped before it could generate the build files.".into());
    }
    let generation = result
        .generation
        .as_ref()
        .ok_or("The configure result contains no build graph.")?;
    let generator = project.generator;
    match generator {
        GeneratorKind::Ninja => {
            wefti_gen_ninja::generate_single_config_with_model(generation, host, build, model)
        }
        GeneratorKind::NinjaMultiConfig => {
            wefti_gen_ninja::generate_multi_config_with_model(generation, host, build, model)
        }
        _ => return Err("Select Ninja or Ninja Multi-Config.".into()),
    }
    .map_err(|error| error.to_string())?;
    let definition = |name: &[u8]| model.definition(DirId::ROOT, name);
    if definition(b"CMAKE_EXPORT_COMPILE_COMMANDS").is_some_and(|value| truth::is_on(value))
        && let Some(graph) = generation.graphs.first()
    {
        let content = compile_commands::render_for_generator(
            generation,
            graph,
            &path::from_native_cmake(build),
            generator,
        )
        .map_err(|error| error.to_string())?;
        write_if_changed(host, &build.join("compile_commands.json"), &content)
            .map_err(|error| error.to_string())?;
    }
    if !definition(b"CMAKE_SKIP_INSTALL_RULES").is_some_and(|value| truth::is_on(value)) {
        let prefix = definition(b"CMAKE_STAGING_PREFIX")
            .or_else(|| definition(b"CMAKE_INSTALL_PREFIX"))
            .map_or(b"/usr/local".as_slice(), |value| value.as_slice());
        write_install(project, prefix)?;
    }
    let result = &mut project.result;
    if let Some(generation) = &result.generation {
        file_generate::write(&mut result.model, generation, project.host.as_ref(), None)
            .map_err(|error| error.to_string())?;
    }
    build_files(project.host.as_ref(), &project.build)
}

fn write_install(project: &Evaluated, prefix: &[u8]) -> Result<(), String> {
    use wefti_base::path_lex::Lexical;
    use wefti_gen_common::{export, install_script};
    use wefti_resolve::{InstallActionKind, InstallEntry, InstallManifest};

    let generation = project
        .result
        .generation
        .as_ref()
        .ok_or("The configure result contains no build graph.")?;
    let host = project.host.as_ref();
    let build = &project.build;
    let mut manifest = InstallManifest::default();
    let mut export_files = Vec::new();
    let mut offsets = Vec::with_capacity(generation.install.actions.len() + 1);
    for action in &generation.install.actions {
        offsets.push(manifest.actions.len());
        if let InstallActionKind::Export { plan } = action.kind {
            let export = generation
                .exports
                .get(plan)
                .ok_or("The install export is missing.")?;
            let files = export::write_export_plan_with_prefix(
                export,
                &build.join("CMakeFiles/Export").join(plan.to_string()),
                Some(&action.destination),
                Some(prefix),
                host,
            )
            .map_err(|error| error.to_string())?;
            let Some((main, configurations)) = files.split_first() else {
                continue;
            };
            let main = path::from_native_cmake(main);
            let filename = Lexical::new(&main).filename();
            let stem = filename.strip_suffix(b".cmake").unwrap_or(filename);
            let filename_prefix = [stem, b"-"].concat();
            let mut main_action = action.clone();
            main_action.kind = InstallActionKind::Export {
                plan: export_files.len(),
            };
            export_files.push(main);
            manifest.actions.push(main_action);
            for file in configurations {
                let file = path::from_native_cmake(file);
                let label = Lexical::new(&file)
                    .filename()
                    .strip_prefix(filename_prefix.as_slice())
                    .and_then(|name| name.strip_suffix(b".cmake"))
                    .unwrap_or_default();
                let config = generation
                    .configs
                    .iter()
                    .map(|config| config.0.as_slice())
                    .find(|config| {
                        let name: &[u8] = if config.is_empty() {
                            b"noconfig"
                        } else {
                            config
                        };
                        name.eq_ignore_ascii_case(label)
                    })
                    .unwrap_or(label);
                let mut config_action = action.clone();
                config_action.configurations = vec![config.into()];
                config_action.kind = InstallActionKind::Export {
                    plan: export_files.len(),
                };
                export_files.push(file);
                manifest.actions.push(config_action);
            }
        } else {
            manifest.actions.push(action.clone());
        }
    }
    offsets.push(manifest.actions.len());
    manifest.directories = generation.install.directories.clone();
    for entry in manifest.directories.values_mut().flatten() {
        if let InstallEntry::Actions(range) = entry {
            let Some((&start, &end)) = offsets.get(range.start).zip(offsets.get(range.end)) else {
                return Err("Invalid range of install actions.".into());
            };
            *range = start..end;
        }
    }
    for plan in generation
        .exports
        .iter()
        .filter(|plan| !plan.install && !plan.file.is_empty())
    {
        export::write_export_plan(plan, build, None, host).map_err(|error| error.to_string())?;
    }
    let options = install_script::InstallScriptOptions {
        prefix,
        configuration: project.build_type.as_bytes(),
        export_files: &export_files,
        ..Default::default()
    };
    install_script::write_install_script(&manifest, build, &options, host)
        .map_err(|error| error.to_string())
}

/// Largest build file that a configure response returns, in bytes.
pub(crate) const MAX_BUILD_FILE_BYTES: u64 = 1 << 20;
/// Largest total size of the build files in a configure response, in bytes.
pub(crate) const MAX_BUILD_TOTAL_BYTES: u64 = 8 << 20;
/// Most files and directories that a configure response reads from the build tree.
pub(crate) const MAX_BUILD_ENTRIES: usize = 4096;

/// Read the build tree for the response. A tree that is larger than the limits
/// gives an error message, and the response returns no files.
pub(crate) fn build_files(
    host: &dyn Host,
    build: &Path,
) -> Result<BTreeMap<String, String>, String> {
    let mut files = BTreeMap::new();
    let mut directories = vec![PathBuf::new()];
    let mut entries = 0usize;
    let mut total = 0u64;
    while let Some(directory) = directories.pop() {
        let listing = host
            .read_dir(&build.join(&directory))
            .map_err(|error| error.to_string())?;
        for entry in listing {
            entries += 1;
            if entries > MAX_BUILD_ENTRIES {
                return Err(format!(
                    "The build tree has more than {MAX_BUILD_ENTRIES} files and directories."
                ));
            }
            let relative = directory.join(path::to_native(&entry.name));
            match entry.kind {
                FileKind::Dir => directories.push(relative),
                FileKind::File => {
                    let name = text(&path::from_native_cmake(&relative));
                    let content = host
                        .read(
                            &build.join(&relative),
                            ReadRange::All {
                                limit: MAX_BUILD_FILE_BYTES,
                            },
                        )
                        .map_err(|_| {
                            format!(
                                "The build file {name} cannot be read or is larger than {MAX_BUILD_FILE_BYTES} bytes."
                            )
                        })?;
                    total = total.saturating_add(content.len() as u64);
                    if total > MAX_BUILD_TOTAL_BYTES {
                        return Err(format!(
                            "The build files are larger than {MAX_BUILD_TOTAL_BYTES} bytes together."
                        ));
                    }
                    files.insert(name, text(&content));
                }
                _ => {}
            }
        }
    }
    Ok(files)
}
