// SPDX-License-Identifier: MIT OR Apache-2.0

//! Native `wefti sbom` command and configured project inputs.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use wefti_api::{FIND_TRACE_MAX_BYTES, FIND_TRACE_PATH, FindTraceDocument};
use wefti_base::{BString, parse_source_date_epoch};
use wefti_buildinfo::{CacheRecord, parse_cache};
use wefti_eval::find_trace::FindOutcome;
use wefti_fetch::{
    DeclaredEntry, GitEntry, LEGACY_LOCK_FILE_NAME, LOCK_FILE_NAME, LockEntry, LockFile,
    atomic_write,
};
use wefti_gen_common::sbom::{
    cyclonedx::render_cyclonedx,
    project::{Compiler, FetchDependency, FoundPackage, ProjectInventory, render_spdx},
};
use wefti_host::{FileKind, Follow, Host, Stream, path};
use wefti_json::{ParseBudget, ReadOptions, ToJson, Value, parse_bounded};
use wefti_store::Digest;

const USAGE: &str = "Usage: wefti sbom [<dir>] [--format spdx|cyclonedx] [--output <file>] [--source <src_dir>] [-h|--help]\n";
const CACHE_NAME: &str = "CMakeCache.txt";
const CACHE_LIMIT: u64 = 16 << 20;
const LOCK_LIMIT: u64 = 4 << 20;
const DIGEST_PATH: &str = "CMakeFiles/wefti/drift-digests-v1.json";
const DIGEST_LIMIT: u64 = 32 << 10;
const FETCH_STAMP_DIR: &str = "CMakeFiles/fc-stamp";
const FETCH_TMP_DIR: &str = "CMakeFiles/fc-tmp";
const MAX_FETCH_DIRS: usize = 4096;
const FETCH_INFO_LIMIT: u64 = 64 << 10;
const SUBBUILD_LIMIT: u64 = 1 << 20;
const GIT_REF_LIMIT: u64 = 4 << 10;
const PACKED_REFS_LIMIT: u64 = 1 << 20;
pub(crate) const JSON_OPTIONS: ReadOptions = ReadOptions {
    allow_comments: false,
    dup_keys_last_wins: false,
};

#[derive(Clone, Copy, Default)]
enum Format {
    #[default]
    Spdx,
    CycloneDx,
}

#[derive(Default)]
struct Options {
    tree: TreeOptions,
    output: Option<BString>,
    format: Format,
}

#[derive(Default)]
pub(crate) struct TreeOptions {
    pub(crate) build: Option<BString>,
    pub(crate) source: Option<BString>,
}

pub(crate) fn option_value<'a>(
    args: &mut impl Iterator<Item = &'a BString>,
    error: &'static str,
) -> Result<&'a BString, &'static str> {
    args.next()
        .filter(|value| !value.is_empty() && !value.starts_with(b"-"))
        .ok_or(error)
}

impl Options {
    fn parse(args: &[BString]) -> Result<Option<Self>, &'static str> {
        let mut options = Self::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_slice() {
                b"-h" | b"--help" => return Ok(None),
                b"--source" => {
                    options.tree.source = Some(
                        option_value(&mut args, "Specify a source directory after --source.")?
                            .clone(),
                    );
                }
                b"--output" => {
                    options.output =
                        Some(option_value(&mut args, "Specify a file after --output.")?.clone());
                }
                b"--format" => {
                    options.format =
                        match option_value(&mut args, "Specify a format after --format.")?
                            .as_slice()
                        {
                            b"spdx" | b"spdx-3.0.1" => Format::Spdx,
                            b"cyclonedx" | b"cyclonedx-1.6" | b"cdx" => Format::CycloneDx,
                            _ => return Err("Use spdx or cyclonedx for --format."),
                        };
                }
                arg if !arg.starts_with(b"-")
                    && !arg.is_empty()
                    && options.tree.build.is_none() =>
                {
                    options.tree.build = Some(arg.into());
                }
                _ => return Err("Specify one build directory and use the options shown below."),
            }
        }
        Ok(Some(options))
    }
}

pub(crate) fn run(_argv0: Option<&BString>, args: &[BString], host: Arc<dyn Host>) -> i32 {
    let options = match Options::parse(args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            host.write_out(Stream::Stdout, USAGE.as_bytes());
            return 0;
        }
        Err(error) => {
            host.write_out(
                Stream::Stderr,
                format!("wefti sbom: {error}\n{USAGE}").as_bytes(),
            );
            return 2;
        }
    };
    match generate(host.as_ref(), &options) {
        Ok(()) => 0,
        Err(error) => {
            host.write_out(Stream::Stderr, format!("wefti sbom: {error}\n").as_bytes());
            1
        }
    }
}

fn generate(host: &dyn Host, options: &Options) -> Result<(), String> {
    let tree = ProjectTree::load(host, &options.tree)?;
    let cache_path = tree.build.join(CACHE_NAME);
    let name = tree.value(b"CMAKE_PROJECT_NAME").ok_or_else(|| {
        format!(
            "{} has no project name. Configure the project before generating an SBOM.",
            cache_path.display()
        )
    })?;
    let epoch = host
        .env_get(b"SOURCE_DATE_EPOCH")
        .map(|value| {
            parse_source_date_epoch(&value)
                .ok_or("Specify SOURCE_DATE_EPOCH as signed decimal seconds.")
        })
        .transpose()?;
    let mut lock = LockFile::default();
    for path in tree.lock_paths() {
        if let Some(file) = load_lock(host, &path)? {
            lock = file;
            break;
        }
    }
    let inventory = ProjectInventory {
        name: name.to_string(),
        version: tree
            .value(b"CMAKE_PROJECT_VERSION")
            .map(ToString::to_string),
        source_dir: path::from_native(&tree.source).to_string(),
        build_dir: path::from_native(&tree.build).to_string(),
        generator: tree.value(b"CMAKE_GENERATOR").map(ToString::to_string),
        dependencies: fetch_dependencies(&lock, &tree.populations(host)?),
        packages: tree.packages(host)?,
        compilers: tree.compilers(host)?,
        source_date_epoch: epoch,
    };
    let bytes = match options.format {
        Format::Spdx => render_spdx(&inventory),
        Format::CycloneDx => render_cyclonedx(&inventory),
    }
    .map_err(|error| error.to_string())?;
    if let Some(output) = &options.output {
        write_output(host, output, &bytes)?;
    } else {
        host.write_out(Stream::Stdout, &bytes);
    }
    Ok(())
}

fn write_output(host: &dyn Host, output: &[u8], bytes: &[u8]) -> Result<(), String> {
    let destination = host.initial_cwd().join(path::to_native(output));
    let mut ancestors: Vec<_> = destination.ancestors().collect();
    while let Some(part) = ancestors.pop() {
        let target = ancestors.is_empty();
        let expected = if target {
            FileKind::File
        } else {
            FileKind::Dir
        };
        match host.metadata_fresh(part, Follow::No) {
            Ok(meta) if meta.kind == expected => {}
            Ok(meta) if meta.kind == FileKind::Symlink => {
                return Err(format!(
                    "Output path contains a symbolic link at {}.",
                    part.display()
                ));
            }
            Ok(_) => return Err(format!("Invalid output path component {}.", part.display())),
            Err(error) if target && error.kind == ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Cannot inspect {}. {error}", part.display())),
        }
    }
    atomic_write(host, &destination, bytes).map_err(|error| error.to_string())
}

pub(crate) fn read_optional(
    host: &dyn Host,
    path: &Path,
    limit: u64,
) -> Result<Option<Vec<u8>>, String> {
    match host.read_regular(path, limit) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Cannot read {}. {error}", path.display())),
    }
}

pub(crate) fn load_lock(host: &dyn Host, path: &Path) -> Result<Option<LockFile>, String> {
    read_optional(host, path, LOCK_LIMIT)?
        .map(|bytes| {
            LockFile::parse(&bytes).map_err(|error| format!("{}: {error}", path.display()))
        })
        .transpose()
}

pub(crate) fn lock_names(lock: &LockFile) -> BTreeSet<String> {
    let json = ToJson::to_json(lock);
    json.get("entries")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(BTreeMap::keys)
        .map(ToString::to_string)
        .chain(lock.declared.keys().cloned())
        .collect()
}

/// The source that the last configure used for one FetchContent dependency.
///
/// The download step records it in `<name>-gitinfo.txt` or `<name>-urlinfo.txt`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Population {
    /// A Git checkout, with the commit of the checked-out source when it is known.
    Git {
        repository: String,
        commit: Option<String>,
    },
    /// An archive, with its SHA-256 digest when `URL_HASH` gave one.
    Archive {
        urls: Vec<String>,
        sha256: Option<String>,
    },
    /// `FETCHCONTENT_SOURCE_DIR_<NAME>` replaced the download with a local directory.
    Local,
}

impl Population {
    /// Return whether a lock entry describes the source that the build used.
    fn agrees_with(&self, entry: &LockEntry) -> bool {
        match (self, entry) {
            (Self::Git { repository, commit }, LockEntry::Git(locked)) => {
                GitEntry::same_repository(repository, &locked.repository)
                    && commit
                        .as_deref()
                        .is_none_or(|commit| commit.eq_ignore_ascii_case(&locked.commit))
            }
            (Self::Archive { urls, sha256 }, LockEntry::Url(locked)) => match sha256 {
                Some(sha256) => sha256.eq_ignore_ascii_case(&locked.sha256.to_hex()),
                None => *urls == locked.urls,
            },
            _ => false,
        }
    }

    /// Return whether the pins that `wefti add` declared hold for the build.
    fn agrees_with_declared(&self, declared: &DeclaredEntry) -> bool {
        let same = |pin: Option<&str>, used: Option<&str>| {
            pin.is_none_or(|pin| used.is_none_or(|used| used.eq_ignore_ascii_case(pin)))
        };
        match self {
            Self::Git { commit, .. } => {
                declared.sha256.is_none()
                    && same(declared.pinned_commit.as_deref(), commit.as_deref())
            }
            Self::Archive { sha256, .. } => {
                declared.pinned_commit.is_none()
                    && same(declared.sha256.as_deref(), sha256.as_deref())
            }
            Self::Local => false,
        }
    }
}

/// Return a source that is safe to publish: the source itself, or only its
/// scheme and host when it holds credentials.
fn public_source(source: &str) -> Option<String> {
    if LockEntry::is_portable_source(source) {
        Some(source.to_owned())
    } else {
        LockEntry::display_endpoint(source)
    }
}

fn fetch_dependencies(
    lock: &LockFile,
    populations: &BTreeMap<String, Population>,
) -> Vec<FetchDependency> {
    let mut names: BTreeMap<String, String> = lock_names(lock)
        .into_iter()
        .map(|name| (name.to_ascii_lowercase(), name))
        .collect();
    for name in populations.keys() {
        names.entry(name.clone()).or_insert_with(|| name.clone());
    }
    names
        .into_iter()
        .map(|(key, name)| {
            // The build record is the truth. Lock data that contradicts it is stale.
            let population = populations.get(&key);
            let declared = lock.declared.get(&key);
            let entry = lock
                .get(&name)
                .filter(|entry| population.is_none_or(|used| used.agrees_with(entry)));
            let mut dependency = FetchDependency {
                name: name.clone(),
                ..FetchDependency::default()
            };
            if let Some(declared) = declared {
                dependency.name.clone_from(&declared.name);
                dependency.spec = Some(declared.spec.clone());
                dependency.link_target.clone_from(&declared.link_target);
                if population.is_none_or(|used| used.agrees_with_declared(declared)) {
                    dependency.tag.clone_from(&declared.tag);
                    dependency.commit_sha.clone_from(&declared.pinned_commit);
                    dependency.sha256.clone_from(&declared.sha256);
                    if declared.sha256.is_some() && declared.spec.starts_with("https://") {
                        dependency.url = Some(declared.spec.clone());
                    }
                }
            }
            match entry {
                Some(LockEntry::Git(entry)) => {
                    dependency.url = Some(entry.repository.clone());
                    dependency.commit_sha = Some(entry.commit.to_ascii_lowercase());
                    dependency.tag = dependency.tag.or_else(|| entry.tag.clone());
                }
                Some(LockEntry::Url(entry)) => {
                    dependency.url = entry.urls.first().cloned();
                    dependency.sha256 = Some(entry.sha256.to_hex());
                    dependency.size = Some(entry.size);
                }
                None => {}
            }
            match population {
                Some(Population::Git { repository, commit }) => {
                    dependency.url = public_source(repository);
                    if let Some(commit) = commit {
                        dependency.commit_sha = Some(commit.clone());
                    }
                }
                Some(Population::Archive { urls, sha256 }) => {
                    dependency.url = urls.first().and_then(|url| public_source(url));
                    if let Some(sha256) = sha256 {
                        dependency.sha256 = Some(sha256.clone());
                    }
                }
                Some(Population::Local) | None => {}
            }
            let source = dependency.url.as_deref().or(dependency.spec.as_deref());
            dependency.purl =
                source.and_then(|source| github_purl(source, dependency.commit_sha.as_deref()));
            dependency
        })
        .collect()
}

fn github_purl(source: &str, commit: Option<&str>) -> Option<String> {
    let repository = [
        "https://github.com/",
        "http://github.com/",
        "ssh://github.com/",
        "github.com:",
        "gh:",
    ]
    .into_iter()
    .find_map(|prefix| source.strip_prefix(prefix))?;
    let (owner, rest) = repository.split_once('/')?;
    let repo = rest.split(['/', '@']).next()?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if ![owner, repo].into_iter().all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    }) {
        return None;
    }
    let mut purl = format!(
        "pkg:github/{}/{}",
        owner.to_ascii_lowercase(),
        repo.to_ascii_lowercase()
    );
    if let Some(commit) = commit {
        purl.push('@');
        purl.push_str(commit);
    }
    Some(purl)
}

pub(crate) struct ProjectTree {
    pub(crate) build: PathBuf,
    pub(crate) source: PathBuf,
    cache: BTreeMap<BString, CacheRecord>,
}

impl ProjectTree {
    pub(crate) fn load(host: &dyn Host, options: &TreeOptions) -> Result<Self, String> {
        let cwd = host.initial_cwd();
        let build = options.build.as_ref().map_or_else(
            || {
                let default = cwd.join("build");
                if host
                    .metadata(&default.join(CACHE_NAME), Follow::Yes)
                    .is_ok_and(|meta| meta.kind == FileKind::File)
                {
                    default
                } else {
                    cwd.clone()
                }
            },
            |value| super::resolve_cli_path(host, value),
        );
        let cache = read_optional(host, &build.join(CACHE_NAME), CACHE_LIMIT)?
            .map_or_else(BTreeMap::new, |bytes| parse_cache(&bytes));
        let source = options
            .source
            .as_ref()
            .or_else(|| {
                cache
                    .get(b"CMAKE_HOME_DIRECTORY".as_slice())
                    .map(|entry| &entry.value)
            })
            .filter(|value| !value.is_empty())
            .map_or(cwd, |value| super::resolve_cli_path(host, value));
        Ok(Self {
            build,
            source,
            cache,
        })
    }

    pub(crate) fn lock_paths(&self) -> impl Iterator<Item = PathBuf> + '_ {
        [LOCK_FILE_NAME, LEGACY_LOCK_FILE_NAME]
            .into_iter()
            .map(|name| self.source.join(name))
    }

    fn value(&self, key: &[u8]) -> Option<&BString> {
        self.cache
            .get(key)
            .map(|entry| &entry.value)
            .filter(|value| !value.is_empty())
    }

    pub(crate) fn packages(&self, host: &dyn Host) -> Result<Vec<FoundPackage>, String> {
        let trace_path = self.build.join(FIND_TRACE_PATH);
        let Some(bytes) = read_optional(host, &trace_path, FIND_TRACE_MAX_BYTES as u64)? else {
            return Ok(Vec::new());
        };
        let document = FindTraceDocument::parse(&bytes)
            .ok_or_else(|| format!("Invalid find package trace in {}.", trace_path.display()))?;
        Ok(document
            .store
            .calls
            .into_iter()
            .map(|call| {
                let selected = call.selected.as_ref();
                FoundPackage {
                    name: call.name.to_string(),
                    version: call
                        .version
                        .as_ref()
                        .or_else(|| selected.and_then(|item| item.version.as_ref()))
                        .map(ToString::to_string),
                    config_file: selected.map(|item| item.file.to_string()),
                    mode: selected
                        .map(|item| item.mode)
                        .or(call.request.mode)
                        .map(|mode| mode.label().into()),
                    found: call.outcome == FindOutcome::Found,
                }
            })
            .collect())
    }

    /// Read the FetchContent sources that the last configure used.
    ///
    /// Look in `CMakeFiles/fc-stamp/<name>` for direct population (CMP0168 NEW)
    /// and in `<FETCHCONTENT_BASE_DIR>/<name>-subbuild` for sub-builds. A
    /// non-empty `FETCHCONTENT_SOURCE_DIR_<NAME>` cache entry replaces both.
    fn populations(&self, host: &dyn Host) -> Result<BTreeMap<String, Population>, String> {
        let mut populations = BTreeMap::new();
        let stamps = self.build.join(FETCH_STAMP_DIR);
        for name in subdirectories(host, &stamps)? {
            let script = self
                .build
                .join(FETCH_TMP_DIR)
                .join(&name)
                .join("download.cmake");
            let current = read_optional(host, &script, FETCH_INFO_LIMIT)?
                .map_or(CurrentDownload::Unknown, |bytes| {
                    CurrentDownload::Script(String::from_utf8_lossy(&bytes).into_owned())
                });
            if let Some(population) = read_population(host, &stamps.join(&name), &name, &current)? {
                populations.insert(name, population);
            }
        }
        let base = self
            .value(b"FETCHCONTENT_BASE_DIR")
            .map(|dir| path::to_native(dir))
            .filter(|dir| dir.is_absolute())
            .unwrap_or_else(|| self.build.join("_deps"));
        for subbuild in subdirectories(host, &base)? {
            let Some(name) = subbuild.strip_suffix("-subbuild") else {
                continue;
            };
            if populations.contains_key(name) {
                continue;
            }
            let prefix = format!("{name}-populate");
            let dir = base.join(&subbuild);
            let stamp = dir
                .join(format!("{prefix}-prefix"))
                .join("src")
                .join(format!("{prefix}-stamp"));
            let current = read_optional(host, &dir.join("CMakeLists.txt"), SUBBUILD_LIMIT)?.map_or(
                CurrentDownload::Unknown,
                |bytes| {
                    CurrentDownload::Declared(declared_method(&String::from_utf8_lossy(&bytes)))
                },
            );
            if let Some(population) = read_population(host, &stamp, &prefix, &current)? {
                populations.insert(name.to_owned(), population);
            }
        }
        for (key, entry) in &self.cache {
            if let Some(upper) = key.strip_prefix(b"FETCHCONTENT_SOURCE_DIR_".as_slice())
                && !upper.is_empty()
                && !entry.value.is_empty()
                && let Ok(upper) = std::str::from_utf8(upper)
            {
                populations.insert(upper.to_ascii_lowercase(), Population::Local);
            }
        }
        Ok(populations)
    }

    fn compilers(&self, host: &dyn Host) -> Result<Vec<Compiler>, String> {
        let receipt = optional_json(host, &self.build.join(crate::drift::RECEIPT), 1 << 20)?;
        let languages = receipt
            .as_ref()
            .and_then(|value| value.get("languages"))
            .and_then(Value::as_object);
        let digest_file = optional_json(host, &self.build.join(DIGEST_PATH), DIGEST_LIMIT)?;
        let digests: BTreeMap<&str, Digest> = digest_file
            .as_ref()
            .and_then(|value| value.get("files"))
            .and_then(Value::as_array)
            .unwrap_or_default()
            .iter()
            .filter_map(|file| {
                Some((
                    file.get("path")?.as_str()?,
                    Digest::from_hex(file.get("sha256")?.as_str()?)?,
                ))
            })
            .collect();
        Ok(self
            .cache
            .iter()
            .filter_map(|(key, entry)| {
                let language = std::str::from_utf8(key)
                    .ok()?
                    .strip_prefix("CMAKE_")?
                    .strip_suffix("_COMPILER")?;
                if language.is_empty()
                    || !language
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    || entry.value.is_empty()
                    || entry.value.ends_with(b"-NOTFOUND")
                {
                    return None;
                }
                let compiler_path = entry.value.to_string();
                let saved = languages.and_then(|values| values.get(language.as_bytes()));
                let tool = saved
                    .and_then(|value| value.get("compiler"))
                    .filter(|tool| {
                        tool.get("supplied").and_then(Value::as_str) == Some(&compiler_path)
                    });
                let resolved = tool
                    .and_then(|value| value.get("resolved"))
                    .and_then(Value::as_str)
                    .map(|value| path::to_native(value.as_bytes()))
                    .or_else(|| {
                        host.canonicalize(&self.build.join(path::to_native(&entry.value)))
                            .ok()
                    });
                let digest = digests
                    .get(compiler_path.as_str())
                    .copied()
                    .or_else(|| {
                        let resolved = path::from_native(resolved.as_deref()?);
                        digests.get(std::str::from_utf8(&resolved).ok()?).copied()
                    })
                    .or_else(|| Digest::from_hex(tool?.get("sha256")?.as_str()?));
                let field = |suffix: &str, receipt_key: &str| {
                    self.value(format!("CMAKE_{language}_COMPILER_{suffix}").as_bytes())
                        .map(ToString::to_string)
                        .or_else(|| {
                            tool.and(saved)?
                                .get(receipt_key)?
                                .as_str()
                                .filter(|value| !value.is_empty())
                                .map(str::to_owned)
                        })
                };
                Some(Compiler {
                    language: language.to_owned(),
                    id: field("ID", "id"),
                    version: field("VERSION", "version"),
                    path: compiler_path,
                    digest: digest.map(Digest::to_hex),
                })
            })
            .collect())
    }
}

/// List the names of the subdirectories of `dir`. A missing directory has none.
fn subdirectories(host: &dyn Host, dir: &Path) -> Result<Vec<String>, String> {
    match host.read_dir_bounded(dir, MAX_FETCH_DIRS) {
        Ok((entries, _)) => Ok(entries
            .into_iter()
            .filter(|entry| entry.kind == FileKind::Dir)
            .filter_map(|entry| std::str::from_utf8(&entry.name).ok().map(str::to_owned))
            .collect()),
        Err(error) if error.kind == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("Cannot read {}. {error}", dir.display())),
    }
}

/// A download method that writes an info file which this reader understands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    /// `GIT_REPOSITORY`, recorded in `<prefix>-gitinfo.txt`.
    Git,
    /// `URL`, recorded in `<prefix>-urlinfo.txt`.
    Url,
}

/// The record of the last configure that tells which download method is current.
///
/// A reconfigure with a different method writes a new info file and keeps the
/// old one. `configure_file` also keeps the time stamp of an unchanged file, so
/// the time stamps cannot tell which info file is current.
enum CurrentDownload {
    /// The download step script of direct population, `fc-tmp/<name>/download.cmake`.
    Script(String),
    /// The method that the generated sub-build `CMakeLists.txt` selects, if
    /// it is a method with an info file.
    Declared(Option<Method>),
    /// No current record. An info file is used only when it is the only one.
    Unknown,
}

impl CurrentDownload {
    /// Return whether an info file describes the current download step.
    fn selects(&self, method: Method, info: &str) -> bool {
        match self {
            Self::Script(script) => {
                info_field(info, "command").is_some_and(|command| script_runs(script, command))
            }
            Self::Declared(current) => *current == Some(method),
            Self::Unknown => true,
        }
    }
}

/// Return whether a direct-population download script runs `command`, the
/// download command that an info file records.
///
/// The script includes each `-P` script of the command. ExternalProject writes
/// a command without a `-P` script, for example the copy of a local `URL`
/// directory, as `execute_process` arguments in bracket form.
fn script_runs(script: &str, command: &str) -> bool {
    let parts: Vec<&str> = command.split(';').collect();
    let mut scripts = parts
        .windows(2)
        .filter_map(|pair| match pair {
            ["-P", file] => Some(*file),
            _ => None,
        })
        .peekable();
    if scripts.peek().is_some() {
        scripts.all(|file| script.contains(&format!("include(\"{file}\")")))
    } else {
        parts
            .iter()
            .filter(|part| **part != "COMMAND")
            .all(|part| script.contains(&format!("[====[{part}]====]")))
    }
}

/// Return the method that the `ExternalProject_Add` call of a generated
/// sub-build `CMakeLists.txt` selects.
///
/// FetchContent writes each declared option as a quoted argument.
/// ExternalProject uses the first method in this order. A custom
/// `DOWNLOAD_COMMAND`, CVS, Subversion and Mercurial have no info file that
/// this reader uses.
fn declared_method(text: &str) -> Option<Method> {
    // The template names the command in a comment before the call.
    let call = text
        .lines()
        .skip_while(|line| !line.trim_start().starts_with("ExternalProject_Add("))
        .collect::<Vec<_>>()
        .join("\n");
    let (_, call) = call.split_once("ExternalProject_Add(")?;
    let args = quoted_arguments(call);
    [
        ("DOWNLOAD_COMMAND", None),
        ("CVS_REPOSITORY", None),
        ("SVN_REPOSITORY", None),
        ("GIT_REPOSITORY", Some(Method::Git)),
        ("HG_REPOSITORY", None),
        ("URL", Some(Method::Url)),
    ]
    .into_iter()
    .find(|(key, _)| args.iter().any(|arg| arg == key))
    .and_then(|(_, method)| method)
}

/// Return the quoted arguments of a command call, up to its closing parenthesis.
fn quoted_arguments(call: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut chars = call.chars();
    while let Some(ch) = chars.next() {
        match ch {
            ')' => break,
            '"' => {
                let mut arg = String::new();
                while let Some(ch) = chars.next() {
                    match ch {
                        '"' => break,
                        '\\' => arg.extend(chars.next()),
                        _ => arg.push(ch),
                    }
                }
                args.push(arg);
            }
            _ => {}
        }
    }
    args
}

/// Return the value of `key=` in an info file. An empty value is absent.
fn info_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .filter_map(|line| line.trim_start().split_once('='))
        .find(|(name, _)| *name == key)
        .map(|(_, value)| value.trim_end())
        .filter(|value| !value.is_empty())
}

/// Read the current `<prefix>-gitinfo.txt` or `<prefix>-urlinfo.txt` in a download stamp directory.
fn read_population(
    host: &dyn Host,
    stamp: &Path,
    prefix: &str,
    current: &CurrentDownload,
) -> Result<Option<Population>, String> {
    let mut infos = Vec::new();
    for (suffix, method) in [("gitinfo", Method::Git), ("urlinfo", Method::Url)] {
        let file = stamp.join(format!("{prefix}-{suffix}.txt"));
        if let Some(bytes) = read_optional(host, &file, FETCH_INFO_LIMIT)? {
            infos.push((method, String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
    if matches!(current, CurrentDownload::Unknown) && infos.len() > 1 {
        return Ok(None);
    }
    let Some((method, text)) = infos
        .into_iter()
        .find(|(method, text)| current.selects(*method, text))
    else {
        return Ok(None);
    };
    let field = |key: &str| info_field(&text, key);
    Ok(match method {
        Method::Git => field("repository").map(|repository| Population::Git {
            repository: repository.to_owned(),
            commit: field("source_dir")
                .map(|dir| path::to_native(dir.as_bytes()))
                .filter(|dir| dir.is_absolute())
                .and_then(|dir| checked_out_commit(host, &dir)),
        }),
        Method::Url => {
            let urls: Vec<String> = field("url(s)")
                .unwrap_or_default()
                .split(';')
                .filter(|url| !url.is_empty())
                .map(str::to_owned)
                .collect();
            let sha256 = field("hash")
                .and_then(|hash| hash.split_once('='))
                .filter(|(algorithm, hex)| {
                    algorithm.eq_ignore_ascii_case("SHA256")
                        && hex.len() == 64
                        && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
                .map(|(_, hex)| hex.to_ascii_lowercase());
            (!urls.is_empty()).then_some(Population::Archive { urls, sha256 })
        }
    })
}

/// Return the commit of `HEAD` in a checked-out Git source without running Git.
///
/// Read a detached `HEAD`, a loose branch ref, or `packed-refs`. Return `None`
/// for any other layout, for example a `.git` file of a worktree.
fn checked_out_commit(host: &dyn Host, source: &Path) -> Option<String> {
    let commit = |text: &str| {
        let text = text.trim();
        (text.len() == 40 && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| text.to_ascii_lowercase())
    };
    let git = source.join(".git");
    let head = host.read_regular(&git.join("HEAD"), GIT_REF_LIMIT).ok()?;
    let head = String::from_utf8(head).ok()?;
    if let Some(commit) = commit(&head) {
        return Some(commit);
    }
    let reference = head.trim().strip_prefix("ref: ")?;
    if !reference.starts_with("refs/") || reference.contains("..") || reference.contains('\\') {
        return None;
    }
    if let Ok(bytes) = host.read_regular(&git.join(reference), GIT_REF_LIMIT)
        && let Some(commit) = String::from_utf8(bytes).ok().as_deref().and_then(commit)
    {
        return Some(commit);
    }
    let packed = host
        .read_regular(&git.join("packed-refs"), PACKED_REFS_LIMIT)
        .ok()?;
    String::from_utf8_lossy(&packed).lines().find_map(|line| {
        let (id, name) = line.split_once(' ')?;
        (name == reference).then(|| commit(id)).flatten()
    })
}

fn optional_json(host: &dyn Host, path: &Path, limit: u64) -> Result<Option<Value>, String> {
    read_optional(host, path, limit)?
        .map(|bytes| {
            parse_bounded(
                &bytes,
                &JSON_OPTIONS,
                &ParseBudget::artifact(limit as usize),
            )
            .map_err(|error| format!("Invalid JSON in {}. {error}", path.display()))
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wefti_host::PureHost;

    #[test]
    fn formats_and_paths_are_parsed() {
        for (argument, cyclonedx) in [
            ("spdx", false),
            ("spdx-3.0.1", false),
            ("cyclonedx", true),
            ("cyclonedx-1.6", true),
            ("cdx", true),
        ] {
            let args = [
                "obj",
                "--format",
                argument,
                "--output",
                "bill.json",
                "--source",
                "src",
            ]
            .map(BString::from);
            let options = Options::parse(&args)
                .expect("valid options")
                .expect("not help");
            assert_eq!(matches!(options.format, Format::CycloneDx), cyclonedx);
            assert_eq!(options.tree.build, Some("obj".into()));
            assert_eq!(options.tree.source, Some("src".into()));
            assert_eq!(options.output, Some("bill.json".into()));
        }
        assert!(Options::parse(&["--format".into(), "bad".into()]).is_err());
        assert!(Options::parse(&["--output".into(), "--source".into()]).is_err());
    }

    #[test]
    fn tree_detects_build_cache_and_honors_explicit_source() {
        let host = PureHost::default();
        let cwd = host.initial_cwd();
        let source = cwd.join("src");
        let build = cwd.join("build");
        host.seed_file(
            &build.join(CACHE_NAME),
            format!("CMAKE_HOME_DIRECTORY:INTERNAL={}\n", source.display()).as_bytes(),
        )
        .expect("seed cache");
        let root = ProjectTree::load(&host, &TreeOptions::default()).expect("tree");
        assert_eq!(root.build, build);
        assert_eq!(root.source, source);
        let explicit = TreeOptions {
            source: Some("other".into()),
            ..TreeOptions::default()
        };
        let tree = ProjectTree::load(&host, &explicit).expect("tree");
        assert_eq!(tree.source, cwd.join("other"));
    }

    #[cfg(unix)]
    #[test]
    fn fetched_sources_come_from_the_build_record() {
        use wefti_fetch::UrlEntry;

        let host = PureHost::default();
        let cwd = host.initial_cwd();
        let build = cwd.join("build");
        let seed = |file: &Path, data: &[u8]| host.seed_file(file, data).expect("seed");
        let commit = "c109f9ac6c4cba4cb3f76a5d711d7ceffa05a56a";
        let other = "0123456789abcdef0123456789abcdef01234567";
        seed(
            &build.join(CACHE_NAME),
            format!(
                "CMAKE_HOME_DIRECTORY:INTERNAL={}\nFETCHCONTENT_SOURCE_DIR_LOCALDEP:PATH=/src/localdep\nFETCHCONTENT_SOURCE_DIR_UNUSED:PATH=\n",
                cwd.display()
            )
            .as_bytes(),
        );
        // Direct population: a detached Git checkout and an archive.
        let gitdep = build.join("_deps/gitdep-src");
        seed(
            &build.join("CMakeFiles/fc-stamp/gitdep/gitdep-gitinfo.txt"),
            format!(
                "# Generated.\n\nmethod=git\nsource_dir={}\nrepository=https://github.com/acme/gitdep.git\nremote=origin\n",
                gitdep.display()
            )
            .as_bytes(),
        );
        seed(&gitdep.join(".git/HEAD"), format!("{commit}\n").as_bytes());
        let digest = "ab".repeat(32);
        seed(
            &build.join("CMakeFiles/fc-stamp/arch/arch-urlinfo.txt"),
            format!(
                "method=url\nurl(s)=https://mirror.invalid/arch.tgz;https://example.invalid/arch.tgz\nhash=SHA256={}\n      no_extract=\n",
                digest.to_ascii_uppercase()
            )
            .as_bytes(),
        );
        let sized =
            UrlEntry::from_bytes(vec!["https://example.invalid/sized.tgz".into()], b"bytes");
        seed(
            &build.join("CMakeFiles/fc-stamp/sized/sized-urlinfo.txt"),
            format!(
                "url(s)=https://other.invalid/sized.tgz\nhash=SHA256={}\n",
                sized.sha256.to_hex()
            )
            .as_bytes(),
        );
        // Sub-build population: a branch in packed-refs and a credential in the URL.
        let oldgit = build.join("_deps/oldgit-src");
        seed(
            &build.join("_deps/oldgit-subbuild/oldgit-populate-prefix/src/oldgit-populate-stamp/oldgit-populate-gitinfo.txt"),
            format!(
                "repository=https://user:secret@example.invalid/oldgit.git\nsource_dir={}\n",
                oldgit.display()
            )
            .as_bytes(),
        );
        seed(&oldgit.join(".git/HEAD"), b"ref: refs/heads/main\n");
        seed(
            &oldgit.join(".git/packed-refs"),
            format!("# pack-refs with: peeled\n{commit} refs/heads/main\n").as_bytes(),
        );

        let git = |repository: &str, commit: &str| {
            LockEntry::Git(GitEntry {
                repository: repository.into(),
                tag: Some("v1".into()),
                commit: commit.into(),
            })
        };
        let mut lock = LockFile::default();
        for (name, entry) in [
            ("gitdep", git("https://github.com/acme/other.git", other)),
            (
                "arch",
                LockEntry::Url(UrlEntry::from_bytes(
                    vec!["https://example.invalid/arch.tgz".into()],
                    b"other",
                )),
            ),
            ("sized", LockEntry::Url(sized)),
            (
                "localdep",
                git("https://github.com/acme/localdep.git", other),
            ),
            (
                "lockonly",
                git("https://github.com/acme/lockonly.git", other),
            ),
        ] {
            lock.insert(name, entry).expect("lock entry");
        }

        let tree = ProjectTree::load(&host, &TreeOptions::default()).expect("tree");
        let populations = tree.populations(&host).expect("populations");
        assert!(!populations.contains_key("unused"));
        let dependencies = fetch_dependencies(&lock, &populations);
        let get = |name: &str| {
            dependencies
                .iter()
                .find(|dependency| dependency.name == name)
                .expect("dependency")
        };
        assert_eq!(dependencies.len(), 6);

        let gitdep = get("gitdep");
        assert_eq!(
            gitdep.url.as_deref(),
            Some("https://github.com/acme/gitdep.git")
        );
        assert_eq!(gitdep.commit_sha.as_deref(), Some(commit));
        assert_eq!(gitdep.tag, None);
        assert_eq!(
            gitdep.purl.as_deref(),
            Some(format!("pkg:github/acme/gitdep@{commit}").as_str())
        );

        let arch = get("arch");
        assert_eq!(arch.url.as_deref(), Some("https://mirror.invalid/arch.tgz"));
        assert_eq!(arch.sha256.as_deref(), Some(digest.as_str()));
        assert_eq!(arch.size, None);

        let sized = get("sized");
        assert_eq!(
            sized.url.as_deref(),
            Some("https://other.invalid/sized.tgz")
        );
        assert_eq!(sized.size, Some(5));

        let oldgit = get("oldgit");
        assert_eq!(oldgit.url.as_deref(), Some("https://example.invalid"));
        assert_eq!(oldgit.commit_sha.as_deref(), Some(commit));

        let localdep = get("localdep");
        assert_eq!(
            (localdep.url.as_ref(), localdep.commit_sha.as_ref()),
            (None, None)
        );

        let lockonly = get("lockonly");
        assert_eq!(
            lockonly.url.as_deref(),
            Some("https://github.com/acme/lockonly.git")
        );
        assert_eq!(lockonly.commit_sha.as_deref(), Some(other));
    }

    #[cfg(unix)]
    #[test]
    fn the_current_download_record_selects_the_info_file() {
        let host = PureHost::default();
        let cwd = host.initial_cwd();
        let build = cwd.join("build");
        let seed = |file: &Path, data: &str| host.seed_file(file, data.as_bytes()).expect("seed");
        seed(
            &build.join(CACHE_NAME),
            &format!("CMAKE_HOME_DIRECTORY:INTERNAL={}\n", cwd.display()),
        );
        let repository = "https://github.com/acme/old.git";
        let url = "https://example.invalid/new.tgz";
        let digest = "ab".repeat(32);
        let git_info = |script: &Path| {
            format!(
                "method=git\ncommand=/bin/cmake;-DCMAKE_MESSAGE_LOG_LEVEL=VERBOSE;-P;{}\nrepository={repository}\n",
                script.display()
            )
        };
        let url_info = |verify: &Path, extract: &Path| {
            format!(
                "method=url\ncommand=/bin/cmake;-P;{};COMMAND;/bin/cmake;-P;{}\nurl(s)={url}\nhash=SHA256={digest}\n",
                verify.display(),
                extract.display()
            )
        };
        let include = |scripts: &[&Path]| {
            scripts
                .iter()
                .map(|script| format!("include(\"{}\")\n", script.display()))
                .collect::<String>()
        };
        // Each reconfigure keeps the info file of the previous method.
        // `download.cmake` of direct population runs the current one.
        for (name, current) in [
            ("forward", Some(Method::Url)),
            ("reverse", Some(Method::Git)),
            ("custom", None),
        ] {
            let stamp = build.join(FETCH_STAMP_DIR).join(name);
            let tmp = build.join(FETCH_TMP_DIR).join(name);
            let clone = tmp.join(format!("{name}-gitclone.cmake"));
            let verify = stamp.join(format!("verify-{name}.cmake"));
            let extract = stamp.join(format!("extract-{name}.cmake"));
            seed(
                &stamp.join(format!("{name}-gitinfo.txt")),
                &git_info(&clone),
            );
            seed(
                &stamp.join(format!("{name}-urlinfo.txt")),
                &url_info(&verify, &extract),
            );
            let script = match current {
                Some(Method::Git) => include(&[clone.as_path()]),
                Some(Method::Url) => include(&[verify.as_path(), extract.as_path()]),
                None => "execute_process(COMMAND [====[/bin/true]====])\n".to_owned(),
            };
            seed(&tmp.join("download.cmake"), &script);
        }
        // A local URL directory is copied with `execute_process` arguments.
        let stamp = build.join(FETCH_STAMP_DIR).join("copied");
        seed(
            &stamp.join("copied-gitinfo.txt"),
            &git_info(&stamp.join("copied-gitclone.cmake")),
        );
        seed(
            &stamp.join("copied-urlinfo.txt"),
            "command=/bin/cmake;-E;rm;-rf;/src;COMMAND;/bin/cmake;-E;copy_directory;/dir;/src\nurl(s)=/dir\n",
        );
        seed(
            &build.join(FETCH_TMP_DIR).join("copied/download.cmake"),
            "execute_process(\n  COMMAND  [====[/bin/cmake]====] [====[-E]====] [====[rm]====] [====[-rf]====] [====[/src]====]\n)\nexecute_process(\n  COMMAND  [====[/bin/cmake]====] [====[-E]====] [====[copy_directory]====] [====[/dir]====] [====[/src]====]\n)\n",
        );
        // Without a current record, two info files are ambiguous.
        let stamp = build.join(FETCH_STAMP_DIR).join("unknown");
        seed(
            &stamp.join("unknown-gitinfo.txt"),
            &git_info(&stamp.join("unknown-gitclone.cmake")),
        );
        seed(
            &stamp.join("unknown-urlinfo.txt"),
            &url_info(&stamp.join("verify.cmake"), &stamp.join("extract.cmake")),
        );
        // A sub-build takes the method from its generated `CMakeLists.txt`.
        for (name, key, value) in [
            ("subforward", "URL", url),
            ("subreverse", "GIT_REPOSITORY", repository),
        ] {
            let dir = build.join(format!("_deps/{name}-subbuild"));
            let stamp = dir.join(format!("{name}-populate-prefix/src/{name}-populate-stamp"));
            let prefix = format!("{name}-populate");
            seed(
                &stamp.join(format!("{prefix}-gitinfo.txt")),
                &git_info(&stamp.join("gitclone.cmake")),
            );
            seed(
                &stamp.join(format!("{prefix}-urlinfo.txt")),
                &url_info(&stamp.join("verify.cmake"), &stamp.join("extract.cmake")),
            );
            seed(
                &dir.join("CMakeLists.txt"),
                &format!(
                    "# We name the target for the ExternalProject_Add() call.\nproject({prefix} NONE)\ninclude(ExternalProject)\nExternalProject_Add({prefix}\n  \"UPDATE_DISCONNECTED\" \"False\" \"{key}\" \"{value}\"\n  SOURCE_DIR \"/src\"\n  CONFIGURE_COMMAND \"\"\n)\n"
                ),
            );
        }

        let tree = ProjectTree::load(&host, &TreeOptions::default()).expect("tree");
        let populations = tree.populations(&host).expect("populations");
        let git = Population::Git {
            repository: repository.to_owned(),
            commit: None,
        };
        let archive = Population::Archive {
            urls: vec![url.to_owned()],
            sha256: Some(digest.clone()),
        };
        let copied = Population::Archive {
            urls: vec!["/dir".to_owned()],
            sha256: None,
        };
        assert_eq!(
            populations,
            BTreeMap::from([
                ("copied".to_owned(), copied),
                ("forward".to_owned(), archive.clone()),
                ("reverse".to_owned(), git.clone()),
                ("subforward".to_owned(), archive),
                ("subreverse".to_owned(), git),
            ])
        );
    }

    #[test]
    fn github_identity_uses_canonical_names_and_pinned_revisions() {
        assert_eq!(
            github_purl("https://github.com/Example/Library.git", Some("0123")).as_deref(),
            Some("pkg:github/example/library@0123")
        );
        assert_eq!(
            github_purl("https://github.com/Example/Library/archive/v1.tar.gz", None).as_deref(),
            Some("pkg:github/example/library")
        );
        assert!(github_purl("https://github.com.invalid/Example/Library", None).is_none());
        assert!(github_purl("https://github.com//Library", None).is_none());
    }
}
