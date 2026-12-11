#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Test the plan and build tree checks of tools/measure/bench_ninja.py."""

from __future__ import annotations

import contextlib
import io
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest

from tools.measure import bench_ninja as bn

ORACLE = """
import pathlib, sys
if sys.argv[1] == "--version":
    print("cmake version 4.5.1")
    sys.exit(0)
if (pathlib.Path(sys.argv[0]).parent / "oracle-fails").exists():
    print("CMake Error: no compiler", file=sys.stderr)
    sys.exit(1)
build = pathlib.Path(sys.argv[sys.argv.index("-B") + 1])
(build / "CMakeFiles").mkdir(parents=True)
(build / "build.ninja").write_text("rule cc\\n")
(build / "CMakeFiles" / "rules.ninja").write_text("rule ar\\n")
"""

NINJA = """
import sys
if sys.argv[1] == "--version":
    print("1.13.2")
    sys.exit(0)
print("ninja: Entering directory `" + sys.argv[2] + "'")
print("[1/2] Building C object CMakeFiles/lib0.dir/src/lib0.c.o")
print("[2/2] Linking C static library liblib0.a")
"""

WEFTI = """
import pathlib, sys
if sys.argv[1] == "--version":
    print("wefti 0.0.0")
    sys.exit(0)
mode = (pathlib.Path(sys.argv[0]).parent / "wefti-mode").read_text()
steps = ["Linking C static library liblib0.a", "Building C object CMakeFiles/lib0.dir/src/lib0.c.o"]
if mode == "other":
    steps[0] = "Linking C static library liblib1.a"
if mode == "write":
    (pathlib.Path(sys.argv[2]) / ".ninja_log").write_text("# ninja log v7\\n")
for index, step in enumerate(steps, 1):
    print(f"[{index}/2] {step}")
"""


class PlannedStepsTests(unittest.TestCase):
    def test_reads_status_lines_only(self):
        log = (
            "ninja: Entering directory `build'\n"
            "[1/3] Building C object a.c.o\n"
            "  4194304  maximum resident set size\n"
            "[2/3] Linking C static library liba.a\n"
            "[3/3] Linking C executable app\n"
        )
        self.assertEqual(bn.planned_steps(log), [
            "Building C object a.c.o", "Linking C static library liba.a", "Linking C executable app",
        ])


class MainTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.tools = {}
        for name, body in (("cmake", ORACLE), ("ninja", NINJA), ("wefti", WEFTI)):
            path = self.root / name
            path.write_text(f"#!{sys.executable}\n{body}", encoding="utf-8")
            path.chmod(0o755)
            self.tools[name] = path

    def run_main(self, wefti_mode: str) -> tuple[int, dict]:
        (self.root / "wefti-mode").write_text(wefti_mode, encoding="utf-8")
        report = self.root / "report.json"
        argv = ["--wefti", str(self.tools["wefti"]), "--oracle", str(self.tools["cmake"]),
                "--ninja", str(self.tools["ninja"]), "--sizes", "2,3", "--runs", "2", "--warmup", "1",
                "--rss-method", "wait4", "--profile", "release", "--json", str(report)]
        with contextlib.redirect_stdout(io.StringIO()):
            code = bn.main(argv)
        return code, json.loads(report.read_text(encoding="utf-8"))

    def test_same_plan_and_unchanged_tree_pass(self):
        code, report = self.run_main("same")
        self.assertEqual(code, 0)
        self.assertEqual(report["meta"]["schema"], "wefti-bench-ninja-v1")
        self.assertEqual(report["meta"]["ninja"]["version"], "1.13.2")
        self.assertEqual([row["targets"] for row in report["results"]], [2, 3])
        for row in report["results"]:
            self.assertEqual(row["steps"], {"ninja": 2, "wefti": 2})
            self.assertTrue(row["same_steps"])
            self.assertTrue(row["build_tree_unchanged"])
            self.assertEqual((row["ninja"]["runs"], row["wefti"]["runs"]), (2, 2))
            self.assertIsNotNone(row["speedup"])

    def test_a_different_plan_fails(self):
        code, report = self.run_main("other")
        self.assertEqual(code, 1)
        self.assertFalse(report["results"][0]["same_steps"])
        self.assertTrue(report["results"][0]["build_tree_unchanged"])

    def test_a_dry_run_that_writes_the_build_tree_fails(self):
        code, report = self.run_main("write")
        self.assertEqual(code, 1)
        self.assertTrue(report["results"][0]["same_steps"])
        self.assertFalse(report["results"][0]["build_tree_unchanged"])

    def test_a_failed_configure_fails_without_timed_runs(self):
        (self.root / "oracle-fails").touch()
        code, report = self.run_main("same")
        self.assertEqual(code, 1)
        for row in report["results"]:
            self.assertIn("no compiler", row["error"])
            self.assertNotIn("wefti", row)


if __name__ == "__main__":
    unittest.main()
