#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Run wefti-fuzz on each fuzz target and write one release receipt per target.

The fuzz lane of assemble_release_receipts.py reads fuzz/<target>.json. The
dashboard gate adds the iterations and the failures of all the receipts, so a
receipt must hold exactly these fields of one complete run:

* iterations: the number of inputs that ran.
* failures: a list with the seed and the outcome of each failed input.
* release_commit and binary_sha256: the identity of the release binary.

wefti-fuzz prints its result to standard error only. This tool parses that
summary and refuses a run whose summary is missing, whose iteration count is
not the requested count, or whose failure lines do not agree with the summary
and the exit code. A refused run writes no receipt.

Without --target, the tool runs every target that `wefti-fuzz` names in its
usage text. Build the fuzzer from the release commit first:

    cargo build --profile fuzz --bin wefti-fuzz
    python3 tools/measure/fuzz_receipts.py --fuzz-bin target/fuzz/wefti-fuzz \\
        --out-dir <receipts>/fuzz --release-commit <sha> --binary-sha256 <digest>

Exit status: 0 when no input failed, 1 when an input failed (the receipts are
written), and 2 for a usage or run error.
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
SCHEMA = "wefti.fuzz-receipt.v1"
DEFAULT_ITERATIONS = 1_000_000
SUMMARY_RE = re.compile(r"^wefti-fuzz: (?P<target>[a-z][a-z0-9-]*): (?P<iterations>\d+) iterations, "
                        r"(?P<rejected>\d+) rejected, (?P<failures>\d+) failures$", re.MULTILINE)
FAILURE_RE = re.compile(r"^  seed (?P<seed>\d+): (?P<outcome>.*)$", re.MULTILINE)
SURFACES_RE = re.compile(r"^surfaces: (?P<names>.+)$", re.MULTILINE)
TARGET_RE = re.compile(r"[a-z][a-z0-9-]*")
SHA_RE = re.compile(r"[0-9a-f]{7,40}")
DIGEST_RE = re.compile(r"[0-9a-f]{64}")


def file_sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def fuzz_targets(fuzz_bin: Path) -> list[str]:
    """Return the targets that the usage text of wefti-fuzz names."""
    result = subprocess.run([str(fuzz_bin)], capture_output=True, text=True, timeout=60, check=False)
    match = SURFACES_RE.search(result.stderr)
    if result.returncode != 2 or match is None:
        raise ValueError(f"{fuzz_bin} printed no list of fuzz targets. Is it wefti-fuzz?")
    targets = [name.strip() for name in match.group("names").split(",")]
    if not targets or not all(TARGET_RE.fullmatch(name) for name in targets):
        raise ValueError(f"{fuzz_bin} printed a malformed list of fuzz targets.")
    return targets


def parse_run(target: str, iterations: int, exit_code: int, stderr: str) -> dict[str, Any]:
    """Return the counts and the failures of one run, or raise ValueError when they do not agree."""
    summaries = list(SUMMARY_RE.finditer(stderr))
    if len(summaries) != 1:
        detail = stderr.strip().splitlines()[-1:] or ["no output"]
        raise ValueError(f"{target}: wefti-fuzz gave no result summary (exit {exit_code}): {detail[0]}")
    summary = summaries[0]
    if summary.group("target") != target:
        raise ValueError(f"{target}: wefti-fuzz reported the target {summary.group('target')}.")
    ran = int(summary.group("iterations"))
    if ran != iterations:
        raise ValueError(f"{target}: wefti-fuzz ran {ran} inputs, not the requested {iterations}.")
    failures = [{"seed": int(match.group("seed")), "outcome": match.group("outcome")}
                for match in FAILURE_RE.finditer(stderr[summary.end():])]
    if len(failures) != int(summary.group("failures")):
        raise ValueError(f"{target}: the summary gives {summary.group('failures')} failures, "
                         f"but wefti-fuzz listed {len(failures)}.")
    if (exit_code == 0) != (not failures):
        raise ValueError(f"{target}: exit code {exit_code} does not agree with {len(failures)} failures.")
    return {"iterations": ran, "rejected": int(summary.group("rejected")), "failures": failures}


def write_atomic(path: Path, payload: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile("w", encoding="utf-8", dir=path.parent, delete=False) as stream:
        stream.write(json.dumps(payload, indent=2) + "\n")
    os.chmod(stream.name, 0o644)
    os.replace(stream.name, path)


def run_target(args: argparse.Namespace, target: str, fuzz_digest: str) -> dict[str, Any]:
    """Run one target and return its receipt."""
    options = ["--seed", str(args.seed), "--iterations", str(args.iterations)]
    if args.budget_ms is not None:
        options += ["--budget-ms", str(args.budget_ms)]
    started = time.monotonic()
    result = subprocess.run([str(args.fuzz_bin), target, *options], capture_output=True, text=True,
                            timeout=args.timeout, check=False)
    seconds = round(time.monotonic() - started, 1)
    counts = parse_run(target, args.iterations, result.returncode, result.stderr)
    return {
        "schema": SCHEMA,
        "target": target,
        "command": ["wefti-fuzz", target, *options],
        "seed": args.seed,
        **counts,
        "exit_code": result.returncode,
        "duration_seconds": seconds,
        "release_commit": args.release_commit,
        "binary_sha256": args.binary_sha256,
        "fuzz_binary_sha256": fuzz_digest,
    }


def parse_args(argv: list[str] | None) -> tuple[argparse.ArgumentParser, argparse.Namespace]:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--fuzz-bin", type=Path, default=ROOT / "target" / "fuzz" / "wefti-fuzz",
                        help="The wefti-fuzz binary of the release commit (default: target/fuzz/wefti-fuzz).")
    parser.add_argument("--out-dir", type=Path, required=True, help="Write <target>.json receipts here.")
    parser.add_argument("--target", action="append", default=[],
                        help="Run this target. Repeat for more. Default: every target.")
    parser.add_argument("--iterations", type=int, default=DEFAULT_ITERATIONS,
                        help=f"Inputs per target (default {DEFAULT_ITERATIONS:,}).")
    parser.add_argument("--seed", type=int, default=1, help="First seed (default 1).")
    parser.add_argument("--budget-ms", type=int, help="Time budget per input in milliseconds.")
    parser.add_argument("--timeout", type=float, help="Seconds for each target run (default: no limit).")
    parser.add_argument("--jobs", type=int, default=1, help="Run this many targets at the same time.")
    parser.add_argument("--release-commit", required=True, help="The commit of the release binary.")
    parser.add_argument("--binary-sha256", required=True, help="The SHA-256 digest of the release binary.")
    args = parser.parse_args(argv)
    args.release_commit = args.release_commit.strip().lower()
    args.binary_sha256 = args.binary_sha256.strip().lower()
    if not SHA_RE.fullmatch(args.release_commit):
        parser.error("--release-commit must be a 7 to 40 character hexadecimal commit SHA.")
    if not DIGEST_RE.fullmatch(args.binary_sha256):
        parser.error("--binary-sha256 must be a 64-character hexadecimal SHA-256 digest.")
    if args.iterations < 1 or args.seed < 0 or args.jobs < 1 or (args.budget_ms is not None and args.budget_ms < 1):
        parser.error("--iterations, --jobs, and --budget-ms must be positive, and --seed must not be negative.")
    for target in args.target:
        if not TARGET_RE.fullmatch(target):
            parser.error(f"{target!r} is not a fuzz target name.")
    return parser, args


def main(argv: list[str] | None = None) -> int:
    parser, args = parse_args(argv)
    if not (args.fuzz_bin.is_file() and os.access(args.fuzz_bin, os.X_OK)):
        parser.exit(2, f"fuzz_receipts: {args.fuzz_bin} is not an executable. "
                       "Run cargo build --profile fuzz --bin wefti-fuzz, or pass --fuzz-bin.\n")
    try:
        known = fuzz_targets(args.fuzz_bin)
        unknown = sorted(set(args.target) - set(known))
        if unknown:
            raise ValueError(f"wefti-fuzz has no target {', '.join(unknown)}. Targets: {', '.join(known)}.")
        targets = list(dict.fromkeys(args.target)) or known
        # A full run replaces the whole directory: the dashboard adds every *.json in it.
        stale = sorted(args.out_dir.glob("*.json")) if not args.target else \
            [args.out_dir / f"{target}.json" for target in targets]
        for path in stale:
            path.unlink(missing_ok=True)
        fuzz_digest = file_sha256(args.fuzz_bin)
        with ThreadPoolExecutor(max_workers=args.jobs) as pool:
            futures = [(target, pool.submit(run_target, args, target, fuzz_digest)) for target in targets]
            errors, failed = [], 0
            for target, future in futures:
                try:
                    receipt = future.result()
                except (OSError, ValueError, subprocess.TimeoutExpired) as error:
                    errors.append(str(error))
                    continue
                write_atomic(args.out_dir / f"{target}.json", receipt)
                failed += bool(receipt["failures"])
                print(f"{target}: {receipt['iterations']:,} inputs, {len(receipt['failures'])} failures, "
                      f"{receipt['duration_seconds']} s", flush=True)
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        parser.exit(2, f"fuzz_receipts: {error}\n")
    for error in errors:
        print(f"fuzz_receipts: {error}", file=sys.stderr)
    if errors:
        return 2
    print(f"Wrote {len(targets)} receipts to {args.out_dir}. {failed} targets had failures.")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
