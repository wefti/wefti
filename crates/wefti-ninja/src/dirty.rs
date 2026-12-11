// SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use wefti_host::{Follow, Host};

use crate::build_log::{BuildLog, timestamp};
use crate::deps_log::DepsLog;
use crate::graph::{Edge, Manifest, NodeId};
use crate::{NinjaError, depfile, invalid};

#[derive(Default)]
pub(crate) struct Scan {
    nodes: Vec<Option<Option<i64>>>,
    extra_ids: HashMap<String, u32>,
    extra: Vec<(String, Option<Option<i64>>)>,
    pub(crate) extra_bytes: usize,
    pub(crate) changed: HashSet<NodeId>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Dep {
    Node(NodeId),
    Extra(u32),
}

pub(crate) fn mtime(
    host: &dyn Host,
    path: &Path,
    windows: bool,
) -> Result<Option<i64>, NinjaError> {
    match host.metadata_fresh(path, Follow::Yes) {
        Ok(meta) => Ok(Some(timestamp(meta.mtime, windows))),
        Err(error) if error.kind == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl Scan {
    pub(crate) fn time(
        &mut self,
        host: &dyn Host,
        graph: &Manifest,
        node: NodeId,
    ) -> Result<Option<i64>, NinjaError> {
        if let Some(&Some(time)) = self.nodes.get(node as usize) {
            return Ok(time);
        }
        let time = mtime(host, &graph.dir.join(graph.path(node)), graph.windows)?;
        self.store(node, time);
        Ok(time)
    }

    fn store(&mut self, node: NodeId, time: Option<i64>) {
        let index = node as usize;
        if self.nodes.len() <= index {
            self.nodes.resize(index + 1, None);
        }
        if let Some(slot) = self.nodes.get_mut(index) {
            *slot = Some(time);
        }
    }

    pub(crate) fn resolve(&mut self, graph: &Manifest, path: &str) -> Dep {
        if let Some(node) = graph.lookup(path) {
            return Dep::Node(node);
        }
        if let Some(&id) = self.extra_ids.get(path) {
            return Dep::Extra(id);
        }
        let id = self.extra.len() as u32;
        self.extra_bytes = self.extra_bytes.saturating_add(2 * path.len());
        self.extra_ids.insert(path.to_owned(), id);
        self.extra.push((path.to_owned(), None));
        Dep::Extra(id)
    }

    pub(crate) fn dep_time(
        &mut self,
        host: &dyn Host,
        graph: &Manifest,
        dep: Dep,
    ) -> Result<Option<i64>, NinjaError> {
        let id = match dep {
            Dep::Node(node) => return self.time(host, graph, node),
            Dep::Extra(id) => id as usize,
        };
        let Some((path, cached)) = self.extra.get_mut(id) else {
            return Ok(None);
        };
        if let Some(time) = *cached {
            return Ok(time);
        }
        let time = mtime(host, &graph.dir.join(path.as_str()), graph.windows)?;
        *cached = Some(time);
        Ok(time)
    }

    pub(crate) fn set(&mut self, node: NodeId, time: Option<i64>, changed: bool) {
        self.store(node, time);
        if changed {
            self.changed.insert(node);
        }
    }

    pub(crate) fn require_inputs(
        &mut self,
        host: &dyn Host,
        graph: &Manifest,
        edge: &Edge,
    ) -> Result<(), NinjaError> {
        for input in edge.inputs().chain(edge.order_only.iter().copied()) {
            if graph.producer(input).is_none() && self.time(host, graph, input)?.is_none() {
                let path = graph.path(input);
                let output = edge.outputs().next().map_or("", |node| graph.path(node));
                return Err(invalid(format!(
                    "'{path}', needed by '{output}', is missing and no rule can build it"
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn phony(
        &mut self,
        host: &dyn Host,
        graph: &Manifest,
        edge: &Edge,
    ) -> Result<(), NinjaError> {
        let mut latest = None;
        let mut changed = false;
        for input in edge.inputs() {
            latest = latest.max(self.time(host, graph, input)?);
            changed |= self.changed.contains(&input);
        }
        for output in edge.outputs() {
            let real = self.time(host, graph, output)?;
            self.set(
                output,
                real.or(latest),
                changed
                    || (edge.inputs().next().is_none()
                        && edge.order_only.is_empty()
                        && real.is_none()),
            );
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
pub(crate) enum DepsMode {
    None,
    Gcc,
    Msvc,
}

pub(crate) struct Command {
    pub(crate) line: String,
    pub(crate) description: String,
    pub(crate) depfile: Option<PathBuf>,
    pub(crate) deps: DepsMode,
    pub(crate) msvc_prefix: String,
    pub(crate) generator: bool,
    pub(crate) restat: bool,
    pub(crate) rspfile: Option<PathBuf>,
    pub(crate) rsp_content: String,
    pub(crate) hash: u64,
}

pub(crate) fn command(
    graph: &Manifest,
    edge: &Edge,
    log: &BuildLog,
) -> Result<Command, NinjaError> {
    let line = graph.binding(edge, "command", true)?;
    let rsp_content = graph.binding(edge, "rspfile_content", true)?;
    let hash = log.command_hash(&line, &rsp_content);
    let path = |value: String| (!value.is_empty()).then(|| graph.dir.join(value));
    let (deps, depfile) = deps_mode(graph, edge)?;
    Ok(Command {
        line,
        hash,
        rsp_content,
        deps,
        depfile: path(depfile),
        description: graph.binding(edge, "description", true)?,
        msvc_prefix: graph.binding(edge, "msvc_deps_prefix", false)?,
        generator: generator(graph, edge)?,
        restat: restat(graph, edge)?,
        rspfile: path(graph.binding(edge, "rspfile", false)?),
    })
}

pub(crate) fn label(graph: &Manifest, edge: &Edge, verbose: bool) -> Result<String, NinjaError> {
    if !verbose {
        let description = graph.binding(edge, "description", true)?;
        if !description.is_empty() {
            return Ok(description);
        }
    }
    graph.binding(edge, "command", true)
}

fn deps_mode(graph: &Manifest, edge: &Edge) -> Result<(DepsMode, String), NinjaError> {
    let depfile = graph.binding(edge, "depfile", false)?;
    let deps = match graph.binding(edge, "deps", false)?.as_str() {
        "" => DepsMode::None,
        "gcc" if !depfile.is_empty() => DepsMode::Gcc,
        "gcc" => return Err(invalid("deps = gcc requires a depfile")),
        "msvc" => DepsMode::Msvc,
        other => return Err(invalid(format!("Unknown Ninja deps mode '{other}'"))),
    };
    Ok((deps, depfile))
}

fn generator(graph: &Manifest, edge: &Edge) -> Result<bool, NinjaError> {
    Ok(!graph.binding(edge, "generator", false)?.is_empty())
}

fn restat(graph: &Manifest, edge: &Edge) -> Result<bool, NinjaError> {
    Ok(edge.dynamic_restat || !graph.binding(edge, "restat", false)?.is_empty())
}

pub(crate) struct Inputs {
    pub(crate) discovered: Vec<Dep>,
    pub(crate) incomplete: bool,
}

pub(crate) struct Logs {
    pub(crate) build: BuildLog,
    pub(crate) deps: DepsLog,
}

impl Logs {
    pub(crate) fn load(host: &dyn Host, dir: &Path) -> Result<Self, NinjaError> {
        Ok(Self {
            build: BuildLog::load(host, dir)?,
            deps: DepsLog::load(host, dir)?,
        })
    }

    pub(crate) fn save(&mut self, host: &dyn Host, graph: &Manifest) -> Result<(), NinjaError> {
        if self.deps.needs_rewrite() {
            host.create_dir_all(&graph.builddir)?;
            self.deps.write(host, &graph.builddir, |path| {
                graph
                    .lookup(path)
                    .and_then(|node| graph.producer(node))
                    .is_some()
            })?;
        }
        if self.build.needs_rewrite() {
            host.create_dir_all(&graph.builddir)?;
            self.build.write(host, &graph.builddir)?;
        }
        Ok(())
    }
}

pub(crate) fn discover(
    host: &dyn Host,
    graph: &Manifest,
    edge: &Edge,
    logs: &Logs,
    scan: &mut Scan,
    logged: &mut Vec<Option<Dep>>,
) -> Result<Inputs, NinjaError> {
    let mut result = Inputs {
        discovered: Vec::new(),
        incomplete: false,
    };
    let (mode, path) = deps_mode(graph, edge)?;
    if mode != DepsMode::None {
        for output in edge.outputs() {
            let time = scan.time(host, graph, output)?;
            if let Some(entry) = logs
                .deps
                .get(graph.path(output))
                .filter(|entry| time.is_some_and(|time| entry.mtime >= time))
            {
                for &input in &entry.inputs {
                    let index = input as usize;
                    if logged.len() <= index {
                        logged.resize(index + 1, None);
                    }
                    let dep = match logged.get_mut(index) {
                        Some(Some(dep)) => *dep,
                        Some(slot) => *slot.insert(scan.resolve(graph, logs.deps.path(input))),
                        None => scan.resolve(graph, logs.deps.path(input)),
                    };
                    result.discovered.push(dep);
                }
            } else {
                result.incomplete = true;
            }
        }
        result.discovered.sort_unstable();
        result.discovered.dedup();
    } else if !path.is_empty() {
        if let Some(inputs) = depfile::read(host, graph, Some(edge), &graph.dir.join(path))? {
            result.discovered = inputs
                .iter()
                .map(|input| scan.resolve(graph, input))
                .collect();
        } else {
            result.incomplete = true;
        }
    }
    Ok(result)
}

pub(crate) struct Check {
    pub(crate) dirty: bool,
    pub(crate) before: Vec<(NodeId, Option<i64>)>,
}

pub(crate) struct DirtyCheck<'a> {
    pub(crate) host: &'a dyn Host,
    pub(crate) graph: &'a Manifest,
    pub(crate) log: &'a BuildLog,
}

impl DirtyCheck<'_> {
    pub(crate) fn check(
        &self,
        scan: &mut Scan,
        edge: &Edge,
        inputs: &Inputs,
        hash: &mut Option<u64>,
    ) -> Result<Check, NinjaError> {
        let Self { host, graph, log } = *self;
        let generator = generator(graph, edge)?;
        let restat = restat(graph, edge)?;
        let mut dirty = inputs.incomplete;
        let mut latest = None;
        for input in edge.inputs() {
            latest = latest.max(scan.time(host, graph, input)?);
            dirty |= scan.changed.contains(&input);
        }
        for &dep in &inputs.discovered {
            let time = scan.dep_time(host, graph, dep)?;
            latest = latest.max(time);
            dirty |=
                time.is_none() || matches!(dep, Dep::Node(input) if scan.changed.contains(&input));
        }
        let mut before = Vec::new();
        for output in edge.outputs() {
            let time = scan.time(host, graph, output)?;
            let entry = log.entries.get(graph.path(output));
            dirty |= time.is_none();
            if !restat || entry.is_none() {
                dirty |= time < latest;
            }
            dirty |= entry.is_some_and(|entry| Some(entry.mtime) < latest);
            if !generator && !dirty {
                dirty = match entry {
                    Some(entry) => entry.hash != self.hash(edge, hash)?,
                    None => true,
                };
            }
            before.push((output, time));
        }
        Ok(Check { dirty, before })
    }

    fn hash(&self, edge: &Edge, hash: &mut Option<u64>) -> Result<u64, NinjaError> {
        if let Some(hash) = *hash {
            return Ok(hash);
        }
        let line = self.graph.binding(edge, "command", true)?;
        let rsp_content = self.graph.binding(edge, "rspfile_content", true)?;
        let value = self.log.command_hash(&line, &rsp_content);
        *hash = Some(value);
        Ok(value)
    }
}
