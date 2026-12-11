# SPDX-License-Identifier: MIT OR Apache-2.0
"""Check that the help, completions, man page, and guides list each native command.

The dispatch in crates/wefti-cli is the source of truth. The test also checks the
environment variables that the code reads against docs/ENV_VARS.md.
"""

from __future__ import annotations

from pathlib import Path
import re
import subprocess
import unittest

ROOT = Path(__file__).resolve().parents[2]
CLI = ROOT / "crates" / "wefti-cli"
COMPLETIONS = ROOT / "completions"


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def dispatched_subcommands() -> set[str]:
    source = read(CLI / "src" / "lib.rs")
    start = source.index("fn run_cmake(")
    end = source.index('rest.strip_prefix(&[BString::from("-E")])', start)
    names = set(re.findall(r'b"([a-z][a-z-]*)"', source[start:end]))
    if re.search(r'first == Some\(OsStr::new\("lsp"\)\)', read(CLI / "src" / "main.rs")):
        names.add("lsp")
    return names


def usage_actions(usage: str) -> set[str]:
    """Return the words next to a `|` in a usage line, such as `enable` in `<enable|disable>`."""
    return set(re.findall(r"(?<![a-z-])[a-z][a-z-]*(?=\|)|(?<=\|)[a-z][a-z-]*", usage))


def sub_actions() -> dict[str, set[str]]:
    shim = read(CLI / "src" / "shim_cmd.rs")
    cache = read(CLI / "src" / "probe_cache.rs")
    shim_usage = "\n".join(re.findall(r"^(?:Usage:)?\s+wefti shim (.*)$", shim, re.MULTILINE))
    cache_usage = re.search(r'const CACHE_USAGE: &str = "Usage: wefti cache (.*)\\n";', cache)
    assert cache_usage is not None
    return {"shim": usage_actions(shim_usage), "cache": usage_actions(cache_usage[1])}


def help_blocks(text: str, command: str) -> str:
    """Return the help lines of `wefti <command>`, with their continuation lines."""
    blocks, keep = [], False
    for line in text.splitlines():
        if line.startswith("  wefti "):
            keep = line.startswith(f"  wefti {command} ")
        elif not line.startswith("    "):
            keep = False
        if keep:
            blocks.append(line)
    return "\n".join(blocks)


def completion_section(name: str, text: str, command: str) -> str:
    if name == "_wefti":
        function = command.replace("-", "_")
        match = re.search(rf"^_wefti_{function}\(\) \{{\n(.*?)^\}}", text, re.MULTILINE | re.DOTALL)
        return match[1] if match else ""
    marker = re.compile(r"^\s*# Subcommand: (?:wefti )?(\S+)", re.MULTILINE)
    starts = [(m.start(), m[1]) for m in marker.finditer(text)]
    for index, (offset, label) in enumerate(starts):
        if label == command:
            end = starts[index + 1][0] if index + 1 < len(starts) else len(text)
            return text[offset:end]
    return ""


class NativeSubcommandParityTests(unittest.TestCase):
    def setUp(self) -> None:
        self.commands = dispatched_subcommands()
        self.assertGreaterEqual(len(self.commands), 27, sorted(self.commands))

    def test_native_help_lists_each_subcommand(self) -> None:
        text = read(CLI / "help" / "native_usage.txt")
        missing = [c for c in sorted(self.commands) if not re.search(rf"(?m)^  wefti {re.escape(c)}\b", text)]
        self.assertEqual(missing, [])

    def test_each_completion_script_offers_each_subcommand(self) -> None:
        patterns = {
            "wefti.bash": r"compgen -W \"build test new init [^\"]*\"",
            "wefti.fish": r"not contains -- \"\$mode\" [^\n]*",
            "_wefti": r"'1:subcommand or path:\(\([^\n]*\)\)'",
            "wefti.ps1": r"\$configureOpts = @\(.*?\n    \)",
        }
        for name, pattern in patterns.items():
            match = re.search(pattern, read(COMPLETIONS / name), re.DOTALL)
            self.assertIsNotNone(match, name)
            listed = set(re.findall(r"[a-z][a-z-]*", match[0]))
            with self.subTest(script=name):
                self.assertEqual(sorted(self.commands - listed), [])

    def test_man_page_and_guide_name_each_subcommand(self) -> None:
        man = read(ROOT / "docs" / "man" / "wefti.1")
        tooling = read(ROOT / "docs" / "TOOLING.md")
        missing = []
        for command in sorted(self.commands):
            if not re.search(rf"(?m)^\.B wefti {re.escape(command)}\b", man):
                missing.append(f"wefti.1: {command}")
            if not re.search(rf"`wefti {re.escape(command)}\b", tooling):
                missing.append(f"TOOLING.md: {command}")
        self.assertEqual(missing, [])

    def test_sub_actions_appear_in_help_man_page_and_completions(self) -> None:
        help_text = read(CLI / "help" / "native_usage.txt")
        man = read(ROOT / "docs" / "man" / "wefti.1")
        scripts = {path.name: read(path) for path in COMPLETIONS.iterdir() if path.suffix != ".md"}
        missing = []
        for command, actions in sub_actions().items():
            self.assertGreaterEqual(len(actions), 5, (command, actions))
            sections = {
                "native_usage.txt": help_blocks(help_text, command),
                "wefti.1": "\n".join(
                    block for block in re.split(r"(?m)^\.br$", man) if re.search(rf"(?m)^\.B wefti {command}$", block)
                ),
                **{name: completion_section(name, text, command) for name, text in scripts.items()},
            }
            for name, section in sections.items():
                missing.extend(f"{name}: {command} {a}" for a in sorted(actions) if not re.search(rf"\b{a}\b", section))
        self.assertEqual(missing, [])


ENV_READS = {
    ".rs": re.compile(r'(?:env_get|env_is|var_os|env::var|env_var)\(\s*b?"(WEFTI_[A-Z0-9_]+)"'),
    ".py": re.compile(r'(?:os\.environ\.get\(|os\.environ\[|os\.getenv\(|env\.get\()\s*"(WEFTI_[A-Z0-9_]+)"'),
    "shell": re.compile(r"\$\{?(?:env:)?(WEFTI_[A-Z0-9_]+)"),
}


def is_test_file(path: str) -> bool:
    name = path.rsplit("/", 1)[-1]
    return "/tests/" in path or name.startswith("test_") or name.endswith(("tests.rs", "_tests.rs"))


class EnvironmentVariableDocsTests(unittest.TestCase):
    def test_each_variable_that_the_code_reads_is_documented(self) -> None:
        documented = set(re.findall(r"WEFTI_[A-Z0-9_]*[A-Z0-9]", read(ROOT / "docs" / "ENV_VARS.md")))
        files = subprocess.run(
            ["git", "-C", str(ROOT), "ls-files", "crates", "scripts", "tools", "env/env.sh"],
            check=True,
            capture_output=True,
            text=True,
            timeout=30,
        ).stdout.split()
        missing = set()
        for path in files:
            if is_test_file(path) or "/driver_tests" in path:
                continue
            suffix = Path(path).suffix
            pattern = ENV_READS.get(suffix)
            if pattern is None and (path.startswith("scripts/") or path == "env/env.sh"):
                pattern = ENV_READS["shell"]
            if pattern is None:
                continue
            try:
                text = read(ROOT / path)
            except (OSError, UnicodeDecodeError):
                continue
            missing.update(f"{name} ({path})" for name in pattern.findall(text) if name not in documented)
        self.assertEqual(sorted(missing), [], "Add these variables to docs/ENV_VARS.md.")


if __name__ == "__main__":
    unittest.main()
