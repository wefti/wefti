#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Write the frozen benchmark data of one release for the website.

The site reads site/data/benchmarks-<version>.json. This tool makes that file
from two release receipts, so that nobody copies medians or memory values by
hand:

* bench-eval.json from bench_eval.py gives the benchEval rows.
* bench-configure.json from bench_configure.py gives the benchConfigure rows.

Each receipt must record the release commit, and the binary SHA-256 digest
when you give --binary-sha256. scripts/reproduce-scorecard.sh writes both
values. The two receipts must come from the same host. A receipt of a debug
build is refused.

Example:
    python3 tools/measure/build_benchmark_data.py --receipts-dir <dir> \\
        --version 0.4.2 --commit <40-hex-sha> --binary-sha256 <64-hex-digest>

The output is deterministic: the same receipts and metadata give the same bytes.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import sys
import tempfile
from typing import Any

if __package__:
    from .build_dashboard_json import verify_report_identity
else:
    from build_dashboard_json import verify_report_identity

ROOT = Path(__file__).resolve().parents[2]
DATA = ROOT / "site" / "data"
TARGET_CMAKE_VERSION = "4.5.1"
MIB = 1024 * 1024
COMMIT_RE = re.compile(r"[0-9a-f]{40}")
DIGEST_RE = re.compile(r"[0-9a-f]{64}")
VERSION_RE = re.compile(r"\d+\.\d+\.\d+(?:-[0-9A-Za-z.]+)?")
EVAL_NAMES = ("bench-eval.json", "bench_eval.json")
CONFIGURE_NAMES = ("bench-configure.json", "bench_configure.json")


def release_version(value: str) -> str:
    """Return the version without a leading "v". The site file name uses this form."""
    version = value.strip().removeprefix("v")
    if not VERSION_RE.fullmatch(version):
        raise ValueError(f"--version must look like 0.4.2, not {value!r}.")
    return version


def release_commit(value: str) -> str:
    commit = value.strip().lower()
    if not COMMIT_RE.fullmatch(commit):
        raise ValueError("--commit must be the full 40-character commit SHA of the release.")
    return commit


def binary_digest(value: str | None) -> str | None:
    if value is None:
        return None
    digest = value.strip().lower()
    if not DIGEST_RE.fullmatch(digest):
        raise ValueError("--binary-sha256 must be a 64-character hexadecimal SHA-256 digest.")
    return digest


def number(value: Any, source: str) -> float | None:
    if value is None:
        return None
    if isinstance(value, bool) or not isinstance(value, (int, float)) or value < 0:
        raise ValueError(f"{source} has the value {value!r}, which is not a nonnegative number.")
    return value


def rows_of(report: dict[str, Any], source: str) -> list[dict[str, Any]]:
    rows = report.get("results")
    if not isinstance(rows, list) or not rows or not all(isinstance(row, dict) for row in rows):
        raise ValueError(f"{source} has no results list.")
    return rows


def eval_rows(report: dict[str, Any], source: str) -> list[dict[str, Any]]:
    """Convert bench_eval.py rows. bench_eval.py already rounds the medians and the memory."""
    rows = []
    for row in rows_of(report, source):
        name = row.get("name")
        if not isinstance(name, str) or not name:
            raise ValueError(f"{source} has a row without a name.")
        where = f"{source}: {name}"
        wefti, oracle = row.get("wefti"), row.get("oracle")
        if not isinstance(wefti, dict) or not isinstance(oracle, dict):
            raise ValueError(f"{where} has no wefti and oracle results.")
        rows.append({
            "name": name,
            "speedup": number(row.get("speedup"), where),
            "weftiMedianMs": number(wefti.get("median_ms"), where),
            "weftiPeakRssMiB": number(wefti.get("peak_rss_mib"), where),
            "cmakeMedianMs": number(oracle.get("median_ms"), where),
            "cmakePeakRssMiB": number(oracle.get("peak_rss_mib"), where),
        })
    return rows


def mib(value: Any, source: str) -> float | None:
    value = number(value, source)
    return None if value is None else value / MIB


def configure_rows(report: dict[str, Any], source: str) -> list[dict[str, Any]]:
    """Convert bench_configure.py rows. The name is "<project> (<case>)"."""
    rows = []
    for row in rows_of(report, source):
        project, case = row.get("project"), row.get("case")
        if not isinstance(project, str) or not isinstance(case, str) or not project or not case:
            raise ValueError(f"{source} has a row without a project and a case.")
        name = f"{project} ({case})"
        where = f"{source}: {name}"
        wefti, oracle = row.get("wefti"), row.get("oracle")
        if not isinstance(wefti, dict) or not isinstance(oracle, dict):
            raise ValueError(f"{where} has no wefti and oracle results.")
        rows.append({
            "name": name,
            "speedup": number(row.get("speedup"), where),
            "weftiMedianMs": number(wefti.get("median_ms"), where),
            "weftiP95Ms": number(wefti.get("p95_ms"), where),
            "weftiPeakRssMiB": mib(wefti.get("peak_rss_bytes"), where),
            "cmakeMedianMs": number(oracle.get("median_ms"), where),
            "cmakeP95Ms": number(oracle.get("p95_ms"), where),
            "cmakePeakRssMiB": mib(oracle.get("peak_rss_bytes"), where),
        })
    return rows


def host_of(report: dict[str, Any], source: str) -> tuple[str | None, float | None]:
    meta = report.get("meta") if isinstance(report.get("meta"), dict) else {}
    host = meta.get("host") if isinstance(meta.get("host"), dict) else meta.get("hardware")
    if not isinstance(host, dict):
        return None, None
    return host.get("cpu_model"), number(host.get("memory_gib"), source)


def refuse_debug_build(report: dict[str, Any], source: str) -> None:
    meta = report.get("meta") if isinstance(report.get("meta"), dict) else {}
    wefti = meta.get("wefti") if isinstance(meta.get("wefti"), dict) else {}
    if "debug" in (wefti.get("profile"), meta.get("wefti_profile")):
        raise ValueError(f"{source} measured a debug build of Wefti. Publish release measurements only.")


def refuse_another_oracle(report: dict[str, Any], source: str) -> None:
    meta = report.get("meta") if isinstance(report.get("meta"), dict) else {}
    oracle = meta.get("oracle") if isinstance(meta.get("oracle"), dict) else {}
    for value in (oracle.get("version"), meta.get("oracle_version")):
        if isinstance(value, str) and TARGET_CMAKE_VERSION not in value:
            raise ValueError(f"{source} measured the oracle {value!r}, not CMake {TARGET_CMAKE_VERSION}.")


def benchmark_data(eval_report: dict[str, Any], configure_report: dict[str, Any], *, version: str,
                   commit: str, digest: str | None, sources: tuple[str, str] = ("bench-eval.json",
                                                                              "bench-configure.json")
                   ) -> dict[str, Any]:
    """Return the site benchmark document of one release.

    Each receipt must record the release commit, and the digest when it is given.
    """
    version, commit, digest = release_version(version), release_commit(commit), binary_digest(digest)
    reports = tuple(zip((eval_report, configure_report), sources))
    for report, source in reports:
        if not isinstance(report, dict):
            raise ValueError(f"{source} is not a JSON object.")
        verify_report_identity(report, commit, digest, True, source)
        refuse_debug_build(report, source)
        refuse_another_oracle(report, source)
    hosts = {host_of(report, source) for report, source in reports} - {(None, None)}
    if len(hosts) > 1:
        raise ValueError("bench-eval.json and bench-configure.json come from different hosts: "
                         + "; ".join(f"{cpu} with {memory} GiB" for cpu, memory in sorted(hosts, key=str)))
    hardware, memory = next(iter(hosts), (None, None))
    data: dict[str, Any] = {
        "commit": commit,
        **({"binarySha256": digest} if digest else {}),
        "weftiVersion": version,
        "targetCmakeVersion": TARGET_CMAKE_VERSION,
        "hardware": hardware,
        "memoryGiB": memory,
        "benchEval": eval_rows(eval_report, sources[0]),
        "benchConfigure": configure_rows(configure_report, sources[1]),
    }
    if not any(row["speedup"] for row in data["benchEval"] + data["benchConfigure"]):
        raise ValueError("The receipts have no measured speedup.")
    return data


def render(data: dict[str, Any]) -> bytes:
    return (json.dumps(data, indent=2, ensure_ascii=False) + "\n").encode()


def find_receipt(directory: Path, names: tuple[str, ...]) -> Path:
    for name in names:
        if (directory / name).is_file():
            return directory / name
    raise ValueError(f"{directory} has no {names[0]}.")


def write_atomic(path: Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile("wb", dir=path.parent, delete=False) as stream:
        stream.write(data)
    os.chmod(stream.name, 0o644)
    os.replace(stream.name, path)


def parse_args(argv: list[str] | None) -> tuple[argparse.ArgumentParser, argparse.Namespace]:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--receipts-dir", type=Path,
                        help="Read bench-eval.json and bench-configure.json from this directory.")
    parser.add_argument("--bench-eval", type=Path, help="The bench_eval.py receipt.")
    parser.add_argument("--bench-configure", type=Path, help="The bench_configure.py receipt.")
    parser.add_argument("--version", required=True, help="The release version, for example 0.4.2.")
    parser.add_argument("--commit", required=True, help="The full commit SHA of the release.")
    parser.add_argument("--binary-sha256", help="The SHA-256 digest of the release binary.")
    parser.add_argument("--out", type=Path, help="Default: site/data/benchmarks-<version>.json.")
    parser.add_argument("--check", action="store_true",
                        help="Write nothing. Fail when --out is missing or has other content.")
    args = parser.parse_args(argv)
    if args.receipts_dir is None and (args.bench_eval is None or args.bench_configure is None):
        parser.error("Give --receipts-dir, or both --bench-eval and --bench-configure.")
    return parser, args


def main(argv: list[str] | None = None) -> int:
    parser, args = parse_args(argv)
    try:
        eval_path = args.bench_eval or find_receipt(args.receipts_dir, EVAL_NAMES)
        configure_path = args.bench_configure or find_receipt(args.receipts_dir, CONFIGURE_NAMES)
        reports = []
        for path in (eval_path, configure_path):
            try:
                reports.append(json.loads(path.read_text(encoding="utf-8")))
            except ValueError as error:
                raise ValueError(f"{path} is not valid JSON: {error}") from error
        data = benchmark_data(*reports, version=args.version, commit=args.commit, digest=args.binary_sha256,
                              sources=(str(eval_path), str(configure_path)))
        out = args.out or DATA / f"benchmarks-{data['weftiVersion']}.json"
        content = render(data)
        if args.check:
            if not out.is_file() or out.read_bytes() != content:
                print(f"{out} does not match the receipts. Run without --check to write it.", file=sys.stderr)
                return 1
            print(f"{out} matches the receipts.")
            return 0
        write_atomic(out, content)
    except (OSError, ValueError) as error:
        parser.exit(2, f"build_benchmark_data: {error}\n")
    print(f"Wrote {out}: {len(data['benchEval'])} evaluation rows, {len(data['benchConfigure'])} configure rows.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
