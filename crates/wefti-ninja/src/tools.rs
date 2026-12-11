// SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use wefti_host::{Host, Stream};

use crate::build_log::BuildLog;
use crate::dirty::{self, Logs};
use crate::eval::shell_quote;
use crate::graph::{EdgeId, Manifest, NodeId, normalize};
use crate::{NinjaError, invalid, parse_manifest, remove_optional, run};

/// Run a Ninja maintenance or inspection tool.
///
/// The available tools are `clean`, `targets`, `commands`, `compdb`, `restat`,
/// `recompact`, `cleandead`, `deps`, `query`, and `inputs`.
///
/// # Errors
///
/// Returns an error if the tool name, arguments, or build state are invalid.
pub fn run_tool(
    dir: &Path,
    manifest: Option<&Path>,
    tool: &str,
    args: &[String],
    host: &dyn Host,
) -> Result<i32, NinjaError> {
    let dir = host.initial_cwd().join(dir);
    let mutating = matches!(tool, "clean" | "restat" | "recompact" | "cleandead");
    let _guard = if mutating {
        run::lock(host, &dir, matches!(tool, "restat" | "recompact"))?
    } else {
        None
    };
    let mut graph = parse_manifest(&dir, manifest, host)?;
    if matches!(tool, "clean" | "cleandead" | "recompact") {
        load_clean_dyndeps(host, &mut graph)?;
    }
    let mut text = String::new();
    let mut status = 0;
    match tool {
        "clean" => status = clean(host, &graph, args)?,
        "targets" => targets(&graph, args, &mut text)?,
        "commands" => commands(&graph, args, &mut text)?,
        "compdb" => compdb(host, &graph, args, &mut text)?,
        "restat" => {
            let paths = args.iter().map(PathBuf::from).collect::<Vec<_>>();
            restat(host, &graph.dir, &graph.builddir, &paths, graph.windows)?;
        }
        "recompact" => {
            let mut logs = Logs::load(host, &graph.builddir)?;
            let keep = |path: &str| {
                graph
                    .lookup(path)
                    .and_then(|node| graph.producer(node))
                    .is_some()
            };
            logs.deps.recompact(keep)?;
            host.create_dir_all(&graph.builddir)?;
            logs.deps.write(host, &graph.builddir, keep)?;
            logs.build.write(host, &graph.builddir)?;
        }
        "cleandead" => {
            let mut log = BuildLog::load(host, &graph.builddir)?;
            let mut count = 0;
            let used = graph
                .edges
                .iter()
                .flat_map(|edge| {
                    edge.outputs()
                        .chain(edge.inputs())
                        .chain(edge.order_only.iter().copied())
                        .chain(edge.validations.iter().copied())
                        .chain(edge.dyndep)
                })
                .collect::<HashSet<_>>();
            let canonical_dir = host.canonicalize_fresh(&dir)?;
            let old = std::mem::take(&mut log.entries);
            for (path, entry) in old {
                if graph.lookup(&path).is_some_and(|node| used.contains(&node)) {
                    log.entries.insert(path, entry);
                } else if let Some(path) =
                    contained_output(host, &canonical_dir, &path, graph.windows)?
                {
                    count += usize::from(remove_optional(host, &path)?);
                } else {
                    log.entries.insert(path, entry);
                }
            }
            host.create_dir_all(&graph.builddir)?;
            log.write(host, &graph.builddir)?;
            let _ = writeln!(text, "Cleaning... {count} files.");
        }
        "deps" => deps(host, &graph, args, &mut text)?,
        "query" => query(&graph, args, &mut text)?,
        "inputs" => inputs(&graph, args, &mut text)?,
        _ => return Err(invalid(format!("Unknown Ninja tool '{tool}'"))),
    }
    if !text.is_empty() {
        host.write_out(Stream::Stdout, text.as_bytes());
    }
    Ok(status)
}

/// Update Ninja build-log timestamps to match the specified outputs.
///
/// Paths resolve from `build_dir`. An empty path list selects every logged output.
/// The function leaves the log format and command hashes intact.
///
/// # Errors
///
/// Returns an error if the build directory cannot be locked or a file operation fails.
pub fn restat_paths(
    host: &dyn Host,
    build_dir: &Path,
    paths: &[PathBuf],
) -> Result<(), NinjaError> {
    let dir = host.initial_cwd().join(build_dir);
    let _guard = run::lock(host, &dir, true)?;
    restat(
        host,
        &dir,
        &dir,
        paths,
        host.system().sysname.as_slice() == b"Windows",
    )
}

fn contained_output(
    host: &dyn Host,
    dir: &Path,
    path: &str,
    windows: bool,
) -> Result<Option<PathBuf>, NinjaError> {
    let raw = if windows {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    };
    let path = Path::new(&raw);
    if (windows && raw.contains(':'))
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Ok(None);
    }
    let Some(name) = path.file_name() else {
        return Ok(None);
    };
    let Some(parent) = path.parent() else {
        return Ok(None);
    };
    match host.canonicalize_fresh(&dir.join(parent)) {
        Ok(parent) if parent.starts_with(dir) => Ok(Some(parent.join(name))),
        Ok(_) => Ok(None),
        Err(error) if error.kind == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn restat(
    host: &dyn Host,
    dir: &Path,
    log_dir: &Path,
    paths: &[PathBuf],
    windows: bool,
) -> Result<(), NinjaError> {
    let mut log = BuildLog::load(host, log_dir)?;
    let paths = paths
        .iter()
        .filter_map(|path| path.to_str())
        .flat_map(|path| {
            let absolute = dir.join(path);
            let relative = absolute
                .strip_prefix(dir)
                .ok()
                .and_then(Path::to_str)
                .unwrap_or(path);
            [normalize(relative, windows), normalize(path, windows)]
        })
        .collect::<HashSet<_>>();
    for (path, entry) in &mut log.entries {
        if paths.is_empty() || paths.contains(path) {
            let mtime = dirty::mtime(host, &dir.join(path), windows)?.unwrap_or(0);
            log.changed |= entry.mtime != mtime;
            entry.mtime = mtime;
        }
    }
    if log.changed {
        log.write(host, log_dir)?;
    }
    Ok(())
}

fn target_nodes(graph: &Manifest, names: &[String]) -> Result<Vec<NodeId>, NinjaError> {
    if names.is_empty() {
        return Ok(graph.roots());
    }
    names.iter().map(|name| graph.target(name)).collect()
}

fn walk(graph: &Manifest, nodes: &[NodeId]) -> Result<Vec<EdgeId>, NinjaError> {
    let mut edges = Vec::new();
    let mut active = HashSet::new();
    let mut done = HashSet::new();
    let mut stack = nodes
        .iter()
        .rev()
        .filter_map(|&node| graph.producer(node))
        .map(|id| (id, false))
        .collect::<Vec<_>>();
    while let Some((id, finish)) = stack.pop() {
        if finish {
            active.remove(&id);
            done.insert(id);
            edges.push(id);
        } else if !done.contains(&id) {
            let edge = graph.edges.get(id).ok_or_else(|| invalid("Unknown edge"))?;
            if !active.insert(id) {
                return Err(invalid("Dependency cycle in selected targets"));
            }
            stack.push((id, true));
            let deps = edge
                .inputs()
                .chain(edge.order_only.iter().copied())
                .filter_map(|node| graph.producer(node))
                .collect::<Vec<_>>();
            stack.extend(deps.into_iter().rev().map(|dep| (dep, false)));
        }
    }
    Ok(edges)
}

fn load_clean_dyndeps(host: &dyn Host, graph: &mut Manifest) -> Result<(), NinjaError> {
    let mut files = BTreeMap::<_, Vec<_>>::new();
    for (id, edge) in graph.edges.iter().enumerate() {
        if let Some(file) = edge.dyndep {
            files.entry(file).or_default().push(id);
        }
    }
    for (file, edges) in files {
        let path = graph.dir.join(graph.path(file));
        if dirty::mtime(host, &path, graph.windows)?.is_some() {
            crate::dyndep::load(graph, file, &edges, host)?;
        }
    }
    Ok(())
}

fn clean(host: &dyn Host, graph: &Manifest, args: &[String]) -> Result<i32, NinjaError> {
    let mut generators = false;
    let mut rules = false;
    let mut names = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-g" => generators = true,
            "-r" => rules = true,
            flag if flag.starts_with('-') => {
                return Err(invalid(format!("Unknown clean option '{flag}'")));
            }
            _ => names.push(arg.as_str()),
        }
    }
    if rules && names.is_empty() {
        return Err(invalid("expected a rule to clean"));
    }
    host.write_out(Stream::Stdout, b"Cleaning... ");
    let mut status = 0;
    let mut fail = |message: &str| {
        host.write_out(
            Stream::Stderr,
            format!("ninja: error: {message}\n").as_bytes(),
        );
        status = 1;
    };
    let mut selected = HashSet::new();
    let mut nodes = Vec::new();
    for &name in &names {
        if rules {
            let rule = graph.scopes.first().and_then(|scope| scope.rules.get(name));
            match rule {
                Some(&id) => {
                    selected.insert(id);
                }
                None if name == "phony" => {}
                None => fail(&format!("unknown rule '{name}'")),
            }
        } else if name.is_empty() {
            fail("failed to canonicalize '': empty path");
        } else {
            match graph.exact_target(name) {
                Ok(node) => nodes.push(node),
                Err(error) => fail(&error.to_string()),
            }
        }
    }
    let edges = if names.is_empty() || rules {
        (0..graph.edges.len()).collect()
    } else {
        walk(graph, &nodes)?
    };
    let mut count = 0;
    for id in edges {
        let Some(edge) = graph.edges.get(id) else {
            continue;
        };
        let Some(rule) = edge.rule else {
            continue;
        };
        if rules && !selected.contains(&rule) {
            continue;
        }
        if !generators && names.is_empty() && !graph.binding(edge, "generator", false)?.is_empty() {
            continue;
        }
        for node in edge.outputs() {
            count += usize::from(remove_optional(host, &graph.dir.join(graph.path(node)))?);
        }
        for key in ["depfile", "rspfile"] {
            let path = graph.binding(edge, key, false)?;
            if !path.is_empty() {
                count += usize::from(remove_optional(host, &graph.dir.join(path))?);
            }
        }
    }
    host.write_out(Stream::Stdout, format!("{count} files.\n").as_bytes());
    Ok(status)
}

fn targets(graph: &Manifest, args: &[String], text: &mut String) -> Result<(), NinjaError> {
    let format = args.first().map_or("depth", String::as_str);
    match format {
        "all" | "rule" => {
            let rule = args.get(1);
            if format == "rule" && rule.is_none() {
                for node in graph.nodes.iter().filter(|node| node.producer.is_none()) {
                    let _ = writeln!(text, "{}", node.path);
                }
            } else {
                for edge in &graph.edges {
                    let name = graph.rule_name(edge);
                    if format == "all" || rule.is_some_and(|rule| rule == name) {
                        for node in edge.outputs() {
                            if format == "all" {
                                let _ = writeln!(text, "{}: {name}", graph.path(node));
                            } else {
                                let _ = writeln!(text, "{}", graph.path(node));
                            }
                        }
                    }
                }
            }
        }
        "depth" => {
            let depth = args
                .get(1)
                .map_or(Ok(1), |depth| depth.parse::<usize>())
                .map_err(|_| invalid("Invalid target depth"))?;
            let depth = if depth == 0 { usize::MAX } else { depth };
            let mut stack = graph
                .root_nodes()
                .into_iter()
                .rev()
                .map(|node| (node, 0))
                .collect::<Vec<_>>();
            let mut seen = HashSet::new();
            while let Some((node, level)) = stack.pop() {
                if !seen.insert(node) {
                    continue;
                }
                let _ = write!(text, "{}{}", "  ".repeat(level.min(64)), graph.path(node));
                if let Some(edge) = graph.producer(node).and_then(|id| graph.edges.get(id)) {
                    let _ = write!(text, ": {}", graph.rule_name(edge));
                    if level + 1 < depth {
                        let inputs = edge
                            .inputs()
                            .chain(edge.order_only.iter().copied())
                            .collect::<Vec<_>>();
                        stack.extend(inputs.into_iter().rev().map(|node| (node, level + 1)));
                    }
                }
                text.push('\n');
            }
        }
        _ => return Err(invalid(format!("Unknown targets mode '{format}'"))),
    }
    Ok(())
}

fn commands(graph: &Manifest, args: &[String], text: &mut String) -> Result<(), NinjaError> {
    let single = args.first().is_some_and(|arg| arg == "-s");
    let names = if single {
        args.get(1..).unwrap_or_default()
    } else {
        args
    };
    let nodes = target_nodes(graph, names)?;
    let edges = if single {
        nodes
            .iter()
            .filter_map(|&node| graph.producer(node))
            .collect()
    } else {
        walk(graph, &nodes)?
    };
    for id in edges {
        if let Some(edge) = graph.edges.get(id).filter(|edge| edge.rule.is_some()) {
            let _ = writeln!(text, "{}", graph.binding(edge, "command", true)?);
        }
    }
    Ok(())
}

fn compdb(
    host: &dyn Host,
    graph: &Manifest,
    args: &[String],
    text: &mut String,
) -> Result<(), NinjaError> {
    let directory = host.canonicalize(&graph.dir)?;
    let directory = directory.to_string_lossy();
    let expand = args.iter().any(|arg| arg == "-x");
    let rules = args
        .iter()
        .filter(|arg| arg.as_str() != "-x")
        .collect::<HashSet<_>>();
    text.push('[');
    let mut separator = "\n";
    for edge in &graph.edges {
        if !rules.is_empty()
            && !rules
                .iter()
                .any(|rule| rule.as_str() == graph.rule_name(edge))
        {
            continue;
        }
        let (Some(input), Some(output)) = (
            edge.inputs().chain(edge.order_only.iter().copied()).next(),
            edge.outputs().next(),
        ) else {
            continue;
        };
        let mut command = graph.binding(edge, "command", true)?;
        if expand {
            let path = graph.binding(edge, "rspfile", true)?;
            if !path.is_empty() {
                let content = graph
                    .binding(edge, "rspfile_content", true)?
                    .replace('\n', " ");
                command = command.replace(&format!("@{path}"), &content);
            }
        }
        text.push_str(separator);
        separator = ",\n";
        for (key, value) in [
            ("  {\n    \"directory\": \"", directory.as_ref()),
            ("\",\n    \"command\": \"", &command),
            ("\",\n    \"file\": \"", graph.path(input)),
            ("\",\n    \"output\": \"", graph.path(output)),
        ] {
            text.push_str(key);
            json_string(text, value);
        }
        text.push_str("\"\n  }");
    }
    text.push_str("\n]\n");
    Ok(())
}

fn json_string(text: &mut String, value: &str) {
    for character in value.chars() {
        match character {
            '"' => text.push_str("\\\""),
            '\\' => text.push_str("\\\\"),
            '\u{8}' => text.push_str("\\b"),
            '\u{c}' => text.push_str("\\f"),
            '\n' => text.push_str("\\n"),
            '\r' => text.push_str("\\r"),
            '\t' => text.push_str("\\t"),
            '\0'..='\u{1f}' => {
                let _ = write!(text, "\\u{:04x}", u32::from(character));
            }
            _ => text.push(character),
        }
    }
}

fn deps(
    host: &dyn Host,
    graph: &Manifest,
    args: &[String],
    text: &mut String,
) -> Result<(), NinjaError> {
    let logs = Logs::load(host, &graph.builddir)?;
    let targets = if args.is_empty() {
        logs.deps
            .outputs()
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>()
    } else {
        target_nodes(graph, args)?
            .into_iter()
            .map(|node| graph.path(node).to_owned())
            .collect()
    };
    for target in targets {
        if let Some(entry) = logs.deps.get(&target) {
            let time = dirty::mtime(host, &graph.dir.join(&target), graph.windows)?;
            let status = if time.is_some_and(|time| time <= entry.mtime) {
                "VALID"
            } else {
                "STALE"
            };
            let _ = writeln!(
                text,
                "{target}: #deps {}, deps mtime {} ({status})",
                entry.inputs.len(),
                entry.mtime
            );
            for &node in &entry.inputs {
                let _ = writeln!(text, "    {}", logs.deps.path(node));
            }
            text.push('\n');
        } else {
            let _ = writeln!(text, "{target}: deps not found");
        }
    }
    Ok(())
}

fn query(graph: &Manifest, args: &[String], text: &mut String) -> Result<(), NinjaError> {
    for node in target_nodes(graph, args)? {
        let _ = writeln!(text, "{}:", graph.path(node));
        if let Some(edge) = graph.producer(node).and_then(|id| graph.edges.get(id)) {
            let _ = writeln!(text, "  input: {}", graph.rule_name(edge));
            for (prefix, group) in [
                ("", &edge.explicit_in),
                ("| ", &edge.implicit_in),
                ("|| ", &edge.order_only),
            ] {
                for &source in group {
                    let _ = writeln!(text, "    {prefix}{}", graph.path(source));
                }
            }
        }
        if let Some(edge) = graph.producer(node).and_then(|id| graph.edges.get(id))
            && !edge.validations.is_empty()
        {
            text.push_str("  validations:\n");
            for &validation in &edge.validations {
                let _ = writeln!(text, "    {}", graph.path(validation));
            }
        }
        text.push_str("  outputs:\n");
        for edge in &graph.edges {
            if edge
                .inputs()
                .chain(edge.order_only.iter().copied())
                .any(|input| input == node)
            {
                for output in edge.outputs() {
                    let _ = writeln!(text, "    {}", graph.path(output));
                }
            }
        }
        let mut heading = false;
        for edge in &graph.edges {
            if edge.validations.contains(&node) {
                if !heading {
                    text.push_str("  validation for:\n");
                    heading = true;
                }
                for output in edge.outputs() {
                    let _ = writeln!(text, "    {}", graph.path(output));
                }
            }
        }
    }
    Ok(())
}

fn inputs(graph: &Manifest, args: &[String], text: &mut String) -> Result<(), NinjaError> {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        text.push_str("Usage: ninja -t inputs [-0] [-d] [-E] [targets]\n");
        return Ok(());
    }
    let mut delimiter = '\n';
    let mut dependency_order = false;
    let mut escape = true;
    let mut names = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-0" | "--print0" => delimiter = '\0',
            "-d" | "--dependency-order" => dependency_order = true,
            "-E" | "--no-shell-escape" => escape = false,
            other if other.starts_with('-') => {
                return Err(invalid(format!("Unknown inputs option '{other}'")));
            }
            _ => names.push(arg.clone()),
        }
    }
    let nodes = target_nodes(graph, &names)?;
    let edges = walk(graph, &nodes)?;
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for edge in edges.iter().filter_map(|&id| graph.edges.get(id)) {
        for node in edge.inputs().chain(edge.order_only.iter().copied()) {
            if seen.insert(node) {
                let path = graph.path(node);
                paths.push(if escape {
                    shell_quote(path, graph.windows).into_owned()
                } else {
                    path.into()
                });
            }
        }
    }
    if !dependency_order {
        paths.sort_unstable();
    }
    for path in paths {
        text.push_str(&path);
        text.push(delimiter);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wefti_host::PureHost;

    #[test]
    fn cleandead_keeps_live_paths_and_files_outside_the_build_directory() -> Result<(), NinjaError>
    {
        let host = PureHost::new("/b".into(), "/wefti".into());
        let dir = Path::new("/b");
        host.seed_file(&dir.join("build.ninja"), b"rule cc\n  command = cc\nbuild a.o: cc a.c | implicit.h || scan.dd order.h |@ validate.h\n  dyndep = scan.dd\n")?;
        host.seed_file(
            &dir.join("scan.dd"),
            b"ninja_dyndep_version = 1\nbuild a.o | shared.pcm: dyndep | dynamic.h\n",
        )?;
        host.seed_file(Path::new("/outside/another"), b"outside")?;
        host.symlink(Path::new("/outside"), &dir.join("external"))?;
        let entry = crate::build_log::Entry {
            start: 0,
            end: 0,
            mtime: 0,
            hash: 0,
        };
        let mut log = BuildLog::default();
        let live = [
            "a.o",
            "a.c",
            "implicit.h",
            "order.h",
            "validate.h",
            "shared.pcm",
            "dynamic.h",
            "scan.dd",
        ];
        for path in live.into_iter().chain(["dead.o"]) {
            if path != "scan.dd" {
                host.seed_file(&dir.join(path), b"file")?;
            }
            log.record(path, entry);
        }
        for path in ["/outside/another", "../outside/another", "external/another"] {
            log.record(path, entry);
        }
        log.write(&host, dir)?;
        assert_eq!(run_tool(dir, None, "cleandead", &[], &host)?, 0);
        for path in live {
            assert!(
                host.metadata(&dir.join(path), wefti_host::Follow::Yes)
                    .is_ok(),
                "{path}"
            );
        }
        assert!(
            host.metadata(Path::new("/outside/another"), wefti_host::Follow::Yes)
                .is_ok()
        );
        assert!(
            host.metadata(&dir.join("dead.o"), wefti_host::Follow::No)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn caret_targets_resolve_in_target_tools_but_not_clean() -> Result<(), NinjaError> {
        let host = PureHost::new("/b".into(), "/wefti".into());
        let dir = Path::new("/b");
        host.seed_file(
            &dir.join("build.ninja"),
            b"rule cc\n  command = cc -c $in -o $out\nrule link\n  command = ld $in -o $out\nbuild foo.o foo2.o: cc foo.c\nbuild bar.o: cc bar.c\nbuild app: link foo.o bar.o\nbuild lib: link foo.c\nbuild alias: phony foo.o\n",
        )?;
        let caret = ["foo.c^".to_owned()];
        for tool in ["query", "commands", "inputs", "deps"] {
            assert_eq!(run_tool(dir, None, tool, &caret, &host)?, 0, "{tool}");
        }
        let stream = host.stream_bytes(Stream::Stdout);
        assert_eq!(
            String::from_utf8_lossy(stream.as_slice()),
            "foo.o:\n  input: cc\n    foo.c\n  outputs:\n    app\n    alias\ncc -c foo.c -o foo.o foo2.o\nfoo.c\nfoo.o: deps not found\n"
        );
        for (tool, target, message) in [
            ("query", "app^", "'app' has no out edge"),
            ("commands", "nothing^", "unknown target 'nothing'"),
            ("inputs", "alias^", "'alias' has no out edge"),
            ("deps", "./nothing", "unknown target 'nothing'"),
        ] {
            let error = run_tool(dir, None, tool, &[target.to_owned()], &host).unwrap_err();
            assert_eq!(error.to_string(), message, "{tool} {target}");
        }
        Ok(())
    }

    #[test]
    fn clean_reports_unknown_targets_and_rules_and_keeps_going() -> Result<(), NinjaError> {
        let host = PureHost::new("/b".into(), "/wefti".into());
        let dir = Path::new("/b");
        host.seed_file(
            &dir.join("build.ninja"),
            b"rule cc\n  command = cc $in -o $out\nbuild a.o: cc a.c\nbuild b.o: cc b.c\nsubninja sub.ninja\n",
        )?;
        host.seed_file(
            &dir.join("sub.ninja"),
            b"rule subr\n  command = cc $in -o $out\nbuild u.o: subr u.c\n",
        )?;
        let cases: [(&[&str], &str, &str); 5] = [
            (&["nosuch", "a.o"], "1 files.", "unknown target 'nosuch'"),
            (&["a.c^"], "0 files.", "unknown target 'a.c^'"),
            (&[""], "0 files.", "failed to canonicalize '': empty path"),
            (&["-r", "subr", "cc"], "2 files.", "unknown rule 'subr'"),
            (&["-r", "phony"], "0 files.", ""),
        ];
        for (args, count, error) in cases {
            for path in ["a.o", "b.o", "u.o"] {
                host.seed_file(&dir.join(path), b"object")?;
            }
            let out = host.stream_bytes(Stream::Stdout).len();
            let err = host.stream_bytes(Stream::Stderr).len();
            let args = args.iter().map(|&arg| arg.to_owned()).collect::<Vec<_>>();
            let code = run_tool(dir, None, "clean", &args, &host)?;
            let stdout = host.stream_bytes(Stream::Stdout);
            let stderr = host.stream_bytes(Stream::Stderr);
            assert_eq!(
                String::from_utf8_lossy(stdout.as_slice().get(out..).unwrap_or_default()),
                format!("Cleaning... {count}\n"),
                "{args:?}"
            );
            let expected = if error.is_empty() {
                String::new()
            } else {
                format!("ninja: error: {error}\n")
            };
            assert_eq!(
                String::from_utf8_lossy(stderr.as_slice().get(err..).unwrap_or_default()),
                expected,
                "{args:?}"
            );
            assert_eq!(code, i32::from(!error.is_empty()), "{args:?}");
        }
        let error = run_tool(dir, None, "clean", &["-r".to_owned()], &host).unwrap_err();
        assert_eq!(error.to_string(), "expected a rule to clean");
        Ok(())
    }

    #[test]
    fn compdb_matches_ninja_layout_escaping_and_edge_selection() -> Result<(), NinjaError> {
        let host = PureHost::new("/b".into(), "/wefti".into());
        let dir = Path::new("/b");
        host.seed_file(
            &dir.join("build.ninja"),
            "rule cc\n  command = cc \"q\" \\\\ x\ty é \u{1}\u{8}\u{c}\u{1b}\u{7f} $in -o $out\nrule cat\n  command = cat $in_newline\nbuild a.o: cc a.c\nbuild y.o: cc | only_implicit.c\nbuild s.o: cc || oo.h\nbuild v.o: cc |@ val.c\nbuild f.o: cat a b\nbuild all: phony a.o\nbuild p: phony\n".as_bytes(),
        )?;
        assert_eq!(run_tool(dir, None, "compdb", &[], &host)?, 0);
        let cc = concat!(r#"cc \"q\" \\\\ x\ty é \u0001\b\f\u001b"#, "\u{7f}");
        let entry = |command: &str, file: &str, output: &str| {
            format!(
                "  {{\n    \"directory\": \"/b\",\n    \"command\": \"{command}\",\n    \"file\": \"{file}\",\n    \"output\": \"{output}\"\n  }}"
            )
        };
        let entries = [
            entry(&format!("{cc} a.c -o a.o"), "a.c", "a.o"),
            entry(&format!("{cc}  -o y.o"), "only_implicit.c", "y.o"),
            entry(&format!("{cc}  -o s.o"), "oo.h", "s.o"),
            entry(r"cat a\nb", "a", "f.o"),
            entry("", "a.o", "all"),
        ];
        let expected = format!("[\n{}\n]\n", entries.join(",\n"));
        let output = host.stream_bytes(Stream::Stdout);
        assert_eq!(String::from_utf8_lossy(output.as_slice()), expected);
        host.seed_file(&dir.join("build.ninja"), b"build p: phony\n")?;
        assert_eq!(run_tool(dir, None, "compdb", &[], &host)?, 0);
        let output = host.stream_bytes(Stream::Stdout);
        assert_eq!(
            output.as_slice().get(expected.len()..),
            Some(&b"[\n]\n"[..])
        );
        Ok(())
    }

    #[test]
    fn compdb_directory_is_the_physical_build_directory() -> Result<(), NinjaError> {
        let host = PureHost::new("/b".into(), "/wefti".into());
        let manifest = b"rule cc\n  command = cc $in -o $out\nbuild a.o: cc a.c\n";
        host.seed_file(Path::new("/b/build.ninja"), manifest)?;
        host.seed_file(Path::new("/b/sub/build.ninja"), manifest)?;
        host.seed_file(Path::new("/b/sub/deep/build.ninja"), manifest)?;
        host.symlink(Path::new("/b/sub"), Path::new("/b/link"))?;
        for (dir, expected) in [
            ("", "/b"),
            (".", "/b"),
            ("sub/./deep/..", "/b/sub"),
            ("sub/deep/", "/b/sub/deep"),
            ("link/deep", "/b/sub/deep"),
            ("/b/sub/deep", "/b/sub/deep"),
        ] {
            let before = host.stream_bytes(Stream::Stdout).len();
            assert_eq!(run_tool(Path::new(dir), None, "compdb", &[], &host)?, 0);
            let output = host.stream_bytes(Stream::Stdout);
            let database = wefti_json::parse(
                output.as_slice().get(before..).unwrap_or_default(),
                &wefti_json::ReadOptions::default(),
            )
            .map_err(|error| invalid(error.to_string()))?;
            assert_eq!(
                database
                    .as_array()
                    .and_then(|entries| entries.first()?.get("directory")?.as_str()),
                Some(expected),
                "{dir}"
            );
        }
        Ok(())
    }

    #[test]
    fn supports_inspection_and_maintenance_tools() -> Result<(), NinjaError> {
        let host = PureHost::new("/b".into(), "/wefti".into());
        let dir = Path::new("/b");
        host.seed_file(
            &dir.join("build.ninja"),
            b"rule cc\n  command = cc -c $in -o $out\nbuild a.o: cc a.c\ndefault a.o\n",
        )?;
        host.seed_file(&dir.join("a.o"), b"object")?;
        let mut log = BuildLog::default();
        let entry = crate::build_log::Entry {
            start: 0,
            end: 0,
            mtime: -1,
            hash: 1,
        };
        log.record("a.o", entry);
        log.record("dead.o", entry);
        log.write(&host, dir)?;
        host.seed_file(&dir.join("dead.o"), b"dead")?;
        restat_paths(&host, dir, &["a.o".into()])?;
        assert_ne!(BuildLog::load(&host, dir)?.entries["a.o"].mtime, -1);
        let names = ["a.o".to_owned()];
        for tool in [
            "query",
            "inputs",
            "commands",
            "targets",
            "compdb",
            "deps",
            "restat",
            "recompact",
            "cleandead",
            "clean",
        ] {
            let args = if matches!(tool, "query" | "inputs" | "deps") {
                &names[..]
            } else {
                &[]
            };
            assert_eq!(run_tool(dir, None, tool, args, &host)?, 0, "{tool}");
        }
        let stream = host.stream_bytes(Stream::Stdout);
        let output = String::from_utf8_lossy(stream.as_slice());
        assert!(output.contains("input: cc"));
        assert!(output.contains("cc -c a.c -o a.o"));
        assert!(output.contains("Cleaning... 1 files."));
        assert!(dirty::mtime(&host, &dir.join("dead.o"), false)?.is_none());
        assert!(dirty::mtime(&host, &dir.join("a.o"), false)?.is_none());
        Ok(())
    }
}
