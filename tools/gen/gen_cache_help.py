#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Generate the built-in help strings of command-line cache entries.

CMake 4.5.1 gives a `-D` or preset cache entry a built-in help string when it
knows the entry name. This script learns the table from the oracle binary:

1. It reads the identifier-shaped C strings of the binary as candidate names.
2. It configures an empty project with each candidate as a `-D` entry and reads
   the help string of each entry from `CMakeCache.txt`. A `<placeholder>` in a
   candidate gets sample values first.
3. It finds the value class of each `<placeholder>` and the match order of the
   patterns with more probes.

The script does not read CMake source code.
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import itertools
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
OUTPUT = ROOT / "crates/wefti-cli/src/generated_cache_help.rs"
NO_HELP = "No help, variable specified on the command line."
CANDIDATE = re.compile(rb"(?<=\x00)(?:[A-Za-z_]|<[A-Za-z][A-Za-z_-]*>)(?:[A-Za-z0-9_]|<[A-Za-z][A-Za-z_-]*>){1,99}(?=\x00)")
PLACEHOLDER = re.compile(r"<([A-Za-z][A-Za-z_-]*)>")
BATCH = 400
PROJECT = "cmake_minimum_required(VERSION 4.0)\nproject(probe NONE)\n"

# Values that find the class of a placeholder. Each class is a set of values
# that the oracle must accept, and all other values here must fail.
CLASS_PROBES = ("Q", "q", "a_b", "a_", "Ab9", "_", "_a", "9a", "a-b", "a.b", "a+b", "a@b", "", "0", "7", "10", "123", "0042", "12345")
CLASSES = {
    "ident": {"Q", "q", "a_b", "a_", "Ab9"},
    "name": {"Q", "q", "a_b", "a_", "Ab9", "a-b"},
    "digits4": {"0042"},
    "digit": {"0", "7"},
    "digits": {"0", "7", "10", "123", "0042", "12345"},
}
SAMPLE_VALUES = ("Qz", "0042", "7")
SAMPLE = {"ident": "Qz", "name": "Qz", "digits4": "0042", "digit": "7", "digits": "7"}


def oracle(override: str | None) -> Path:
    """Find the CMake 4.5.1 oracle binary."""
    value = override or os.environ.get("WEFTI_ORACLE_CMAKE")
    if not value:
        raise ValueError("Set WEFTI_ORACLE_CMAKE or use --cmake.")
    path = Path(value).expanduser().resolve()
    if not path.is_file():
        raise ValueError(f"The oracle binary {path} does not exist.")
    version = subprocess.run([path, "--version"], capture_output=True, text=True, check=False).stdout
    if "cmake version 4.5.1" not in version:
        raise ValueError(f"The oracle at {path} is not CMake 4.5.1.")
    return path


def candidates(binary: Path) -> list[str]:
    """Return the identifier-shaped C strings of the oracle binary."""
    names = {match.group().decode() for match in CANDIDATE.finditer(binary.read_bytes())}
    return sorted(name for name in names if not name.startswith("__"))


class Prober:
    """Configure probe projects with the oracle and read the help strings."""

    def __init__(self, cmake: Path, work: Path, jobs: int) -> None:
        self.cmake = cmake
        self.work = work
        self.jobs = jobs
        self.counter = itertools.count()
        source = work / "src"
        source.mkdir()
        (source / "CMakeLists.txt").write_text(PROJECT, encoding="utf-8")
        self.source = source
        self.baseline = self.run([]) or {}
        if not self.baseline:
            raise ValueError("The oracle did not configure the empty probe project.")

    def run(self, names: list[str]) -> dict[str, str] | None:
        """Return the help strings of one configure, or `None` without a cache."""
        build = self.work / f"b{next(self.counter)}"
        args = [str(self.cmake), "-S", str(self.source), "-B", str(build), "-G", "Unix Makefiles"]
        args += [f"-D{name}:STRING=probe" for name in names]
        subprocess.run(args, capture_output=True, check=False)
        try:
            return read_cache(build / "CMakeCache.txt")
        except FileNotFoundError:
            return None
        finally:
            shutil.rmtree(build, ignore_errors=True)

    def helps(self, names: list[str]) -> dict[str, str]:
        """Return the help string of each name that the oracle can show."""
        batches = [names[start:start + BATCH] for start in range(0, len(names), BATCH)]
        found: dict[str, str] = {}
        with ThreadPoolExecutor(self.jobs) as pool:
            for part in pool.map(self.bisect, batches):
                found.update(part)
        return found

    def bisect(self, names: list[str]) -> dict[str, str]:
        """Probe `names`, and split a batch that the oracle cannot configure."""
        if not names:
            return {}
        helps = self.run(names)
        if helps is not None:
            return {name: helps[name] for name in names if name in helps}
        if len(names) == 1:
            return {}
        middle = len(names) // 2
        return {**self.bisect(names[:middle]), **self.bisect(names[middle:])}

    def builtin(self, names: list[str]) -> dict[str, str]:
        """Return the built-in help of each name, without configure-time help.

        A batch probe finds the names. A probe for each found name alone then
        reads the help, so that no other entry of the batch can change it.
        """
        found = [name for name, text in self.helps(names).items() if text != NO_HELP]
        result = {}
        with ThreadPoolExecutor(self.jobs) as pool:
            for name, helps in zip(found, pool.map(lambda name: self.run([name]) or {}, found)):
                text = helps.get(name, NO_HELP)
                if text != NO_HELP and self.baseline.get(name) != text:
                    result[name] = text
        return result

    def patterns(self, templates: list[str]) -> dict[str, str]:
        """Return the built-in help of each name pattern.

        Each placeholder gets each sample value in turn. The help of the
        first sample name that has a built-in help is the help of the pattern.
        """
        instances: dict[str, list[str]] = {}
        for template in templates:
            slots = sorted(set(PLACEHOLDER.findall(template)))
            for values in itertools.product(SAMPLE_VALUES, repeat=len(slots)):
                instances.setdefault(template, []).append(instantiate(template, dict(zip(slots, values))))
        helps = self.builtin(sorted({name for names in instances.values() for name in names}))
        result = {}
        for template, names in instances.items():
            text = next((helps[name] for name in names if name in helps), None)
            if text is not None:
                result[template] = text
        return result


def read_cache(path: Path) -> dict[str, str]:
    """Return the help string of each entry of a `CMakeCache.txt` file.

    CMake writes a help string as `//` lines. A wrapped line starts with the
    space where CMake wrapped it, and `\\n` stands for a newline, so the text
    after `//` of the lines joins back to the exact help string.
    """
    helps = {}
    comment: list[str] = []
    for line in path.read_text(encoding="utf-8", errors="surrogateescape").splitlines():
        if line.startswith("//"):
            text = line[2:]
            comment.append("\n" + text[2:] if text.startswith("\\n") else text)
            continue
        entry = re.match(r'^(?:"([^"]*)"|([^:#][^:]*)):[A-Z]+=', line)
        if entry and comment:
            helps[entry[1] or entry[2]] = "".join(comment)
        comment = []
    return helps


def parts(pattern: str) -> list[str]:
    """Split a pattern into literal text and `<placeholder>` items."""
    return [item for item in re.split(r"(<[A-Za-z][A-Za-z_-]*>)", pattern) if item]


def instantiate(pattern: str, values: dict[str, str]) -> str:
    """Replace each placeholder of `pattern` with its value."""
    return PLACEHOLDER.sub(lambda match: values[match[1]], pattern)


def classify(prober: Prober, patterns: list[str]) -> dict[str, str]:
    """Find the value class of each placeholder name."""
    classes: dict[str, str] = {}
    for slot in sorted({name for pattern in patterns for name in PLACEHOLDER.findall(pattern)}):
        pattern = next(pattern for pattern in patterns if f"<{slot}>" in pattern)
        others = {name: "Qz" for name in PLACEHOLDER.findall(pattern) if name != slot}
        probes = {value: instantiate(pattern, {**others, slot: value}) for value in CLASS_PROBES}
        helps = prober.helps(list(probes.values()))
        accepted = {value for value, name in probes.items() if helps.get(name, NO_HELP) != NO_HELP}
        match = [name for name, values in CLASSES.items() if values == accepted]
        if not match:
            raise ValueError(f"Placeholder <{slot}> accepts an unknown value set: {sorted(accepted)}")
        classes[slot] = match[0]
    return classes


def matcher(pattern: str, classes: dict[str, str]):
    """Return a function that tells if a name matches `pattern`.

    A placeholder ends at the first later place where the next literal text
    starts. The oracle does not try a longer placeholder value.
    """
    items = parts(pattern)
    for first, second in zip(items, items[1:]):
        if PLACEHOLDER.fullmatch(first) and PLACEHOLDER.fullmatch(second):
            raise ValueError(f"The pattern {pattern} has two placeholders together.")
    checks = {
        "ident": re.compile("[A-Za-z][A-Za-z0-9_]*"),
        "name": re.compile("[A-Za-z][A-Za-z0-9_-]*"),
        "digits4": re.compile("[0-9]{4}"),
        "digit": re.compile("[0-9]"),
        "digits": re.compile("[0-9]+"),
    }

    def matches(name: str) -> bool:
        position = 0
        for index, item in enumerate(items):
            slot = PLACEHOLDER.fullmatch(item)
            if slot is None:
                if not name.startswith(item, position):
                    return False
                position += len(item)
                continue
            following = items[index + 1] if index + 1 < len(items) else None
            end = len(name) if following is None else name.find(following, position)
            if end < 0 or not checks[classes[slot[1]]].fullmatch(name[position:end]):
                return False
            position = end
        return position == len(name)

    return matches


def order(prober: Prober, table: dict[str, str], classes: dict[str, str]) -> list[str]:
    """Sort the patterns so that the first match gives the oracle result."""
    patterns = sorted(name for name in table if "<" in name)
    compiled = {pattern: matcher(pattern, classes) for pattern in patterns}
    fragments = set()
    for pattern in patterns:
        for item in parts(pattern):
            if PLACEHOLDER.fullmatch(item):
                continue
            words = [word for word in item.split("_") if word]
            for start, end in itertools.combinations(range(len(words) + 1), 2):
                fragments.add("_".join(words[start:end]))
    names = set()
    for pattern in patterns:
        slots = PLACEHOLDER.findall(pattern)
        for slot in slots:
            if classes[slot] not in ("ident", "name"):
                continue
            base = {name: SAMPLE[classes[name]] for name in slots}
            for fragment in fragments:
                for value in (fragment, f"Qz_{fragment}", f"{fragment}_Qz"):
                    names.add(instantiate(pattern, {**base, slot: value}))
    ambiguous = sorted(
        name for name in names
        if name not in table and sum(1 for p in patterns if compiled[p](name)) > 1
    )
    helps = prober.helps(ambiguous)
    by_help: dict[str, list[str]] = {}
    for pattern in patterns:
        by_help.setdefault(table[pattern], []).append(pattern)
    before: dict[str, set[str]] = {pattern: set() for pattern in patterns}
    for name in ambiguous:
        matches = [pattern for pattern in patterns if compiled[pattern](name)]
        winners = [pattern for pattern in matches if table[pattern] == helps.get(name, NO_HELP)]
        if len(winners) != 1:
            if winners and len(set(table[w] for w in winners)) == 1:
                continue
            raise ValueError(f"The oracle help of {name} matches none or several of {matches}.")
        for loser in matches:
            if loser != winners[0]:
                before[loser].add(winners[0])
    ordered: list[str] = []
    remaining = set(patterns)
    while remaining:
        ready = sorted(pattern for pattern in remaining if not before[pattern] & remaining)
        if not ready:
            raise ValueError(f"The pattern order has a cycle in {sorted(remaining)}.")
        ordered.extend(ready)
        remaining.difference_update(ready)
    for name in ambiguous:
        first = next(pattern for pattern in ordered if compiled[pattern](name))
        if table[first] != helps.get(name, NO_HELP):
            raise ValueError(f"The pattern order does not give the oracle help of {name}.")
    print(f"Checked the pattern order with {len(ambiguous)} names.", file=sys.stderr)
    for name in [name for name in table if "<" not in name]:
        first = next((pattern for pattern in ordered if compiled[pattern](name)), None)
        if first is not None and table[first] == table[name]:
            del table[name]
    return ordered


def literal(text: str) -> str:
    """Return `text` as a Rust string literal."""
    return json.dumps(text, ensure_ascii=False)


def render(table: dict[str, str], ordered: list[str], classes: dict[str, str]) -> str:
    """Return the Rust module text."""
    lines = [
        "// SPDX-License-Identifier: BSD-3-Clause",
        "// Derived from CMake (Copyright Kitware, Inc. and Contributors);",
        "// see third_party/licences/CMake-BSD-3-Clause.txt.",
        "// @generated by tools/gen/gen_cache_help.py from the CMake 4.5.1 oracle.",
        "// Do not hand-edit; re-run `python3 tools/gen/gen_cache_help.py --out <file>`.",
        "",
        "use super::Slot;",
        "",
        "/// The built-in help strings of exact cache entry names, sorted by name.",
        "pub(super) static EXACT_HELP: &[(&str, &str)] = &[",
    ]
    for name in sorted(name for name in table if "<" not in name):
        lines.append(f"    ({literal(name)}, {literal(table[name])}),")
    lines += [
        "];",
        "",
        "/// The built-in help strings of name patterns, in match order.",
        "///",
        "/// [`SLOTS`] gives the text that each `<placeholder>` can match. A",
        "/// placeholder ends where the next literal text first occurs.",
        "pub(super) static PATTERN_HELP: &[(&str, &str)] = &[",
    ]
    for pattern in ordered:
        lines.append(f"    ({literal(pattern)}, {literal(table[pattern])}),")
    lines += [
        "];",
        "",
        "/// The text class of each placeholder in [`PATTERN_HELP`].",
        "pub(super) static SLOTS: &[(&str, Slot)] = &[",
    ]
    rust = {
        "ident": "Slot::Ident",
        "name": "Slot::Name",
        "digits4": "Slot::Digits { min: 4, max: 4 }",
        "digit": "Slot::Digits { min: 1, max: 1 }",
        "digits": "Slot::Digits { min: 1, max: usize::MAX }",
    }
    used = {slot for pattern in ordered for slot in PLACEHOLDER.findall(pattern)}
    for slot in sorted(used):
        lines.append(f"    ({literal(f'<{slot}>')}, {rust[classes[slot]]}),")
    lines.append("];")
    return "\n".join(lines) + "\n"


def rustfmt(text: str) -> str:
    """Format the Rust text with the workspace `rustfmt` settings."""
    result = subprocess.run(
        ["rustfmt", "--edition", "2024", "--emit", "stdout"],
        input=text, capture_output=True, text=True, check=False,
    )
    if result.returncode != 0:
        raise ValueError(f"rustfmt failed: {result.stderr}")
    return result.stdout


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--stdout", action="store_true", help="Print the Rust module. This is the default.")
    mode.add_argument("--out", type=Path, help=f"Write the Rust module to this path, usually {OUTPUT.relative_to(ROOT)}.")
    parser.add_argument("--cmake", help="Path to the CMake 4.5.1 oracle. The default is WEFTI_ORACLE_CMAKE.")
    parser.add_argument("--jobs", type=int, default=4, help="Number of oracle runs at the same time.")
    args = parser.parse_args()
    try:
        cmake = oracle(args.cmake)
        with tempfile.TemporaryDirectory(prefix="wefti-cache-help-") as work:
            prober = Prober(cmake, Path(work), max(1, args.jobs))
            names = candidates(cmake)
            table = prober.builtin([name for name in names if "<" not in name])
            table.update(prober.patterns([name for name in names if "<" in name]))
            patterns = [name for name in table if "<" in name]
            classes = classify(prober, patterns)
            ordered = order(prober, table, classes)
        output = rustfmt(render(table, ordered, classes))
        if args.out is not None:
            args.out.write_text(output, encoding="utf-8")
        else:
            sys.stdout.write(output)
        print(f"Generated {len(table)} help strings ({len(ordered)} patterns).", file=sys.stderr)
    except BrokenPipeError:
        return 0
    except (OSError, ValueError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
