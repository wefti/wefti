#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""List the GitHub repositories that the vcpkg ports download at VCPKG_COMMIT.

The vcpkg lane of the ecosystem workflow configures these repositories, so
the unseen pool must exclude them. The tool reads each ports/*/portfile.cmake
file from the Git object store at the pinned commit. It takes the REPO
argument of each vcpkg_from_github() call and each github.com URL. The result
does not depend on the state of the working tree.

    python3 tools/corpus/vcpkg_upstreams.py --vcpkg-repo <path> --fetch --out vcpkg-upstreams.json
"""

import argparse
from hashlib import sha256
import json
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/ecosystem.yml"
VCPKG_URL = "https://github.com/microsoft/vcpkg.git"
COMMIT = re.compile(r"[0-9a-f]{40}")
SLUG = re.compile(r"[A-Za-z0-9-]+/[A-Za-z0-9_.-]+")
FROM_GITHUB = re.compile(r"\bvcpkg_from_github\s*\(([^)]*)\)", re.IGNORECASE)
REPO_ARGUMENT = re.compile(r'\bREPO\s+"?([^\s")]+)')
GITHUB_URL = re.compile(
    r"(?:github\.com|codeload\.github\.com|raw\.githubusercontent\.com)[/:]"
    r"([A-Za-z0-9-]+)/([A-Za-z0-9_.-]+)",
    re.IGNORECASE,
)
COMMENT = re.compile(r"#[^\n]*")


def pinned_commit(workflow=WORKFLOW):
    """Return the VCPKG_COMMIT value of the ecosystem workflow."""
    match = re.search(r"^\s*VCPKG_COMMIT:\s*([0-9a-f]{40})\s*$", workflow.read_text(encoding="utf-8"),
                      re.MULTILINE)
    if not match:
        raise ValueError(f"{workflow} does not set VCPKG_COMMIT.")
    return match[1]


def slug(owner, repository):
    """Return a lower-case owner/repo slug, or None if the text is not one."""
    name = f"{owner}/{repository.removesuffix('.git')}".lower()
    return name if SLUG.fullmatch(name) and not name.endswith(("/.", "/..")) else None


def portfile_upstreams(port, text):
    """Return the GitHub slugs of one portfile and the count of REPO values with variables."""
    found, unresolved = set(), 0
    for call in FROM_GITHUB.finditer(COMMENT.sub("", text)):
        for value in REPO_ARGUMENT.findall(call[1]):
            value = value.replace("${PORT}", port)
            if "${" in value:
                unresolved += 1
            elif value.count("/") == 1 and (name := slug(*value.split("/"))):
                found.add(name)
    # Comments keep their URLs: a URL in a comment still names an upstream.
    found.update(name for match in GITHUB_URL.finditer(text) if (name := slug(*match.groups())))
    return found, unresolved


def git(repository, *arguments, stdin=None):
    result = subprocess.run(["git", "-C", str(repository), *arguments], input=stdin,
                            capture_output=True, check=False, timeout=600)
    if result.returncode:
        detail = result.stderr.decode("utf-8", "replace").strip()
        raise ValueError(f"git {' '.join(arguments[:2])} failed. {detail}")
    return result.stdout


def fetch(repository, commit):
    """Fetch one vcpkg commit with no history into a new or existing repository."""
    repository.mkdir(parents=True, exist_ok=True)
    git(repository, "init", "--quiet")
    git(repository, "fetch", "--quiet", "--no-tags", "--depth=1", VCPKG_URL, commit)


def portfiles(repository, commit):
    """Yield (port, text) for each ports/<port>/portfile.cmake at the commit."""
    listing = git(repository, "ls-tree", "-r", "-z", "--name-only", commit, "--", "ports")
    paths = sorted(path for path in listing.decode().split("\0")
                   if re.fullmatch(r"ports/[^/]+/portfile\.cmake", path))
    if not paths:
        raise ValueError(f"The vcpkg commit {commit} has no portfiles.")
    batch = git(repository, "cat-file", "--batch",
                stdin="".join(f"{commit}:{path}\n" for path in paths).encode())
    for path in paths:
        header, _, batch = batch.partition(b"\n")
        size = int(header.split()[2])
        yield path.split("/")[1], batch[:size].decode("utf-8", "replace")
        batch = batch[size + 1:]


def upstreams(repository, commit):
    """Return the JSON report of every GitHub upstream at the commit."""
    found, unresolved, count = set(), 0, 0
    for port, text in portfiles(repository, commit):
        names, missing = portfile_upstreams(port, text)
        found |= names
        unresolved += missing
        count += 1
    names = sorted(found)
    return {"vcpkg_commit": commit, "portfiles": count, "unresolved_repo_arguments": unresolved,
            "upstreams": names, "upstreams_sha256": sha256("\n".join(names).encode()).hexdigest()}


def load(path):
    """Read the upstream slugs of a report that this tool wrote."""
    report = json.loads(Path(path).read_text(encoding="utf-8"))
    names = report.get("upstreams") if isinstance(report, dict) else None
    if not isinstance(names, list) or not names or not all(isinstance(name, str) and SLUG.fullmatch(name)
                                                           for name in names):
        raise ValueError(f"{path} is not a vcpkg upstream report.")
    return frozenset(names)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--vcpkg-repo", type=Path, required=True,
                        help="Read the ports from this Git repository.")
    parser.add_argument("--commit", help="Read this vcpkg commit. Default: VCPKG_COMMIT of the ecosystem workflow.")
    parser.add_argument("--fetch", action="store_true", help="Fetch the commit into --vcpkg-repo first.")
    parser.add_argument("--out", type=Path, required=True, help="Write the JSON report to this path.")
    args = parser.parse_args(argv)
    try:
        commit = args.commit or pinned_commit()
        if not COMMIT.fullmatch(commit):
            raise ValueError("Use a full 40-character vcpkg commit.")
        if args.fetch:
            fetch(args.vcpkg_repo.absolute(), commit)
        report = upstreams(args.vcpkg_repo.absolute(), commit)
        args.out.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"{error}\n")
    print(f"Saved {len(report['upstreams'])} upstreams from {report['portfiles']} portfiles. "
          f"{report['unresolved_repo_arguments']} REPO values use variables.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
