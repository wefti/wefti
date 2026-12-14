#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Compare pinned upstream projects with CMake 4.5.1 through PATH.

The evaluator runs upstream build code.

L1 compares configure results. L2 compares Ninja dry runs. L3 compares the build,
CTest results, and installed files.

A schema 2 manifest (holdout v2) fixes the protocol: L1 and L2 with Ninja. It
also separates an oracle timeout from an oracle failure, names each oracle
failure with a fixed label, counts each public category, and records the tool
environment. Run --shard K/M on several machines, then combine the shard
reports with --merge. A merge accepts only shards of one binary, commit, and
manifest.

A schema 2 report records manifest_sha256, the SHA-256 digest of the manifest
bytes that the run read. --commitment compares this digest and the protocol,
schema, pool, and environment fields of the manifest with the public commitment
of unseen_qualify.py. A difference stops the run before it evaluates a project.

Each report records binary_sha256, the digest of the staged binary that the run
executes, and release_commit from --release-commit or GITHUB_SHA. The release
receipt verifier reads these two fields.
"""

import argparse
from collections import Counter
from contextlib import contextmanager
from dataclasses import dataclass
from functools import lru_cache
from hashlib import sha256
import json
import os
from pathlib import Path
import platform
import re
import shutil
import sys
import tempfile
import time
import tomllib
import xml.etree.ElementTree as ET

from normalize import normalize_codemodel_abstract_target_ties
from unseen_classify import CATEGORIES
from unseen_pool import CORPUS
from unseen_select import validate_pin

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "measure"))
from corpus_eval import install_tree  # noqa: E402
from ninja_canon import Normalizer, canonicalize  # noqa: E402
from oracle_prop_test import (  # noqa: E402
    clean_environment, executable, resolve_identity, run_command, validate_sha, validate_sha256, write_json,
)
from path_swap_eval import EXE_SUFFIX, TOOLS, succeeded, support_path, verify_path  # noqa: E402

LEVELS = ("L1", "L2", "L3")
GENERATORS = ("Ninja", "Xcode", "Visual Studio 17 2022", "Visual Studio 18 2026")
# A difference in one of these artifacts causes a second oracle configure.
REPEAT_ARTIFACTS = frozenset({"cache", "codemodel", "ninja"})
SCRATCH = None if os.name == "nt" else "/tmp"
CACHE_ENTRY = re.compile(r'^((?:"[^"]*"|[^":]+):[A-Z]+)=(.*)$')
DRY_RUN_PREFIX = re.compile(r"^\[\d+/\d+\] ", re.MULTILINE)
DIAGNOSTIC_CATEGORIES = {
    "unknown-command": r"unknown cmake command|unknown command",
    "genex": r"generator expression",
    "find-module": r"could not find|find_package",
    "policy": r"\bCMP\d{4}\b",
}
PROTOCOL_V2 = "unseen-v2:L1+L2:Ninja"
TIMEOUT = 120
TIMEOUT_V2 = 300
SUITES_V2 = ("dev-v2", "holdout-v2")
TIERS = ("50-199", "200-999", "1000+")
POLICY_MINIMUM = "-DCMAKE_POLICY_VERSION_MINIMUM=3.5"
SUBMODULES = ["git", "submodule", "update", "--quiet", "--init", "--recursive", "--depth", "1"]
ORACLE_RED_PATTERNS = (
    ("cmake-minimum-removed", r"Compatibility with CMake < 3\.5 has been removed"),
    ("missing-compiler", r"No CMAKE_\w+_COMPILER could be found|compiler identification is unknown"),
    ("missing-package", r"Could not find a package configuration file|Could NOT find"),
    ("missing-source", r"does not contain a CMakeLists\.txt|is not an existing directory|Cannot find source file"),
    ("configure-error", r"CMake Error"),
)
ORACLE_RED_REASONS = (*(label for label, _ in ORACLE_RED_PATTERNS), "crash", "dry-run", "other")
MIN_PUBLIC_CATEGORY_REPOS = 10
# Limits for the difference samples in project records.
SAMPLE_ENTRIES = 12
SAMPLE_NINJA_EDGES = 8
SAMPLE_CHARS = 160
SAMPLE_STDERR_CHARS = 300
_MISSING = object()
IDENTITY_KEYS = ("release_commit", "binary_sha256")
SHA256_DIGEST = re.compile(r"[0-9a-f]{64}")
# The suite of a qualification commitment, and its manifest digest field for each manifest suite.
COMMITMENT_SUITE = "holdout-v2"
COMMITMENT_DIGESTS = {"dev-v2": "dev_manifest_sha256", "holdout-v2": "sealed_manifest_sha256"}


def cache_entries(build):
    entries = {}
    for line in (build / "CMakeCache.txt").read_text(encoding="utf-8").splitlines():
        if line.startswith(("#", "//")):
            continue
        if match := CACHE_ENTRY.fullmatch(line):
            entries[match[1]] = match[2]
    return entries


def codemodel(build, normalize):
    """Resolve File API references before comparing their content."""
    reply = build / ".cmake/api/v1/reply"
    index = json.loads(next(reply.glob("index-*.json")).read_text(encoding="utf-8"))
    model = next(obj["jsonFile"] for obj in index["objects"] if obj["kind"] == "codemodel")
    active = set()

    @lru_cache(maxsize=None)
    def read_reply(name):
        if Path(name).name != name or not name.endswith(".json") or name in active:
            raise ValueError("Invalid File API reply reference.")
        active.add(name)
        try:
            data = json.loads((reply / name).read_text(encoding="utf-8"))
            return canonical(data)
        finally:
            active.remove(name)

    def canonical(value):
        if isinstance(value, dict):
            return {key: read_reply(item) if key == "jsonFile" else canonical(item)
                    for key, item in value.items()}
        if isinstance(value, list):
            return [canonical(item) for item in value]
        if isinstance(value, str):
            return normalize.text(value)
        return value

    return normalize_codemodel_abstract_target_ties(
        read_reply(model), dir_data_key="jsonFile"
    )


XCODE_PROJECT_GUID_RE = re.compile(r"^[0-9A-Fa-f]{24}$")
# `xcodebuild` emits a live NSLog timestamp, PID/TID, and temporary `.xcresult`
# bundle path on SDK failures even across two consecutive runs of the same
# upstream CMake binary. Mask only those volatile fields and keep the error
# body, SDK path, and line ordering intact.
XCODEBUILD_RESULT_BUNDLE_RE = re.compile(
    r"(?m)^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\.\d{3} "
    r"xcodebuild\[\d+:\d+\] "
    r"Writing error result bundle to [^\r\n]+/ResultBundle_[^\r\n]+\.xcresult$"
)


def normalize_volatile_stderr(text: str) -> str:
    return XCODEBUILD_RESULT_BUNDLE_RE.sub(
        "<timestamp> xcodebuild[<pid>:<tid>] Writing error result bundle to <xcodebuild-result-bundle>.xcresult",
        text,
    )


def capture_l1(build, source, tool_paths, configure, generator="Ninja"):
    errors = {}
    try:
        cache = cache_entries(build)
    except (OSError, ValueError) as error:
        cache, errors["cache"] = None, str(error)
    replacements = {}
    cache_tools = {}
    # Map tool locations and module roots to stable labels. The cmake label has
    # priority when all three shim names resolve to the same executable.
    for key, name in (("CMAKE_ROOT", "modules"), ("CMAKE_CPACK_COMMAND", "cpack"),
                      ("CMAKE_CTEST_COMMAND", "ctest"), ("CMAKE_EDIT_COMMAND", "ccmake"),
                      ("CMAKE_COMMAND", "cmake")):
        key += ":INTERNAL"
        label = f"<{name}>"
        if name in tool_paths:
            replacements[tool_paths[name]] = label
        path = (cache or {}).get(key, "")
        if Path(path).is_absolute():
            replacements[Path(path)] = label
            cache_tools[key] = label
    normalize = Normalizer(build, source, replacements)
    artifacts = {
        "exit": configure["returncode"],
        "stderr": normalize_volatile_stderr(normalize.text(configure["stderr"])).strip(),
    }
    if cache is not None:
        normalized_cache = {}
        for key, value in cache.items():
            # CMake's Xcode generator derives PROJECT_<name>_GUID_CMAKE from
            # CFUUIDCreate (cmGlobalXCodeGenerator.cxx:3886-3897, 5021-5026),
            # whereas target GUIDs are deterministic SHA-256 hashes.
            if (generator == "Xcode" and key.startswith("PROJECT_")
                    and key.endswith("_GUID_CMAKE:INTERNAL")
                    and XCODE_PROJECT_GUID_RE.fullmatch(value)):
                normalized_cache[key] = "<xcode-project-guid>"
            else:
                normalized_cache[key] = cache_tools.get(key, normalize.text(value))
        artifacts["cache"] = normalized_cache
    captures = [("codemodel", codemodel)]
    if generator == "Ninja":
        captures.append(("ninja", lambda build, normalize: canonicalize(normalize)))
    for name, capture in captures:
        try:
            artifacts[name] = capture(build, normalize)
        except (KeyError, OSError, ValueError, StopIteration, RecursionError) as error:
            errors[name] = str(error) or "Required File API or Ninja data is missing."
    return artifacts, errors, normalize


def git_environment():
    """Return an environment in which Git reads no user configuration and asks for no password."""
    return {**clean_environment(), "GIT_TERMINAL_PROMPT": "0",
            "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull}


def clone(project, source, timeout, env, log):
    """Fetch one commit with no history and check out that exact tree and its submodules."""
    source.mkdir()
    for command in (
        ["git", "init", "--quiet"],
        ["git", "fetch", "--quiet", "--no-tags", "--depth=1", project["url"], project["commit"]],
        ["git", "checkout", "--quiet", "--detach", "FETCH_HEAD"],
        ["git", "rev-parse", "HEAD"],
    ):
        result = run_command(command, source, timeout, env)
        log.append(result)
        if not succeeded(result):
            return False
    if result["stdout"].strip() != project["commit"] or not (source / "CMakeLists.txt").is_file():
        return False
    if project.get("submodules"):
        log.append(run_command(SUBMODULES, source, timeout, env))
        return succeeded(log[-1])
    return True


def restore_commands(commit, submodules):
    """Return the Git commands that undo every write of a configure to the source tree."""
    commands = [["git", "reset", "--quiet", "--hard", commit], ["git", "clean", "-ffdxq"]]
    if submodules:
        foreach = ["git", "submodule", "foreach", "--quiet", "--recursive"]
        commands += [[*foreach, "git", "reset", "--quiet", "--hard"], [*foreach, "git", "clean", "-ffdxq"]]
    return commands


def classify(result, default, diagnostics=True):
    """Name a failure. Read diagnostic text only if the caller permits it."""
    code = result["returncode"]
    if result["error"]:
        return "timeout"
    if code < 0:
        return "crash"
    if diagnostics:
        for category, pattern in DIAGNOSTIC_CATEGORIES.items():
            if re.search(pattern, result["stderr"], re.IGNORECASE):
                return category
    return default


def run_lane_command(command, cwd, timeout, env):
    """Resolve argv[0] via lane PATH so Windows CreateProcessW uses the staged lane binary."""
    resolved = shutil.which(str(command[0]), path=env.get("PATH"))
    argv = [resolved or command[0], *command[1:]]
    return run_command(argv, cwd, timeout, env)


def configure_lane(run, args, env, tool_paths, log, extra=()):
    source, build = run / "src", run / "build"
    (run / "home").mkdir()
    query = build / ".cmake/api/v1/query"
    query.mkdir(parents=True)
    (query / "codemodel-v2").touch()
    target = ["-A", args.arch] if args.arch else []
    configure = run_lane_command(["cmake", "-S", source, "-B", build, "-G", args.generator, *target, *extra],
                                 run, args.timeout, env)
    log["L1"] = configure
    if not succeeded(configure):
        return None, {}, None
    artifacts, errors, normalize = capture_l1(build, source, tool_paths, configure, args.generator)
    if errors:
        log["artifact_errors"] = errors
    return artifacts, errors, normalize


@contextmanager
def at_run_path(lane, run):
    """Move one configured lane to the shared path for the duration of a step."""
    lane.rename(run)
    try:
        yield
    finally:
        run.rename(lane)


def oracle_unstable(run, spent, project, differences, oracle, candidate, args, env, tool_paths, git_env, log):
    """Check whether the oracle also changes every artifact (and cache key) that differs.

    Configure the oracle again at the same path with a clean source tree. The
    source tree comes from the candidate lane, so a passing project pays nothing.
    """
    run.rename(spent)
    run.mkdir()
    (spent / "src").rename(run / "src")
    for command in restore_commands(project["commit"], project.get("submodules")):
        restored = run_command(command, run / "src", args.timeout, git_env)
        log["clone"].append(restored)
        if not succeeded(restored):
            return False
    repeat_log = {}
    repeat, errors, _ = configure_lane(run, args, env, tool_paths, repeat_log, project.get("configure_args", ()))
    log["oracle"]["L1_repeat"] = repeat_log["L1"]
    if repeat is None or errors:
        return False
    for key in differences:
        if key == "cache":
            ref_cache = oracle.get("cache", {})
            cand_cache = candidate.get("cache", {})
            rep_cache = repeat.get("cache", {})
            diff_keys = {k for k in set(ref_cache) | set(cand_cache) if ref_cache.get(k) != cand_cache.get(k)}
            if not diff_keys or not all(rep_cache.get(k) != ref_cache.get(k) for k in diff_keys):
                return False
        elif repeat.get(key) == oracle.get(key):
            return False
    return True


def junit_results(report, normalize):
    """Return the name and outcome of each CTest case, without times or output."""
    if not report.is_file():
        return []
    return sorted(
        (normalize.text(case.attrib["name"]), case.get("status", "run"),
         tuple(sorted(child.tag for child in case if child.tag in ("error", "failure", "skipped"))))
        for case in ET.parse(report).iter("testcase")
    )


def capture_install_tree(prefix, normalize):
    """Capture installed relative paths, entry types, symlink targets, and POSIX exec bits."""
    entries = []
    for entry in install_tree(prefix):
        item = dict(entry)
        full = prefix / entry["path"]
        if entry.get("type") == "symlink":
            item["target"] = normalize.text(os.readlink(full))
        elif entry.get("type") == "file" and os.name != "nt":
            item["executable"] = bool(full.lstat().st_mode & 0o111)
        entries.append(item)
    return entries


def l3_commands(args, run):
    multi_config = args.generator != "Ninja"
    config = ["--config", args.config] if multi_config else []
    return (
        ("build", ["cmake", "--build", "build", "--parallel", "2", *config]),
        ("ctest", ["ctest", "--test-dir", "build", *(["-C", args.config] if multi_config else []),
                   "--output-junit", str(run / "l3.xml"), "--timeout", str(args.timeout), "-j", "2",
                   "--no-tests=ignore"]),
        ("install", ["cmake", "--install", "build", "--prefix", str(run / "install"), *config]),
    )


def run_l3(lane, run, args, env, log, normalize):
    """Build, test, and install one lane. Stop at the first step that fails.

    Return the comparable artifacts and the failed (step, command result) or None.
    """
    artifacts = {}
    log["L3"] = {}
    with at_run_path(lane, run):
        for step, command in l3_commands(args, run):
            if step == "install" and not (run / "build/cmake_install.cmake").is_file():
                continue
            outcome = log["L3"][step] = run_lane_command(command, run, args.timeout, env)
            if not succeeded(outcome):
                return artifacts, (step, outcome)
            if step == "ctest":
                try:
                    artifacts[step] = junit_results(run / "l3.xml", normalize)
                except (ET.ParseError, KeyError) as error:
                    return artifacts, (step, {**outcome, "stderr": f"Invalid JUnit report: {error}"})
            elif step == "install":
                artifacts[step] = capture_install_tree(run / "install", normalize)
    return artifacts, None


def dry_commands(result, normalize):
    return {normalize.text(command.rstrip("\n"))
            for command in DRY_RUN_PREFIX.split(result["stdout"])[1:]}


def previews(oracle, wefti, limit=SAMPLE_CHARS):
    """Cut two texts to one window that shows their first difference. None stays None.

    The window starts at the first character if the difference is well inside the limit.
    Otherwise the window starts shortly before the difference, after a "…" mark.
    """
    start = 0
    if oracle is not None and wefti is not None and max(len(oracle), len(wefti)) > limit:
        common = len(os.path.commonprefix((oracle, wefti)))
        context = limit // 4
        if common >= limit - context:
            start = common - context

    def cut(text):
        if text is None:
            return None
        return ("…" + text[start:] if start else text)[:limit]

    return cut(oracle), cut(wefti)


def mapping_sample(oracle, wefti, label):
    """Sample the first differing keys of two maps that have text values."""
    sample = {"only_oracle": [], "only_wefti": [], "changed": []}
    differing = sorted(key for key in oracle.keys() | wefti.keys() if oracle.get(key) != wefti.get(key))
    for key in differing[:SAMPLE_ENTRIES]:
        name = key[:SAMPLE_CHARS]
        if key not in wefti:
            sample["only_oracle"].append(name)
        elif key not in oracle:
            sample["only_wefti"].append(name)
        else:
            before, after = previews(oracle[key], wefti[key])
            sample["changed"].append({label: name, "oracle": before, "wefti": after})
    return sample


def json_sample(oracle, wefti):
    """Sample the first differing JSON paths. A null preview means that the path is absent."""
    found = []

    def text(value):
        return None if value is _MISSING else json.dumps(value, sort_keys=True)

    def walk(before, after, path):
        if len(found) >= SAMPLE_ENTRIES or before == after:
            return
        if isinstance(before, dict) and isinstance(after, dict):
            for key in sorted(before.keys() | after.keys()):
                walk(before.get(key, _MISSING), after.get(key, _MISSING), f"{path}.{key}")
        elif isinstance(before, list) and isinstance(after, list):
            for index in range(max(len(before), len(after))):
                walk(before[index] if index < len(before) else _MISSING,
                     after[index] if index < len(after) else _MISSING, f"{path}[{index}]")
        else:
            left, right = previews(text(before), text(after))
            found.append({"path": path[:SAMPLE_CHARS], "oracle": left, "wefti": right})

    walk(oracle, wefti, "$")
    return found


def ninja_sample(oracle, wefti):
    """Sample the differing fields of canonical Ninja edges, matched by their outputs."""
    before, after = [{" ".join(row["outputs"] + row["implicit_outputs"]): row for row in rows}
                     for rows in (oracle, wefti)]
    differing = []
    for name in sorted(before.keys() | after.keys()):
        rows = before.get(name), after.get(name)
        if rows[0] == rows[1]:
            continue
        # An edge that only one lane has is identified by its command.
        fields = (["command"] if None in rows
                  else [field for field in sorted(rows[0]) if rows[0][field] != rows[1].get(field)])
        differing.extend((name, field, rows) for field in fields)

    sample = {"only_oracle": [], "only_wefti": []}
    for name, field, rows in differing[:SAMPLE_NINJA_EDGES]:
        label = f"{name[:70]} {field}: "
        values = [None if row is None else
                  row[field] if isinstance(row[field], str) else json.dumps(row[field])
                  for row in rows]
        for side, value in zip(sample, previews(*values, SAMPLE_CHARS - len(label))):
            if value is not None:
                sample[side].append(label + value)
    return sample


def l1_diff_sample(differences, oracle, candidate):
    """Show a bounded part of each L1 artifact that differs."""
    sample = {}
    if "cache" in differences:
        sample["cache"] = mapping_sample(oracle.get("cache", {}), candidate.get("cache", {}), "key")
    if "codemodel" in differences:
        sample["codemodel"] = json_sample(oracle.get("codemodel", _MISSING),
                                          candidate.get("codemodel", _MISSING))
    if "ninja" in differences:
        sample["ninja"] = ninja_sample(oracle.get("ninja", []), candidate.get("ninja", []))
    if "stderr" in differences:
        before, after = previews(oracle["stderr"], candidate["stderr"], SAMPLE_STDERR_CHARS)
        sample["stderr"] = {"oracle": before, "wefti": after}
    return sample


def install_sample(oracle, wefti):
    """Show a bounded set of the installed paths that differ."""
    before, after = [{entry["path"]: json.dumps({key: value for key, value in entry.items() if key != "path"},
                                                sort_keys=True)
                      for entry in entries}
                     for entries in (oracle, wefti)]
    return mapping_sample(before, after, "path")


def oracle_red_reason(command, level):
    """Name an oracle failure with a fixed public label. Never copy its text."""
    if command["returncode"] < 0:
        return "crash"
    if level == "L2":
        return "dry-run"
    return next((label for label, pattern in ORACLE_RED_PATTERNS
                 if re.search(pattern, command["stderr"])), "other")


def oracle_failed(result, level, command, args):
    """Record an oracle failure at one level and return the result."""
    label = "oracle-timeout" if args.schema_version >= 2 and command["error"] else "oracle-red"
    result["levels"][level] = result["failure_category"] = label
    if args.schema_version >= 2 and label == "oracle-red":
        result["oracle_red_reason"] = oracle_red_reason(command, level)
    return result


def evaluate(project, root, args, envs, tool_paths):
    # Samples contain project content. A sealed holdout record must not have them.
    details = project["split"] == "dev" or args.show_holdout_details
    result ={"name": project["name"], "split": project["split"], "levels": {},
              "commands": {"clone": [], "oracle": {}, "wefti": {}}}
    if args.schema_version >= 2:
        result["category"] = project["category"]
    levels, log = result["levels"], result["commands"]
    extra = project.get("configure_args", ())
    seed = root / "checkout"
    clone_env = git_environment()
    if not clone(project, seed, project.get("clone_timeout", args.clone_timeout), clone_env, log["clone"]):
        last = log["clone"][-1]
        # Git messages are not CMake diagnostics.
        result["failure_category"] = ("clone-timeout" if last["error"]
                                      else classify(last, "source", diagnostics=False))
        return result

    run = root / "run"
    run.mkdir()
    oracle_dir, wefti_dir = root / "oracle-run", root / "wefti-run"
    oracle_env, wefti_env = [{**env, "HOME": str(run / "home"),
                              "XDG_CACHE_HOME": str(run / "home/.cache")}
                             for env in envs]
    shutil.copytree(seed, run / "src", symlinks=True)
    oracle, oracle_errors, oracle_norm = configure_lane(
        run, args, oracle_env, tool_paths[0], log["oracle"], extra
    )
    if oracle is None:
        return oracle_failed(result, "L1", log["oracle"]["L1"], args)
    if oracle_errors:
        levels["L1"] = "unavailable"
        result["failure_category"] = "evaluation"
        return result
    run.rename(oracle_dir)
    run.mkdir()
    seed.rename(run / "src")
    candidate, candidate_errors, candidate_norm = configure_lane(
        run, args, wefti_env, tool_paths[1], log["wefti"], extra
    )
    result["configure_usable"] = candidate is not None and not candidate_errors
    if candidate is None:
        levels["L1"] = "fail"
        result["failure_category"] = classify(log["wefti"]["L1"], "configure")
        return result
    differences = sorted(key for key, value in oracle.items() if candidate.get(key) != value)
    if candidate_errors or differences:
        levels["L1"] = "fail"
        result["l1_differences"] = differences
        if (not candidate_errors and REPEAT_ARTIFACTS & set(differences)
                and oracle_unstable(run, wefti_dir, project, differences, oracle, candidate, args,
                                    oracle_env, tool_paths[0], clone_env, log)):
            levels["L1"] = result["failure_category"] = "oracle-unstable"
            return result
        if details and differences:
            result["l1_diff_sample"] = l1_diff_sample(differences, oracle, candidate)
        category = "generator" if {"codemodel", "ninja"} & set(differences) else "configure"
        result["failure_category"] = classify(
            log["wefti"]["L1"], category,
            diagnostics=candidate.get("stderr") != oracle["stderr"],
        )
        return result
    levels["L1"] = "pass"
    if args.level == "L1":
        return result

    run.rename(wefti_dir)
    if args.generator == "Ninja":
        command = ["ninja", "-C", "build", "-n", "-v"]
        with at_run_path(oracle_dir, run):
            reference = log["oracle"]["L2"] = run_lane_command(command, run, args.timeout, oracle_env)
        if not succeeded(reference):
            return oracle_failed(result, "L2", reference, args)
        with at_run_path(wefti_dir, run):
            dry_run = log["wefti"]["L2"] = run_lane_command(command, run, args.timeout, wefti_env)
        if (not succeeded(dry_run)
                or dry_commands(reference, oracle_norm) != dry_commands(dry_run, candidate_norm)):
            levels["L2"] = "fail"
            result["failure_category"] = (classify(dry_run, "generator")
                                          if not succeeded(dry_run) else "generator")
            return result
        levels["L2"] = "pass"
    if args.level == "L2":
        return result

    reference, failure = run_l3(oracle_dir, run, args, oracle_env, log["oracle"], oracle_norm)
    if failure:
        levels["L3"] = result["failure_category"] = "oracle-red"
        return result
    observed, failure = run_l3(wefti_dir, run, args, wefti_env, log["wefti"], candidate_norm)
    for step, _ in l3_commands(args, run):
        if failure and failure[0] == step:
            category = classify(failure[1], step, diagnostics=False)
        elif reference.get(step) != observed.get(step):
            category = step
        else:
            continue
        levels["L3"] = "fail"
        result["l3_differences"] = [step]
        result["failure_category"] = category
        # A failed install step has no tree to compare.
        if details and step == "install" and not (failure and failure[0] == step):
            result["l3_diff_sample"] = install_sample(reference.get(step, []), observed.get(step, []))
        return result
    levels["L3"] = "pass"
    return result


def oracle_tools(oracle):
    """Return the oracle cmake and the ctest and cpack beside it."""
    oracle = executable(oracle)
    return {name: executable(oracle if name == "cmake" else oracle.with_name(name + EXE_SUFFIX))
            for name in TOOLS}


def lane_environments(root, lanes, timeout):
    """Put the tools of each (lane, tools) pair first on a clean PATH. Return one environment per lane."""
    env = clean_environment()
    # Do not expose Cargo or rustc from the host PATH during project evaluation.
    path = os.pathsep.join(entry for entry in env["PATH"].split(os.pathsep) if entry
                           and not any(shutil.which(tool, path=entry) for tool in ("cargo", "rustc")))
    support = support_path(root, path)
    envs = []
    for lane, tools in lanes:
        if os.name == "nt":
            # Links need extra rights on Windows. Use the installation directory.
            bin_dir = tools["cmake"].parent
        else:
            bin_dir = root / lane
            bin_dir.mkdir()
            for name, path in tools.items():
                (bin_dir / name).symlink_to(path)
        lane_env = {**env, "PATH": os.pathsep.join(map(str, [bin_dir, *support])),
                    "NINJA_STATUS": "[%f/%t] "}
        verify_path(bin_dir, root, timeout, lane_env)
        envs.append(lane_env)
        tools.update({name: bin_dir / (name + EXE_SUFFIX) for name in TOOLS})
    return envs


def setup_paths(root, args):
    stage = args.stage.absolute()
    if not (stage / f"cmake{EXE_SUFFIX}").is_file():
        stage /= "bin"
    tool_paths = [oracle_tools(args.oracle), {name: executable(stage / (name + EXE_SUFFIX)) for name in TOOLS}]
    if tool_paths[0]["cmake"].resolve() == tool_paths[1]["cmake"].resolve():
        raise ValueError("The oracle and stage must use different executables.")
    envs = lane_environments(root, zip(("oracle", "wefti"), tool_paths), args.timeout)
    if args.generator == "Ninja" and not shutil.which("ninja", path=envs[0]["PATH"]):
        raise ValueError("Ninja is required on PATH.")
    return envs, tool_paths


def environment_fingerprint(env, cwd):
    """Name the tools that decide a configure result. The digest covers every field."""
    def first_line(*command):
        try:
            result = run_lane_command(list(command), cwd, 60, env)
        except OSError:
            return None
        lines = result["stdout"].splitlines() if succeeded(result) else []
        return lines[0].strip() if lines else None

    fields = {"system": platform.system(), "machine": platform.machine(),
              "cmake": first_line("cmake", "--version"), "ninja": first_line("ninja", "--version"),
              "cc": first_line("cc", "--version"), "cxx": first_line("c++", "--version")}
    if fields["system"] == "Darwin":
        fields["sdk"] = first_line("xcrun", "--show-sdk-version")
    return {**fields, "sha256": sha256(json.dumps(fields, sort_keys=True).encode()).hexdigest()}


def shard(value):
    match = re.fullmatch(r"([1-9]\d*)/([1-9]\d*)", value)
    if match and (int(match[1]) <= int(match[2])):
        return int(match[1]), int(match[2])
    raise argparse.ArgumentTypeError("Use a one-based shard K/M with 1 <= K <= M.")


@dataclass(frozen=True)
class Manifest:
    """The projects of an unseen manifest. Schema 2 adds the suite and its frozen inputs."""

    projects: list
    schema_version: int = 1
    suite: str | None = None
    protocol: str | None = None
    pool_sha256: str | None = None
    environment_sha256: str | None = None
    manifest_sha256: str | None = None


def is_digest(value):
    return isinstance(value, str) and SHA256_DIGEST.fullmatch(value) is not None


def check_v2_project(project):
    timeout = project.get("clone_timeout")
    arguments = project.get("configure_args")
    if (project.get("category") not in CATEGORIES or project.get("tier") not in TIERS
            or not isinstance(project.get("submodules"), bool)
            or not isinstance(arguments, list) or any(argument != POLICY_MINIMUM for argument in arguments)
            or type(timeout) is not int or timeout <= 0):
        raise ValueError("A schema 2 project has an invalid category, tier, submodules, "
                         "configure_args, or clone_timeout value.")


def load_manifest(path):
    """Parse a manifest. For schema 2, record the SHA-256 digest of the bytes that this function parsed."""
    content = path.read_bytes()
    data = tomllib.loads(content.decode("utf-8"))
    schema_version, projects = data.get("schema_version", 1), data["project"]
    names = set()
    for project in projects:
        validate_pin(project["name"], project["url"], project["commit"])
        key = project["name"].lower()
        if key in names or project["split"] not in {"dev", "holdout"}:
            raise ValueError("The manifest contains a duplicate repository or an invalid split.")
        names.add(key)
        if schema_version == 2:
            check_v2_project(project)
    if schema_version == 1:
        return Manifest(projects)
    digests = [data.get(key) for key in ("pool_sha256", "environment_sha256")]
    if (schema_version != 2 or data.get("suite") not in SUITES_V2 or data.get("protocol") != PROTOCOL_V2
            or not all(map(is_digest, digests))):
        raise ValueError("The manifest has an unsupported schema, suite, protocol, or digest.")
    return Manifest(projects, 2, data["suite"], data["protocol"], *digests, sha256(content).hexdigest())


def check_commitment(manifest, path):
    """Stop unless the public commitment of unseen_qualify.py records this schema 2 manifest.

    Name only the fields that differ. The commitment and the manifest header hold no project data.
    """
    if manifest.schema_version != 2:
        raise ValueError("--commitment requires a schema 2 manifest.")
    commitment = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(commitment, dict) or commitment.get("suite") != COMMITMENT_SUITE:
        raise ValueError(f"The commitment is not a {COMMITMENT_SUITE} commitment of unseen_qualify.py.")
    expected = {"schema_version": manifest.schema_version, "protocol": manifest.protocol,
                "pool_sha256": manifest.pool_sha256, "environment_sha256": manifest.environment_sha256,
                COMMITMENT_DIGESTS[manifest.suite]: manifest.manifest_sha256}
    different = [key for key, value in expected.items()
                 if type(commitment.get(key)) is not type(value) or commitment.get(key) != value]
    if different:
        raise ValueError(f"The manifest does not match the commitment: {', '.join(different)}.")


def select_projects(args, manifest=None):
    manifest = manifest or load_manifest(args.manifest)
    selected = [project for project in manifest.projects
                if args.split == "all" or args.split == project["split"]]
    index, count = args.shard
    return selected[index - 1::count][:args.limit]


def public_record(result, schema_version):
    """Keep the fields that name no repository and quote no project text."""
    keys = ("levels", "failure_category", "configure_usable")
    if schema_version >= 2:
        keys += ("category", "oracle_red_reason")
    return {key: result[key] for key in keys if key in result}


def verdict(result, rungs):
    """Return pass or fail for an oracle-green project, or None for an ineligible one."""
    states = [result["levels"].get(rung) for rung in rungs]
    if "fail" in states:
        return "fail"
    return "pass" if all(state == "pass" for state in states) else None


def category_rows(results, rungs):
    """Count each public category. Leave out a category with too few eligible projects."""
    rows = []
    for category in CATEGORIES:
        verdicts = Counter(verdict(result, rungs) for result in results if result.get("category") == category)
        eligible = verdicts["pass"] + verdicts["fail"]
        if eligible >= MIN_PUBLIC_CATEGORY_REPOS:
            rows.append({"category": category, "reposTotal": eligible, "reposPassed": verdicts["pass"]})
    return rows


def summary(results, level, schema_version=1):
    rungs = LEVELS[:LEVELS.index(level) + 1]
    rates = {}
    for rung in rungs:
        counts = Counter(result["levels"].get(rung) for result in results)
        passed, eligible = counts["pass"], counts["pass"] + counts["fail"]
        rates[rung] = {"passed": passed, "eligible": eligible,
                       "rate": passed / eligible if eligible else None}
    histogram = Counter(result["failure_category"] for result in results if "failure_category" in result)
    # Only an oracle-green project has this field.
    usable = [result["configure_usable"] for result in results if "configure_usable" in result]
    usability = {"passed": sum(usable), "eligible": len(usable),
                 "rate": sum(usable) / len(usable) if usable else None}
    data = {"configure_usability": usability, "pass_rates": rates,
            "failure_categories": dict(sorted(histogram.items()))}
    if schema_version >= 2:
        reasons = Counter(result["oracle_red_reason"] for result in results if "oracle_red_reason" in result)
        data.update(projects_total=len(results), oracle_red_reasons=dict(sorted(reasons.items())),
                    categories=category_rows(results, rungs))
    return data


def run_identity(tool_paths, args):
    """Return the release_commit and binary_sha256 of the Wefti binary that the run executes."""
    identity = resolve_identity(tool_paths[1]["cmake"].resolve(), args.release_commit, args.binary_sha256)
    return {key: identity[key] for key in IDENTITY_KEYS if key in identity}


def build_report(rows, level, manifest, environment=None, shard_index=(1, 1), details=False, identity=None):
    """Summarize each split. Keep project details for the dev split, or for all with details."""
    report = dict(identity or {})
    if manifest.schema_version >= 2:
        report.update(schema_version=2, suite=manifest.suite, protocol=manifest.protocol,
                      pool_sha256=manifest.pool_sha256, manifest_sha256=manifest.manifest_sha256,
                      environment=environment)
        if shard_index[1] > 1:
            report["shard"] = "{}/{}".format(*shard_index)
    for split, results in rows.items():
        report[split] = summary(results, level, manifest.schema_version)
        if split == "dev" or details:
            report[split]["projects"] = results
        if "shard" in report:
            report[split]["records"] = [public_record(result, 2) for result in results]
    return report


def merge_reports(paths):
    """Combine the shard reports of one schema 2 run.

    Return the manifest data, rows, environment, and identity.
    """
    reports = [json.loads(path.read_text(encoding="utf-8")) for path in paths]
    first = reports[0]
    same = ("schema_version", "suite", "protocol", "pool_sha256", "manifest_sha256", "environment")
    if any(report.get("schema_version") != 2 or "shard" not in report for report in reports):
        raise ValueError("--merge reads only schema 2 shard reports.")
    if any([report.get(key) for key in same] != [first.get(key) for key in same] for report in reports):
        raise ValueError("The shard reports come from different manifests or tool environments.")
    if not is_digest(first.get("manifest_sha256")):
        raise ValueError("The shard reports must record the same valid manifest_sha256.")
    if not first.get("binary_sha256") or any(
            [report.get(key) for key in IDENTITY_KEYS] != [first.get(key) for key in IDENTITY_KEYS]
            for report in reports):
        raise ValueError("The shard reports must record the same release_commit and binary_sha256.")
    try:
        shards = sorted(shard(report["shard"]) for report in reports)
    except argparse.ArgumentTypeError as error:
        raise ValueError(str(error)) from None
    if shards != [(index, shards[0][1]) for index in range(1, shards[0][1] + 1)]:
        raise ValueError("The shard reports must cover shards 1 to M once each.")
    rows = {}
    for split in ("dev", "holdout"):
        parts = [report[split] for report in reports if split in report]
        if parts:
            rows[split] = [row for part in parts for row in part.get("projects") or part["records"]]
    manifest = Manifest([], 2, first["suite"], first["protocol"], first["pool_sha256"],
                        manifest_sha256=first["manifest_sha256"])
    return manifest, rows, first["environment"], {key: first[key] for key in IDENTITY_KEYS if key in first}


def percent(rate):
    return "—" if rate is None else f"{rate:.1%}"


def markdown(report):
    lines = ["# Unseen corpus results", "",
             "Pass rates use the projects that reached each level and passed the oracle check.", ""]
    if "suite" in report:
        environment = report["environment"]
        lines.extend((f'Suite {report["suite"]}, protocol `{report["protocol"]}`. Tool environment '
                      f'`{environment["sha256"][:12]}`'
                      + ("" if environment.get("matches_manifest", True) else
                         ", which differs from the qualification environment") + ".", ""))
    for split in ("dev", "holdout"):
        if split not in report:
            continue
        data = report[split]
        usability = data["configure_usability"]
        lines.extend((f"## {split}", "",
                      f'Configure usability: {usability["passed"]} of {usability["eligible"]} '
                      f'oracle-green projects ({percent(usability["rate"])}).', "",
                      "| Level | Passed | Eligible | Pass rate |",
                      "| --- | ---: | ---: | ---: |"))
        for level, stats in data["pass_rates"].items():
            lines.append(f'| {level} | {stats["passed"]} | {stats["eligible"]} | '
                         f'{percent(stats["rate"])} |')
        lines.extend(("", "### Failure categories", ""))
        lines.extend(f"- {category} ({count})" for category, count in data["failure_categories"].items())
        if not data["failure_categories"]:
            lines.append("None.")
        if "categories" in data:
            lines.extend(("", "### Oracle failure reasons", ""))
            lines.extend(f"- {reason} ({count})" for reason, count in data["oracle_red_reasons"].items())
            if not data["oracle_red_reasons"]:
                lines.append("None.")
            lines.extend(("", f"### Categories with at least {MIN_PUBLIC_CATEGORY_REPOS} eligible projects", "",
                          "| Category | Passed | Eligible | Pass rate |", "| --- | ---: | ---: | ---: |"))
            lines.extend(f'| {row["category"]} | {row["reposPassed"]} | {row["reposTotal"]} | '
                         f'{percent(row["reposPassed"] / row["reposTotal"])} |' for row in data["categories"])
        if "projects" in data:
            lines.extend(("", "### Projects", ""))
            for result in data["projects"]:
                status = ", ".join(f"{level} {state}" for level, state in result["levels"].items())
                lines.append(f'- `{result["name"]}` — {status or result["failure_category"]}')
        lines.append("")
    return "\n".join(lines)


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, default=CORPUS / "unseen.toml")
    parser.add_argument("--split", choices=("dev", "holdout", "all"), default="dev")
    parser.add_argument("--limit", type=int, help="Limit the number of projects after sharding.")
    parser.add_argument("--shard", type=shard, default=(1, 1))
    parser.add_argument("--merge", type=Path, nargs="+", metavar="REPORT",
                        help="Combine the JSON reports of all shards of one schema 2 run. Run nothing.")
    parser.add_argument("--commitment", type=Path, metavar="JSON",
                        help="Require that this unseen_qualify.py commitment records the schema 2 manifest.")
    parser.add_argument("--stage", type=Path)
    parser.add_argument("--oracle", type=Path)
    parser.add_argument("--level", choices=LEVELS, default="L1")
    parser.add_argument("--generator", choices=GENERATORS, default="Ninja")
    parser.add_argument("--arch", help="Set the platform (-A) for a Visual Studio generator.")
    parser.add_argument("--config", default="Debug", help="Configuration for a multi-config generator.")
    parser.add_argument("--timeout", type=int,
                        help=f"Set the time limit per command in seconds. Default: {TIMEOUT}, or {TIMEOUT_V2} "
                             "for a schema 2 manifest.")
    parser.add_argument("--clone-timeout", type=int,
                        help="Set the time limit per Git command. Default: max(--timeout, 240).")
    parser.add_argument("--release-commit", help="Record this Wefti commit as release_commit. Default: GITHUB_SHA.")
    parser.add_argument("--binary-sha256", help="Require this SHA-256 digest of the staged Wefti binary.")
    parser.add_argument("--out-json", type=Path, required=True)
    parser.add_argument("--out-md", type=Path, required=True)
    parser.add_argument("--show-holdout-details", action="store_true", help="Include holdout project details.")
    parser.set_defaults(schema_version=1)
    args = parser.parse_args(argv)
    if not args.merge and (args.stage is None or args.oracle is None):
        parser.error("Specify --stage and --oracle, or --merge.")
    if args.merge and args.commitment:
        parser.error("Use --commitment to evaluate a manifest, not with --merge.")
    if args.clone_timeout is None:
        args.clone_timeout = max(args.timeout or TIMEOUT, 240)
    if ((args.timeout is not None and args.timeout <= 0) or args.clone_timeout <= 0
            or (args.limit is not None and args.limit <= 0)):
        parser.error("Use positive values for --timeout, --clone-timeout, and --limit.")
    if args.arch and not args.generator.startswith("Visual Studio"):
        parser.error("Use --arch only with a Visual Studio generator.")
    if args.level == "L2" and args.generator != "Ninja":
        parser.error("L2 requires the Ninja generator.")
    if args.out_json.resolve() == args.out_md.resolve():
        parser.error("Specify separate JSON and Markdown output files.")
    try:
        if args.release_commit is not None:
            args.release_commit = validate_sha(args.release_commit, "--release-commit")
        if args.binary_sha256 is not None:
            args.binary_sha256 = validate_sha256(args.binary_sha256, "--binary-sha256")
    except ValueError as error:
        parser.error(str(error))
    return parser, args


CLEANUP_DELAYS = (0.2, 0.5, 1.0)


def remove_scratch(work):
    """Remove a scratch directory, retrying briefly if a late child write causes ENOTEMPTY."""
    for delay in CLEANUP_DELAYS:
        try:
            shutil.rmtree(work)
            return True
        except FileNotFoundError:
            return True
        except OSError:
            time.sleep(delay)
    shutil.rmtree(work, ignore_errors=True)
    return not os.path.lexists(work)


def evaluate_manifest(args, manifest):
    """Evaluate the selected projects. Return the rows of each split, the tool environment, and the identity."""
    args.schema_version = manifest.schema_version
    if manifest.schema_version >= 2 and (args.level, args.generator) != ("L2", "Ninja"):
        raise ValueError(f"The {PROTOCOL_V2} protocol requires --level L2 and the Ninja generator.")
    if manifest.schema_version >= 2 and args.timeout not in (None, TIMEOUT_V2):
        raise ValueError(f"The {PROTOCOL_V2} protocol uses --timeout {TIMEOUT_V2}.")
    args.timeout = args.timeout or (TIMEOUT_V2 if manifest.schema_version >= 2 else TIMEOUT)
    rows = {split: [] for split in ("dev", "holdout") if args.split in (split, "all")}
    projects = select_projects(args, manifest)
    if not projects:
        raise ValueError("The selection contains no projects.")
    environment = None
    with tempfile.TemporaryDirectory(prefix="wefti-unseen-tools-", dir=SCRATCH,
                                     ignore_cleanup_errors=True) as directory:
        envs, tool_paths = setup_paths(Path(directory).resolve(), args)
        identity = run_identity(tool_paths, args)
        if manifest.schema_version >= 2:
            environment = environment_fingerprint(envs[0], Path(directory))
            environment["matches_manifest"] = environment["sha256"] == manifest.environment_sha256
        for project in projects:
            split = project["split"]
            details = split == "dev" or args.show_holdout_details
            if details:
                print(f'Evaluate {project["name"]}.', flush=True)
            work = tempfile.mkdtemp(prefix="wefti-unseen-project-", dir=SCRATCH)
            try:
                try:
                    result = evaluate(project, Path(work).resolve(), args, envs, tool_paths)
                except (OSError, KeyError, TypeError, ValueError) as error:
                    result = {"name": project["name"], "levels": {},
                              "failure_category": "evaluation", "error": str(error)}
            finally:
                remove_scratch(work)
            rows[split].append(result if details else public_record(result, manifest.schema_version))
    return rows, environment, identity


def main(argv=None):
    parser, args = parse_args(argv)
    try:
        if args.merge:
            manifest, rows, environment, identity = merge_reports(args.merge)
            level = "L2"
        else:
            manifest = load_manifest(args.manifest)
            if args.commitment:
                check_commitment(manifest, args.commitment)
            rows, environment, identity = evaluate_manifest(args, manifest)
            level = args.level
        report = build_report(rows, level, manifest, environment,
                              (1, 1) if args.merge else args.shard, args.show_holdout_details, identity)
        write_json(args.out_json, report)
        args.out_md.parent.mkdir(parents=True, exist_ok=True)
        args.out_md.write_text(markdown(report), encoding="utf-8")
        print(json.dumps({split: summary(results, level, manifest.schema_version)
                          for split, results in rows.items()}, sort_keys=True))
    except (OSError, KeyError, TypeError, ValueError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
