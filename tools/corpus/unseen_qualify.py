#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Qualify a stratified sample of the unseen pool with the oracle and write holdout v2.

Wefti never runs here. Only Git, CMake 4.5.1, and Ninja run.

unseen_classify.py gives each pool repository a category, and its stars give a
tier. The 18 strata are the six categories times the three tiers. In each
stratum, the SHA-256 of the pool digest and the repository name sets the order.
The tool qualifies candidates in that order until 25 pass. A candidate passes
when all of these steps succeed:

1. A shallow clone of the pinned commit and its submodules.
2. An oracle configure with Ninja and then an oracle Ninja dry run, each in 300
   seconds. After the "Compatibility with CMake < 3.5 has been removed" error,
   and only after it, one more configure adds -DCMAKE_POLICY_VERSION_MINIMUM=3.5.
3. The same configure and dry run again, on a clean source tree at the same
   path. They must give the same exit status, diagnostics, cache, codemodel,
   Ninja manifest, and dry-run commands.

The first 5 admissions of each stratum form the public dev-v2 manifest. The
other 20 form the sealed holdout-v2 manifest. The public commitment records
digests and counts only, and the standard output shows aggregate counts only.

The JSONL ledger has one line for each qualified candidate, without its name.
A second run reads the ledger and qualifies only the candidates that it does not
have, so an interrupted run can continue. The ledger, the pool, and the public
order of a stratum together name each sealed repository: keep the ledger and the
pool private.
"""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor, as_completed
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
from types import SimpleNamespace

from unseen_classify import CATEGORIES, CLASSIFIER_SHA256, UNCLASSIFIED, classify
from unseen_eval import (
    POLICY_MINIMUM, PROTOCOL_V2, SCRATCH, SUBMODULES, TIERS, TIMEOUT_V2, clone, configure_lane, dry_commands,
    environment_fingerprint, git_environment, lane_environments, oracle_red_reason, oracle_tools,
    restore_commands, run_command, run_lane_command, succeeded,
)
from unseen_pool import CORPUS, MIN_STARS, ROOT, tracked_by_git
from unseen_select import validate_pin

STRATA = tuple((category, tier) for category in CATEGORIES for tier in TIERS)
PER_STRATUM = 25
DEV_PER_STRATUM = 5
CLONE_TIMEOUT = 240
SUBMODULE_CLONE_TIMEOUT = 600
DRY_RUN = ["ninja", "-C", "build", "-n", "-v"]
ADMITTED = "admitted"
CLEANUP_DELAYS = (0.5, 2.0)
BLANK_RECORD = {"outcome": None, "oracle_seconds": None, "source_mib": None, "submodules": False,
                "policy_minimum": False}


def star_tier(stars):
    return TIERS[0] if stars < 200 else TIERS[1] if stars < 1000 else TIERS[2]


def stratum_key(stratum):
    return "{}|{}".format(*stratum)


def load_pool(path):
    """Return the pool digest and its entries."""
    data = path.read_bytes()
    pool = json.loads(data)
    if not isinstance(pool, dict) or pool.get("schema_version") != 2 or not isinstance(pool.get("entries"), list):
        raise ValueError("The pool must be a schema 2 document of unseen_pool.py.")
    for entry in pool["entries"]:
        validate_pin(entry["name"], entry["url"], entry["head_sha"])
        if type(entry["stars"]) is not int or entry["stars"] < MIN_STARS:
            raise ValueError(f"A pool entry has fewer than {MIN_STARS} stars.")
    return sha256(data).hexdigest(), pool["entries"]


def strata(entries, pool_sha256):
    """Group the classified entries by stratum, each group in its seeded order."""
    groups = {stratum: [] for stratum in STRATA}
    for entry in entries:
        category = classify(entry)
        if category != UNCLASSIFIED:
            groups[(category, star_tier(entry["stars"]))].append(entry)
    for group in groups.values():
        group.sort(key=lambda entry: sha256(f"{pool_sha256}:{entry['name'].lower()}".encode()).digest())
    return groups


def source_mib(root):
    total = 0
    for directory, names, files in os.walk(root):
        names[:] = [name for name in names if name != ".git"]
        total += sum((Path(directory) / name).lstat().st_size for name in files if name != ".git")
    return round(total / 2**20, 1)


def reset(run, project, git_env):
    """Remove the build and home directories and undo every write to the source tree."""
    for directory in ("build", "home"):
        shutil.rmtree(run / directory, ignore_errors=True)
    for command in restore_commands(project["commit"], project["submodules"]):
        if not succeeded(run_command(command, run / "src", CLONE_TIMEOUT, git_env)):
            raise ValueError("Could not restore the source tree.")


def oracle_pass(run, env, tools, extra):
    """Configure and dry-run once. Return what the oracle produced, or the command that failed."""
    lane = SimpleNamespace(arch=None, generator="Ninja", timeout=TIMEOUT_V2)
    log = {}
    artifacts, errors, normalize = configure_lane(run, lane, env, tools, log, extra)
    if artifacts is None:
        return None, log["L1"]
    if errors:
        raise ValueError("The configure gave incomplete File API or Ninja data.")
    dry_run = run_lane_command(DRY_RUN, run, TIMEOUT_V2, env)
    if not succeeded(dry_run):
        return None, dry_run
    return (artifacts, dry_commands(dry_run, normalize)), None


def oracle_outcome(run, project, env, tools, git_env):
    """Return the outcome of the oracle steps and the configure arguments that the project needs."""
    extra = []
    first, failed = oracle_pass(run, env, tools, extra)
    if failed and not failed["error"] and oracle_red_reason(failed, "L1") == "cmake-minimum-removed":
        extra = [POLICY_MINIMUM]
        reset(run, project, git_env)
        first, failed = oracle_pass(run, env, tools, extra)
    if failed:
        return ("oracle-timeout" if failed["error"] else "oracle-red"), extra
    reset(run, project, git_env)
    second, failed = oracle_pass(run, env, tools, extra)
    if failed and failed["error"]:
        return "oracle-timeout", extra
    return (ADMITTED if second == first else "oracle-unstable"), extra


def qualify(entry, work, env, tools):
    """Qualify one pool entry and return its ledger fields."""
    project = {"url": entry["url"], "commit": entry["head_sha"], "submodules": False}
    record = dict(BLANK_RECORD)
    run = work / "run"
    run.mkdir()
    git_env = git_environment()
    log = []
    cloned = clone(project, run / "src", CLONE_TIMEOUT, git_env, log)
    if cloned and (run / "src/.gitmodules").is_file():
        project["submodules"] = record["submodules"] = True
        log.append(run_command(SUBMODULES, run / "src", SUBMODULE_CLONE_TIMEOUT, git_env))
        cloned = succeeded(log[-1])
    if not cloned:
        return {**record, "outcome": "clone-timeout" if log[-1]["error"] else "clone-failed"}
    record["source_mib"] = source_mib(run / "src")
    oracle_env = {**env, "HOME": str(run / "home"), "XDG_CACHE_HOME": str(run / "home/.cache")}
    started = time.monotonic()
    record["outcome"], extra = oracle_outcome(run, project, oracle_env, tools, git_env)
    record.update(oracle_seconds=round(time.monotonic() - started, 1), policy_minimum=bool(extra))
    return record


def remove_scratch(work):
    """Remove a scratch directory. Try again when a late write stops the removal, then leave it.

    A child process that a timeout stopped can still write into the tree while
    rmtree runs, which gives ENOTEMPTY. Each attempt has its own directory, so a
    directory that stays does not change the record of any attempt.
    """
    for delay in CLEANUP_DELAYS:
        try:
            shutil.rmtree(work)
            return True
        except FileNotFoundError:
            return True
        except OSError:
            time.sleep(delay)
    shutil.rmtree(work, ignore_errors=True)
    if not os.path.lexists(work):
        return True
    print(f"warning: could not remove the scratch directory {work}", file=sys.stderr, flush=True)
    return False


def attempt(entry, env, tools):
    """Qualify one entry in a new scratch directory and return its ledger fields.

    An error in the qualification gives the outcome "evaluation". An error when
    the tool removes the scratch directory does not change the outcome, and it
    does not stop the wave.
    """
    work = Path(tempfile.mkdtemp(prefix="wefti-qualify-", dir=SCRATCH)).resolve()
    try:
        return qualify(entry, work, env, tools)
    except (OSError, KeyError, TypeError, ValueError):
        return {**BLANK_RECORD, "outcome": "evaluation"}
    finally:
        remove_scratch(work)


def write_atomic(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    partial = path.with_name(path.name + ".tmp")
    partial.write_bytes(data)
    partial.replace(path)


def read_ledger(path, header):
    """Return the ledger records by (stratum, rank). Drop a partial last line that a crash left."""
    text = path.read_text(encoding="utf-8") if path.exists() else ""
    complete = text[:text.rfind("\n") + 1]
    lines = complete.splitlines()
    if not lines:
        complete = json.dumps(header, sort_keys=True) + "\n"
    elif json.loads(lines[0]) != header:
        raise ValueError(f"The ledger {path} belongs to another pool, classifier, protocol, or environment.")
    if complete != text:
        write_atomic(path, complete.encode())
    return {(record["stratum"], record["rank"]): record for record in map(json.loads, lines[1:])}


def next_ranks(candidates, known, key):
    """Return the unknown ranks that can still be among the first PER_STRATUM admissions."""
    admitted, unknown = 0, []
    for rank in range(len(candidates)):
        if admitted + len(unknown) >= PER_STRATUM:
            break
        record = known.get((key, rank))
        if record is None:
            unknown.append(rank)
        elif record["outcome"] == ADMITTED:
            admitted += 1
    return unknown


def admissions(candidates, known, key):
    """Return the first PER_STRATUM admissions in rank order and the attempts that they cost."""
    picked, attempts = [], 0
    for rank, entry in enumerate(candidates):
        if len(picked) == PER_STRATUM:
            break
        attempts += 1
        if known[(key, rank)]["outcome"] == ADMITTED:
            picked.append((entry, known[(key, rank)]))
    return picked, attempts


def run_waves(groups, known, ledger, attempt, jobs):
    """Qualify wave after wave until each stratum has its admissions or no more candidates."""
    wave_number = 0
    while wave := [(stratum, rank) for stratum, candidates in groups.items()
                   for rank in next_ranks(candidates, known, stratum_key(stratum))]:
        wave_number += 1
        print(f"Wave {wave_number}: qualify {len(wave)} candidates.", flush=True)
        with ThreadPoolExecutor(max_workers=jobs) as pool, ledger.open("a", encoding="utf-8") as stream:
            futures = {pool.submit(attempt, groups[stratum][rank]): (stratum, rank) for stratum, rank in wave}
            for future in as_completed(futures):
                stratum, rank = futures[future]
                record = {"stratum": stratum_key(stratum), "rank": rank, **future.result()}
                stream.write(json.dumps(record, sort_keys=True) + "\n")
                stream.flush()
                known[(record["stratum"], rank)] = record


def manifest_text(suite, split, rows, pool_sha256, environment_sha256):
    def quoted(value):
        return json.dumps(value, ensure_ascii=False)

    lines = ["# SPDX-License-Identifier: MIT OR Apache-2.0",
             f"# {suite}. tools/corpus/unseen_qualify.py wrote this file. Do not edit it.",
             "schema_version = 2", f"suite = {quoted(suite)}", f"protocol = {quoted(PROTOCOL_V2)}",
             f"pool_sha256 = {quoted(pool_sha256)}", f"environment_sha256 = {quoted(environment_sha256)}"]
    for (category, tier), entry, record in rows:
        submodules = record["submodules"]
        lines += ["", "[[project]]", f"name = {quoted(entry['name'])}", f"url = {quoted(entry['url'])}",
                  f"commit = {quoted(entry['head_sha'])}", f"split = {quoted(split)}",
                  f"category = {quoted(category)}", f"tier = {quoted(tier)}",
                  f"submodules = {'true' if submodules else 'false'}",
                  f"configure_args = {quoted([POLICY_MINIMUM] if record['policy_minimum'] else [])}",
                  f"clone_timeout = {SUBMODULE_CLONE_TIMEOUT if submodules else CLONE_TIMEOUT}"]
    return ("\n".join(lines) + "\n").encode()


def qualify_pool(args, env, tools, environment_sha256):
    """Qualify the pool, write the manifests and the commitment, and return the commitment."""
    pool_sha256, entries = load_pool(args.pool)
    groups = strata(entries, pool_sha256)
    header = {"pool_sha256": pool_sha256, "classifier_sha256": CLASSIFIER_SHA256, "protocol": PROTOCOL_V2,
              "environment_sha256": environment_sha256}
    known = read_ledger(args.ledger, header)

    run_waves(groups, known, args.ledger, lambda entry: attempt(entry, env, tools), args.jobs)
    dev, holdout, rows, outcomes = [], [], [], Counter()
    for stratum, candidates in groups.items():
        key = stratum_key(stratum)
        picked, attempts = admissions(candidates, known, key)
        if len(picked) < PER_STRATUM:
            raise ValueError(f"The stratum {key} has {len(picked)} qualified repositories of "
                             f"{len(candidates)} candidates. It needs {PER_STRATUM}.")
        outcomes.update(known[(key, rank)]["outcome"] for rank in range(attempts))
        dev += [(stratum, entry, record) for entry, record in picked[:DEV_PER_STRATUM]]
        holdout += [(stratum, entry, record) for entry, record in picked[DEV_PER_STRATUM:]]
        rows.append({"category": stratum[0], "tier": stratum[1], "candidates": len(candidates),
                     "attempts": attempts, "admitted": len(picked)})
    dev_bytes = manifest_text("dev-v2", "dev", dev, pool_sha256, environment_sha256)
    sealed_bytes = manifest_text("holdout-v2", "holdout", holdout, pool_sha256, environment_sha256)
    classified = sum(row["candidates"] for row in rows)
    commitment = {
        "suite": "holdout-v2", "schema_version": 2, "protocol": PROTOCOL_V2,
        "pool_sha256": pool_sha256, "classifier_sha256": CLASSIFIER_SHA256,
        "environment_sha256": environment_sha256,
        "dev_manifest_sha256": sha256(dev_bytes).hexdigest(),
        "sealed_manifest_sha256": sha256(sealed_bytes).hexdigest(),
        "per_stratum": PER_STRATUM, "dev_per_stratum": DEV_PER_STRATUM, "strata": rows,
        "totals": {"pool": len(entries), "unclassified": len(entries) - classified, "candidates": classified,
                   "attempts": sum(row["attempts"] for row in rows), "dev": len(dev), "holdout": len(holdout)},
        "outcomes": dict(sorted(outcomes.items())),
    }
    write_atomic(args.dev_out, dev_bytes)
    write_atomic(args.holdout_out, sealed_bytes)
    write_atomic(args.commitment_out, (json.dumps(commitment, indent=2) + "\n").encode())
    return commitment


def oracle_environment(root, oracle):
    """Return the oracle lane environment of the evaluator and its tool paths."""
    tools = oracle_tools(oracle)
    [env] = lane_environments(root, [("oracle", tools)], TIMEOUT_V2)
    if not shutil.which("ninja", path=env["PATH"]):
        raise ValueError("Ninja is required on PATH.")
    return env, tools


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("pool", type=Path, help="Read the schema 2 pool of unseen_pool.py.")
    parser.add_argument("--oracle", type=Path, default=os.environ.get("WEFTI_ORACLE_CMAKE"),
                        help="CMake 4.5.1. Default: $WEFTI_ORACLE_CMAKE.")
    parser.add_argument("--ledger", type=Path, required=True,
                        help="Read and extend the JSONL ledger. Keep it private.")
    parser.add_argument("--holdout-out", type=Path, required=True,
                        help="Write the sealed holdout-v2 manifest here. Keep it private.")
    parser.add_argument("--dev-out", type=Path, default=CORPUS / "dev-v2.toml")
    parser.add_argument("--commitment-out", type=Path, default=CORPUS / "holdout-v2.commitment.json")
    parser.add_argument("--jobs", type=int, default=4, help="Qualify this many candidates at the same time.")
    args = parser.parse_args(argv)
    if args.oracle is None:
        parser.error("Set --oracle or source env/env.sh.")
    if args.jobs < 1:
        parser.error("--jobs must be at least 1.")
    outputs = [path.resolve() for path in (args.ledger, args.holdout_out, args.dev_out, args.commitment_out)]
    if len(set(outputs)) != len(outputs):
        parser.error("Use a different path for each output.")
    for path in outputs[:2]:
        if tracked_by_git(path):
            parser.error(f"Git can track {path}. Write the ledger and the sealed manifest outside the "
                         "repository or to an ignored path, for example env/corpus/.")
    return parser, args


def main(argv=None):
    parser, args = parse_args(argv)
    try:
        with tempfile.TemporaryDirectory(prefix="wefti-qualify-tools-", dir=SCRATCH,
                                         ignore_cleanup_errors=True) as directory:
            root = Path(directory).resolve()
            env, tools = oracle_environment(root, args.oracle)
            environment_sha256 = environment_fingerprint(env, root)["sha256"]
            commitment = qualify_pool(args, env, tools, environment_sha256)
    except (OSError, KeyError, TypeError, ValueError) as error:
        parser.exit(1, f"{error}\n")
    totals = commitment["totals"]
    outcomes = ", ".join(f"{label} {count}" for label, count in commitment["outcomes"].items())
    print(f"Qualified {totals['attempts']} of {totals['candidates']} candidates in {len(STRATA)} strata "
          f"({outcomes}). dev-v2 has {totals['dev']} projects. holdout-v2 has {totals['holdout']} sealed "
          f"projects. sealed_manifest_sha256={commitment['sealed_manifest_sha256']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
