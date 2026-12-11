#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Test the timed and untimed environments of tools/measure/bench_configure.py."""

from __future__ import annotations

from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest import mock

from tools.measure import bench_configure as bc


class TrialEnvironmentTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.source = self.root / "project"
        self.source.mkdir()
        (self.source / "CMakeLists.txt").write_text("project(p C)\n", encoding="utf-8")
        warm = mock.patch.object(bc, "warm_xcrun")
        self.warm = warm.start()
        self.addCleanup(warm.stop)

    def configure_envs(self, timed: bool) -> list[dict]:
        work = self.root / f"work-{timed}"
        work.mkdir()
        envs = []

        def configure_sample(binary, source, build, args, work, generator, env, timeout, *, timed=True):
            envs.append(env)
            return bc.Sample(ms=1.0)

        with mock.patch.object(bc, "configure_sample", configure_sample):
            bc.configure_runs(Path("wefti"), (self.source, []), work, "Ninja", {"PATH": "/usr/bin:/bin"}, 60,
                              synthetic=False, cases=(bc.COLD, bc.WARM_PROBE), timed=timed)
        return envs

    def test_the_trial_home_is_warmed_before_timing(self) -> None:
        env = bc.trial_env({"PATH": "/usr/bin"}, self.root)
        self.warm.assert_called_once_with(env)
        self.assertEqual(env["HOME"], str(self.root / "home"))

    def test_timed_runs_use_default_settings_and_evidence_runs_record_probes(self) -> None:
        for env in self.configure_envs(timed=True):
            self.assertNotIn("WEFTI_PROBE_JOBS", env)
            self.assertNotIn("WEFTI_M6_PROBE_LOG", env)
            self.assertNotIn("CC", env)
        for env in self.configure_envs(timed=False):
            self.assertEqual(env["WEFTI_PROBE_JOBS"], "1")
            self.assertIn("WEFTI_M6_PROBE_LOG", env)


if __name__ == "__main__":
    unittest.main()
