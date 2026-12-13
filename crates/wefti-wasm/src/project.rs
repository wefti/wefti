use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use wefti_api::{ApiError, CacheDefine, ConfigureRequest, ConfigureResult, run_configure};
use wefti_host::{Host, PureHost, Stream, path};
use wefti_json::Value;
use wefti_model::{CacheType, GeneratorKind};
use wefti_presets::{EnvSnapshot, PresetKind, PresetSettings};

use crate::{response, strings};

/// Recursion depth limit and ceiling for WebAssembly configures.
pub(crate) const WASM_MAX_RECURSION: u32 = 200;
pub(crate) const WASM_STEP_BUDGET: u64 = 100_000;
/// Wall-clock budget of one WebAssembly configure. It agrees with the editor service.
pub(crate) const WASM_WALL_BUDGET: Duration = Duration::from_secs(5);

#[cfg(test)]
pub(crate) fn wasm_limits() -> wefti_base::Limits {
    wasm_limits_with_budget(WASM_WALL_BUDGET)
}

fn wasm_limits_with_budget(wall_budget: Duration) -> wefti_base::Limits {
    wefti_base::Limits {
        // WebAssembly has a small call stack and no native stack guard, so recursion stops
        // at a low fixed depth that no script can raise.
        max_recursion: WASM_MAX_RECURSION,
        max_recursion_ceiling: WASM_MAX_RECURSION,
        max_value_bytes: 1 << 20,
        max_file_read: 1 << 20,
        regex_steps: 100_000,
        wall_budget: Some(wall_budget),
        max_command_arguments: 1 << 16,
        max_command_argument_bytes: 4 << 20,
        max_cache_bytes: 16 << 20,
        max_live_variable_bytes: 64 << 20,
    }
}

/// Virtual host wrapper that reads the real WASI monotonic clock so the
/// playground's `wall_budget` enforces elapsed wall time rather than
/// `PureHost`'s simulated clock.
struct TimedPureHost {
    inner: Arc<PureHost>,
    started: Instant,
}

impl TimedPureHost {
    // Playground runs `PureHost` for filesystem isolation while enforcing real
    // monotonic elapsed time against `wall_budget`.
    #[allow(clippy::disallowed_methods)]
    fn start() -> Instant {
        Instant::now()
    }

    fn new(inner: Arc<PureHost>, started: Instant) -> Arc<Self> {
        Arc::new(Self { inner, started })
    }
}

impl Host for TimedPureHost {
    wefti_host::forward_host!(inner, fs, env, process);
    wefti_host::forward_host!(@method inner, write_out(stream: Stream, bytes: &[u8]));
    wefti_host::forward_host!(@method inner, registry_host_view() -> Option<wefti_host::RegistryView>);
    wefti_host::forward_host!(@method inner, registry_value(
        root: wefti_host::RegistryRoot,
        subkey: &[u8],
        name: Option<&[u8]>,
        view: wefti_host::RegistryView,
    ) -> wefti_host::HostResult<Option<wefti_base::BString>>);
    wefti_host::forward_host!(@method inner, registry_value_with_separator(
        root: wefti_host::RegistryRoot,
        subkey: &[u8],
        name: Option<&[u8]>,
        view: wefti_host::RegistryView,
        separator: Option<&[u8]>,
    ) -> wefti_host::HostResult<Option<wefti_base::BString>>);
    wefti_host::forward_host!(@method inner, registry_value_names(
        root: wefti_host::RegistryRoot,
        subkey: &[u8],
        view: wefti_host::RegistryView,
    ) -> wefti_host::HostResult<Option<Vec<wefti_base::BString>>>);
    wefti_host::forward_host!(@method inner, registry_subkeys(
        root: wefti_host::RegistryRoot,
        subkey: &[u8],
        view: wefti_host::RegistryView,
    ) -> wefti_host::HostResult<Option<Vec<wefti_base::BString>>>);
    wefti_host::forward_host!(@method inner, read_stdin(limit: u64) -> wefti_host::HostResult<Vec<u8>>);
    wefti_host::forward_host!(@method inner, is_terminal(stream: Stream) -> bool);
    wefti_host::forward_host!(@method inner, terminal_size(stream: Stream) -> Option<(usize, usize)>);
    wefti_host::forward_host!(@method inner, terminal_width(stream: Stream) -> Option<usize>);
    wefti_host::forward_host!(@method inner, now() -> wefti_host::FileTime);
    wefti_host::forward_host!(@method inner, now_for_cache() -> wefti_host::FileTime);
    wefti_host::forward_host!(@method inner, note_clock_content());
    wefti_host::forward_host!(@method inner, format_now(format: &[u8], utc: bool) -> Option<wefti_base::BString>);
    wefti_host::forward_host!(@method inner, sleep(duration: Duration));
    wefti_host::forward_host!(@method inner, time_zone() -> wefti_host::TimeZone);
    wefti_host::forward_host!(@method inner, current_exe() -> wefti_host::HostResult<PathBuf>);
    wefti_host::forward_host!(@method inner, initial_cwd() -> PathBuf);
    wefti_host::forward_host!(@method inner, system() -> wefti_host::SystemInfo);
    wefti_host::forward_host!(@method inner, effective_uid() -> Option<u32>);

    fn monotonic(&self) -> Duration {
        self.started.elapsed()
    }
}

mod toolchain;

pub(super) const SOURCE: &str = if cfg!(windows) { "C:/src" } else { "/src" };
const CMAKE_ROOT: &str = "/cmake";
const PLACEHOLDER_RETRIES: usize = 32;

pub(super) struct Project<'a> {
    files: BTreeMap<String, String>,
    defines: BTreeMap<String, String>,
    generator: Option<&'a str>,
    build_type: Option<&'a str>,
    preset: Option<&'a str>,
}

pub(super) struct Evaluated {
    pub(super) result: ConfigureResult,
    pub(super) host: Arc<PureHost>,
    pub(super) build: PathBuf,
    pub(super) generator: GeneratorKind,
    pub(super) build_type: String,
}

impl<'a> Project<'a> {
    pub(super) fn from_json(request: &'a Value) -> Result<Self, Value> {
        let files = strings(request.get("files").unwrap_or(&Value::Null), "files")?;
        for file in files.keys() {
            if file.is_empty()
                || file.bytes().any(|byte| matches!(byte, b'\\' | 0))
                || !Path::new(file)
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
            {
                return Err(response::failure(
                    "INPUT",
                    &format!("Use a project-relative path for {file:?}."),
                ));
            }
        }
        Ok(Self {
            files,
            defines: request
                .get("defines")
                .map(|value| strings(value, "defines"))
                .transpose()?
                .unwrap_or_default(),
            generator: request
                .get("generator")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty()),
            build_type: request.get("buildType").and_then(Value::as_str),
            preset: request
                .get("preset")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty()),
        })
    }

    pub(super) fn evaluate(self) -> Result<Evaluated, Value> {
        self.evaluate_with_budget(WASM_WALL_BUDGET)
    }

    pub(crate) fn evaluate_with_budget(self, budget: Duration) -> Result<Evaluated, Value> {
        let started = TimedPureHost::start();
        let mut placeholders = BTreeSet::new();
        for attempt in 0..=PLACEHOLDER_RETRIES {
            let remaining = budget.saturating_sub(started.elapsed());
            if attempt > 0 && remaining.is_zero() {
                return Err(response::failure(
                    "CONFIGURE",
                    "Execution exceeded the configured wall-clock budget.",
                ));
            }
            let (request, host, generator, build_type) =
                self.prepare(&placeholders, started, remaining)?;
            let build = request.build_dir.clone();
            match run_configure(request) {
                Ok(result) => {
                    return Ok(Evaluated {
                        result,
                        host,
                        build,
                        generator,
                        build_type,
                    });
                }
                Err(error) => {
                    let stderr = host.events();
                    let count = placeholders.len();
                    if attempt < PLACEHOLDER_RETRIES
                        && matches!(&error, ApiError::GenerateFailed { .. })
                    {
                        placeholders.extend(
                            stderr
                                .iter()
                                .filter(|event| event.stream == Stream::Stderr)
                                .filter_map(|event| missing_source(&event.bytes)),
                        );
                        if placeholders.len() > count {
                            continue;
                        }
                    }
                    return Err(response::api_error(&error, &stderr));
                }
            }
        }
        Err(response::failure(
            "CONFIGURE",
            "Configure did not complete.",
        ))
    }

    fn prepare(
        &self,
        placeholders: &BTreeSet<PathBuf>,
        started: Instant,
        wall_budget: Duration,
    ) -> Result<(ConfigureRequest, Arc<PureHost>, GeneratorKind, String), Value> {
        let source = Path::new(SOURCE);
        let host = Arc::new(PureHost::new(source.into(), virtual_path("/usr/bin/wefti")));
        let host_error =
            |error: wefti_host::HostError| response::failure("FILESYSTEM", &error.to_string());
        for file in placeholders {
            host.seed_file(file, b"").map_err(host_error)?;
        }
        for (file, contents) in &self.files {
            host.seed_file(&source.join(file), contents.as_bytes())
                .map_err(host_error)?;
        }

        let preset = self.resolve_preset(source, &host)?;
        let settings = preset.as_ref().and_then(|preset| match &preset.settings {
            PresetSettings::Configure(settings) => Some(settings.as_ref()),
            _ => None,
        });
        let preset_generator = preset
            .as_ref()
            .and_then(|preset| preset.generator.as_ref())
            .map(ToString::to_string);
        let name = self
            .generator
            .or(preset_generator.as_deref())
            .unwrap_or("Ninja");
        let generator = match name {
            "Ninja" => GeneratorKind::Ninja,
            "Ninja Multi-Config" => GeneratorKind::NinjaMultiConfig,
            _ => {
                return Err(response::failure(
                    "GENERATOR",
                    &format!("Unsupported generator {name:?}. Select Ninja or Ninja Multi-Config."),
                ));
            }
        };
        let build = preset
            .as_ref()
            .and_then(|preset| preset.binary_dir.as_ref())
            .map_or_else(
                || virtual_path("/build"),
                |path| source.join(path::to_native(path)),
            );
        let build = normalize(&build);
        if build == source || build == virtual_path("/") {
            return Err(response::failure(
                "PRESET",
                "Select a separate build directory.",
            ));
        }
        host.create_dir_all(&build).map_err(host_error)?;
        let cmake_root = virtual_path(CMAKE_ROOT);
        toolchain::seed(&host, &build, &cmake_root).map_err(host_error)?;

        let timed_host = TimedPureHost::new(host.clone(), started);
        let mut request = ConfigureRequest::new(source, &build, cmake_root, timed_host)
            .generator(generator)
            .limits(wasm_limits_with_budget(wall_budget))
            .step_budget(WASM_STEP_BUDGET)
            .collect_index(true)
            .define(CacheDefine {
                name: "CMAKE_PLATFORM_INFO_INITIALIZED".into(),
                value: "1".into(),
                ty: Some(CacheType::Internal),
            });
        request.services.collect_annotations = true;
        if let Some(preset) = &preset {
            for (key, value) in &preset.environment {
                host.env_set(key, value.as_deref().map(Vec::as_slice));
            }
        }
        if let Some(settings) = settings {
            if let Some(cache) = &settings.cache_variables {
                request.defines.extend(cache.iter().map(|(name, variable)| {
                    CacheDefine {
                        name: name.clone(),
                        value: variable.value.clone(),
                        ty: variable
                            .kind
                            .as_ref()
                            .map(|kind| CacheType::parse(kind).unwrap_or(CacheType::String)),
                    }
                }));
            }
            for (name, value, ty) in [
                (
                    "CMAKE_TOOLCHAIN_FILE",
                    &settings.toolchain_file,
                    CacheType::Filepath,
                ),
                (
                    "CMAKE_INSTALL_PREFIX",
                    &settings.install_dir,
                    CacheType::Path,
                ),
            ] {
                if let Some(value) = value {
                    request.defines.push(CacheDefine {
                        name: name.into(),
                        value: value.clone(),
                        ty: Some(ty),
                    });
                }
            }
        }
        let build_type = self.build_type.unwrap_or("Debug");
        if generator == GeneratorKind::Ninja
            && !request
                .defines
                .iter()
                .any(|definition| definition.name == b"CMAKE_BUILD_TYPE")
        {
            request.defines.push(CacheDefine {
                name: "CMAKE_BUILD_TYPE".into(),
                value: build_type.into(),
                ty: Some(CacheType::String),
            });
        }
        if generator == GeneratorKind::NinjaMultiConfig
            && !request
                .defines
                .iter()
                .any(|definition| definition.name == b"CMAKE_CONFIGURATION_TYPES")
        {
            request.defines.push(CacheDefine {
                name: "CMAKE_CONFIGURATION_TYPES".into(),
                value: "Debug;Release;RelWithDebInfo".into(),
                ty: Some(CacheType::String),
            });
        }
        request
            .defines
            .extend(self.defines.iter().map(|(name, value)| CacheDefine {
                name: name.as_str().into(),
                value: value.as_str().into(),
                ty: None,
            }));
        Ok((request, host, generator, build_type.to_owned()))
    }

    fn resolve_preset(
        &self,
        source: &Path,
        host: &PureHost,
    ) -> Result<Option<wefti_presets::ResolvedPreset>, Value> {
        if self.preset.is_none()
            && !["CMakePresets.json", "CMakeUserPresets.json"]
                .iter()
                .any(|file| self.files.contains_key(*file))
        {
            return Ok(None);
        }
        let preset_error =
            |error: wefti_presets::PresetsError| response::failure("PRESET", &error.to_string());
        let presets = wefti_presets::load(source, host).map_err(preset_error)?;
        let env = EnvSnapshot::from_host(host);
        let kind = PresetKind::Configure;
        if let Some(name) = self.preset {
            return presets
                .resolve(kind, name.as_bytes(), &env)
                .map(Some)
                .map_err(preset_error);
        }
        match presets.list_visible(kind, &env).as_slice() {
            [preset] => presets
                .resolve(kind, &preset.name, &env)
                .map(Some)
                .map_err(preset_error),
            _ => Ok(None),
        }
    }
}

fn virtual_path(path: &str) -> PathBuf {
    if cfg!(windows) {
        format!("C:{path}").into()
    } else {
        path.into()
    }
}

fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            _ => result.push(part),
        }
    }
    result
}

// Add placeholders only for missing source paths reported by the resolver.
fn missing_source(event: &[u8]) -> Option<PathBuf> {
    let diagnostic = std::str::from_utf8(event).ok()?;
    let (header, body) = diagnostic.split_once("Cannot find source file:\n")?;
    let file = Path::new(body.trim_start_matches('\n').lines().next()?.trim());
    let source = Path::new(SOURCE);
    let file = if file.is_absolute() {
        normalize(file)
    } else {
        let directory = header
            .strip_prefix("CMake Error at ")
            .and_then(|header| header.split_once(" ("))
            .and_then(|(site, _)| site.rsplit_once(':'))
            .map(|(listfile, _)| source.join(listfile))
            .and_then(|listfile| listfile.parent().map(Path::to_owned))
            .unwrap_or_else(|| source.to_owned());
        normalize(&directory.join(file))
    };
    (file.starts_with(source)
        && matches!(
            file.extension().and_then(std::ffi::OsStr::to_str),
            Some("c" | "C" | "cc" | "cpp" | "cxx" | "c++" | "h" | "hh" | "hpp" | "hxx" | "h++")
        ))
    .then_some(file)
}
