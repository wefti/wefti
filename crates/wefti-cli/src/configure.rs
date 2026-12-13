use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use wefti_base::{BString, truth::is_on};
use wefti_commands::ConfigureRuntime;
use wefti_diag::{Effect, MessageKind};
use wefti_eval::journal::ReplaySetupInputs;
use wefti_eval::{BuiltinFn, CmdError, Cx, Interp, Registry, RunMode, Services};
use wefti_host::{FileKind, FileTime, Follow, Host, Stream, WriteMode, path};
use wefti_instrument::Query;
use wefti_json::Value;
use wefti_model::{Cache, CacheType, GeneratorKind};

use crate::options::{self, DirectoryArg, Options};
use crate::persona::{
    DiagStyle, Persona, resolve_diag_style, resolve_rich_color, rich_width, stick_diag_style,
};
use crate::profile::ProfilePhase;
use crate::{cache, emit_cli_error, new_interp_with_paths, presets};

mod cache_glob;
mod cache_setup;
mod diagnostics;
pub(crate) mod find_hints;
mod graphviz;
#[cfg(test)]
mod noop_tests;
mod preloads;
mod profiling;
pub(crate) mod receipt;
mod restart;
pub(crate) mod speed;
#[cfg(test)]
mod tests;
#[cfg(any(windows, feature = "vs-cross"))]
mod vs_probe;

use cache_glob::CacheGlob;
use graphviz::write_graphviz;
use preloads::Preloads;
use profiling::Profilers;
mod unused_cli;

pub(crate) use diagnostics::{
    MapSourceLookup, RichGenerateHost, initialize_diagnostics, render_rich_cmake_diagnostic,
    warn_legacy_define,
};

const HOME_DIR: &[u8] = b"CMAKE_HOME_DIRECTORY";
const GENERATOR: &[u8] = b"CMAKE_GENERATOR";

pub(crate) fn register(registry: &mut Registry) {
    wefti_commands::register_all(registry);
    static PROJECT: OnceLock<BuiltinFn> = OnceLock::new();
    if let Some((command, flags)) = registry.get(b"project") {
        PROJECT.get_or_init(|| command);
        registry.add(
            "project",
            |cx, args| {
                validate_generator(cx)?;
                PROJECT.get().ok_or(CmdError::Reported)?(cx, args)
            },
            flags,
        );
    }
}

fn validate_generator(cx: &mut Cx<'_>) -> Result<(), CmdError> {
    let model = cx.project();
    if let Some(kind) = model.generator.filter(|kind| !kind.is_ide()) {
        let spec = &model.generator_spec;
        if let Err(error) = wefti_model::GeneratorSpec::parse(
            kind,
            &spec.toolset,
            &spec.platform,
            &spec.instance,
            None,
        ) {
            cx.issue(
                MessageKind::Error,
                Effect::Fatal,
                None,
                error.to_string().into(),
            );
            return Err(CmdError::Reported);
        }
    }
    Ok(())
}

pub(crate) fn run(argv: &[BString], opts: Options, host: Arc<dyn Host>) -> i32 {
    let (cmake_command, cmake_root) = wefti_host::discover_cmake_root(host.as_ref(), argv.first());
    let Some(cmake_root) = cmake_root else {
        return crate::missing_cmake_root(host.as_ref(), &cmake_command, true);
    };
    match configure_project(argv, opts, Arc::clone(&host), cmake_command, cmake_root) {
        Ok(()) => 0,
        Err(Exit::Code(code)) => code,
        Err(Exit::Message(message)) => error(host.as_ref(), message),
    }
}

enum Exit {
    Code(i32),
    Message(String),
}

impl Exit {
    fn message(message: impl ToString) -> Self {
        Self::Message(message.to_string())
    }
}

struct ConfigureSession<'a> {
    argv: &'a [BString],
    host: Arc<dyn Host>,
    opts: Options,
    src: PathBuf,
    bin: PathBuf,
    list_file: BString,
    preset: presets::Application,
    profiling: Profilers,
    drift: crate::drift::Tracker,
    prior_compdb: wefti_gen_common::compile_commands_native::OwnedSnapshot,
    /// `CMakeCache.txt` had a record that did not parse. The load already reported
    /// it. CMake 4.5.1 then runs the listfiles, but the configure step fails.
    cache_parse_error: bool,
}

struct Configured {
    queries: Vec<Query>,
    sample: bool,
    /// A no-op configure (R0) that held: the listfiles and the generation did not run.
    noop: Option<NoopConfigure>,
}

/// A no-op configure (R0) that held.
struct NoopConfigure {
    /// The text that the skipped generation wrote, to write again.
    generation_output: Vec<(Stream, Vec<u8>)>,
}

/// Largest no-op record that a configure reads.
const MAX_NOOP_BYTES: u64 = 64 << 20;

/// Retained state from a completed interactive `ccmake` configure phase.
///
/// Allows `ccmake` to run [`RetainedConfigure::generate`] directly on the
/// configured [`Interp`] and model without re-executing `CMakeLists.txt` or
/// spawning configure-time child processes a second time.
#[cfg(any(unix, windows, test))]
pub(crate) struct RetainedConfigure {
    inner: Option<RetainedInner>,
}

#[cfg(any(unix, windows, test))]
struct RetainedInner {
    argv: Vec<BString>,
    host: Arc<dyn Host>,
    opts: Options,
    src: PathBuf,
    bin: PathBuf,
    list_file: BString,
    preset: presets::Application,
    profiling: Profilers,
    drift: crate::drift::Tracker,
    prior_compdb: wefti_gen_common::compile_commands_native::OwnedSnapshot,
    runtime: ConfigureRuntime,
    interp: Interp,
    configured: Configured,
    results: Vec<Value>,
    start: Duration,
    time: FileTime,
}

#[cfg(any(unix, windows, test))]
impl RetainedConfigure {
    /// Run the generate phase on the retained configured session and finalize
    /// runtime records, profiling, and SARIF output.
    pub(crate) fn generate(mut self) -> i32 {
        let Some(mut inner) = self.inner.take() else {
            return 1;
        };
        let host = Arc::clone(&inner.host);
        let session = ConfigureSession {
            argv: &inner.argv,
            host: Arc::clone(&inner.host),
            opts: inner.opts,
            src: inner.src,
            bin: inner.bin,
            list_file: inner.list_file,
            preset: inner.preset,
            profiling: inner.profiling,
            drift: inner.drift,
            prior_compdb: inner.prior_compdb,
            // A cache parse error fails the configure step, so no session is retained.
            cache_parse_error: false,
        };
        inner.runtime.release_evaluation_state(&inner.interp);
        let outcome = session.generate(&mut inner.interp, inner.configured, &mut inner.results);
        let finish = inner.runtime.finish(outcome.is_ok() && !session.opts.view);
        session
            .drift
            .finish(outcome.is_ok() && finish.is_none() && !session.opts.view);
        let outcome = match (outcome, finish) {
            (Ok(()), Some(err)) => {
                inner.interp.cx().issue(
                    MessageKind::Error,
                    Effect::Fatal,
                    None,
                    err.to_string().into(),
                );
                Err(Exit::Code(1))
            }
            (outcome, _) => outcome,
        };
        let code = match &outcome {
            Ok(()) => 0,
            Err(Exit::Code(code)) => *code,
            Err(Exit::Message(_)) => 1,
        };
        let profile = session.profiling.write(session.host.as_ref(), inner.start);
        let sarif = session.write_sarif(&mut inner.interp, inner.results, inner.time, code);
        let final_outcome = match (sarif, profile) {
            (Err(err), _) | (_, Err(err)) => Err(err),
            (Ok(()), Ok(())) => outcome,
        };
        match final_outcome {
            Ok(()) => 0,
            Err(Exit::Code(code)) => code,
            Err(Exit::Message(message)) => error(host.as_ref(), message),
        }
    }
}

#[cfg(any(unix, windows, test))]
impl Drop for RetainedConfigure {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            let _ = inner.runtime.finish(false);
        }
    }
}

/// Resolve the target binary directory for `opts` without modifying disk state.
#[cfg(any(unix, windows, test))]
pub(crate) fn resolve_binary_dir(opts: &Options, host: &dyn Host) -> PathBuf {
    let (mut src, mut bin) = resolve_directories(
        host,
        &opts.directories,
        opts.extensions.bare_profile_arg.as_deref(),
    );
    let cwd = host.initial_cwd();
    if let Some(bin_dir) = bin {
        return bin_dir;
    }
    if src.is_none()
        && let Ok(saved) = cache::load(host, &cwd)
    {
        src = saved
            .get(HOME_DIR)
            .map(|entry| path::to_native(&entry.value));
    }
    if opts.preset.is_some() {
        let src_dir = src.unwrap_or_else(|| cwd.clone());
        let mut probe_opts = Options {
            preset: opts.preset.clone(),
            presets_file: opts.presets_file.clone(),
            ..Options::default()
        };
        if let Ok(mut applied) = presets::apply(host, &src_dir, &mut probe_opts)
            && let Some(dir) = applied.binary.take()
        {
            bin = Some(dir);
        }
    }
    bin.unwrap_or(cwd)
}

/// Return the cache that a configure of `opts` starts from: the cache file, then the
/// preset variables, the cache arguments (`-C`, `-D`, `-U`) in order, and the
/// `PreLoad.cmake` scripts (`cmCursesMainForm::LoadCache`). The function writes no
/// file.
#[cfg(any(unix, windows, test))]
pub(crate) fn prepare_cache(
    argv: Vec<BString>,
    mut opts: Options,
    host: Arc<dyn Host>,
) -> Result<Cache, i32> {
    let (cmake_command, cmake_root) = wefti_host::discover_cmake_root(host.as_ref(), argv.first());
    let cmake_root = cmake_root.ok_or(1)?;
    opts.view = true;
    let exit_code = |exit: Exit| match exit {
        Exit::Code(code) => code,
        Exit::Message(_) => 1,
    };
    let (mut session, saved) =
        ConfigureSession::resolve(&argv, opts, Arc::clone(&host)).map_err(exit_code)?;
    let (runtime, mut interp, _) = session
        .initialize(saved, cmake_command, cmake_root, |_| {})
        .map_err(exit_code)?;
    let _ = session.apply_cache_edits(&runtime, &mut interp);
    let selected = session.select_generator(&mut interp);
    let cache = std::mem::take(interp.cx().cache());
    let _ = runtime.finish(false);
    selected.map_err(exit_code)?;
    Ok(cache)
}

/// Run ONLY the configure phase (writing `CMakeCache.txt` without generating
/// build files) and return the retained session ready for [`RetainedConfigure::generate`].
#[cfg(any(unix, windows, test))]
pub(crate) fn configure_only(
    argv: Vec<BString>,
    opts: Options,
    host: Arc<dyn Host>,
) -> Result<RetainedConfigure, i32> {
    let (cmake_command, cmake_root) = wefti_host::discover_cmake_root(host.as_ref(), argv.first());
    let Some(cmake_root) = cmake_root else {
        return Err(crate::missing_cmake_root(
            host.as_ref(),
            &cmake_command,
            true,
        ));
    };
    let start = host.monotonic();
    let (mut session, mut saved) = match ConfigureSession::resolve(&argv, opts, Arc::clone(&host)) {
        Ok(resolved) => resolved,
        Err(Exit::Code(code)) => return Err(code),
        Err(Exit::Message(message)) => return Err(error(host.as_ref(), message)),
    };
    for attempt in 0..=1 {
        let selection = restart::selection(&saved);
        let (mut runtime, mut interp, has_cache) =
            match session.initialize(saved, cmake_command.clone(), cmake_root.clone(), |_| {}) {
                Ok(initialized) => initialized,
                Err(Exit::Code(code)) => return Err(code),
                Err(Exit::Message(message)) => return Err(error(host.as_ref(), message)),
            };
        interp.add_session_data(Arc::clone(&selection));
        let configure_start = session.host.monotonic();
        let time = session.host.now();
        let mut preloads = session.apply_cache_edits(&runtime, &mut interp);
        let results = std::mem::take(&mut preloads.results);
        let outcome = (|| {
            if runtime.denied() {
                return Err(Exit::Code(1));
            }
            if session.opts.view {
                session.list_cache(&mut interp);
                return Err(Exit::Code(i32::from(session.cache_parse_error)));
            }
            if preloads.fatal {
                return Err(Exit::Code(preloads.exit_code));
            }
            if let Err(exit) = session.check_source() {
                session.list_cache(&mut interp);
                return Err(exit);
            }
            session.select_generator(&mut interp)?;
            if preloads.missing {
                return Err(Exit::Code(1));
            }
            session.drift.check(interp.cx().cache(), !has_cache);
            session.configure(
                &mut runtime,
                &mut interp,
                has_cache,
                configure_start,
                preloads,
                &selection,
            )
        })();
        let changes = selection.take_changes();
        if !changes.is_empty() && !runtime.denied() {
            let _ = runtime.finish(false);
            if attempt != 0 {
                return Err(error(
                    host.as_ref(),
                    "The platform selection changed again during configure.".into(),
                ));
            }
            saved = match restart::reset(&mut session, &mut interp, changes) {
                Ok(saved) => saved,
                Err(Exit::Code(code)) => return Err(code),
                Err(Exit::Message(message)) => return Err(error(host.as_ref(), message)),
            };
            continue;
        }
        match outcome {
            Ok(configured) => {
                let ConfigureSession {
                    host: session_host,
                    opts,
                    src,
                    bin,
                    list_file,
                    preset,
                    profiling,
                    drift,
                    prior_compdb,
                    ..
                } = session;
                return Ok(RetainedConfigure {
                    inner: Some(RetainedInner {
                        argv,
                        host: session_host,
                        opts,
                        src,
                        bin,
                        list_file,
                        preset,
                        profiling,
                        drift,
                        prior_compdb,
                        runtime,
                        interp,
                        configured,
                        results,
                        start,
                        time,
                    }),
                });
            }
            Err(exit) => {
                let _ = runtime.finish(false);
                let code = match &exit {
                    Exit::Code(code) => *code,
                    Exit::Message(_) => 1,
                };
                let _ = session.profiling.write(session.host.as_ref(), start);
                let _ = session.write_sarif(&mut interp, results, time, code);
                return match exit {
                    Exit::Code(code) => Err(code),
                    Exit::Message(message) => Err(error(host.as_ref(), message)),
                };
            }
        }
    }
    Err(1)
}

fn configure_project(
    argv: &[BString],
    opts: Options,
    host: Arc<dyn Host>,
    cmake_command: PathBuf,
    cmake_root: PathBuf,
) -> Result<(), Exit> {
    let start = host.monotonic();
    let pack_host = Arc::clone(&host);
    let (mut session, mut saved) = ConfigureSession::resolve(argv, opts, host)?;
    let mut pack = None;
    let mut active_debugger: Option<crate::debugger::Session> = None;
    for attempt in 0..=1 {
        let selection = restart::selection(&saved);
        let (mut runtime, mut interp, has_cache) =
            match session.initialize(saved, cmake_command.clone(), cmake_root.clone(), |mode| {
                if pack.is_none() {
                    pack = crate::probe_cache::ConfigurePack::start(pack_host.as_ref(), mode);
                }
            }) {
                Ok(initialized) => initialized,
                Err(exit) => {
                    crate::debugger::finish(active_debugger, 1);
                    return Err(exit);
                }
            };
        interp.add_session_data(Arc::clone(&selection));
        if active_debugger.is_some() {
            crate::debugger::attach(active_debugger.as_ref(), &mut interp);
        }
        let configure_start = session.host.monotonic();
        let time = session.host.now();
        let mut preloads = session.apply_cache_edits(&runtime, &mut interp);
        let mut results = std::mem::take(&mut preloads.results);
        let mut ran = false;
        let outcome = (|| {
            if runtime.denied() {
                return Err(Exit::Code(1));
            }
            if session.opts.view {
                session.list_cache(&mut interp);
                return if session.cache_parse_error {
                    Err(Exit::Code(1))
                } else {
                    Ok(())
                };
            }
            if preloads.fatal {
                return Err(Exit::Code(preloads.exit_code));
            }
            if let Err(exit) = session.check_source() {
                // `cmake -L` lists the cache even when the configure step fails.
                session.list_cache(&mut interp);
                return Err(exit);
            }
            session.select_generator(&mut interp)?;
            if preloads.missing {
                return Err(Exit::Code(1));
            }
            if active_debugger.is_none() {
                active_debugger =
                    crate::debugger::start_if_enabled(Arc::clone(&session.host), &session.opts)
                        .map_err(Exit::Code)?;
                if active_debugger.is_some() {
                    crate::debugger::attach(active_debugger.as_ref(), &mut interp);
                }
            }
            ran = true;
            session.drift.check(interp.cx().cache(), !has_cache);
            let configured = session.configure(
                &mut runtime,
                &mut interp,
                has_cache,
                configure_start,
                preloads,
                &selection,
            )?;
            runtime.release_evaluation_state(&interp);
            session.generate(&mut interp, configured, &mut results)
        })();
        let changes = selection.take_changes();
        if !changes.is_empty() && !runtime.denied() {
            let _ = runtime.finish(false);
            if attempt != 0 {
                crate::debugger::finish(active_debugger, 1);
                return Err(Exit::Message(
                    "The platform selection changed again during configure.".into(),
                ));
            }
            saved = match restart::reset(&mut session, &mut interp, changes) {
                Ok(saved) => saved,
                Err(exit) => {
                    crate::debugger::finish(active_debugger, 1);
                    return Err(exit);
                }
            };
            continue;
        }
        let finish = runtime.finish(outcome.is_ok() && !session.opts.view);
        session
            .drift
            .finish(outcome.is_ok() && finish.is_none() && !session.opts.view);
        let outcome = match (outcome, finish) {
            (Ok(()), Some(error)) => {
                interp.cx().issue(
                    MessageKind::Error,
                    Effect::Fatal,
                    None,
                    error.to_string().into(),
                );
                Err(Exit::Code(1))
            }
            (outcome, _) => outcome,
        };
        let code = match &outcome {
            Ok(()) => 0,
            Err(Exit::Code(code)) => *code,
            Err(Exit::Message(_)) => 1,
        };
        find_hints::finish(
            session.host.as_ref(),
            &session.opts,
            &session.src,
            &session.bin,
            &mut interp,
            ran,
        );
        let profile = session.profiling.write(session.host.as_ref(), start);
        let sarif = session.write_sarif(&mut interp, results, time, code);
        let final_outcome = match (sarif, profile) {
            (Err(err), _) | (_, Err(err)) => Err(err),
            (Ok(()), Ok(())) => outcome,
        };
        let final_code = match &final_outcome {
            Ok(()) => 0,
            Err(Exit::Code(code)) => *code,
            Err(Exit::Message(_)) => 1,
        };
        crate::debugger::finish(active_debugger, final_code);
        if final_outcome.is_ok()
            && let Some(pack) = pack
        {
            pack.finish(pack_host.as_ref());
        }
        return final_outcome;
    }
    Err(Exit::Code(1))
}

impl<'a> ConfigureSession<'a> {
    fn resolve(
        argv: &'a [BString],
        mut opts: Options,
        host: Arc<dyn Host>,
    ) -> Result<(Self, Cache), Exit> {
        let (mut src, mut bin) = resolve_directories(
            host.as_ref(),
            &opts.directories,
            opts.extensions.bare_profile_arg.as_deref(),
        );
        let cwd = host.initial_cwd();
        if let Some(listing) = opts.list_presets
            && (src.is_some()
                || bin.is_none()
                || opts
                    .directories
                    .iter()
                    .any(|arg| matches!(arg, DirectoryArg::Binary(_))))
        {
            return Err(Exit::Code(presets::list(
                host.as_ref(),
                src.as_deref().unwrap_or(&cwd),
                opts.presets_file.as_deref(),
                listing,
            )));
        }
        let loaded = cache_setup::load(host.as_ref(), bin.as_deref().unwrap_or(&cwd))?;
        let mut cache_parse_error = loaded.parse_error;
        let mut saved = loaded.cache;
        if src.is_none() {
            src = saved
                .get(HOME_DIR)
                .map(|entry| path::to_native(&entry.value));
        }
        let had_src = src.is_some();
        let had_bin = bin.is_some();
        let src = src.unwrap_or_else(|| cwd.clone());

        if let Some(listing) = opts.list_presets {
            return Err(Exit::Code(presets::list(
                host.as_ref(),
                &src,
                opts.presets_file.as_deref(),
                listing,
            )));
        }
        let mut preset = presets::Application::default();
        if opts.preset.is_some() {
            preset = presets::apply(host.as_ref(), &src, &mut opts).map_err(Exit::Code)?;
            if bin.is_none()
                && let Some(dir) = preset.binary.take()
            {
                if dir != cwd {
                    let loaded = cache_setup::load(host.as_ref(), &dir)?;
                    cache_parse_error = loaded.parse_error;
                    saved = loaded.cache;
                }
                bin = Some(dir);
            }
        }
        if !had_src && !had_bin && opts.preset.is_none() {
            options::warn(
                host.as_ref(),
                "No source or binary directory provided.  Both will be assumed to be the\n  same as the current working directory, but note that this warning will\n  become a fatal error in future CMake releases.",
            );
        }
        let bin = bin.unwrap_or(cwd);
        // Read drift and native compile-db ownership baselines before cache cleanup can remove `CMakeFiles`.
        let drift = crate::drift::Tracker::begin(
            &host,
            opts.persona == Persona::Native,
            opts.view,
            &bin,
            &src,
        );
        let prior_compdb = if opts.view {
            wefti_gen_common::compile_commands_native::OwnedSnapshot::default()
        } else {
            wefti_gen_common::compile_commands_native::snapshot_owned(host.as_ref(), &bin)
        };
        if opts.fresh && !opts.view {
            cache_setup::clear(host.as_ref(), &bin).map_err(|err| {
                Exit::Message(format!(
                    "Could not remove the cache in {}: {err}",
                    bin.display()
                ))
            })?;
            saved = Cache::default();
            cache_parse_error = false;
        }
        if !opts.view {
            cache_setup::apply_environment_identity(host.as_ref(), &bin, &mut saved)?;
            cache_setup::refresh_toolchain(
                host.as_ref(),
                &src,
                &bin,
                &opts.cache_edits,
                &mut saved,
            )?;
        }
        let list_file =
            cache_setup::select_list_file(host.as_ref(), opts.project_file.as_ref(), &saved)?;
        let profiling = Profilers::new(host.as_ref(), &opts, &bin);
        Ok((
            Self {
                argv,
                host,
                opts,
                src,
                bin,
                list_file,
                preset,
                profiling,
                drift,
                prior_compdb,
                cache_parse_error,
            },
            saved,
        ))
    }

    fn initialize(
        &self,
        saved: Cache,
        cmake_command: PathBuf,
        cmake_root: PathBuf,
        start_pack: impl FnOnce(wefti_eval::ProbeCacheMode),
    ) -> Result<(ConfigureRuntime, Interp, bool), Exit> {
        let host = self.host.as_ref();
        if let Some(old) = saved.get(HOME_DIR) {
            let old_src = path::to_native(&old.value);
            if old_src != self.src
                && host
                    .canonicalize(&old_src)
                    .ok()
                    .is_none_or(|old| host.canonicalize(&self.src).ok().as_ref() != Some(&old))
            {
                return Err(Exit::Message(format!(
                    "The source \"{}/CMakeLists.txt\" does not match the source \"{}/CMakeLists.txt\" used to generate cache.  Re-run cmake with a different source directory.",
                    self.src.display(),
                    old_src.display()
                )));
            }
        }

        let has_cache = saved.contains(HOME_DIR);
        let (mut speed, persistent) =
            speed::settings(host, &self.opts, self.profiling.observes_commands());
        start_pack(speed.probe_cache);
        let style = resolve_diag_style(self.opts.persona, self.opts.extensions.diagnostics, host);
        if self.opts.persona == Persona::Native {
            stick_diag_style(host, style);
        }
        if speed.incremental
            && speed::setup_replay_disabled(host)
            && (saved.contains(b"CMAKE_TOOLCHAIN_FILE")
                || host.env_get(b"CMAKE_TOOLCHAIN_FILE").is_some()
                || [&self.src, &self.bin]
                    .into_iter()
                    .any(|dir| is_file(host, &dir.join("PreLoad.cmake"))))
        {
            speed.incremental = false;
        }
        let mut setup = ReplaySetupInputs::new();
        if speed.incremental {
            setup.loaded_cache(&saved);
            setup.field("source", self.src.as_os_str().as_encoded_bytes());
            setup.field("binary", self.bin.as_os_str().as_encoded_bytes());
            setup.field("preset_environment", &self.preset.environment);
        }
        // Rich formatting annotates live diagnostics during emission. Replay keeps its
        // normal eligibility checks for regions that issue diagnostics.
        let hermetic_active = speed.hermetic != wefti_eval::HermeticMode::Off;
        let services = Services {
            speed,
            find_trace: find_hints::level(&self.opts, self.host.as_ref()),
            native_persona: self.opts.persona == Persona::Native
                && !crate::persona::oracle_mode(host),
            track_compiler_identifications: self.drift.is_enabled(),
            ..Services::default()
        };
        let runtime = ConfigureRuntime::new(
            Arc::clone(&self.host),
            &self.src,
            &self.bin,
            &services,
            persistent,
        );
        // The native profile destination is a CLI output. It does not change
        // listfile evaluation, so it must not change the configure replay key.
        let replay_args;
        let interp_args = if !self.opts.profile_args.is_empty() {
            replay_args = self
                .argv
                .iter()
                .enumerate()
                .filter(|(index, _)| self.opts.profile_args.binary_search(index).is_err())
                .map(|(_, arg)| arg.clone())
                .collect::<Vec<_>>();
            &replay_args
        } else {
            self.argv
        };
        let mut interp = new_interp_with_paths(
            &self.opts,
            RunMode::Configure,
            runtime.host(),
            cmake_command,
            cmake_root,
            interp_args,
            services,
        );
        self.prepare_presentation(&mut interp, style);
        if hermetic_active {
            runtime.attach(&mut interp);
        }
        *interp.cx().cache() = saved;
        cache_setup::initialize_standard_cache(&mut interp.cx(), &self.src, &self.list_file);
        interp.add_session_data(setup);
        #[cfg(any(windows, feature = "vs-cross"))]
        interp.add_session_data(vs_probe::hook());
        interp.set_list_file_name(self.list_file.clone());
        interp.set_project_injection(true);
        set_directory_vars(&mut interp, &self.src, &self.bin);
        Ok((runtime, interp, has_cache))
    }

    /// Select the generator from the cache after the `-D`, `-C`, and `PreLoad.cmake`
    /// edits, as CMake 4.5.1 does: `-G` first, then a known `CMAKE_GENERATOR` cache
    /// value, then the default. A cache value that differs from the selection is an
    /// error. Write the generator entries that the cache does not have yet.
    fn select_generator(&self, interp: &mut Interp) -> Result<(), Exit> {
        let (generator, spec) = self.generator_selection(&mut interp.cx())?;
        if let Some(setup) = interp.session_data_mut_or_init::<ReplaySetupInputs>() {
            setup.field("generator", &generator);
            setup.field("generator_platform", &spec.platform);
            setup.field("generator_toolset", &spec.toolset);
            setup.field("generator_instance", &spec.instance);
        }
        Ok(())
    }

    fn generator_selection(
        &self,
        cx: &mut Cx<'_>,
    ) -> Result<(BString, wefti_model::GeneratorSpec), Exit> {
        let host = self.host.as_ref();
        let cached = cx.cache().get(GENERATOR).map(|entry| entry.value.clone());
        let generator = self
            .opts
            .generator
            .clone()
            .or_else(|| cached.clone().filter(|name| options::is_generator(name)))
            .unwrap_or_else(|| options::default_generator(host));
        if let Some(old) = cached
            && old != generator
        {
            let mut message = format!(
                "Error: generator : {generator}\nDoes not match the generator used previously: {old}\nEither remove the CMakeCache.txt file and CMakeFiles directory or choose a different binary directory."
            );
            let rich =
                resolve_diag_style(self.opts.persona, self.opts.extensions.diagnostics, host)
                    == DiagStyle::Rich;
            if self.opts.persona == Persona::Native && !crate::persona::oracle_mode(host) && rich {
                message.push_str(&format!(
                    "\nHint: run wefti --fresh -G \"{generator}\" to start a new cache in this build directory, or pass a new -B <build-dir>."
                ));
            }
            return Err(Exit::Message(message));
        }
        let cache = cx.cache();
        let spec_value = |given: Option<&BString>, key: &[u8]| {
            given
                .or_else(|| cache.get(key).map(|entry| &entry.value))
                .cloned()
                .unwrap_or_default()
        };
        let spec = wefti_model::GeneratorSpec {
            toolset: spec_value(self.opts.toolset.as_ref(), b"CMAKE_GENERATOR_TOOLSET"),
            platform: spec_value(self.opts.architecture.as_ref(), b"CMAKE_GENERATOR_PLATFORM"),
            instance: spec_value(None, b"CMAKE_GENERATOR_INSTANCE"),
            ..wefti_model::GeneratorSpec::default()
        };
        cache_setup::initialize_generator_cache(cache, &generator, &spec);
        let project = cx.project();
        project.generator = GeneratorKind::from_name(&generator);
        project.generator_spec = spec.clone();
        if !project.generator.is_some_and(GeneratorKind::is_ninja) {
            cache_setup::initialize_cache_editor(cx, host);
        }
        Ok((generator, spec))
    }

    /// Add the effective toolchain selection and the preload scripts to the replay
    /// setup inputs. Call this after the environment defaults, immediately before the
    /// configure starts.
    fn add_setup_files(&self, interp: &mut Interp, preloads: &Preloads) {
        let toolchain = interp
            .cx()
            .cache()
            .get(b"CMAKE_TOOLCHAIN_FILE")
            .map(|entry| entry.value.clone())
            .filter(|value| !value.is_empty());
        let host = self.host.as_ref();
        let Some(setup) = interp.session_data_mut_or_init::<ReplaySetupInputs>() else {
            return;
        };
        if let Some(value) = toolchain {
            let file = wefti_eval::journal::resolve_setup_file(
                host,
                &path::to_native(&value),
                &self.src,
                &self.bin,
            );
            setup.file("toolchain", file);
        }
        for file in &preloads.files {
            setup.file("preload", file.clone());
        }
    }

    fn prepare_presentation(&self, interp: &mut Interp, style: DiagStyle) {
        if self.opts.persona == Persona::Native && !crate::persona::oracle_mode(self.host.as_ref())
        {
            interp.track_listfile_digests();
        }
        self.profiling.attach(interp);
        if style == DiagStyle::Rich {
            let rich = rich_options(self.host.as_ref());
            interp.add_session_data(rich);
            interp.set_rich_diagnostics(rich);
        }
    }

    fn check_source(&self) -> Result<(), Exit> {
        let host = self.host.as_ref();
        let name = String::from_utf8_lossy(&self.list_file);
        if is_file(host, &self.src.join(name.as_ref())) {
            return Ok(());
        }
        let problem = if is_dir(host, &self.src) {
            format!("does not appear to contain {name}")
        } else {
            "does not exist".into()
        };
        let hint = if self.opts.persona == crate::persona::Persona::Native {
            "Specify --help for usage."
        } else {
            "Specify --help for usage, or press the help button on the CMake GUI."
        };
        let profile_hint =
            if self.opts.extensions.bare_profile_arg.as_deref() == Some(self.src.as_path()) {
                "\nHint: pass a profile output directory with --profile=<dir>."
            } else {
                ""
            };
        Err(Exit::Message(format!(
            "The source directory \"{}\" {problem}.\n{hint}{profile_hint}",
            path::from_native_cmake(&self.src)
        )))
    }

    fn configure(
        &self,
        runtime: &mut wefti_commands::ConfigureRuntime,
        interp: &mut Interp,
        has_cache: bool,
        start: Duration,
        preloads: Preloads,
        selection: &wefti_commands::ConfigureSelection,
    ) -> Result<Configured, Exit> {
        let phase_host = self.phase_host(interp);
        let host = phase_host.as_ref();
        // The system module loads the toolchain when project() starts platform setup.
        cache_setup::apply_environment_defaults(host, interp.cx().cache(), has_cache);
        wefti_instrument::query::clear_generated_queries(host, &self.bin).map_err(Exit::message)?;
        if host
            .env_get(b"CTEST_USE_INSTRUMENTATION")
            .is_some_and(|value| is_on(&value))
        {
            use wefti_instrument::{DATA_VERSION, InstrumentOption, Query};
            let mut query = Query {
                version: DATA_VERSION,
                callbacks: Vec::new(),
                hooks: Vec::new(),
                options: vec![
                    InstrumentOption::CdashSubmit,
                    InstrumentOption::DynamicSystemInformation,
                ],
            };
            if host
                .env_get(b"CTEST_USE_VERBOSE_INSTRUMENTATION")
                .is_some_and(|value| is_on(&value))
            {
                query.options.push(InstrumentOption::CdashVerbose);
            }
            wefti_instrument::query::write_generated_query(host, &self.bin, &query)
                .map_err(Exit::message)?;
        }
        self.add_setup_files(interp, &preloads);
        if preloads.exit_code == 0
            && !self.cache_parse_error
            && let Some(noop) = self
                .profiling
                .measure(host, ProfilePhase::Eval, || self.try_noop(interp, host))
        {
            if self.show_status() {
                let elapsed = host.monotonic().saturating_sub(start);
                options::out(
                    host,
                    &format!("-- Configuring done ({:.1}s)\n", elapsed.as_secs_f64()),
                );
            }
            return Ok(Configured {
                queries: Vec::new(),
                sample: false,
                noop: Some(noop),
            });
        }
        // Only a query that exists before evaluation needs the initial system sample.
        // A no-op hit returns above, so it never spawns a sampling process.
        let sample_before = wefti_instrument::query::read_queries(host, &self.bin)
            .is_ok_and(|queries| crate::sample_instrumentation(&queries));
        let mut configure_step = crate::InstrumentationStep::start(host, sample_before);
        let result = self.profiling.measure(host, ProfilePhase::Eval, || {
            self.profiling.measure_listfile(
                host,
                &self.src.join(path::to_native(&self.list_file)),
                || runtime.run(interp, &[]),
            )
        });
        if selection.changed() {
            return Err(Exit::Code(1));
        }
        // A target with the reserved name `codegen` or a bad cache record fails a
        // configure step whose listfiles succeeded.
        let incomplete = result.exit_code == 0
            && (wefti_resolve::validate_codegen_name(interp.cx().project(), host).is_err()
                || self.cache_parse_error);
        if incomplete && self.show_status() {
            options::out(host, "-- Configuring incomplete, errors occurred!\n");
        }
        let exit_code = if incomplete {
            1
        } else if result.exit_code == 0 {
            preloads.exit_code
        } else {
            result.exit_code
        };
        // Ninja first adds the editor to the cache after the listfiles run.
        if interp
            .cx()
            .project()
            .generator
            .is_some_and(GeneratorKind::is_ninja)
        {
            cache_setup::initialize_cache_editor(&mut interp.cx(), host);
        }
        let directories = interp.cx().project().dirs().count();
        cache::insert_internal(
            interp.cx().cache(),
            b"CMAKE_NUMBER_OF_MAKEFILES",
            directories.to_string().into(),
            "number of local generators",
        );
        let cache_result = cache::save(host, &self.bin, interp.cx().cache());
        if let Err(error) = cache_result {
            emit_cli_error(host, format!("Could not write CMakeCache.txt: {error}"));
            if exit_code == 0 {
                return Err(Exit::Code(1));
            }
        }
        let queries =
            wefti_instrument::query::read_queries(host, &self.bin).map_err(Exit::message)?;
        let sample = crate::sample_instrumentation(&queries);
        if !sample {
            configure_step.before = None;
        } else if configure_step.before.is_none() {
            // A script query that requests dynamic information appeared during evaluation.
            configure_step.before = Some(wefti_instrument::snippet::SystemSample::collect(host));
        }
        if !queries.is_empty() {
            configure_step
                .record(
                    host,
                    &self.bin,
                    self.argv,
                    wefti_instrument::SnippetRole::Configure,
                    &crate::CommandExit::Code(exit_code),
                )
                .map_err(Exit::message)?;
        }
        if result.exit_code == 0 && !incomplete && self.show_status() {
            let elapsed = host.monotonic().saturating_sub(start);
            options::out(
                host,
                &format!("-- Configuring done ({:.1}s)\n", elapsed.as_secs_f64()),
            );
        }
        if exit_code != 0 {
            if let Err(error) = wefti_gen_common::fileapi::write_error_replies(
                interp.cx().project(),
                host,
                &self.bin,
            ) {
                emit_cli_error(host, error.to_string());
            }
            self.list_cache(interp);
            return Err(Exit::Code(exit_code));
        }
        Ok(Configured {
            queries,
            sample,
            noop: None,
        })
    }

    /// Return `true` if this configure may use the no-op record (R0).
    ///
    /// R0 needs the Native persona, incremental evaluation, and no option that
    /// observes the evaluation or the generation: the oracle mode, `--fresh`,
    /// `--graphviz`, `-L`, `-N`, `--sarif-output`, SARIF export, `--debugger`,
    /// `--trace`, command profiling, instrumentation, `WEFTI_NOOP=0`, `WEFTI_REPLAY=0`, and
    /// `WEFTI_NO_INCREMENTAL=1` turn it off. A command-line variable that the project
    /// never reads also turns it off when the unused variable warning is on: only a
    /// run of the listfiles knows which variables they read.
    fn noop_allowed(&self, interp: &mut Interp, host: &dyn Host) -> bool {
        let env_is = |name: &[u8], value: &[u8]| host.env_get(name).is_some_and(|v| v == value);
        let opts = &self.opts;
        let selected = opts.persona == Persona::Native
            && !crate::persona::oracle_mode(host)
            && interp.cx().services().speed.incremental
            && !env_is(b"WEFTI_NOOP", b"0")
            && !env_is(b"WEFTI_REPLAY", b"0")
            && !env_is(b"WEFTI_NO_INCREMENTAL", b"1")
            && !opts.fresh
            && !opts.view
            && opts.graphviz.is_none()
            && opts.list_cache.is_none()
            && opts.sarif.is_none()
            && !opts.debugger
            && opts.trace.is_none()
            && opts.profile_output.is_none()
            && !self.profiling.observes_commands()
            && !host
                .env_get(b"CTEST_USE_INSTRUMENTATION")
                .is_some_and(|value| is_on(&value));
        if !selected {
            return false;
        }
        let (sarif, unused_off) = {
            let mut cx = interp.cx();
            let sarif = cx
                .cache()
                .get(b"CMAKE_EXPORT_SARIF")
                .is_some_and(|entry| is_on(&entry.value));
            let unused_off = cx.diag_state().get(wefti_diag::DiagCategory::UnusedCli)
                == wefti_diag::DiagAction::Ignore;
            (sarif, unused_off)
        };
        !sarif
            && (unused_off || interp.unread_variables().next().is_none())
            && wefti_instrument::query::read_queries(host, &self.bin)
                .is_ok_and(|queries| queries.is_empty())
    }

    /// Check the no-op record (R0) before the listfiles run.
    ///
    /// On a hit whose generation sidecar (F0) also holds, write the recorded files,
    /// complete the skipped generation, write the recorded configure text, and
    /// return the text of the skipped generation. Neither the listfiles nor the
    /// generation run, and `CMakeCache.txt` already holds the cache. On a miss,
    /// return `None`: the normal configure runs, and it writes the same files.
    fn try_noop(&self, interp: &mut Interp, host: &dyn Host) -> Option<NoopConfigure> {
        if !self.noop_allowed(interp, host) {
            return None;
        }
        let file = self.bin.join(wefti_eval::journal::NOOP_FILE);
        let bytes = self
            .host
            .read(
                &file,
                wefti_host::ReadRange::All {
                    limit: MAX_NOOP_BYTES,
                },
            )
            .ok()?;
        let wefti_eval::journal::NoopCheck::Hit(hit) =
            interp.check_noop_configure_stamps(&self.src, &self.bin, &bytes)
        else {
            return None;
        };
        let digests = hit.generation()?.clone();
        host.release_cache();
        if !cache::is_saved(host, &self.bin, interp.cx().cache()) {
            return None;
        }
        let gate = crate::generate::skip::Gate::new(host, &self.opts, true, false);
        let candidate = crate::generate::skip::noop_candidate(
            interp, host, &self.bin, &self.src, &digests, gate,
        )
        .ok()?;
        if !interp.noop_queries_hold(&hit) {
            return None;
        }
        crate::generate::skip::check_noop_queries(host, &candidate).ok()?;
        interp.apply_noop_writes(&hit).ok()?;
        let generation_output =
            crate::generate::skip::apply_noop(host, &self.bin, candidate).ok()?;
        interp.write_noop_output(&hit);
        if host
            .env_get(b"WEFTI_MEASURE_REPLAY")
            .is_some_and(|value| value == "1")
        {
            let report = self.bin.join("CMakeFiles/wefti/noop-result.v1.json");
            let _ = host.write(
                &report,
                b"{\"check\":\"hit\",\"record\":\"kept\",\"version\":1}",
                WriteMode::TruncateRegular,
            );
        }
        Some(NoopConfigure { generation_output })
    }

    /// Write the configure receipt (`why.v1.json`) of a Native configure.
    fn write_receipt(
        &self,
        interp: &mut Interp,
        host: &dyn Host,
        mode: receipt::Mode,
        f0: &'static str,
    ) {
        if self.opts.persona != Persona::Native || crate::persona::oracle_mode(host) {
            return;
        }
        let (project, listfile_digests) = interp.receipt_inputs();
        let listfiles = (mode != receipt::Mode::Noop).then(|| receipt::project_listfiles(project));
        receipt::write(
            host,
            &receipt::Facts {
                argv: self.argv,
                source: &self.src,
                binary: &self.bin,
                cache: &project.cache,
                listfiles,
                listfile_digests,
                mode,
                f0,
            },
        );
    }

    fn generate(
        &self,
        interp: &mut Interp,
        configured: Configured,
        results: &mut Vec<Value>,
    ) -> Result<(), Exit> {
        let phase_host = self.phase_host(interp);
        let host = phase_host.as_ref();
        let phases = self.profiling.phases();
        let _span = phases.start(host, ProfilePhase::Generate);
        let Configured {
            queries,
            sample,
            noop,
        } = configured;
        if let Some(noop) = noop {
            let show_status = self.show_status();
            let start = host.monotonic();
            for (stream, text) in &noop.generation_output {
                host.write_out(*stream, text);
            }
            if show_status {
                let elapsed = host.monotonic().saturating_sub(start);
                options::out(
                    host,
                    &format!("-- Generating done ({:.1}s)\n", elapsed.as_secs_f64()),
                );
            }
            self.drift.generated(interp.cx().cache());
            self.write_receipt(interp, host, receipt::Mode::Noop, "noop");
            if show_status {
                options::out(
                    host,
                    &format!(
                        "-- Build files have been written to: {}\n",
                        path::from_native_cmake(&self.bin)
                    ),
                );
            }
            return Ok(());
        }
        if let Some(graph) = &self.opts.graphviz {
            write_graphviz(Arc::clone(&phase_host), graph, interp)?;
        }
        let show_status = self.show_status();
        if self.opts.debug_output && show_status {
            options::out(
                host,
                &format!(
                    "-- Generating {}\n   Called from: [1]\t{}\n",
                    path::from_native_cmake(&self.bin),
                    path::from_native_cmake(&self.src.join("CMakeLists.txt"))
                ),
            );
        }
        if let Some(message) = diagnostics::unsupported_config_variable(interp) {
            host.write_out(Stream::Stderr, message.as_bytes());
            generation_failed(host);
            return Err(Exit::Code(1));
        }
        let start = host.monotonic();
        let generate_step = crate::InstrumentationStep::start(host, sample);
        let incremental = interp.cx().services().speed.incremental;
        let gate =
            crate::generate::skip::Gate::new(host, &self.opts, incremental, !queries.is_empty());
        let result = crate::generate::run(
            interp,
            host,
            &self.bin,
            &queries,
            self.opts.persona,
            Some(&self.prior_compdb),
            (gate, phases),
        );
        use crate::generate::Outcome;
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(failure) => {
                if let crate::generate::Failure::Message(message) = failure {
                    if message.starts_with("CMake Error ") || message.starts_with("CMake Error:") {
                        host.write_out(Stream::Stderr, message.as_bytes());
                        if !message.ends_with('\n') {
                            host.write_out(Stream::Stderr, b"\n");
                        }
                    } else {
                        emit_cli_error(host, message);
                    }
                }
                generation_failed(host);
                return Err(Exit::Code(1));
            }
        };
        let elapsed = host.monotonic().saturating_sub(start);
        if !matches!(outcome, Outcome::Unsupported) && show_status {
            options::out(
                host,
                &format!("-- Generating done ({:.1}s)\n", elapsed.as_secs_f64()),
            );
        }
        let generated = matches!(outcome, Outcome::Complete(_) | Outcome::Skipped(_));
        let f0_decision = match &outcome {
            Outcome::Skipped(kind) => kind.as_str(),
            _ => "full",
        };
        let allow_unused_hints = self.opts.persona == Persona::Native
            && !crate::persona::oracle_mode(host)
            && !self.opts.view
            && self.opts.list_cache.is_none()
            && !host
                .env_get(b"WEFTI_NO_HINTS")
                .is_some_and(|value| value.as_slice() == b"1");
        if unused_cli::report(host, interp, results, allow_unused_hints)
            || matches!(outcome, Outcome::DeferredError)
        {
            generation_failed(host);
            return Err(Exit::Code(1));
        }
        if generated && !queries.is_empty() {
            generate_step
                .record(
                    host,
                    &self.bin,
                    self.argv,
                    wefti_instrument::SnippetRole::Generate,
                    &crate::CommandExit::Code(0),
                )
                .map_err(Exit::message)?;
        }
        cache::save(host, &self.bin, interp.cx().cache())
            .map_err(|err| Exit::Message(format!("Could not write CMakeCache.txt: {err}")))?;
        if let Outcome::Complete(Some(pending)) = outcome {
            self.profiling.measure(host, ProfilePhase::F0Record, || {
                crate::generate::skip::publish(host, &self.bin, *pending);
            });
        }
        if generated {
            self.drift.generated(interp.cx().cache());
            let mode = if interp.cx().services().speed.incremental {
                receipt::Mode::Incremental
            } else {
                receipt::Mode::Full
            };
            self.write_receipt(interp, host, mode, f0_decision);
        }
        if generated && !queries.is_empty() {
            wefti_instrument::hooks::run_hook(
                host,
                &self.bin,
                wefti_instrument::Hook::PostGenerate,
            )
            .map_err(Exit::message)?;
        }
        if generated && show_status {
            options::out(
                host,
                &format!(
                    "-- Build files have been written to: {}\n",
                    path::from_native_cmake(&self.bin)
                ),
            );
        }
        self.list_cache(interp);
        Ok(())
    }

    /// Return the host of the evaluator if it adds no audit layer, else the
    /// session host.
    ///
    /// The evaluator host can cache queries. The configure and generate steps
    /// must then write through it, so that it never gives an old answer for a
    /// file that they write, such as `CMakeCache.txt`. A strict hermetic host
    /// audits the evaluation only, so these steps keep the session host there.
    fn phase_host(&self, interp: &mut Interp) -> Arc<dyn Host> {
        let cx = interp.cx();
        if cx.services().speed.hermetic == wefti_eval::HermeticMode::Off {
            cx.host_arc()
        } else {
            Arc::clone(&self.host)
        }
    }

    fn show_status(&self) -> bool {
        self.opts
            .log_level
            .is_none_or(|level| level >= wefti_eval::LogLevel::Status)
    }

    fn list_cache(&self, interp: &mut Interp) {
        if let Some(list) = &self.opts.list_cache {
            list_cache(self.host.as_ref(), interp, list);
        }
    }

    fn write_sarif(
        &self,
        interp: &mut Interp,
        preloads: Vec<Value>,
        start: FileTime,
        exit_code: i32,
    ) -> Result<(), Exit> {
        let host = self.host.as_ref();
        let default = self.bin.join(".cmake/sarif");
        let default_output;
        let output = match &self.opts.sarif {
            Some(path) => path,
            None if interp
                .cx()
                .cache()
                .get(b"CMAKE_EXPORT_SARIF")
                .is_some_and(|entry| is_on(&entry.value)) =>
            {
                host.create_dir_all(&default).map_err(Exit::message)?;
                default_output = default.join("cmake.sarif");
                &default_output
            }
            None => return Ok(()),
        };
        let command = self
            .argv
            .first()
            .filter(|argument| path::to_native(argument).is_absolute())
            .cloned()
            .unwrap_or_else(|| interp.cx().var_or_empty(b"CMAKE_COMMAND"));
        let invocation = crate::sarif::Invocation {
            arguments: self.argv,
            command: &command,
            start,
            exit_code,
            directories: Some((&self.src, &self.bin)),
        };
        if crate::sarif::write(host, output, interp, preloads, invocation) {
            Ok(())
        } else {
            Err(Exit::Code(1))
        }
    }
}

/// Select the source and build directories from `-S`, `-B`, and the positional paths,
/// in command-line order, as CMake 4.5.1 does.
///
/// A positional path that holds `CMakeLists.txt` is the source directory. When no
/// build directory is known yet, it also makes the current directory the build
/// directory. A positional path without `CMakeLists.txt` or `CMakeCache.txt` fills
/// the directory that is not known yet. When both are known, it is an extra path.
///
/// A replaced source directory gets an "Ignoring extra path" warning at once, with its
/// full path. The last extra path gets the warning at the end, as written. A replaced
/// build directory gets no warning.
fn resolve_directories(
    host: &dyn Host,
    args: &[DirectoryArg],
    bare_profile_arg: Option<&Path>,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let cwd = host.initial_cwd();
    let mut source: Option<&Path> = None;
    let mut binary: Option<&Path> = None;
    // The source comes from a build tree (its `CMAKE_HOME_DIRECTORY`).
    let mut source_from_cache = None;
    // The current directory is the build directory until `-B` names another one.
    let mut binary_is_cwd = false;
    let mut replaced = Vec::new();
    let mut extra: Option<(&Path, &[u8])> = None;
    for arg in args {
        match arg {
            DirectoryArg::Source(path) => {
                replace_source(&mut source, &mut replaced, path.as_path());
            }
            DirectoryArg::Binary(path) => binary = Some(path.as_path()),
            DirectoryArg::Positional(pos, raw) => {
                let path = match pos.file_name().and_then(|name| name.to_str()) {
                    Some("CMakeCache.txt" | "CMakeLists.txt") => pos.parent().unwrap_or(pos),
                    _ => pos.as_path(),
                };
                if is_file(host, &path.join("CMakeCache.txt")) {
                    binary = Some(path);
                    source_from_cache = Some(path);
                } else if is_file(host, &path.join("CMakeLists.txt")) {
                    replace_source(&mut source, &mut replaced, path);
                    binary_is_cwd |= binary.is_none();
                } else {
                    let exists = host.metadata(pos, Follow::Yes).is_ok();
                    let has_source = source.is_some() || source_from_cache.is_some();
                    let has_binary = binary.is_some() || binary_is_cwd;
                    match (has_source, has_binary) {
                        (false, false) => {
                            replace_source(&mut source, &mut replaced, path);
                            binary_is_cwd = true;
                            if exists {
                                extra = Some((path, raw.as_slice()));
                            }
                        }
                        (true, false) => binary = Some(path),
                        (false, true) if exists => replace_source(&mut source, &mut replaced, path),
                        (false, true) => {
                            replace_source(&mut source, &mut replaced, cwd.as_path());
                            extra = Some((path, raw.as_slice()));
                        }
                        (true, true) => extra = Some((path, raw.as_slice())),
                    }
                }
            }
        }
    }
    let warn = |path: &Path, rendered: BString| {
        let profile_hint = if bare_profile_arg == Some(path) {
            "\n\n  Hint: pass a profile output directory with --profile=<dir>."
        } else {
            ""
        };
        options::warn(
            host,
            &format!("Ignoring extra path from command line:\n\n   \"{rendered}\"{profile_hint}"),
        );
    };
    for path in replaced {
        warn(path, render_ignored_path(path));
    }
    if let Some((path, raw)) = extra {
        warn(path, BString::from(raw));
    }
    // A later -B replaces the build directory but keeps the source of the
    // positional build tree. The caller loads the final cache separately.
    let source = source.map(Path::to_path_buf).or_else(|| {
        let previous = source_from_cache.filter(|path| Some(*path) != binary)?;
        let saved = cache::load(host, previous).ok()?;
        saved
            .get(HOME_DIR)
            .map(|entry| path::to_native(&entry.value))
    });
    (source, binary.map(Path::to_path_buf))
}

/// Set the source directory to `path`. Keep a different previous source directory for
/// the "Ignoring extra path" warning.
fn replace_source<'p>(source: &mut Option<&'p Path>, replaced: &mut Vec<&'p Path>, path: &'p Path) {
    if let Some(old) = source.replace(path)
        && old != path
    {
        replaced.push(old);
    }
}

fn render_ignored_path(path: &Path) -> BString {
    let raw = path::from_native(path);
    if cfg!(windows)
        || matches!(
            raw.as_slice(),
            [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic()
        )
        || raw.starts_with(b"\\\\?\\")
    {
        wefti_base::path_lex::cmake_style_windows(&raw)
    } else {
        raw
    }
}

fn set_directory_vars(interp: &mut Interp, src: &Path, bin: &Path) {
    let mut cx = interp.cx();
    let source = path::from_native_cmake(src);
    let binary = path::from_native_cmake(bin);
    cx.set_var(b"CMAKE_SOURCE_DIR", source.clone());
    cx.set_var(b"CMAKE_CURRENT_SOURCE_DIR", source);
    cx.set_var(b"CMAKE_BINARY_DIR", binary.clone());
    cx.set_var(b"CMAKE_CURRENT_BINARY_DIR", binary);
}

/// Remove the non-`STATIC` cache entries that the `-U` glob `pattern` matches.
pub(crate) fn remove_cache_glob(cache: &mut Cache, pattern: &[u8]) {
    let pattern = CacheGlob::new(pattern);
    let names: Vec<_> = cache
        .iter()
        .filter(|(name, entry)| entry.ty != CacheType::Static && pattern.matches(name))
        .map(|(name, _)| name.clone())
        .collect();
    for name in &names {
        cache.remove(name);
    }
}

/// Remove the non-`STATIC` cache entries that `pattern` matches and return
/// their names.
fn remove_entries(
    interp: &mut Interp,
    pattern: &CacheGlob,
    tracked: &mut BTreeSet<BString>,
) -> Vec<BString> {
    let mut cx = interp.cx();
    let names: Vec<_> = cx
        .cache()
        .iter()
        .filter(|(name, entry)| entry.ty != CacheType::Static && pattern.matches(name))
        .map(|(name, _)| name.clone())
        .collect();
    for name in &names {
        cx.cache().remove(name);
        tracked.remove(name);
    }
    interp.untrack_variable_reads(names.iter().cloned());
    names
}

fn list_cache(host: &dyn Host, interp: &mut Interp, list: &options::ListCache) {
    let mut cx = interp.cx();
    let filter = list
        .pattern
        .as_ref()
        .and_then(|pattern| cx.regex(pattern).ok());
    let mut budget = cx.limits().regex_steps;
    let mut out = BString::from("-- Cache values\n");
    for (name, entry) in cache::sorted(cx.cache()) {
        if matches!(
            entry.ty,
            CacheType::Internal | CacheType::Uninitialized | CacheType::Static
        ) || (!list.advanced && entry.advanced)
            || filter.as_ref().is_some_and(|r| {
                !r.find_at(name, 0, Default::default(), &mut budget)
                    .is_ok_and(|m| m.is_some())
            })
        {
            continue;
        }
        if list.help {
            out.extend_from_slice(b"// ");
            out.extend_from_slice(&entry.help);
            out.push(b'\n');
        }
        out.extend_from_slice(name);
        out.extend_from_slice(format!(":{}=", entry.ty.as_str()).as_bytes());
        out.extend_from_slice(&entry.value);
        out.push(b'\n');
        if list.help {
            out.push(b'\n');
        }
    }
    host.write_out(Stream::Stdout, &out);
}

/// Rich diagnostic settings for standard error on `host`.
pub(crate) fn rich_options(host: &dyn Host) -> wefti_diag::rich::RichOptions {
    wefti_diag::rich::RichOptions {
        color: resolve_rich_color(host, host.is_terminal(Stream::Stderr), DiagStyle::Rich),
        terminal_width: rich_width(host),
        ..wefti_diag::rich::RichOptions::default()
    }
}

pub(crate) fn is_file(host: &dyn Host, path: &Path) -> bool {
    host.metadata(path, Follow::Yes)
        .is_ok_and(|meta| meta.kind == FileKind::File)
}

pub(crate) fn is_dir(host: &dyn Host, path: &Path) -> bool {
    host.metadata(path, Follow::Yes)
        .is_ok_and(|meta| meta.kind == FileKind::Dir)
}

fn generation_failed(host: &dyn Host) {
    host.write_out(
        Stream::Stderr,
        b"CMake Generate step failed.  Build files cannot be regenerated correctly.\n",
    );
}

fn error(host: &dyn Host, message: String) -> i32 {
    emit_cli_error(host, message);
    1
}

#[cfg(test)]
#[test]
fn failed_configure_publishes_a_file_api_error_index() -> wefti_host::HostResult<()> {
    use std::sync::Arc;
    use wefti_host::{PureHost, WriteMode};

    let work = Path::new(if cfg!(windows) { "C:/work" } else { "/work" });
    let host = Arc::new(PureHost::new(work.into(), work.join("bin/cmake")));
    host.seed_file(
        &work.join("CMakeLists.txt"),
        br#"
cmake_minimum_required(VERSION 4.5)
project(Failure NONE)
message(FATAL_ERROR "Cannot configure this project.")
"#,
    )?;
    let root = work.join("data");
    host.seed_file(&root.join("Modules/CMakeDetermineSystem.cmake"), b"")?;
    host.env_set(
        b"WEFTI_VENDORED_DATA_ROOT",
        Some(&wefti_host::path::from_native_cmake(&root)),
    );
    let api = work.join("build/.cmake/api/v1");
    let query = api.join("query");
    host.create_dir_all(&query)?;
    host.write(&query.join("configureLog-v1"), b"", WriteMode::CreateNew)?;

    let argv = ["cmake", "-S", ".", "-B", "build", "-G", "Unix Makefiles"].map(BString::from);
    assert_eq!(crate::run(&argv, host.clone()), 1);
    assert!(
        host.read_dir(&api.join("reply"))?
            .iter()
            .any(|entry| entry.name.starts_with(b"error-"))
    );
    Ok(())
}

#[cfg(test)]
#[test]
fn repeated_source_reports_normalized_path_and_extra_path_keeps_raw_spelling() {
    use wefti_host::PureHost;

    let host = PureHost::default();
    let args = [
        BString::from("-S"),
        BString::from("/work/a/../old"),
        BString::from("-S"),
        BString::from("/work/new"),
        BString::from("-B"),
        BString::from("/work/build"),
        BString::from("/extra/path/"),
    ];
    let options::ParseResult::Run(opts) =
        options::parse(&args, crate::persona::Persona::Compat, &host)
    else {
        panic!("expected option parse to succeed");
    };
    let (src, bin) = resolve_directories(&host, &opts.directories, None);
    assert_eq!(src.as_deref(), Some(Path::new("/work/new")));
    assert_eq!(bin.as_deref(), Some(Path::new("/work/build")));
    let stderr = String::from_utf8_lossy(&host.stream_bytes(Stream::Stderr)).into_owned();
    assert!(
        stderr.contains("   \"/work/old\""),
        "repeated -S should report normalized path:\n{stderr}"
    );
    assert!(
        !stderr.contains("/work/a/../old"),
        "repeated -S should not leak unnormalized spelling:\n{stderr}"
    );
    assert!(
        stderr.contains("   \"/extra/path/\""),
        "extra positional operand should preserve raw spelling:\n{stderr}"
    );
}

/// Each row is a command line from a CMake 4.5.1 oracle run in `/work`, with the
/// source and build directories that the oracle used and its "Ignoring extra path"
/// warnings in order. `None` is the current directory as the build directory.
#[cfg(all(test, unix))]
#[test]
fn positional_paths_follow_cmake_directory_selection() {
    use wefti_host::PureHost;

    type PathCase<'a> = (&'a [&'a str], &'a str, Option<&'a str>, &'a [&'a str]);
    let rows: &[PathCase<'_>] = &[
        (&["src", "extra"], "/work/src", None, &["extra"]),
        (&["src", "extra/"], "/work/src", None, &["extra/"]),
        (&["src", "nonexist"], "/work/src", None, &["nonexist"]),
        (
            &["-S", "src", "extra"],
            "/work/src",
            Some("/work/extra"),
            &[],
        ),
        (
            &["-S", "src", "extra", "extra2"],
            "/work/src",
            Some("/work/extra"),
            &["extra2"],
        ),
        (
            &["-S", "src", "nonexist"],
            "/work/src",
            Some("/work/nonexist"),
            &[],
        ),
        (
            &["-B", "extra", "src", "extra2"],
            "/work/src",
            Some("/work/extra"),
            &["extra2"],
        ),
        (
            &["extra", "src"],
            "/work/src",
            None,
            &["/work/extra", "extra"],
        ),
        (
            &["extra/", "src"],
            "/work/src",
            None,
            &["/work/extra", "extra/"],
        ),
        (&["extra", "extra2"], "/work/extra", None, &["extra2"]),
        (
            &["extra", "-S", "src"],
            "/work/src",
            None,
            &["/work/extra", "extra"],
        ),
        (
            &["extra2", "extra", "-S", "src"],
            "/work/src",
            None,
            &["/work/extra2", "extra"],
        ),
        (&["src/", "src2"], "/work/src2", None, &["/work/src"]),
        (&["src", "-S", "src2"], "/work/src2", None, &["/work/src"]),
        (
            &["-S", "src2", "src", "extra"],
            "/work/src",
            None,
            &["/work/src2", "extra"],
        ),
        (
            &["-B", "extra2", "extra"],
            "/work/extra",
            Some("/work/extra2"),
            &[],
        ),
        (
            &["-B", "b", "extra", "src", "src2"],
            "/work/src2",
            Some("/work/b"),
            &["/work/extra", "/work/src"],
        ),
        (&["nonexist"], "/work/nonexist", None, &[]),
        (
            &["-B", "b", "nonexist"],
            "/work",
            Some("/work/b"),
            &["nonexist"],
        ),
        (
            &["-B", "b", "-B", "extra", "-S", "src"],
            "/work/src",
            Some("/work/extra"),
            &[],
        ),
        (
            &["-S", "src", "-S", "src2", "-S", "src", "-B", "b"],
            "/work/src",
            Some("/work/b"),
            &["/work/src", "/work/src2"],
        ),
        (
            &["-B", "b", "-S", "src", "extra", "extra"],
            "/work/src",
            Some("/work/b"),
            &["extra"],
        ),
        (&["src", "src"], "/work/src", None, &[]),
        (
            &["src", "-B", "extra", "extra2"],
            "/work/src",
            Some("/work/extra"),
            &["extra2"],
        ),
    ];
    for (argv, source, binary, warnings) in rows {
        let host = PureHost::default();
        for dir in ["/work/extra", "/work/extra2", "/work/b"] {
            host.create_dir_all(Path::new(dir)).unwrap();
        }
        for dir in ["/work/src", "/work/src2"] {
            host.seed_file(&Path::new(dir).join("CMakeLists.txt"), b"project(P NONE)\n")
                .unwrap();
        }
        let args: Vec<BString> = argv.iter().map(|arg| BString::from(*arg)).collect();
        let options::ParseResult::Run(opts) =
            options::parse(&args, crate::persona::Persona::Compat, &host)
        else {
            panic!("{argv:?}: expected option parse to succeed");
        };
        let (src, bin) = resolve_directories(&host, &opts.directories, None);
        assert_eq!(src.as_deref(), Some(Path::new(source)), "{argv:?}");
        assert_eq!(bin.as_deref(), binary.map(Path::new), "{argv:?}");
        let stderr = String::from_utf8_lossy(&host.stream_bytes(Stream::Stderr)).into_owned();
        let reported: Vec<&str> = stderr
            .lines()
            .filter_map(|line| line.strip_prefix("   \"")?.strip_suffix('"'))
            .collect();
        assert_eq!(reported, *warnings, "{argv:?}:\n{stderr}");
    }
}

#[cfg(all(test, unix))]
#[test]
fn the_last_build_directory_wins_and_a_cached_source_survives() {
    let host = wefti_host::PureHost::default();
    host.seed_file(
        Path::new("/work/cached/CMakeCache.txt"),
        b"CMAKE_HOME_DIRECTORY:INTERNAL=/work/src\n",
    )
    .unwrap();
    for (argv, src, bin) in [
        (["-B", "new", "cached"], None, "/work/cached"),
        (["-B", "new", "cached/CMakeCache.txt"], None, "/work/cached"),
        (["cached", "-B", "new"], Some("/work/src"), "/work/new"),
    ] {
        let args = argv.map(BString::from);
        let options::ParseResult::Run(opts) =
            options::parse(&args, crate::persona::Persona::Compat, &host)
        else {
            panic!("expected valid arguments");
        };
        let (source, binary) = resolve_directories(&host, &opts.directories, None);
        assert_eq!(source.as_deref(), src.map(Path::new), "{argv:?}");
        assert_eq!(binary.as_deref(), Some(Path::new(bin)), "{argv:?}");
    }
}
