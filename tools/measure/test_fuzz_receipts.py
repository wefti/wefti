# SPDX-License-Identifier: MIT OR Apache-2.0
from __future__ import annotations

from contextlib import redirect_stderr, redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

import build_dashboard_json as builder
import fuzz_receipts

COMMIT = "0123456789abcdef0123456789abcdef01234567"
DIGEST = "a" * 64

# A stand-in wefti-fuzz with the output format of crates/wefti-fuzz/src/main.rs.
# FAKE_FUZZ selects a fault: fail:<target>, short:<target>, crash:<target>, or mismatch:<target>.
FAKE_FUZZ = """\
import os, sys
TARGETS = ["syntax", "regex", "store-frame"]
if len(sys.argv) == 1:
    sys.stderr.write("wefti-fuzz: missing surface\\nusage: wefti-fuzz <surface> [--seed <s>] "
                     "[--iterations <n>] [--budget-ms <ms>]\\nsurfaces: " + ", ".join(TARGETS) + "\\n")
    sys.exit(2)
target, options = sys.argv[1], dict(zip(sys.argv[2::2], sys.argv[3::2]))
fault, _, faulty = os.environ.get("FAKE_FUZZ", "").partition(":")
iterations = int(options["--iterations"]) - (1 if (fault, faulty) == ("short", target) else 0)
if (fault, faulty) == ("crash", target):
    sys.stderr.write("wefti-fuzz: worker thread stopped\\n")
    sys.exit(1)
failures = 2 if (fault, faulty) in {("fail", target), ("mismatch", target)} else 0
sys.stderr.write(f"wefti-fuzz: {target}: {iterations} iterations, 3 rejected, {failures} failures\\n")
listed = 1 if fault == "mismatch" and faulty == target else failures
for index in range(listed):
    sys.stderr.write(f"  seed {int(options['--seed']) + index}: Panic(\\"index out of bounds\\")\\n")
sys.exit(1 if failures else 0)
"""


class FuzzReceiptTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.fuzz_bin = self.root / "wefti-fuzz"
        self.fuzz_bin.write_text(f"#!{sys.executable}\n{FAKE_FUZZ}", encoding="utf-8")
        self.fuzz_bin.chmod(0o755)
        self.out = self.root / "receipts" / "fuzz"

    def run_tool(self, *argv: str, fault: str = "") -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err), mock.patch.dict(os.environ, {"FAKE_FUZZ": fault}):
            try:
                code = fuzz_receipts.main(["--fuzz-bin", str(self.fuzz_bin), "--out-dir", str(self.out),
                                           "--iterations", "50", "--release-commit", COMMIT,
                                           "--binary-sha256", DIGEST, *argv])
            except SystemExit as exit_code:
                code = exit_code.code
        return code, out.getvalue(), err.getvalue()

    def receipts(self) -> dict[str, dict]:
        return {path.stem: json.loads(path.read_text(encoding="utf-8")) for path in sorted(self.out.glob("*.json"))}

    def test_every_target_of_the_fuzzer_gets_a_receipt_that_the_dashboard_reads(self) -> None:
        code, stdout, _ = self.run_tool("--jobs", "2")
        self.assertEqual(code, 0)
        receipts = self.receipts()
        self.assertEqual(set(receipts), {"syntax", "regex", "store-frame"})
        receipt = receipts["store-frame"]
        self.assertEqual(
            {key: receipt[key] for key in ("schema", "target", "command", "seed", "iterations", "rejected",
                                            "failures", "exit_code", "release_commit", "binary_sha256",
                                            "fuzz_binary_sha256")},
            {"schema": fuzz_receipts.SCHEMA, "target": "store-frame",
             "command": ["wefti-fuzz", "store-frame", "--seed", "1", "--iterations", "50"], "seed": 1,
             "iterations": 50, "rejected": 3, "failures": [], "exit_code": 0, "release_commit": COMMIT,
             "binary_sha256": DIGEST, "fuzz_binary_sha256": hashlib.sha256(self.fuzz_bin.read_bytes()).hexdigest()})
        self.assertEqual((self.out / "syntax.json").stat().st_mode & 0o777, 0o644)
        self.assertIn("Wrote 3 receipts", stdout)
        section = {"gates": [{"id": "fuzz"}]}
        builder.merge_fuzz(section, self.out, (COMMIT, DIGEST, True))
        self.assertEqual({key: section["gates"][0][key] for key in ("status", "passed", "total", "failures")},
                         {"status": "pass", "passed": 150, "total": 150, "failures": 0})

    def test_failed_inputs_are_recorded_and_fail_the_run(self) -> None:
        code, _, _ = self.run_tool(fault="fail:regex")
        self.assertEqual(code, 1)
        regex = self.receipts()["regex"]
        self.assertEqual(regex["failures"], [{"seed": 1, "outcome": 'Panic("index out of bounds")'},
                                             {"seed": 2, "outcome": 'Panic("index out of bounds")'}])
        self.assertEqual(regex["exit_code"], 1)
        section = {"gates": [{"id": "fuzz"}]}
        builder.merge_fuzz(section, self.out, (COMMIT, DIGEST, True))
        self.assertEqual((section["gates"][0]["status"], section["gates"][0]["failures"]), ("fail", 2))

    def test_an_incomplete_or_inconsistent_run_writes_no_receipt(self) -> None:
        for fault, message in (("short:syntax", "ran 49 inputs"), ("crash:syntax", "no result summary"),
                               ("mismatch:syntax", "listed 1")):
            with self.subTest(fault=fault):
                code, _, stderr = self.run_tool(fault=fault)
                self.assertEqual(code, 2)
                self.assertIn(message, stderr)
                self.assertEqual(set(self.receipts()), {"regex", "store-frame"})

    def test_a_full_run_removes_stale_receipts_and_a_subset_keeps_the_others(self) -> None:
        self.out.mkdir(parents=True)
        (self.out / "retired-target.json").write_text("{}", encoding="utf-8")
        self.assertEqual(self.run_tool()[0], 0)
        self.assertEqual(set(self.receipts()), {"syntax", "regex", "store-frame"})
        before = (self.out / "syntax.json").read_bytes()
        code, _, _ = self.run_tool("--target", "regex", "--seed", "9")
        self.assertEqual(code, 0)
        self.assertEqual((self.out / "syntax.json").read_bytes(), before)
        self.assertEqual(self.receipts()["regex"]["seed"], 9)

    def test_bad_arguments_and_unknown_targets_exit_2(self) -> None:
        for argv in (("--target", "nope"), ("--iterations", "0"), ("--target", "Bad Name")):
            with self.subTest(argv=argv):
                self.assertEqual(self.run_tool(*argv)[0], 2)
        for flag, value in (("--release-commit", "xyz"), ("--binary-sha256", "short")):
            with self.subTest(flag=flag):
                code, _, stderr = self.run_tool(flag, value)
                self.assertEqual(code, 2)
                self.assertIn(flag, stderr)
        not_fuzz = self.root / "not-fuzz"
        not_fuzz.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        not_fuzz.chmod(0o755)
        code, _, stderr = self.run_tool("--fuzz-bin", str(not_fuzz))
        self.assertEqual(code, 2)
        self.assertIn("no list of fuzz targets", stderr)
        code, _, stderr = self.run_tool("--fuzz-bin", str(self.root / "missing"))
        self.assertEqual(code, 2)
        self.assertIn("is not an executable", stderr)
        self.assertFalse(self.out.exists())


if __name__ == "__main__":
    unittest.main()
