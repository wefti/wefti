#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0

from __future__ import annotations

from contextlib import redirect_stderr, redirect_stdout
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

CORPUS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(CORPUS_DIR))

import unseen_eval
import unseen_qualify
from test_unseen_eval import FAKE_TOOL
from unseen_classify import CATEGORIES, KEYWORDS, classify

OWNER = "sealedowner"
STARS = {"50-199": 100, "200-999": 500, "1000+": 5000}
LEDGER_KEYS = {"stratum", "rank", "outcome", "oracle_seconds", "source_mib", "submodules", "policy_minimum"}


def _topic(category: str) -> str:
    return next(word for word in sorted(KEYWORDS[category])
                if classify({"name": "o/r", "topics": [word]}) == category)


def _entry(name: str, stars: int, topics: list) -> dict:
    return {"name": name, "url": f"https://github.com/{name}", "head_sha": sha256(name.encode()).hexdigest()[:40],
            "stars": stars, "topics": topics, "description": None, "languages": {"C": 1.0}}


def _pool_entries(per_stratum: int = 60) -> list:
    entries = [_entry(f"{OWNER}/c{c}t{t}n{n}", stars, [_topic(category)])
               for c, category in enumerate(CATEGORIES) for t, stars in enumerate(STARS.values())
               for n in range(per_stratum)]
    return entries + [_entry(f"{OWNER}/zz{n}", 100, []) for n in range(5)]


def _fails(name: str) -> bool:
    return sha256(name.encode()).digest()[0] % 4 == 0


def _fake_qualify(entry, work, env, tools):
    name = entry["name"]
    return {"outcome": "oracle-red" if _fails(name) else "admitted", "oracle_seconds": 1.5,
            "source_mib": 0.5, "submodules": name.endswith("7"), "policy_minimum": name.endswith("3")}


class QualifyPoolTest(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.entries = _pool_entries()
        self.pool = self._write_pool(self.entries)

    def _write_pool(self, entries: list) -> Path:
        path = self.root / "pool.json"
        path.write_text(json.dumps({"schema_version": 2, "entries": entries}), encoding="utf-8")
        return path

    def _main(self, name: str, fake=_fake_qualify, *argv: str) -> tuple[dict, str]:
        out = self.root / name
        paths = {flag: out / file for flag, file in (("--ledger", "ledger.jsonl"), ("--holdout-out", "sealed.toml"),
                                                    ("--dev-out", "dev.toml"),
                                                    ("--commitment-out", "commitment.json"))}
        output = io.StringIO()
        with redirect_stdout(output), \
                mock.patch.object(unseen_qualify, "oracle_environment", return_value=({}, {})), \
                mock.patch.object(unseen_qualify, "environment_fingerprint", return_value={"sha256": "e" * 64}), \
                mock.patch.object(unseen_qualify, "qualify", fake):
            unseen_qualify.main([str(self.pool), "--oracle", "cmake",
                                 *(str(part) for pair in paths.items() for part in pair), *argv])
        return {flag.strip("-"): path for flag, path in paths.items()}, output.getvalue()

    def _files(self, paths: dict) -> dict:
        return {key: paths[key].read_bytes() for key in ("dev-out", "holdout-out", "commitment-out")}

    def _expected(self) -> dict:
        pool_sha256 = sha256(self.pool.read_bytes()).hexdigest()
        expected = {}
        for c, category in enumerate(CATEGORIES):
            for t, tier in enumerate(STARS):
                prefix = f"{OWNER}/c{c}t{t}n"
                names = sorted((entry["name"] for entry in self.entries if entry["name"].startswith(prefix)),
                               key=lambda name: sha256(f"{pool_sha256}:{name.lower()}".encode()).digest())
                admitted = [name for name in names if not _fails(name)][:25]
                expected[(category, tier)] = (admitted, names.index(admitted[-1]) + 1)
        return expected

    def test_admits_the_first_25_of_each_stratum_and_publishes_aggregates_only(self) -> None:
        paths, stdout = self._main("run")
        dev, sealed = (unseen_eval.load_manifest(paths[key]) for key in ("dev-out", "holdout-out"))
        self.assertEqual((dev.suite, len(dev.projects), sealed.suite, len(sealed.projects)),
                         ("dev-v2", 90, "holdout-v2", 360))
        self.assertEqual({project["split"] for project in dev.projects}, {"dev"})
        self.assertEqual({project["split"] for project in sealed.projects}, {"holdout"})
        commitment = json.loads(paths["commitment-out"].read_text(encoding="utf-8"))
        for (category, tier), (admitted, attempts) in self._expected().items():
            with self.subTest(category=category, tier=tier):
                def names(manifest):
                    return [project["name"] for project in manifest.projects
                            if (project["category"], project["tier"]) == (category, tier)]
                self.assertEqual(names(dev), admitted[:5])
                self.assertEqual(names(sealed), admitted[5:])
                row = next(row for row in commitment["strata"] if (row["category"], row["tier"]) == (category, tier))
                self.assertEqual((row["candidates"], row["attempts"], row["admitted"]), (60, attempts, 25))
        project = next(project for project in sealed.projects if project["name"].endswith("7"))
        self.assertEqual((project["submodules"], project["clone_timeout"]), (True, 600))
        project = next(project for project in sealed.projects if project["name"].endswith("3"))
        self.assertEqual(project["configure_args"], [unseen_eval.POLICY_MINIMUM])
        self.assertEqual(commitment["sealed_manifest_sha256"], sha256(paths["holdout-out"].read_bytes()).hexdigest())
        self.assertEqual(commitment["dev_manifest_sha256"], sha256(paths["dev-out"].read_bytes()).hexdigest())
        self.assertEqual(commitment["pool_sha256"], sha256(self.pool.read_bytes()).hexdigest())
        totals = commitment["totals"]
        self.assertEqual((totals["pool"], totals["unclassified"], totals["candidates"]), (1085, 5, 1080))
        self.assertEqual(sum(commitment["outcomes"].values()), totals["attempts"])
        self.assertEqual(commitment["outcomes"]["admitted"], 450)
        ledger = paths["ledger"].read_text(encoding="utf-8").splitlines()
        self.assertEqual(len(ledger), totals["attempts"] + 1)
        self.assertTrue(all(set(json.loads(line)) == LEDGER_KEYS for line in ledger[1:]))
        for text in (stdout, paths["commitment-out"].read_text(encoding="utf-8"), "\n".join(ledger)):
            self.assertNotIn(OWNER, text)
        self.assertIn("holdout-v2 has 360 sealed projects", stdout)

    def test_an_interrupted_run_continues_from_the_ledger_and_gives_the_same_files(self) -> None:
        whole, _ = self._main("whole")
        calls = []

        def stop_at_call_100(entry, work, env, tools):
            calls.append(entry)
            if len(calls) == 100:
                raise RuntimeError("stopped")
            return _fake_qualify(entry, work, env, tools)

        def count(entry, work, env, tools):
            calls.append(entry)
            return _fake_qualify(entry, work, env, tools)

        with self.assertRaises(RuntimeError):
            self._main("resumed", stop_at_call_100, "--jobs", "1")
        ledger = self.root / "resumed/ledger.jsonl"
        kept = len(ledger.read_text(encoding="utf-8").splitlines()) - 1
        with ledger.open("a", encoding="utf-8") as stream:
            stream.write('{"stratum": "torn')
        calls.clear()
        paths, _ = self._main("resumed", count)
        attempts = json.loads(paths["commitment-out"].read_text(encoding="utf-8"))["totals"]["attempts"]
        self.assertEqual(len(calls), attempts - kept)
        self.assertEqual(self._files(paths), self._files(whole))

        def forbidden(entry, work, env, tools):
            raise AssertionError("A complete ledger needs no qualification.")

        before = ledger.read_bytes()
        paths, _ = self._main("resumed", forbidden)
        self.assertEqual(self._files(paths), self._files(whole))
        self.assertEqual(ledger.read_bytes(), before)

    def test_parallel_jobs_give_the_same_files(self) -> None:
        serial, _ = self._main("serial", _fake_qualify, "--jobs", "1")
        parallel, _ = self._main("parallel", _fake_qualify, "--jobs", "8")
        self.assertEqual(self._files(parallel), self._files(serial))
        self.assertCountEqual(parallel["ledger"].read_text(encoding="utf-8").splitlines(),
                              serial["ledger"].read_text(encoding="utf-8").splitlines())

    def test_a_scratch_directory_that_stays_does_not_stop_the_wave(self) -> None:
        clean, _ = self._main("clean")
        scratch = self.root / "scratch"
        scratch.mkdir()
        works = []
        real_rmtree = unseen_qualify.shutil.rmtree

        def leave_a_file(entry, work, env, tools):
            works.append(work)
            (work / "run").mkdir()
            (work / "run/late.log").write_text("late write", encoding="utf-8")
            return _fake_qualify(entry, work, env, tools)

        def not_empty(path, ignore_errors=False, **kwargs):
            if Path(path) not in works:
                real_rmtree(path, ignore_errors=ignore_errors, **kwargs)
            elif not ignore_errors:
                raise OSError(66, "Directory not empty", str(path))

        error = io.StringIO()
        with redirect_stderr(error), mock.patch.object(unseen_qualify, "SCRATCH", str(scratch)), \
                mock.patch.object(unseen_qualify, "CLEANUP_DELAYS", (0, 0)), \
                mock.patch.object(unseen_qualify.shutil, "rmtree", not_empty):
            paths, stdout = self._main("stays", leave_a_file, "--jobs", "4")
        self.assertEqual(self._files(paths), self._files(clean))
        self.assertCountEqual(paths["ledger"].read_text(encoding="utf-8").splitlines(),
                              clean["ledger"].read_text(encoding="utf-8").splitlines())
        self.assertNotIn('"evaluation"', paths["ledger"].read_text(encoding="utf-8"))
        self.assertEqual(error.getvalue().count("could not remove the scratch directory"), len(works))
        self.assertNotIn(OWNER, error.getvalue() + stdout)
        self.assertTrue(all(work.parent == scratch.resolve() for work in works))
        real_rmtree(scratch)

    def test_a_late_write_during_cleanup_gets_another_removal(self) -> None:
        scratch = self.root / "scratch"
        scratch.mkdir()
        real_rmtree = unseen_qualify.shutil.rmtree
        calls = []

        def busy_once(path, ignore_errors=False, **kwargs):
            calls.append(Path(path))
            if len(calls) == 1:
                raise OSError(66, "Directory not empty", str(path))
            real_rmtree(path, ignore_errors=ignore_errors, **kwargs)

        error = io.StringIO()
        entry = self.entries[1]
        with redirect_stderr(error), mock.patch.object(unseen_qualify, "SCRATCH", str(scratch)), \
                mock.patch.object(unseen_qualify, "CLEANUP_DELAYS", (0, 0)), \
                mock.patch.object(unseen_qualify.shutil, "rmtree", busy_once), \
                mock.patch.object(unseen_qualify, "qualify", _fake_qualify):
            record = unseen_qualify.attempt(entry, {}, {})
        self.assertEqual(record, _fake_qualify(entry, None, {}, {}))
        self.assertEqual(len(calls), 2)
        self.assertEqual(list(scratch.iterdir()), [])
        self.assertEqual(error.getvalue(), "")

    def test_a_qualification_error_is_an_evaluation_outcome_and_cleans_up(self) -> None:
        scratch = self.root / "scratch"
        scratch.mkdir()

        def broken(entry, work, env, tools):
            (work / "partial").write_text("x", encoding="utf-8")
            raise OSError("disk full")

        with mock.patch.object(unseen_qualify, "SCRATCH", str(scratch)), \
                mock.patch.object(unseen_qualify, "qualify", broken):
            record = unseen_qualify.attempt(self.entries[0], {}, {})
        self.assertEqual(record, {**unseen_qualify.BLANK_RECORD, "outcome": "evaluation"})
        self.assertEqual(list(scratch.iterdir()), [])

    def test_a_small_stratum_stops_the_run_without_names(self) -> None:
        small = f"{OWNER}/c2t1n"
        self.pool = self._write_pool([entry for entry in self.entries
                                      if not entry["name"].startswith(small) or int(entry["name"][len(small):]) < 10])
        error = io.StringIO()
        with redirect_stderr(error), self.assertRaises(SystemExit) as exit_code:
            paths, _ = self._main("small")
        self.assertEqual(exit_code.exception.code, 1)
        self.assertIn(f"The stratum {CATEGORIES[2]}|200-999 has", error.getvalue())
        self.assertNotIn(OWNER, error.getvalue())
        self.assertFalse((self.root / "small/sealed.toml").exists())
        self.assertTrue((self.root / "small/ledger.jsonl").exists())

    def test_the_ledger_of_another_pool_is_rejected(self) -> None:
        ledger = self.root / "other/ledger.jsonl"
        ledger.parent.mkdir()
        ledger.write_text(json.dumps({"pool_sha256": "f" * 64}) + "\n", encoding="utf-8")
        error = io.StringIO()
        with redirect_stderr(error), self.assertRaises(SystemExit):
            self._main("other")
        self.assertIn("belongs to another pool", error.getvalue())

    def test_strata_use_star_tiers_and_a_pool_seeded_order(self) -> None:
        topic = _topic(CATEGORIES[0])
        entries = [_entry(f"o/b{stars}", stars, [topic]) for stars in (50, 199, 200, 999, 1000)]
        entries += [_entry(f"o/r{n}", 100, [topic]) for n in range(20)] + [_entry("o/zz", 100, [])]
        groups = unseen_qualify.strata(entries, "a" * 64)
        tiers = {entry["name"]: tier for (_, tier), group in groups.items() for entry in group}
        self.assertEqual([tiers[f"o/b{stars}"] for stars in (50, 199, 200, 999, 1000)],
                         ["50-199", "50-199", "200-999", "200-999", "1000+"])
        self.assertNotIn("o/zz", tiers)
        self.assertEqual(len(groups), 18)
        other = unseen_qualify.strata(entries, "b" * 64)
        key = (CATEGORIES[0], "50-199")
        self.assertCountEqual(groups[key], other[key])
        self.assertNotEqual(groups[key], other[key])
        self.assertEqual(groups, unseen_qualify.strata(list(reversed(entries)), "a" * 64))

    def test_sealed_outputs_must_stay_out_of_git(self) -> None:
        root = unseen_qualify.ROOT

        def parse(ledger: Path, sealed: Path) -> None:
            unseen_qualify.parse_args(["pool.json", "--oracle", "cmake", "--ledger", str(ledger),
                                       "--holdout-out", str(sealed)])

        for ledger, sealed in ((self.root / "l.jsonl", root / "conformance/corpus/holdout-v2.toml"),
                               (root / "tools/corpus/ledger.jsonl", self.root / "s.toml"),
                               (root / "conformance/corpus/manifest.toml", self.root / "s.toml")):
            with self.subTest(ledger=ledger, sealed=sealed), redirect_stderr(io.StringIO()) as error, \
                    self.assertRaises(SystemExit):
                parse(ledger, sealed)
            self.assertIn("Git can track", error.getvalue())
        parse(root / "env/corpus/ledger.jsonl", root / "env/corpus/holdout-v2.toml")
        parse(self.root / "l.jsonl", self.root / "s.toml")


@unittest.skipIf(os.name == "nt", "The fake tools need POSIX executable scripts.")
class QualifyOracleTest(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        origin = self.root / "origin"
        origin.mkdir()
        (origin / "CMakeLists.txt").write_text("project(p)\n", encoding="utf-8")
        git = ["git", "-C", str(origin), "-c", "user.name=t", "-c", "user.email=t@example.invalid",
               "-c", "commit.gpgsign=false", "-c", "core.hooksPath=" + os.devnull]
        for command in (["init", "--quiet"], ["add", "."], ["commit", "--quiet", "-m", "one"]):
            subprocess.run([*git, *command], check=True, capture_output=True)
        commit = subprocess.run([*git, "rev-parse", "HEAD"], check=True, capture_output=True,
                                text=True).stdout.strip()
        self.entry = {"url": str(origin), "head_sha": commit}
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        for tool in ("cmake", "ctest", "cpack", "ninja"):
            (bin_dir / tool).write_text(f"#!{sys.executable}\n{FAKE_TOOL}", encoding="utf-8")
            (bin_dir / tool).chmod(0o755)
        self.plan = self.root / "plan.json"
        self.env = {**os.environ, "FAKE_PLAN": str(self.plan),
                    "PATH": os.pathsep.join((str(bin_dir), os.environ["PATH"]))}
        self.tools = {name: bin_dir / name for name in ("cmake", "ctest", "cpack")}
        self.runs = 0

    def _qualify(self, plan: dict, entry: dict | None = None) -> tuple[dict, list]:
        self.plan.write_text(json.dumps(plan), encoding="utf-8")
        calls = Path(f"{self.plan}.calls")
        calls.unlink(missing_ok=True)
        self.runs += 1
        work = self.root / f"work-{self.runs}"
        work.mkdir()
        record = unseen_qualify.qualify(entry or self.entry, work, self.env, self.tools)
        lines = calls.read_text(encoding="utf-8").splitlines() if calls.exists() else []
        return record, [json.loads(line) for line in lines]

    def test_a_stable_project_is_admitted_after_two_clean_runs(self) -> None:
        record, calls = self._qualify({})
        self.assertEqual(record["outcome"], "admitted")
        self.assertEqual([call["step"] for call in calls], ["configure", "dry_run"] * 2)
        self.assertFalse(any(call["dirty"] for call in calls if call["step"] == "configure"))
        self.assertEqual((record["submodules"], record["policy_minimum"], record["source_mib"]), (False, False, 0.0))
        self.assertIsInstance(record["oracle_seconds"], float)
        self.assertEqual(set(record), LEDGER_KEYS - {"stratum", "rank"})

    def test_only_the_cmake_3_5_removal_error_gets_the_policy_minimum(self) -> None:
        record, calls = self._qualify({"policy_removed": True})
        self.assertEqual((record["outcome"], record["policy_minimum"]), ("admitted", True))
        configures = [call for call in calls if call["step"] == "configure"]
        self.assertEqual([unseen_eval.POLICY_MINIMUM in call["args"] for call in configures], [False, True, True])
        self.assertFalse(any(call["dirty"] for call in configures))
        record, calls = self._qualify({"configure_exit": 1, "stderr": "CMake Error: missing file\n"})
        self.assertEqual((record["outcome"], len(calls)), ("oracle-red", 1))
        record, calls = self._qualify({"configure_exit": 1,
                                       "stderr": "Compatibility with CMake < 3.5 has been removed from CMake.\n"})
        self.assertEqual((record["outcome"], len(calls)), ("oracle-red", 2))

    def test_failures_get_separate_outcomes(self) -> None:
        cases = (({"dry_run_exit": 1}, "oracle-red"), ({"random_target": True}, "oracle-unstable"))
        for plan, outcome in cases:
            with self.subTest(outcome=outcome):
                self.assertEqual(self._qualify(plan)[0]["outcome"], outcome)
        with mock.patch.object(unseen_qualify, "TIMEOUT_V2", 1):
            record, calls = self._qualify({"configure_sleep": 3})
        self.assertEqual((record["outcome"], len(calls)), ("oracle-timeout", 1))
        record, calls = self._qualify({}, {**self.entry, "head_sha": "0" * 40})
        self.assertEqual((record["outcome"], calls), ("clone-failed", []))


if __name__ == "__main__":
    unittest.main()
