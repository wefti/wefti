#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0

from contextlib import redirect_stdout
from datetime import date
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest import mock

CORPUS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(CORPUS_DIR))

import unseen_pool  # noqa: E402

SINCE, UNTIL = date(2026, 5, 1), date(2026, 6, 30)


def node(name, stars=60, pushed="2026-06-15", language="C++", **overrides):
    return {
        "nameWithOwner": name, "url": f"https://github.com/{name}", "isFork": False,
        "isArchived": False, "isPrivate": False, "isMirror": False, "isTemplate": False,
        "stargazerCount": stars, "pushedAt": f"{pushed}T00:00:00Z", "description": "A JSON parser",
        "diskUsage": 1234, "primaryLanguage": {"name": language},
        "languages": {"totalSize": 300, "edges": [{"size": 200, "node": {"name": "C++"}},
                                                  {"size": 100, "node": {"name": "Python"}}]},
        "repositoryTopics": {"nodes": [{"topic": {"name": "parser"}}, {"topic": {"name": "json"}}]},
        "defaultBranchRef": {"name": "main", "target": {"oid": "a" * 40,
                                                        "file": {"type": "blob", "mode": 0o100644}}},
        **overrides,
    }


class FakeSearch:
    QUERY = re.compile(r"language:(\S+) stars:(\S+) pushed:(\S+)\.\.(\S+) ")
    PAGE_SIZE = 2

    def __init__(self, nodes):
        self.nodes, self.queries = nodes, []

    def __call__(self, query, cursor):
        self.queries.append(query)
        language, stars, start, end = self.QUERY.search(query).groups()
        low, _, high = stars.removeprefix(">=").partition("..")
        matched = [item for item in self.nodes
                   if item["primaryLanguage"]["name"] == language
                   and int(low) <= item["stargazerCount"] <= int(high or 10**9)
                   and start <= item["pushedAt"][:10] <= end]
        offset = int(cursor or 0)
        end = offset + self.PAGE_SIZE
        return {"repositoryCount": len(matched), "nodes": matched[offset:end],
                "pageInfo": {"hasNextPage": end < len(matched), "endCursor": str(end)}}


def build(nodes, upstreams=frozenset(), extra=()):
    with mock.patch.object(unseen_pool, "cited_repositories", return_value={"madler/zlib"}):
        return unseen_pool.build_pool(SINCE, UNTIL, upstreams, extra, fetch=FakeSearch(nodes))


class WindowTest(unittest.TestCase):
    def test_month_windows_cover_the_range_in_calendar_months(self):
        self.assertEqual(unseen_pool.month_windows(date(2025, 1, 15), date(2025, 3, 10)), [
            (date(2025, 1, 15), date(2025, 1, 31)), (date(2025, 2, 1), date(2025, 2, 28)),
            (date(2025, 3, 1), date(2025, 3, 10)),
        ])

    def test_query_and_split_divide_dates_before_stars(self):
        window = unseen_pool.Window("C++", (50, 99), (date(2026, 6, 1), date(2026, 6, 4)))
        self.assertEqual(window.query(), "is:public fork:false archived:false language:C++ stars:50..99 "
                                         "pushed:2026-06-01..2026-06-04 sort:stars-desc")
        first, second = window.split()
        self.assertEqual((first.pushed, second.pushed), ((date(2026, 6, 1), date(2026, 6, 2)),
                                                          (date(2026, 6, 3), date(2026, 6, 4))))
        day = unseen_pool.Window("C", (50, 99), (date(2026, 6, 1),) * 2)
        self.assertEqual([half.stars for half in day.split()], [(50, 74), (75, 99)])
        top = unseen_pool.Window("C", (5000, None), (date(2026, 6, 1),) * 2)
        self.assertIn("stars:>=5000 ", top.query())
        self.assertIsNone(top.split())


class HarvestTest(unittest.TestCase):
    def test_split_windows_find_every_result_above_the_search_limit(self):
        nodes = [node(f"org/repo{index}", pushed=f"2026-06-{index + 10:02d}") for index in range(7)]
        with mock.patch.object(unseen_pool, "SEARCH_LIMIT", 3):
            pool = build(nodes)
        self.assertEqual([entry["name"] for entry in pool["entries"]], [f"org/repo{index}" for index in range(7)])
        self.assertEqual(pool["truncated_windows"], 0)
        unsplit = (len(unseen_pool.LANGUAGES) * len(unseen_pool.STAR_BANDS)
                   * len(unseen_pool.month_windows(SINCE, UNTIL)))
        self.assertGreater(pool["windows"], unsplit)

    def test_a_window_that_cannot_be_split_counts_as_truncated(self):
        nodes = [node(f"org/same{index}", stars=70) for index in range(5)]
        with mock.patch.object(unseen_pool, "SEARCH_LIMIT", 3):
            pool = build(nodes)
        self.assertEqual(pool["truncated_windows"], 1)

    def test_entry_records_metadata_for_the_classifier_and_qualification(self):
        pool = build([node("Org/Parser")])
        self.assertEqual(pool["entries"], [{
            "name": "Org/Parser", "url": "https://github.com/Org/Parser", "default_branch": "main",
            "head_sha": "a" * 40, "stars": 60, "pushed_at": "2026-06-15T00:00:00Z", "language": "C++",
            "languages": {"C++": 0.6667, "Python": 0.3333}, "description": "A JSON parser",
            "topics": ["json", "parser"], "disk_usage_kib": 1234,
        }])
        self.assertEqual(pool["schema_version"], 2)
        self.assertEqual((pool["since"], pool["until"]), ("2026-05-01", "2026-06-30"))

    def test_filters_reject_unusable_repositories(self):
        target = {"name": "main", "target": {"oid": "a" * 40, "file": {"type": "blob", "mode": 0o120000}}}
        rejected = [
            node("org/fork", isFork=True), node("org/archived", isArchived=True),
            node("org/mirror", isMirror=True), node("org/template", isTemplate=True),
            node("org/private", isPrivate=True), node("org/old", pushed="2026-04-30"),
            node("org/few", stars=49), node("org/symlink", defaultBranchRef=target),
            node("org/nolists", defaultBranchRef={"name": "main", "target": {"oid": "a" * 40, "file": None}}),
        ]
        pool = build([*rejected, node("org/kept")])
        self.assertEqual([entry["name"] for entry in pool["entries"]], ["org/kept"])

    def test_exclusions_cover_vcpkg_citations_manifests_and_cmake(self):
        nodes = [node("Kitware/CMake"), node("vcpkg-org/port"), node("madler/zlib"),
                 node("someone/zlib"), node("extra/repo"), node("org/kept")]
        pool = build(nodes, upstreams=frozenset({"vcpkg-org/port"}), extra=("Extra/Repo",))
        self.assertEqual([entry["name"] for entry in pool["entries"]], ["org/kept"])

    def test_harvest_excludes_every_entry_of_the_corpus_manifests(self):
        names, repos = unseen_pool.harvest_exclusions(frozenset())
        for filename in unseen_pool.EXCLUSION_MANIFESTS:
            with (unseen_pool.CORPUS / filename).open("rb") as file:
                projects = tomllib.load(file)["project"]
            missing = sum(project["name"].lower() not in names | repos for project in projects)
            with self.subTest(manifest=filename):
                self.assertGreater(len(projects), 0)
                self.assertEqual(missing, 0)

    def test_cited_repositories_read_tracked_files_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "tracked.md").write_text("See https://github.com/Cited/Repo.git and git@github.com:ssh/one\n")
            subprocess.run(["git", "-C", tmp, "init", "--quiet"], check=True)
            subprocess.run(["git", "-C", tmp, "add", "tracked.md"], check=True)
            (root / "untracked.md").write_text("https://github.com/not/tracked\n")
            self.assertEqual(unseen_pool.cited_repositories(root), {"cited/repo", "ssh/one"})


class MainTest(unittest.TestCase):
    def test_writes_the_pool_and_prints_its_digest(self):
        with tempfile.TemporaryDirectory() as tmp:
            upstreams, out = Path(tmp) / "vcpkg.json", Path(tmp) / "pool.json"
            upstreams.write_text(json.dumps({"upstreams": ["vcpkg-org/port"]}), encoding="utf-8")
            fake = FakeSearch([node("org/b"), node("org/a", language="C"), node("vcpkg-org/port")])
            argv = ["--vcpkg-upstreams", str(upstreams), "--out", str(out),
                    "--since", "2026-05-01", "--until", "2026-06-30"]
            with mock.patch.object(unseen_pool, "search_page", fake), redirect_stdout(io.StringIO()) as output, \
                    mock.patch.object(unseen_pool, "cited_repositories", return_value=set()):
                self.assertEqual(unseen_pool.main(argv), 0)
            data = out.read_bytes()
            self.assertEqual([entry["name"] for entry in json.loads(data)["entries"]], ["org/a", "org/b"])
            self.assertIn(f"pool_sha256={sha256(data).hexdigest()}", output.getvalue())
            self.assertTrue(any("language:C " in query for query in fake.queries))

    def test_refuses_a_pool_path_that_git_can_track(self):
        out = unseen_pool.ROOT / "conformance/corpus/pool-test-output.json"
        fake = FakeSearch([node("org/a")])
        with mock.patch.object(unseen_pool, "search_page", fake), \
                mock.patch("sys.stderr", io.StringIO()) as error, self.assertRaises(SystemExit):
            unseen_pool.main(["--vcpkg-upstreams", os.devnull, "--out", str(out),
                              "--since", "2026-05-01", "--until", "2026-06-30"])
        self.assertIn("Git can track", error.getvalue())
        self.assertEqual(fake.queries, [])
        self.assertFalse(out.exists())
        self.assertFalse(unseen_pool.tracked_by_git(unseen_pool.ROOT / "env/corpus/pool.json"))

    def test_rejects_a_reversed_date_range(self):
        with self.assertRaises(SystemExit), mock.patch("sys.stderr", io.StringIO()):
            unseen_pool.main(["--vcpkg-upstreams", os.devnull, "--out", os.devnull,
                              "--since", "2026-07-01", "--until", "2026-06-30"])


if __name__ == "__main__":
    unittest.main()
