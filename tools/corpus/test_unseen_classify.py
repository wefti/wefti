#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Tests for the frozen category classifier of the unseen corpus."""

import json
from pathlib import Path
import sys
import unittest

CORPUS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(CORPUS_DIR))

from unseen_classify import (  # noqa: E402
    CATEGORIES, CLASSIFIER_SHA256, CORE, DATA, KEYWORDS, MEDIA, MULTI, NETWORK, SYSTEMS,
    UNCLASSIFIED, classify,
)

DASHBOARD = CORPUS_DIR.parents[1] / "site/data/latest.json"


def entry(name="example/project", topics=(), description=None, languages=None):
    return {"name": name, "topics": list(topics), "description": description,
            "languages": languages or {"C++": 1.0}}


class ClassifyTest(unittest.TestCase):
    def test_categories_are_the_dashboard_labels(self):
        rows = json.loads(DASHBOARD.read_text(encoding="utf-8"))["tracks"]["unseenHoldout"]["categories"]
        self.assertEqual(tuple(row["category"] for row in rows), CATEGORIES)

    def test_each_keyword_names_one_category(self):
        seen = {}
        for category, words in KEYWORDS.items():
            for word in words:
                self.assertNotIn(word, seen, f"{word} is in {seen.get(word)} and {category}")
                seen[word] = category

    def test_topics_select_each_category(self):
        cases = (
            (("header-only", "data-structures"), CORE),
            (("http-server", "websocket"), NETWORK),
            (("cryptography",), NETWORK),
            (("ipc", "shared-memory"), NETWORK),
            (("vulkan", "rendering"), MEDIA),
            (("audio", "midi"), MEDIA),
            (("compression",), DATA),
            (("linear-algebra",), DATA),
            (("embedded", "rtos"), SYSTEMS),
            (("compiler",), SYSTEMS),
            (("python-bindings",), MULTI),
            (("qt6", "framework"), MULTI),
        )
        for topics, category in cases:
            with self.subTest(topics=topics):
                self.assertEqual(classify(entry(topics=topics)), category)

    def test_name_and_description_count_when_topics_are_empty(self):
        self.assertEqual(classify(entry(name="someone/tiny-json")), DATA)
        self.assertEqual(classify(entry(description="A small MQTT client for sensors.")), NETWORK)
        self.assertEqual(classify(entry(description="Fast Image Processing in C++")), MEDIA)

    def test_topic_outweighs_description_words(self):
        # The description gives NETWORK 2 points. The topic gives DATA 3 points.
        item = entry(topics=("database",), description="An HTTP server.")
        self.assertEqual(classify(item), DATA)

    def test_a_tie_goes_to_the_specific_domain(self):
        self.assertEqual(classify(entry(topics=("logging", "networking"))), NETWORK)
        self.assertEqual(classify(entry(topics=("testing", "framework"))), CORE)

    def test_build_system_topics_carry_no_signal(self):
        for topics in ((), ("cmake", "cpp", "c", "library"), ("cplusplus", "cpp-library")):
            with self.subTest(topics=topics):
                self.assertEqual(classify(entry(topics=topics)), UNCLASSIFIED)

    def test_foreign_language_share_adds_the_multi_language_weight(self):
        python = {"C++": 0.7, "Python": 0.3}
        self.assertEqual(classify(entry(languages=python)), MULTI)
        # Build, documentation, and shader languages are part of a C or C++ project.
        native = {"C": 0.4, "CMake": 0.2, "HTML": 0.2, "Shell": 0.1, "GLSL": 0.1}
        self.assertEqual(classify(entry(languages=native)), UNCLASSIFIED)
        self.assertEqual(classify(entry(languages={"C++": 0.76, "Python": 0.24})), UNCLASSIFIED)
        # Two topics outweigh the language share.
        self.assertEqual(classify(entry(topics=("vulkan", "rendering"), languages=python)), MEDIA)

    def test_matching_ignores_case_and_missing_fields(self):
        self.assertEqual(classify({"name": "Org/OpenGL-Demo"}), MEDIA)
        self.assertEqual(classify({"name": "org/x", "topics": None, "description": None,
                                   "languages": None}), UNCLASSIFIED)

    def test_table_digest_is_frozen(self):
        # A table change changes the digest that the public commitment records.
        self.assertEqual(CLASSIFIER_SHA256,
                         "9157090989d860a82c2e6aa3d2eb250b34a1ae64961d378d9c6f475b392bf82e")


if __name__ == "__main__":
    unittest.main()
