# SPDX-License-Identifier: MIT OR Apache-2.0
from __future__ import annotations

from contextlib import redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest import mock

import build_benchmark_data as data_tool

COMMIT = "0123456789abcdef0123456789abcdef01234567"
DIGEST = "a" * 64
HOST = {"system": "Darwin", "cpu_model": "Apple M1", "memory_gib": 16.0, "os_version": "macOS 27.0"}


def eval_summary(median: float | None, rss: float | None, ok: bool = True) -> dict:
    return {"ok": ok, "error": None if ok else "exit 1", "runs": 5, "median_ms": median,
            "p95_ms": median and median + 1, "min_ms": median, "peak_rss_mib": rss, "samples_ms": []}


def eval_report(**meta) -> dict:
    rows = [
        {"name": "-P var-expansion", "category": "script", "notes": None,
         "oracle": eval_summary(43.59, 11.1), "wefti": eval_summary(27.33, 5.6), "speedup": 43.59 / 27.33},
        {"name": "configure 500 targets (warm)", "category": "project", "notes": None,
         "oracle": eval_summary(900.0, 40.0), "wefti": eval_summary(None, None, ok=False), "speedup": None},
    ]
    return {"meta": {"schema": "wefti-bench-v1", "host": dict(HOST),
                     "wefti": {"version": "wefti 0.4.2", "profile": "unknown"},
                     "oracle": {"version": "cmake version 4.5.1"}, **meta},
            "results": rows, "release_commit": COMMIT, "binary_sha256": DIGEST}


def configure_summary(median: float, p95: float, rss_bytes: int) -> dict:
    return {"median_ms": median, "p95_ms": p95, "iqr_ms": 1.0, "min_ms": median, "max_ms": p95,
            "peak_rss_bytes": rss_bytes, "failures": 0, "unavailable": 0, "samples": []}


def configure_report(**meta) -> dict:
    rows = [
        {"project": "synthetic", "case": "cold configure",
         "wefti": configure_summary(2896.7184579814784, 2995.893042010721, 38649856),
         "oracle": configure_summary(3539.578291994985, 3709.999999962747, 37994496),
         "speedup": 3539.578291994985 / 2896.7184579814784, "cold_speedup": None},
        {"project": "Local FetchContent", "case": "warm-fetch",
         "wefti": configure_summary(100.0, 120.0, 1048576),
         "oracle": configure_summary(800.0, 900.0, 2097152), "speedup": 8.0, "cold_speedup": 2.0},
    ]
    return {"meta": {"hardware": dict(HOST), "oracle_version": "4.5.1", "wefti_profile": "unknown", **meta},
            "results": rows, "release_commit": COMMIT, "binary_sha256": DIGEST}


class BenchmarkDataTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)

    def build(self, eval_payload=None, configure_payload=None, **metadata):
        options = {"version": "v0.4.2", "commit": COMMIT, "digest": DIGEST, **metadata}
        return data_tool.benchmark_data(eval_payload or eval_report(), configure_payload or configure_report(),
                                        **options)

    def receipts(self, eval_payload=None, configure_payload=None) -> Path:
        directory = self.root / "receipts"
        directory.mkdir(exist_ok=True)
        (directory / "bench-eval.json").write_text(json.dumps(eval_payload or eval_report()), encoding="utf-8")
        (directory / "bench-configure.json").write_text(json.dumps(configure_payload or configure_report()),
                                                        encoding="utf-8")
        return directory

    def main(self, *argv: str) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            try:
                code = data_tool.main(list(argv))
            except SystemExit as exit_code:
                code = exit_code.code
        return code, out.getvalue(), err.getvalue()

    def test_rows_copy_the_receipt_values_without_hand_rounding(self) -> None:
        data = self.build()
        self.assertEqual(
            {key: data[key] for key in ("commit", "binarySha256", "weftiVersion", "targetCmakeVersion",
                                        "hardware", "memoryGiB")},
            {"commit": COMMIT, "binarySha256": DIGEST, "weftiVersion": "0.4.2", "targetCmakeVersion": "4.5.1",
             "hardware": "Apple M1", "memoryGiB": 16.0})
        self.assertEqual(data["benchEval"][0], {
            "name": "-P var-expansion", "speedup": 43.59 / 27.33, "weftiMedianMs": 27.33,
            "weftiPeakRssMiB": 5.6, "cmakeMedianMs": 43.59, "cmakePeakRssMiB": 11.1})
        failed = data["benchEval"][1]
        self.assertEqual((failed["speedup"], failed["weftiMedianMs"], failed["cmakeMedianMs"]), (None, None, 900.0))
        self.assertEqual(data["benchConfigure"][0], {
            "name": "synthetic (cold configure)", "speedup": 3539.578291994985 / 2896.7184579814784,
            "weftiMedianMs": 2896.7184579814784, "weftiP95Ms": 2995.893042010721, "weftiPeakRssMiB": 36.859375,
            "cmakeMedianMs": 3539.578291994985, "cmakeP95Ms": 3709.999999962747, "cmakePeakRssMiB": 36.234375})
        self.assertEqual(data["benchConfigure"][1]["name"], "Local FetchContent (warm-fetch)")

    def test_the_output_has_the_shape_of_the_newest_published_release_file(self) -> None:
        def version(path: Path) -> tuple[int, ...]:
            return tuple(int(part) for part in path.stem.removeprefix("benchmarks-").split("."))

        newest = max(data_tool.DATA.glob("benchmarks-*.json"), key=version)
        frozen = json.loads(newest.read_text(encoding="utf-8"))
        data = self.build()
        self.assertEqual(list(data), list(frozen))
        for key in ("benchEval", "benchConfigure"):
            self.assertEqual({tuple(row) for row in data[key]}, {tuple(row) for row in frozen[key]})

    def test_the_same_receipts_give_the_same_bytes(self) -> None:
        directory = self.receipts()
        outputs = []
        for name in ("first.json", "second.json"):
            out = self.root / name
            code, stdout, _ = self.main("--receipts-dir", str(directory), "--version", "0.4.2", "--commit", COMMIT,
                                        "--binary-sha256", DIGEST, "--out", str(out))
            self.assertEqual(code, 0)
            self.assertIn("2 evaluation rows, 2 configure rows", stdout)
            outputs.append(out.read_bytes())
        self.assertEqual(outputs[0], outputs[1])
        self.assertEqual(outputs[0], data_tool.render(self.build()))

    def test_the_default_output_is_the_site_file_of_the_version(self) -> None:
        directory = self.receipts()
        with mock.patch.object(data_tool, "DATA", self.root / "site"):
            code, _, _ = self.main("--receipts-dir", str(directory), "--version", "v0.4.2", "--commit", COMMIT)
        self.assertEqual(code, 0)
        written = json.loads((self.root / "site/benchmarks-0.4.2.json").read_text(encoding="utf-8"))
        self.assertNotIn("binarySha256", written)
        self.assertEqual(written["weftiVersion"], "0.4.2")

    def test_check_mode_reports_a_stale_file_and_writes_nothing(self) -> None:
        directory = self.receipts()
        out = self.root / "benchmarks.json"
        common = ("--receipts-dir", str(directory), "--version", "0.4.2", "--commit", COMMIT, "--out", str(out))
        self.assertEqual(self.main(*common, "--check")[0], 1)
        self.assertFalse(out.exists())
        self.assertEqual(self.main(*common)[0], 0)
        self.assertEqual(self.main(*common, "--check")[0], 0)
        out.write_text(out.read_text(encoding="utf-8").replace("27.33", "27.3"), encoding="utf-8")
        code, _, stderr = self.main(*common, "--check")
        self.assertEqual(code, 1)
        self.assertIn("does not match the receipts", stderr)

    def test_receipts_of_another_release_are_refused(self) -> None:
        other_commit = eval_report()
        other_commit["release_commit"] = "f" * 40
        unsigned = configure_report()
        unsigned.pop("release_commit")
        other_digest = configure_report()
        other_digest["binary_sha256"] = "b" * 64
        for name, payloads in (("commit", (other_commit, None)), ("unsigned", (None, unsigned)),
                               ("digest", (None, other_digest))):
            with self.subTest(name=name), self.assertRaises(ValueError):
                self.build(*payloads)

    def test_receipts_from_two_hosts_a_debug_build_or_another_oracle_are_refused(self) -> None:
        cases = (
            ("host", eval_report(host={**HOST, "cpu_model": "Intel Xeon"}), None, "different hosts"),
            ("memory", None, configure_report(hardware={**HOST, "memory_gib": 32.0}), "different hosts"),
            ("debug", eval_report(wefti={"version": "wefti 0.4.2", "profile": "debug"}), None, "debug build"),
            ("debug-configure", None, configure_report(wefti_profile="debug"), "debug build"),
            ("oracle", eval_report(oracle={"version": "cmake version 3.31.0"}), None, "not CMake 4.5.1"),
        )
        for name, eval_payload, configure_payload, message in cases:
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, message):
                self.build(eval_payload, configure_payload)

    def test_metadata_and_malformed_rows_are_refused(self) -> None:
        bad_rows = eval_report()
        bad_rows["results"][0]["wefti"]["median_ms"] = -1
        no_rows = configure_report()
        no_rows["results"] = []
        unnamed = configure_report()
        unnamed["results"][0].pop("case")
        nothing_measured = eval_report()
        nothing_measured["results"] = nothing_measured["results"][1:]
        nothing_configured = configure_report()
        for row in nothing_configured["results"]:
            row["speedup"] = None
        cases = (
            ("short commit", {"commit": COMMIT[:12]}, None, None),
            ("bad digest", {"digest": "short"}, None, None),
            ("bad version", {"version": "latest"}, None, None),
            ("negative", {}, bad_rows, None),
            ("no rows", {}, None, no_rows),
            ("unnamed", {}, None, unnamed),
            ("no speedup", {}, nothing_measured, nothing_configured),
        )
        for name, metadata, eval_payload, configure_payload in cases:
            with self.subTest(name=name), self.assertRaises(ValueError):
                self.build(eval_payload, configure_payload, **metadata)

    def test_the_command_line_needs_both_receipts_and_reports_errors(self) -> None:
        code, _, stderr = self.main("--version", "0.4.2", "--commit", COMMIT, "--bench-eval", "x.json")
        self.assertEqual(code, 2)
        self.assertIn("--bench-configure", stderr)
        code, _, stderr = self.main("--receipts-dir", str(self.root), "--version", "0.4.2", "--commit", COMMIT)
        self.assertEqual(code, 2)
        self.assertIn("has no bench-eval.json", stderr)
        directory = self.receipts()
        (directory / "bench-eval.json").write_text("{", encoding="utf-8")
        code, _, stderr = self.main("--receipts-dir", str(directory), "--version", "0.4.2", "--commit", COMMIT,
                                    "--out", str(self.root / "out.json"))
        self.assertEqual(code, 2)
        self.assertIn("is not valid JSON", stderr)
        self.assertFalse((self.root / "out.json").exists())


if __name__ == "__main__":
    unittest.main()
