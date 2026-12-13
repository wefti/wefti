# SPDX-License-Identifier: MIT OR Apache-2.0
"""Unit tests for tools/measure/codec_fuzz.py."""

from __future__ import annotations

import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

_MEASURE_DIR = Path(__file__).resolve().parent
if str(_MEASURE_DIR) not in sys.path:
    sys.path.insert(0, str(_MEASURE_DIR))

import codec_fuzz


# A fake staged binary. Like Wefti, it selects its persona from the executable name.
# Its configure has a no-op fast path that does not read the journal. It replays the
# child directory only from a journal with a correct checksum and child digest.
# FAKE_FAULT adds one defect, so that the tests can show that the fuzzer finds it.
FAKE_WEFTI = r'''
import hashlib
import json
import os
from pathlib import Path
import sys

if Path(sys.argv[0]).name == "wefti-lsp":
    sys.stdin.buffer.read()
    sys.stdout.write('{"jsonrpc":"2.0","id":1,"result":{}}')
    sys.exit(0)
if "-S" not in sys.argv:
    sys.exit("Usage: wefti -S <source> -B <build>")
fault = os.environ.get("FAKE_FAULT", "")
source = Path(sys.argv[sys.argv.index("-S") + 1])
build = Path(sys.argv[sys.argv.index("-B") + 1])
state = build / "CMakeFiles/wefti"
state.mkdir(parents=True, exist_ok=True)
child_file = source / "child/CMakeLists.txt"
child = hashlib.sha256(child_file.read_bytes()).hexdigest().encode()
inputs = hashlib.sha256((source / "CMakeLists.txt").read_bytes() + child).hexdigest()
noop = state / "noop.v1.bin"
if noop.is_file() and noop.read_text() == inputs:
    sys.exit(0)
journal = state / "configure.v1.bin"
frame = journal.read_bytes() if journal.is_file() else b""
checked = len(frame) > 54 and hashlib.sha256(frame[:-32]).digest() == frame[-32:]
if fault == "trust-journal":
    replayed = bool(frame)
else:
    replayed = checked and frame[22:-32] == child and fault != "no-replay"
(build / "build.ninja").write_bytes(
    b"child " + child + (b" journal" if fault == "corrupt-output" and not checked else b""))
if checked or not frame or fault != "keep-journal":
    body = b"WEFTI-CONFIGURE\0\x02\x02" + len(child).to_bytes(4, "little") + child
    journal.write_bytes(body + hashlib.sha256(body).digest())
noop.write_text(inputs)
if os.environ.get("WEFTI_MEASURE_REPLAY") == "1":
    report = {"replayed": [child_file.as_posix()] if replayed else []}
    (state / "replay-result.v1.json").write_text(json.dumps(report))
'''


@unittest.skipIf(os.name == "nt", "The fake binary uses a POSIX script and a symlink.")
class CodecFuzzTests(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.bin = Path(directory.name).resolve() / "bin"
        self.bin.mkdir()
        self.wefti = self.bin / "wefti"
        self.wefti.write_text(f"#!{sys.executable}\n{FAKE_WEFTI}", encoding="utf-8")
        self.wefti.chmod(0o755)
        self.lsp = self.bin / "wefti-lsp"
        self.lsp.symlink_to("wefti")

    def fuzz(self, surface, fault=""):
        command = [sys.executable, codec_fuzz.__file__, "--wefti", self.wefti, "--lsp", self.lsp,
                   "--surface", surface, "--iterations", "4"]
        env = dict(os.environ, FAKE_FAULT=fault)
        return subprocess.run(command, env=env, capture_output=True, text=True, timeout=120)

    def test_executable_path_keeps_the_symlink_name(self):
        self.assertEqual(codec_fuzz.executable_path(str(self.lsp)), self.lsp)
        self.assertTrue(codec_fuzz.executable_path("wefti-lsp").is_absolute())

    def test_lsp_surface_runs_the_language_server_persona(self):
        result = self.fuzz("lsp-frame")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("PASS lsp-frame", result.stdout)

    def test_replay_journal_surface_passes_with_a_no_op_fast_path(self):
        result = self.fuzz("replay-journal")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("PASS replay-journal with seed 1 and 4 iterations.", result.stdout)

    def test_replay_journal_surface_finds_each_journal_defect(self):
        cases = {
            "no-replay": "The control configure did not replay the child directory",
            "trust-journal": "replayed the child directory from a journal with a wrong checksum",
            "corrupt-output": "A changed journal changed the generated files.",
            "keep-journal": "did not write a valid journal after a changed journal",
        }
        for fault, message in cases.items():
            with self.subTest(fault=fault):
                result = self.fuzz("replay-journal", fault)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)


if __name__ == "__main__":
    unittest.main()
