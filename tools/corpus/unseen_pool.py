#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Save a GitHub repository pool with verified default-branch commits.

GitHub search returns at most 1,000 repositories for one query. The harvest
divides each language into star bands and push months. It divides a window
again, first by push date and then by stars, while the window has more than
1,000 results.

The pool excludes every repository that the project already uses: the
corpus manifests, all holdout v1 entries, the vcpkg upstreams, each
github.com/<owner>/<repo> in a tracked file, and Kitware/CMake.

    python3 tools/corpus/vcpkg_upstreams.py --vcpkg-repo <path> --fetch --out vcpkg.json
    python3 tools/corpus/unseen_pool.py --vcpkg-upstreams vcpkg.json --out env/corpus/pool.json

The pool is private. The tool refuses an output path that Git can track.
"""

import argparse
from dataclasses import dataclass
from datetime import date, datetime, timedelta, timezone
from hashlib import sha256
import json
from pathlib import Path
import re
import subprocess
import time
import tomllib
from urllib.parse import urlsplit

from vcpkg_upstreams import GITHUB_URL, load as load_upstreams, slug

ROOT = Path(__file__).resolve().parents[2]
CORPUS = ROOT / "conformance/corpus"
REPO_NAME = re.compile(r"[A-Za-z0-9-]+/[A-Za-z0-9_.-]+")
COMMIT = re.compile(r"[0-9a-f]{40}")
LANGUAGES = ("C", "C++")
MIN_STARS = 50
STAR_BANDS = ((50, 99), (100, 199), (200, 499), (500, 999), (1000, 4999), (5000, None))
SEARCH_LIMIT = 1000
EXCLUSION_MANIFESTS = ("manifest.toml", "large_projects.toml", "l3_generators.toml", "unseen.toml")
ALWAYS_EXCLUDED = frozenset({"kitware/cmake"})
QUERY = """
query($search: String!, $after: String) {
  search(type: REPOSITORY, query: $search, first: 25, after: $after) {
    repositoryCount
    nodes {
      ... on Repository {
        nameWithOwner url isFork isArchived isPrivate isMirror isTemplate stargazerCount pushedAt
        description diskUsage
        primaryLanguage { name }
        languages(first: 10, orderBy: {field: SIZE, direction: DESC}) {
          totalSize edges { size node { name } }
        }
        repositoryTopics(first: 20) { nodes { topic { name } } }
        defaultBranchRef {
          name
          target { ... on Commit { oid file(path: "CMakeLists.txt") { type mode } } }
        }
      }
    }
    pageInfo { hasNextPage endCursor }
  }
}
"""


def repository_url(url):
    parsed = urlsplit(url)
    if parsed.hostname in {"github.com", "codeload.github.com"}:
        parts = parsed.path.strip("/").split("/")
        if len(parts) >= 2:
            return f"{parts[0]}/{parts[1].removesuffix('.git')}".lower()
    return None


def tables(data):
    """Yield nested tables, including test dependencies and prerequisites."""
    if isinstance(data, dict):
        yield data
        for value in data.values():
            yield from tables(value)
    elif isinstance(data, list):
        for item in data:
            yield from tables(item)


def exclusions(filenames=("manifest.toml", "large_projects.toml")):
    names, repos = set(), set()
    for filename in filenames:
        with (CORPUS / filename).open("rb") as file:
            data = tomllib.load(file)
        names.update(project["name"].lower() for project in data["project"])
        for table in tables(data):
            if repo := table.get("repository"):
                repos.add(repo.lower())
            if url := table.get("url"):
                if repo := repository_url(url):
                    repos.add(repo)
    return names, repos


def cited_repositories(root=ROOT):
    """Return each github.com/<owner>/<repo> that a tracked text file names."""
    result = subprocess.run(
        ["git", "-C", str(root), "grep", "-I", "-h", "-o", "-i", "-E",
         r"github\.com[/:][A-Za-z0-9-]+/[A-Za-z0-9_.-]+"],
        capture_output=True, text=True, check=False, timeout=300,
    )
    # git grep returns 1 when no file matches.
    if result.returncode not in (0, 1):
        raise ValueError(f"git grep failed. {result.stderr.strip()}")
    return {name for match in GITHUB_URL.finditer(result.stdout) if (name := slug(*match.groups()))}


def harvest_exclusions(vcpkg_upstreams, extra=()):
    """Return the excluded short names and owner/repo slugs of a v2 harvest."""
    names, repos = exclusions(EXCLUSION_MANIFESTS)
    repos |= cited_repositories() | set(vcpkg_upstreams) | ALWAYS_EXCLUDED
    repos.update(name.lower() for name in extra)
    return names, repos


@dataclass(frozen=True)
class Window:
    """One search query: a language, an inclusive star range, and an inclusive push-date range."""

    language: str
    stars: tuple
    pushed: tuple

    def query(self):
        low, high = self.stars
        stars = f">={low}" if high is None else f"{low}..{high}"
        return (f"is:public fork:false archived:false language:{self.language} stars:{stars} "
                f"pushed:{self.pushed[0].isoformat()}..{self.pushed[1].isoformat()} sort:stars-desc")

    def split(self):
        """Return two windows that cover this one, or None for a window that cannot be split."""
        start, end = self.pushed
        if start < end:
            middle = start + (end - start) // 2
            return (Window(self.language, self.stars, (start, middle)),
                    Window(self.language, self.stars, (middle + timedelta(days=1), end)))
        low, high = self.stars
        if high is not None and low < high:
            middle = (low + high) // 2
            return (Window(self.language, (low, middle), self.pushed),
                    Window(self.language, (middle + 1, high), self.pushed))
        return None


def month_windows(since, until):
    """Return the inclusive calendar-month ranges from `since` to `until`."""
    ranges, start = [], since
    while start <= until:
        following = (start.replace(day=1) + timedelta(days=32)).replace(day=1)
        ranges.append((start, min(until, following - timedelta(days=1))))
        start = following
    return ranges


def missing_file(error):
    path = error.get("path", [])
    return (error.get("type") == "NOT_FOUND"
            and path[:2] == ["search", "nodes"]
            and path[3:] == ["defaultBranchRef", "target", "file"])


def search_page(query, cursor):
    command = ["gh", "api", "graphql", "-f", f"query={QUERY}", "-f", f"search={query}"]
    if cursor:
        command.extend(("-f", f"after={cursor}"))
    for attempt in range(4):
        try:
            result = subprocess.run(command, capture_output=True, text=True, timeout=60)
        except subprocess.TimeoutExpired:
            if attempt == 3:
                raise ValueError("GitHub API request timed out.") from None
        else:
            try:
                response = json.loads(result.stdout)
            except json.JSONDecodeError:
                response = {}
            errors = response.get("errors", [])
            if (response.get("data") or {}).get("search") and (
                result.returncode == 0 or (errors and all(map(missing_file, errors)))
            ):
                return response["data"]["search"]
            detail = result.stderr.strip() or str(errors)
            retryable = re.search(
                r"rate.?limit|HTTP (429|50[234])|timed? ?out", detail, re.IGNORECASE
            )
            if not retryable or attempt == 3:
                raise ValueError(f"GitHub API search failed. {detail}")
        # Bound the wait so a full rate-limit window can be retried later.
        time.sleep(5 * 2**attempt)


def harvest(windows, fetch):
    """Return the result pages of every window and the window counts.

    A window above the search limit gives way to its two halves. A window that
    cannot be split gives its first 1,000 results and counts as truncated.
    """
    pages, stats = [], {"windows": 0, "truncated_windows": 0}
    pending = list(reversed(windows))
    while pending:
        window = pending.pop()
        stats["windows"] += 1
        try:
            page = fetch(window.query(), None)
            count = page["repositoryCount"]
            if count > SEARCH_LIMIT and (halves := window.split()):
                pending.extend(reversed(halves))
                continue
            stats["truncated_windows"] += count > SEARCH_LIMIT
            pages.append((window, page["nodes"]))
            while page["pageInfo"]["hasNextPage"]:
                page = fetch(window.query(), page["pageInfo"]["endCursor"])
                pages.append((window, page["nodes"]))
        except ValueError as error:
            raise ValueError(f"Search {window.query()!r}. {error}") from error
    return pages, stats


def language_shares(languages):
    total = languages.get("totalSize") or 0
    return {edge["node"]["name"]: round(edge["size"] / total, 4)
            for edge in languages.get("edges", []) if total}


def pool_entry(node, language, cutoff, excluded_names, excluded_repos):
    if not node or not node.get("defaultBranchRef") or not node.get("primaryLanguage"):
        return None
    name = node["nameWithOwner"]
    owner_repo = name.lower()
    branch = node["defaultBranchRef"]
    target = branch["target"]
    file = target.get("file") or {}
    if (owner_repo in excluded_repos or owner_repo in excluded_names
            or owner_repo.split("/")[-1] in excluded_names
            or node["isPrivate"] or node["isFork"] or node["isArchived"]
            or node.get("isMirror") or node.get("isTemplate")
            or node["primaryLanguage"]["name"] != language
            or node["stargazerCount"] < MIN_STARS or node["pushedAt"][:10] < cutoff
            or file.get("type") != "blob" or file.get("mode") not in {0o100644, 0o100755}
            or not COMMIT.fullmatch(target.get("oid", ""))):
        return None
    return {
        "name": name, "url": node["url"], "default_branch": branch["name"],
        "head_sha": target["oid"], "stars": node["stargazerCount"], "pushed_at": node["pushedAt"],
        "language": language, "languages": language_shares(node.get("languages") or {}),
        "description": node.get("description") or "",
        "topics": sorted(entry["topic"]["name"] for entry in node["repositoryTopics"]["nodes"]),
        "disk_usage_kib": node.get("diskUsage"),
    }


def tracked_by_git(path):
    """Return whether Git could track the path: it is in the repository and no ignore rule covers it."""
    return path.is_relative_to(ROOT) and subprocess.run(
        ["git", "-C", ROOT, "check-ignore", "--quiet", path], capture_output=True, timeout=60).returncode != 0


def source_commit():
    result = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"], capture_output=True,
                            text=True, check=False, timeout=60)
    return result.stdout.strip() if result.returncode == 0 else None


def build_pool(since, until, upstreams, extra=(), fetch=None):
    """Harvest every window and return the pool document."""
    excluded_names, excluded_repos = harvest_exclusions(upstreams, extra)
    months = month_windows(since, until)
    windows = [Window(language, band, month)
               for language in LANGUAGES for band in STAR_BANDS for month in months]
    pages, stats = harvest(windows, fetch or search_page)
    pool = {}
    for window, nodes in pages:
        for node in nodes:
            entry = pool_entry(node, window.language, since.isoformat(), excluded_names, excluded_repos)
            if entry:
                pool[entry["name"].lower()] = entry
    return {
        "schema_version": 2,
        "harvested_at": datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z"),
        "source_commit": source_commit(),
        "since": since.isoformat(), "until": until.isoformat(),
        "languages": list(LANGUAGES), "star_bands": [list(band) for band in STAR_BANDS],
        "vcpkg_upstreams_sha256": sha256("\n".join(sorted(upstreams)).encode()).hexdigest(),
        "excluded_repositories": len(excluded_repos),
        **stats,
        "entries": [pool[key] for key in sorted(pool)],
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", type=Path, required=True, help="Write the JSON pool to this path.")
    parser.add_argument("--vcpkg-upstreams", type=Path, required=True,
                        help="Read the vcpkg upstream report of vcpkg_upstreams.py.")
    parser.add_argument("--since", type=date.fromisoformat,
                        help="Use this first UTC push date. Default: two years before --until.")
    parser.add_argument("--until", type=date.fromisoformat, help="Use this last UTC push date. Default: today.")
    parser.add_argument("--exclude", default=[], action="append", metavar="OWNER/REPO",
                        help="Exclude a repository already used in a compatibility run.")
    args = parser.parse_args(argv)
    if any(not REPO_NAME.fullmatch(name) for name in args.exclude):
        parser.error("--exclude must use OWNER/REPO.")
    until = args.until or datetime.now(timezone.utc).date()
    day = 28 if (until.month, until.day) == (2, 29) else until.day
    since = args.since or until.replace(year=until.year - 2, day=day)
    if since > until:
        parser.error("--since must not be after --until.")
    if tracked_by_git(args.out.resolve()):
        parser.error(f"Git can track {args.out}. Write the pool outside the repository or to an "
                     "ignored path, for example env/corpus/.")
    try:
        document = build_pool(since, until, load_upstreams(args.vcpkg_upstreams), args.exclude)
        data = (json.dumps(document, indent=2, ensure_ascii=False) + "\n").encode()
        args.out.write_bytes(data)
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"{error}\n")
    print(f"Saved {len(document['entries'])} candidates from {document['windows']} search windows "
          f"({document['truncated_windows']} truncated). pool_sha256={sha256(data).hexdigest()}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
