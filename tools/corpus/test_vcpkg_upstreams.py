#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Tests for the vcpkg upstream extractor."""

from contextlib import redirect_stdout
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import textwrap
import unittest
from unittest import mock

CORPUS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(CORPUS_DIR))

import vcpkg_upstreams  # noqa: E402

PORTFILE = textwrap.dedent("""\
    vcpkg_from_github(
        OUT_SOURCE_PATH SOURCE_PATH
        REPO "Example-Org/Fast.Lib"
        REF "v${VERSION}"
        HEAD_REF main
    )
    vcpkg_from_github(OUT_SOURCE_PATH EXTRA REPO ${PORT}/${PORT} REF v1)
    vcpkg_from_github(OUT_SOURCE_PATH OTHER REPO ${OWNER}/thing REF v1)
    vcpkg_from_gitlab(GITLAB_URL https://gitlab.com REPO gitlab-org/not-github)
    # Upstream issue: https://github.com/Comment-Org/commented-repo/issues/1
    vcpkg_download_distfile(ARCHIVE URLS "https://codeload.github.com/dl-org/dl-repo/tar.gz/v1")
    vcpkg_from_git(URL https://github.com/git-org/git-repo.git REF abc)
""")


def git(repository, *arguments):
    subprocess.run(["git", "-C", str(repository), "-c", "user.name=t", "-c", "user.email=t@example.invalid",
                    "-c", "commit.gpgsign=false", "-c", f"core.hooksPath={os.devnull}", *arguments],
                   check=True, capture_output=True)


class PortfileTest(unittest.TestCase):
    def test_reads_repo_arguments_and_github_urls(self):
        found, unresolved = vcpkg_upstreams.portfile_upstreams("zlib", PORTFILE)
        self.assertEqual(found, {"example-org/fast.lib", "zlib/zlib", "comment-org/commented-repo",
                                 "dl-org/dl-repo", "git-org/git-repo"})
        self.assertEqual(unresolved, 1)

    def test_repo_outside_vcpkg_from_github_is_not_an_upstream(self):
        found, _ = vcpkg_upstreams.portfile_upstreams("x", "vcpkg_from_gitlab(REPO group/project)\n")
        self.assertEqual(found, set())

    def test_repo_argument_in_a_comment_is_ignored(self):
        text = "# vcpkg_from_github(REPO old/name)\nvcpkg_from_github(REPO new/name)\n"
        self.assertEqual(vcpkg_upstreams.portfile_upstreams("x", text)[0], {"new/name"})

    def test_pinned_commit_reads_the_ecosystem_workflow(self):
        self.assertRegex(vcpkg_upstreams.pinned_commit(), r"\A[0-9a-f]{40}\Z")


class CommitTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.repository = self.root / "vcpkg"
        for path, text in (("ports/zlib/portfile.cmake", PORTFILE),
                           ("ports/b/portfile.cmake", "vcpkg_from_github(REPO b-org/b)\n"),
                           ("ports/b/vcpkg.json", '{"homepage": "https://github.com/not/scanned"}'),
                           ("scripts/x.cmake", "vcpkg_from_github(REPO not/scanned)\n")):
            (self.repository / path).parent.mkdir(parents=True, exist_ok=True)
            (self.repository / path).write_text(text, encoding="utf-8")
        git(self.repository, "init", "--quiet")
        git(self.repository, "add", ".")
        git(self.repository, "commit", "--quiet", "-m", "ports")
        self.commit = subprocess.run(["git", "-C", str(self.repository), "rev-parse", "HEAD"],
                                     check=True, capture_output=True, text=True).stdout.strip()

    def test_reads_the_commit_and_not_the_working_tree(self):
        (self.repository / "ports/b/portfile.cmake").write_text("vcpkg_from_github(REPO edited/tree)\n")
        report = vcpkg_upstreams.upstreams(self.repository, self.commit)
        names = ["b-org/b", "comment-org/commented-repo", "dl-org/dl-repo", "example-org/fast.lib",
                 "git-org/git-repo", "zlib/zlib"]
        self.assertEqual(report, {
            "vcpkg_commit": self.commit, "portfiles": 2, "unresolved_repo_arguments": 1,
            "upstreams": names, "upstreams_sha256": sha256("\n".join(names).encode()).hexdigest(),
        })

    def test_cli_fetches_the_commit_and_writes_a_report_that_load_reads(self):
        out = self.root / "upstreams.json"
        clone = self.root / "clone"
        with mock.patch.object(vcpkg_upstreams, "VCPKG_URL", f"file://{self.repository}"), \
                redirect_stdout(io.StringIO()) as output:
            vcpkg_upstreams.main(["--vcpkg-repo", str(clone), "--fetch", "--commit", self.commit,
                                  "--out", str(out)])
        self.assertIn("Saved 6 upstreams from 2 portfiles.", output.getvalue())
        self.assertIn("zlib/zlib", vcpkg_upstreams.load(out))

    def test_load_rejects_a_report_without_upstreams(self):
        path = self.root / "bad.json"
        for payload in ({}, {"upstreams": []}, {"upstreams": ["not a slug"]}, []):
            with self.subTest(payload=payload):
                path.write_text(json.dumps(payload), encoding="utf-8")
                with self.assertRaises(ValueError):
                    vcpkg_upstreams.load(path)

    def test_missing_commit_is_an_error(self):
        with self.assertRaises(ValueError):
            list(vcpkg_upstreams.portfiles(self.repository, "0" * 40))


if __name__ == "__main__":
    unittest.main()
