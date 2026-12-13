# SPDX-License-Identifier: MIT OR Apache-2.0
"""Verify release workflow integrity guards, VSIX sidecar handling, and inputs."""

from __future__ import annotations

import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
from tempfile import TemporaryDirectory
import unittest

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github" / "workflows" / "release.yml"
SAMPLE_VERSION = "0.4.1"
SAMPLE_TAG = f"v{SAMPLE_VERSION}"
SUBPROCESS_TIMEOUT_SECONDS = 15
ATTEST_ACTION = "actions/attest-build-provenance@e8998f949152b193b063cb0ec769d69d929409be"
EXPECTED_ARCHIVES = (
    f"wefti-{SAMPLE_VERSION}-aarch64-apple-darwin.tar.gz",
    f"wefti-{SAMPLE_VERSION}-x86_64-apple-darwin.tar.gz",
    f"wefti-{SAMPLE_VERSION}-x86_64-unknown-linux-gnu.tar.gz",
    f"wefti-{SAMPLE_VERSION}-aarch64-unknown-linux-gnu.tar.gz",
    f"wefti-{SAMPLE_VERSION}-x86_64-pc-windows-msvc.zip",
    f"wefti-{SAMPLE_VERSION}-aarch64-pc-windows-msvc.zip",
)


def load_workflow() -> dict:
    """Parse .github/workflows/release.yml with YAML aliases resolved."""
    try:
        import yaml  # type: ignore[import-not-found]
    except ModuleNotFoundError:
        yaml = None
    if yaml is not None:
        return yaml.safe_load(WORKFLOW.read_text(encoding="utf-8"))

    ruby = shutil.which("ruby")
    if ruby is None:
        raise unittest.SkipTest("Needs PyYAML or Ruby to parse release.yml.")

    result = subprocess.run(
        [
            ruby,
            "-ryaml",
            "-rjson",
            "-e",
            "puts JSON.generate(YAML.safe_load_file(ARGV[0], aliases: true))",
            str(WORKFLOW),
        ],
        capture_output=True,
        text=True,
        timeout=SUBPROCESS_TIMEOUT_SECONDS,
        check=False,
    )
    if result.returncode != 0:
        raise AssertionError(f"YAML parse failed: {result.stderr}")
    return json.loads(result.stdout)


def find_step(job: dict, name: str) -> tuple[int, dict]:
    """Return the index and mapping for a named workflow step."""
    for index, step in enumerate(job["steps"]):
        if step.get("name") == name:
            return index, step
    raise AssertionError(f"Missing step {name!r}.")


def find_action_steps(job: dict, prefix: str) -> list[tuple[int, dict]]:
    """Return all steps whose uses field starts with prefix."""
    return [
        (index, step)
        for index, step in enumerate(job["steps"])
        if str(step.get("uses", "")).startswith(prefix)
    ]


def run_bash_step(
    script: str,
    cwd: Path,
    env_overrides: dict[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    """Run a workflow bash step with GitHub Actions strict flags and a timeout."""
    env = os.environ.copy()
    if env_overrides:
        env.update(env_overrides)
    return subprocess.run(
        ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", script],
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        timeout=SUBPROCESS_TIMEOUT_SECONDS,
        check=False,
    )


def write_executable(path: Path, content: str) -> None:
    """Write a small stub executable for local subprocess tests."""
    path.write_text(content, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


class ReleaseWorkflowTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.workflow = load_workflow()
        cls.jobs = cls.workflow["jobs"]

    def make_prepared_dist(self, work: Path) -> Path:
        """Create a dist directory verified by the prepare-release checksum step."""
        dist = work / "dist"
        dist.mkdir()
        for index, name in enumerate(EXPECTED_ARCHIVES):
            archive = dist / name
            archive.write_bytes(f"mock archive payload {index}\n".encode("ascii"))
            digest_run = subprocess.run(
                ["sha256sum", "--", name],
                cwd=dist,
                capture_output=True,
                text=True,
                timeout=SUBPROCESS_TIMEOUT_SECONDS,
                check=False,
            )
            self.assertEqual(digest_run.returncode, 0, digest_run.stderr)
            (dist / f"{name}.sha256").write_text(digest_run.stdout, encoding="ascii")

        _, verify_step = find_step(self.jobs["prepare-release"], "Verify package checksums")
        result = run_bash_step(
            verify_step["run"],
            cwd=dist,
            env_overrides={"RELEASE_VERSION": SAMPLE_VERSION},
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        for name in EXPECTED_ARCHIVES:
            (dist / f"{name}.sha256").unlink()
        return dist

    def test_every_action_is_pinned_to_a_commit(self) -> None:
        # A tag or a branch can move. A full commit SHA cannot.
        text = WORKFLOW.read_text(encoding="utf-8")
        uses = re.findall(r"(?m)^\s*(?:-\s+)?uses:\s*(.+?)\s*$", text)
        self.assertGreater(len(uses), 10)
        for line in uses:
            self.assertRegex(line, r"^[\w.-]+/[\w./-]+@[0-9a-f]{40} # \S+$")

    def test_release_installs_npm_tools_only_from_the_lockfile(self) -> None:
        text = WORKFLOW.read_text(encoding="utf-8")
        self.assertNotIn("npx", text)
        self.assertNotRegex(text, r"npm (?:install|i|exec)\b")
        self.assertNotRegex(text, r"npm ci(?! --ignore-scripts)")
        job = self.jobs["publish-vscode-extension"]
        self.assertEqual(job["permissions"], {"contents": "read"})
        install_idx, install = find_step(job, "Install the publishing tools")
        self.assertEqual(install["working-directory"], "editors/vscode")
        self.assertEqual(install["run"].strip(), "npm ci --ignore-scripts")
        for name in ("Publish to the Visual Studio Marketplace", "Publish to Open VSX"):
            publish_idx, _ = find_step(job, name)
            self.assertLess(install_idx, publish_idx)
        manifest = json.loads((ROOT / "editors/vscode/package.json").read_text(encoding="utf-8"))
        lock = json.loads((ROOT / "editors/vscode/package-lock.json").read_text(encoding="utf-8"))
        for tool, version in (("@vscode/vsce", "4.1.1"), ("ovsx", "1.4.0")):
            self.assertEqual(manifest["devDependencies"][tool], version)
            entry = lock["packages"][f"node_modules/{tool}"]
            self.assertEqual(entry["version"], version)
            self.assertTrue(entry["integrity"].startswith("sha512-"))
        self.assertEqual(manifest["scripts"]["package"], "vsce package --no-dependencies")

    def test_wheel_check_runs_before_upload_and_uses_the_local_packages(self) -> None:
        job = self.jobs["build-wheels"]
        repack, _ = find_step(job, "Repack the verified archives into wheels")
        check, step = find_step(job, "Install and test the Linux wheels without a package index")
        self.assertLess(repack, check)
        for index, _ in find_action_steps(job, "actions/upload-artifact@"):
            self.assertLess(check, index)
        for part in ("--no-index", "--find-links=wheels-wefti ", "--find-links=wheels-wefti-cmake",
                     '"$bin/cmake" -S', '"$bin/ctest" --test-dir', "--no-tests=error"):
            self.assertIn(part, step["run"])

    def test_prepare_release_and_pypi_inputs_stay_intact(self) -> None:
        prepare = self.jobs["prepare-release"]
        self.assertEqual(
            prepare["permissions"],
            {"contents": "read", "id-token": "write", "attestations": "write"},
        )
        _, attest_step = find_step(prepare, "Attest build provenance")
        self.assertEqual(attest_step["uses"], ATTEST_ACTION)
        self.assertEqual(
            attest_step["with"]["subject-path"].strip().splitlines(),
            ["dist/*.tar.gz", "dist/*.zip", "dist/SHA256SUMS.txt"],
        )

        uploads = find_action_steps(prepare, "actions/upload-artifact@")
        release_upload = next(step for _, step in uploads if step["with"]["name"] == "release")
        self.assertEqual(
            release_upload["with"]["path"].strip().splitlines(),
            ["dist/*.tar.gz", "dist/*.zip", "dist/SHA256SUMS.txt"],
        )

        wheels = self.jobs["build-wheels"]
        _, repack = find_step(wheels, "Repack the verified archives into wheels")
        self.assertIn("scripts/build-wheels.py --dist dist --checksums dist/SHA256SUMS.txt", repack["run"])
        self.assertEqual(
            [step["with"]["packages-dir"] for _, step in find_action_steps(self.jobs["publish-pypi"], "pypa/gh-action-pypi-publish@")],
            ["wheels-wefti"],
        )
        self.assertEqual(
            [step["with"]["packages-dir"] for _, step in find_action_steps(self.jobs["publish-pypi-cmake"], "pypa/gh-action-pypi-publish@")],
            ["wheels-wefti-cmake"],
        )

    def test_vscode_extension_sidecar_and_attestation_wiring(self) -> None:
        job = self.jobs["build-vscode-extension"]
        self.assertEqual(
            job["permissions"],
            {"contents": "read", "id-token": "write", "attestations": "write"},
        )
        pkg_idx, pkg_step = find_step(job, "Package the extension")
        attest_idx, attest_step = find_step(job, "Attest build provenance")
        uploads = find_action_steps(job, "actions/upload-artifact@")
        self.assertEqual(len(uploads), 1)
        upload_idx, upload_step = uploads[0]

        self.assertLess(pkg_idx, attest_idx)
        self.assertLess(attest_idx, upload_idx)
        self.assertIn('sha256sum -- "$vsix" > "$vsix.sha256"', pkg_step["run"])
        self.assertIn('sha256sum --strict --check "$vsix.sha256"', pkg_step["run"])

        self.assertEqual(attest_step["uses"], ATTEST_ACTION)
        expected_paths = [
            "editors/vscode/wefti-${{ steps.version.outputs.value }}.vsix",
            "editors/vscode/wefti-${{ steps.version.outputs.value }}.vsix.sha256",
        ]
        self.assertEqual(attest_step["with"]["subject-path"].strip().splitlines(), expected_paths)
        self.assertEqual(upload_step["with"]["name"], "vscode-extension")
        self.assertEqual(upload_step["with"]["path"].strip().splitlines(), expected_paths)
        self.assertEqual(upload_step["with"]["if-no-files-found"], "error")

    def test_publish_ghcr_rechecks_archives_before_extraction(self) -> None:
        job = self.jobs["publish-ghcr"]
        downloads = find_action_steps(job, "actions/download-artifact@")
        self.assertEqual(len(downloads), 1)
        download_idx, download_step = downloads[0]
        self.assertEqual(download_step["with"]["name"], "release")
        self.assertEqual(download_step["with"]["path"], "dist")

        verify_idx, verify_step = find_step(job, "Verify downloaded archive checksums")
        extract_idx, _ = find_step(job, "Extract the Linux archives into the build context")
        self.assertLess(download_idx, verify_idx)
        self.assertLess(verify_idx, extract_idx)
        self.assertEqual(verify_step["working-directory"], "dist")

    @unittest.skipUnless(
        shutil.which("bash") and shutil.which("sha256sum") and shutil.which("diff"),
        "Needs bash, sha256sum, and diff.",
    )
    def test_ghcr_checksum_recheck_script_accepts_valid_and_rejects_tampering(self) -> None:
        _, verify_step = find_step(self.jobs["publish-ghcr"], "Verify downloaded archive checksums")
        script = verify_step["run"]
        env = {"RELEASE_TAG": SAMPLE_TAG}

        with TemporaryDirectory() as tmp:
            dist = self.make_prepared_dist(Path(tmp))
            manifest_lines = (dist / "SHA256SUMS.txt").read_text(encoding="ascii").splitlines()
            self.assertEqual(len(manifest_lines), 6)
            for line in manifest_lines:
                self.assertRegex(line, r"^[0-9a-f]{64}  wefti-0\.4\.1-.+\.(tar\.gz|zip)$")

            # Valid six archives and matching SHA256SUMS.txt pass.
            ok = run_bash_step(script, cwd=dist, env_overrides=env)
            self.assertEqual(ok.returncode, 0, ok.stderr)

            # Tampering with a Linux archive fails before extraction.
            linux_archive = dist / f"wefti-{SAMPLE_VERSION}-x86_64-unknown-linux-gnu.tar.gz"
            original_linux = linux_archive.read_bytes()
            linux_archive.write_bytes(original_linux + b"x")
            bad_linux = run_bash_step(script, cwd=dist, env_overrides=env)
            self.assertNotEqual(bad_linux.returncode, 0)
            linux_archive.write_bytes(original_linux)

            # Tampering with a non-Linux archive also fails because all six hashes are checked.
            macos_archive = dist / f"wefti-{SAMPLE_VERSION}-aarch64-apple-darwin.tar.gz"
            original_macos = macos_archive.read_bytes()
            macos_archive.write_bytes(original_macos + b"x")
            bad_macos = run_bash_step(script, cwd=dist, env_overrides=env)
            self.assertNotEqual(bad_macos.returncode, 0)
            macos_archive.write_bytes(original_macos)

            # Truncating SHA256SUMS.txt fails.
            original_sums = (dist / "SHA256SUMS.txt").read_text(encoding="ascii")
            (dist / "SHA256SUMS.txt").write_text("\n".join(manifest_lines[:5]) + "\n", encoding="ascii")
            truncated = run_bash_step(script, cwd=dist, env_overrides=env)
            self.assertNotEqual(truncated.returncode, 0)
            (dist / "SHA256SUMS.txt").write_text(original_sums, encoding="ascii")

            # An unexpected file in dist fails.
            extra = dist / f"wefti-{SAMPLE_VERSION}.vsix"
            extra.write_bytes(b"unexpected")
            with_extra = run_bash_step(script, cwd=dist, env_overrides=env)
            self.assertNotEqual(with_extra.returncode, 0)
            extra.unlink()

            # A missing archive fails.
            macos_archive.unlink()
            missing = run_bash_step(script, cwd=dist, env_overrides=env)
            self.assertNotEqual(missing.returncode, 0)

    @unittest.skipUnless(
        shutil.which("bash") and shutil.which("sha256sum") and shutil.which("diff"),
        "Needs bash, sha256sum, and diff.",
    )
    def test_release_and_marketplace_steps_handle_vsix_sidecar_safely(self) -> None:
        _, release_step = find_step(self.jobs["release"], "Attach archives to the GitHub Release")
        _, market_step = find_step(
            self.jobs["publish-vscode-extension"],
            "Publish to the Visual Studio Marketplace",
        )
        _, ovsx_step = find_step(self.jobs["publish-vscode-extension"], "Publish to Open VSX")

        with TemporaryDirectory() as tmp:
            work = Path(tmp)
            dist = self.make_prepared_dist(work)
            vsix_name = f"wefti-{SAMPLE_VERSION}.vsix"
            vsix_path = dist / vsix_name
            vsix_path.write_bytes(b"mock vsix archive\n")

            sidecar_run = run_bash_step(
                'vsix="wefti-$RELEASE_VERSION.vsix"\n'
                'sha256sum -- "$vsix" > "$vsix.sha256"\n'
                'sha256sum --strict --check "$vsix.sha256"\n',
                cwd=dist,
                env_overrides={"RELEASE_VERSION": SAMPLE_VERSION},
            )
            self.assertEqual(sidecar_run.returncode, 0, sidecar_run.stderr)
            sidecar_path = dist / f"{vsix_name}.sha256"
            sidecar_text = sidecar_path.read_text(encoding="ascii")
            self.assertRegex(sidecar_text, rf"^[0-9a-f]{{64}}  {re.escape(vsix_name)}\n$")

            stub_bin = work / "bin"
            stub_bin.mkdir()
            gh_log = work / "gh-args.txt"
            write_executable(
                stub_bin / "gh",
                "#!/usr/bin/env bash\n"
                "set -euo pipefail\n"
                'if [[ "$1" == "release" && "$2" == "view" ]]; then exit 1; fi\n'
                f'printf "%s\\n" "$@" > "{gh_log}"\n',
            )
            release_env = {
                "PATH": f"{stub_bin}:{os.environ.get('PATH', '')}",
                "RELEASE_TAG": SAMPLE_TAG,
                "GH_TOKEN": "stub-token",
                "GH_REPO": "wefti/wefti",
            }
            published = run_bash_step(release_step["run"], cwd=dist, env_overrides=release_env)
            self.assertEqual(published.returncode, 0, published.stderr)
            gh_args = gh_log.read_text(encoding="utf-8").splitlines()
            self.assertEqual(gh_args[:3], ["release", "create", SAMPLE_TAG])
            self.assertEqual(gh_args[-2:], ["--verify-tag", "--generate-notes"])
            uploaded_assets = gh_args[3:-2]
            self.assertEqual(
                sorted(uploaded_assets),
                sorted([*EXPECTED_ARCHIVES, vsix_name, f"{vsix_name}.sha256", "SHA256SUMS.txt"]),
            )
            self.assertEqual(
                len((dist / "SHA256SUMS.txt").read_text(encoding="ascii").splitlines()),
                6,
            )

            # Corrupting the VSIX fails before gh runs.
            gh_log.unlink()
            original_vsix = vsix_path.read_bytes()
            vsix_path.write_bytes(original_vsix + b"corrupt")
            failed_release = run_bash_step(release_step["run"], cwd=dist, env_overrides=release_env)
            self.assertNotEqual(failed_release.returncode, 0)
            self.assertFalse(gh_log.exists())
            vsix_path.write_bytes(original_vsix)

            # Marketplace and Open VSX receive only the .vsix file, never the .vsix.sha256 sidecar.
            vsix_dir = work / "vsix"
            vsix_dir.mkdir()
            shutil.copy2(vsix_path, vsix_dir / vsix_name)
            shutil.copy2(sidecar_path, vsix_dir / f"{vsix_name}.sha256")
            tool_bin = work / "editors/vscode/node_modules/.bin"
            tool_bin.mkdir(parents=True)
            tool_log = work / "tool-args.txt"
            for tool in ("vsce", "ovsx"):
                write_executable(
                    tool_bin / tool,
                    "#!/usr/bin/env bash\n"
                    "set -euo pipefail\n"
                    f'printf "%s\\n" {tool} "$@" > "{tool_log}"\n',
                )

            market_res = run_bash_step(
                market_step["run"],
                cwd=work,
                env_overrides={
                    "PATH": f"{stub_bin}:{os.environ.get('PATH', '')}",
                    "VSCE_PAT": "stub-pat",
                },
            )
            self.assertEqual(market_res.returncode, 0, market_res.stderr)
            self.assertEqual(
                tool_log.read_text(encoding="utf-8").splitlines(),
                ["vsce", "publish", "--skip-duplicate", "--packagePath", f"vsix/{vsix_name}"],
            )

            ovsx_res = run_bash_step(
                ovsx_step["run"],
                cwd=work,
                env_overrides={
                    "PATH": f"{stub_bin}:{os.environ.get('PATH', '')}",
                    "OVSX_PAT": "stub-pat",
                },
            )
            self.assertEqual(ovsx_res.returncode, 0, ovsx_res.stderr)
            self.assertEqual(
                tool_log.read_text(encoding="utf-8").splitlines(),
                ["ovsx", "publish", "--skip-duplicate", f"vsix/{vsix_name}"],
            )


if __name__ == "__main__":
    unittest.main()
