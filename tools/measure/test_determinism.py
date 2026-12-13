# SPDX-License-Identifier: MIT OR Apache-2.0
"""Unit tests for the generator suite of tools/measure/determinism.py."""

from __future__ import annotations

from contextlib import redirect_stderr, redirect_stdout
import io
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest import mock

_MEASURE_DIR = Path(__file__).resolve().parent
if str(_MEASURE_DIR) not in sys.path:
    sys.path.insert(0, str(_MEASURE_DIR))

import determinism


# A fake generator. Each configure records new host observations: file times, the
# wall clock, stat records, and a compiled ABI probe. FAKE_FAULT adds one real
# difference between two configures, which the suite must find.
FAKE_WEFTI = r'''
import json
import os
from pathlib import Path
import sys
import time

if sys.argv[1:] == ["-E", "capabilities"]:
    print(json.dumps({"generators": [{"name": "Ninja"}]}))
    sys.exit(0)
fault = os.environ.get("FAKE_FAULT", "")
build = Path(sys.argv[sys.argv.index("-B") + 1])
state = build / "CMakeFiles/wefti"
state.mkdir(parents=True)
noise = os.urandom(8).hex()
(build / "build.ninja").write_text(
    f"# Build directory {build}\n" + (f"# {noise}\n" if fault == "build" else ""))
trace = {"build": str(build), "cache": {"path": str(build / "CMakeCache.txt"), "mtime_ns": time.time_ns()},
         "calls": [noise] if fault == "trace" else []}
(state / "find-trace.v1.json").write_text(json.dumps(trace))
(state / "why.v1.json").write_text(json.dumps({"mode": "full", "timestampUtc": noise}))
(state / "generation.v1.bin").write_bytes(os.urandom(16))
(state / "configure.v1.bin").write_bytes(os.urandom(16))
(state / "target-cache.v1.bin").write_bytes(os.urandom(16) if fault == "state" else b"targets")
abi = build / "CMakeFiles/4.5.1/CMakeDetermineCompilerABI_C.bin"
abi.parent.mkdir(parents=True)
abi.write_bytes(os.urandom(16))
print(f"-- Build files have been written to: {build}")
'''


@unittest.skipIf(os.name == "nt", "The fake generator is a POSIX script.")
class GeneratorSuiteTests(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.binary = self.root / "wefti"
        self.binary.write_text(f"#!{sys.executable}\n{FAKE_WEFTI}", encoding="utf-8")
        self.binary.chmod(0o755)

    def check(self, fault=""):
        work = self.root / f"work-{fault or 'clean'}"
        work.mkdir()
        stdout, stderr = io.StringIO(), io.StringIO()
        with mock.patch.object(determinism.shutil, "which", return_value="ninja"), \
                redirect_stdout(stdout), redirect_stderr(stderr):
            status = determinism.check_generators(SimpleNamespace(timeout=60), self.binary, work,
                                                  dict(os.environ, FAKE_FAULT=fault))
        return status, stdout.getvalue(), stderr.getvalue()

    def test_same_directory_configures_match_when_only_host_observations_differ(self):
        status, stdout, stderr = self.check()
        self.assertEqual(status, 0, stderr)
        self.assertIn("PASS Ninja.", stdout)

    def test_real_differences_fail(self):
        for fault, name in (("build", "build.ninja"), ("trace", "find-trace.v1.json"),
                            ("state", "target-cache.v1.bin")):
            with self.subTest(fault=fault):
                status, _, stderr = self.check(fault)
                self.assertEqual(status, 1)
                self.assertIn("FAIL Ninja.", stderr)
                self.assertIn(name, stderr)


class ProbeOutputTests(unittest.TestCase):
    def test_compiler_probe_files_are_probe_output(self):
        for path in ("CMakeFiles/4.5.1/CMakeDetermineCompilerABI_C.bin",
                     "CMakeFiles/4.5.1/CMakeDetermineCompilerABI_CXX.bin",
                     "CMakeFiles/4.5.1/CompilerIdC/a.out",
                     "CMakeFiles/CMakeScratch/TryCompile-abc/probe.c"):
            self.assertTrue(determinism.is_probe_output(Path(path)), path)

    def test_generated_files_are_not_probe_output(self):
        for path in ("CMakeFiles/4.5.1/CMakeCCompiler.cmake", "CMakeFiles/4.5.1/CMakeSystem.cmake",
                     "CMakeFiles/CMakeDetermineCompilerABI_C.bin", "build.ninja"):
            self.assertFalse(determinism.is_probe_output(Path(path)), path)


if __name__ == "__main__":
    unittest.main()
