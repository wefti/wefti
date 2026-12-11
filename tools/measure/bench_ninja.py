#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Compare the dry run of `wefti build` with the dry run of the Ninja executable.

CMake 4.5.1 configures each synthetic project of bench_eval.py one time with the
Ninja generator. Then `ninja -C <build> -n` and `wefti build <build> -n` read the
same build.ninja. The two tools take turns run by run. A dry run reads the
manifest, checks the files, and plans the build, but runs no build command.

The report gives the median and p95 time and the peak RSS of each tool. It also
checks that both tools plan the same steps and that no dry run changes the build
tree.

Example:

    source env/env.sh
    python3 tools/measure/bench_ninja.py --sizes 500,2000 --runs 10 --json /tmp/bench-ninja.json
"""

from __future__ import annotations

import argparse
import datetime
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import tempfile

if __package__:
    from .bench_eval import (
        Bench, Context, build_profile, describe_hardware, find_oracle, find_wefti, fmt_ms, fmt_rss,
        host_hardware, isolated_env, read_text, rss_method, run_bench, speedup, tool_version,
        write_synthetic_project,
    )
else:
    from bench_eval import (
        Bench, Context, build_profile, describe_hardware, find_oracle, find_wefti, fmt_ms, fmt_rss,
        host_hardware, isolated_env, read_text, rss_method, run_bench, speedup, tool_version,
        write_synthetic_project,
    )

TOOLS = ("ninja", "wefti")
STEP = re.compile(r"^\[\d+/\d+\] (.*)$", re.MULTILINE)


def dry_run_bench(build: Path, targets: int) -> Bench:
    def command(cx: Context) -> tuple[list[str], Path]:
        if cx.name == "ninja":
            return [str(cx.binary), "-C", str(build), "-n"], build
        return [str(cx.binary), "build", str(build), "-n"], build

    return Bench(f"synthetic {targets} targets", "dry-run", command)


def planned_steps(output: str) -> list[str]:
    """Return the step descriptions of a dry run in the order of the output."""
    return STEP.findall(output)


def tree_state(build: Path) -> dict[str, tuple[int, int]]:
    """Return the size and modification time of each file and directory in the build tree."""
    state = {}
    for path in build.rglob("*"):
        info = path.lstat()
        state[str(path.relative_to(build))] = (info.st_size, info.st_mtime_ns)
    return state


def configure(oracle: Path, ninja: Path, source: Path, build: Path, env: dict[str, str],
              timeout: float) -> str | None:
    """Configure the project with the oracle. Return an error, or None."""
    command = [str(oracle), "-S", str(source), "-B", str(build), "-G", "Ninja",
               f"-DCMAKE_MAKE_PROGRAM={ninja}", "-DCMAKE_BUILD_TYPE=Debug"]
    try:
        result = subprocess.run(command, env=env, capture_output=True, text=True, timeout=timeout, check=False)
    except subprocess.TimeoutExpired:
        return f"The configure timed out after {timeout:.0f} s."
    if result.returncode:
        return f"The configure failed: {(result.stderr or result.stdout)[-400:]}"
    return None


def compare(bench: Bench, build: Path, contexts: dict[str, Context], args: argparse.Namespace,
            method: str) -> dict:
    """Time the dry runs of both tools and check their plans and the build tree."""
    before = tree_state(build)
    results = run_bench(bench, contexts, TOOLS, args.runs, args.warmup, args.timeout, method)
    steps = {tool: planned_steps(read_text(contexts[tool].scratch / "last-run.log")) for tool in TOOLS}
    row = {tool: results[tool].summary() for tool in TOOLS}
    ok = row["ninja"]["ok"] and row["wefti"]["ok"]
    return {
        **row,
        "steps": {tool: len(steps[tool]) for tool in TOOLS},
        "same_steps": ok and bool(steps["ninja"]) and sorted(steps["ninja"]) == sorted(steps["wefti"]),
        "build_tree_unchanged": tree_state(build) == before,
        "speedup": speedup(row["ninja"], row["wefti"]),
    }


def markdown(rows: list[dict], meta: dict) -> str:
    lines = [
        "## wefti build vs Ninja dry run",
        "",
        f"- Wefti: `{meta['wefti']['version']}`, profile **{meta['wefti']['profile']}**",
        f"- Ninja: `{meta['ninja']['version']}`; configure: `{meta['oracle']['version']}`",
        f"- Host: {meta['host']['system']} {meta['host']['machine']}, {meta['host']['cpus']} CPUs; "
        f"{meta['runs']} runs + {meta['warmup']} warm-up, tools in turns; RSS via {meta['rss_method']}",
        f"- Hardware: {describe_hardware(meta['host'])}",
        "- Times are median (p95) in ms. With fewer than 20 runs, p95 is the slowest run. "
        "Speedup = ninja median / wefti median (above 1.0 means Wefti is faster).",
        "",
        "| Project | Steps | ninja ms | wefti ms | Speedup | ninja RSS MiB | wefti RSS MiB "
        "| Same steps | Tree unchanged |",
        "|---|---:|---:|---:|---:|---:|---:|---|---|",
    ]
    for row in rows:
        if "error" in row:
            lines.append(f"| {row['name']} | - | FAIL | FAIL | - | - | - | - | - |")
            continue
        ratio = row["speedup"]
        lines.append(
            f"| {row['name']} | {row['steps']['ninja']} | {fmt_ms(row['ninja'])} | {fmt_ms(row['wefti'])} | "
            f"{'-' if ratio is None else f'{ratio:.2f}x'} | {fmt_rss(row['ninja'])} | {fmt_rss(row['wefti'])} | "
            f"{'yes' if row['same_steps'] else 'NO'} | {'yes' if row['build_tree_unchanged'] else 'NO'} |"
        )
    errors = [(row["name"], row["error"]) for row in rows if "error" in row]
    errors += [(row["name"], f"{tool}: {row[tool]['error']}") for row in rows if "error" not in row
               for tool in TOOLS if row[tool]["error"]]
    if errors:
        lines += ["", "### Failures", ""]
        lines += [f"- {name}: {error.replace(chr(10), ' ')[:300]}" for name, error in errors]
    return "\n".join(lines) + "\n"


def passed(row: dict) -> bool:
    return "error" not in row and row["speedup"] is not None and row["same_steps"] and row["build_tree_unchanged"]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--wefti", help="Wefti binary (default: target/stage/bin/wefti)")
    parser.add_argument("--oracle", help="CMake 4.5.1 binary (default: $WEFTI_ORACLE_CMAKE)")
    parser.add_argument("--ninja", help="Ninja binary (default: ninja on PATH)")
    parser.add_argument("--profile", default="auto", help="Cargo profile of the Wefti binary (default: detect)")
    parser.add_argument("--sizes", default="500,2000", help="synthetic project target counts")
    parser.add_argument("--runs", type=int, default=10, help="timed runs per tool and project")
    parser.add_argument("--warmup", type=int, default=1, help="untimed runs per tool and project")
    parser.add_argument("--timeout", type=float, default=300, help="seconds per command")
    parser.add_argument("--rss-method", default="auto", choices=["auto", "time", "wait4"],
                        help="peak RSS source: /usr/bin/time or wait4 resource usage")
    parser.add_argument("--json", type=Path, help="write the results as JSON to this file")
    parser.add_argument("--markdown", type=Path, help="write the Markdown table to this file")
    args = parser.parse_args(argv)
    sizes = [int(size) for size in args.sizes.split(",") if size.strip()]
    if args.runs < 1 or args.warmup < 0 or not sizes or min(sizes) < 1:
        parser.error("Use at least one run, no negative warm-up, and positive sizes.")
    ninja = args.ninja or shutil.which("ninja")
    if not ninja:
        parser.error("Cannot find ninja. Put it on PATH or use --ninja.")
    binaries = {"ninja": Path(ninja).resolve(), "wefti": find_wefti(args.wefti)}
    oracle = find_oracle(args.oracle)
    method = rss_method(args.rss_method)
    env = {**isolated_env(dict(os.environ)), "NINJA_STATUS": "[%f/%t] "}

    started = datetime.datetime.now(datetime.timezone.utc)
    rows = []
    with tempfile.TemporaryDirectory(prefix="wefti-bench-ninja-", dir="/tmp") as temporary:
        scratch = Path(temporary).resolve()
        contexts = {}
        for tool, binary in binaries.items():
            (scratch / tool).mkdir()
            contexts[tool] = Context(tool, binary, scratch / tool, "Ninja", env)
        for size in sizes:
            source, build = scratch / f"source-{size}", scratch / f"build-{size}"
            write_synthetic_project(source, size)
            bench = dry_run_bench(build, size)
            error = configure(oracle, binaries["ninja"], source, build, env, args.timeout)
            if error:
                rows.append({"name": bench.name, "targets": size, "error": error})
                continue
            rows.append({"name": bench.name, "targets": size, **compare(bench, build, contexts, args, method)})
            print(f"{bench.name}: ninja {fmt_ms(rows[-1]['ninja'])} ms, wefti {fmt_ms(rows[-1]['wefti'])} ms",
                  flush=True)

    meta = {
        "schema": "wefti-bench-ninja-v1",
        "started": started.isoformat(timespec="seconds"),
        "finished": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
        "runs": args.runs,
        "warmup": args.warmup,
        "rss_method": method,
        "run_order": "tools alternate run by run",
        "host": {"system": platform.system(), "release": platform.release(), "machine": platform.machine(),
                 "cpus": os.cpu_count(), **host_hardware()},
        "wefti": {"path": str(binaries["wefti"]), "version": tool_version(binaries["wefti"]),
                  "profile": build_profile(binaries["wefti"], args.profile)},
        "ninja": {"path": str(binaries["ninja"]), "version": tool_version(binaries["ninja"])},
        "oracle": {"path": str(oracle), "version": tool_version(oracle)},
    }
    report = markdown(rows, meta)
    print()
    print(report, end="")
    if args.markdown:
        args.markdown.write_text(report, encoding="utf-8")
    if args.json:
        args.json.write_text(json.dumps({"meta": meta, "results": rows}, indent=2) + "\n", encoding="utf-8")
    return 0 if all(passed(row) for row in rows) else 1


if __name__ == "__main__":
    raise SystemExit(main())
