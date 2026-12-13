<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/wefti-wordmark-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/wefti-wordmark-light.svg">
    <img alt="Wefti" src="assets/brand/wefti-wordmark-light.svg" width="380">
  </picture>
</p>

# Wefti

Wefti v0.4.2 is a Rust replacement for CMake 4.5.1. Configure, build, test, and package projects with your existing `CMakeLists.txt` and `CMakePresets.json`. Use `wefti` for the built-in Ninja executor, live test progress, and tools to inspect or edit CMake files. Use the `cmake`, `ctest`, `cpack`, and `ccmake` commands to run Wefti in CMake compatibility mode. [v0.4.2 release](https://github.com/wefti/wefti/releases/tag/v0.4.2)

## Install

On macOS or Linux, use Bash, Python 3, and `curl`. The installer checks the archive's SHA-256 checksum. The last command adds Wefti to `PATH` for the current shell.

```sh
curl -fsSLO https://raw.githubusercontent.com/wefti/wefti/v0.4.2/scripts/install.sh
bash install.sh --version 0.4.2
export PATH="$HOME/.local/bin:$PATH"
```

On Windows, use PowerShell 5.1 or later. The installer checks the archive's checksum and installs Wefti in `%LOCALAPPDATA%\wefti` by default.

```powershell
Invoke-WebRequest https://raw.githubusercontent.com/wefti/wefti/v0.4.2/scripts/install.ps1 -UseBasicParsing -OutFile install.ps1
.\install.ps1 -Version 0.4.2
$env:Path = "$env:LOCALAPPDATA\wefti\bin;$env:Path"
```

Run `wefti --version` to check the install. The first line shows `cmake version 4.5.1`. The second line shows `wefti 0.4.2`.

The release has x64 and Arm64 archives for macOS, Linux, and Windows. For Homebrew, Scoop, PyPI, Nix, source builds, or instructions to verify an archive, see the [install guide](https://wefti.dev/install.html) and [packaging guide](packaging/README.md). Run `wefti self-update` to update an install from a script or archive.

## Quick start

Use Ninja and a C compiler. Run `wefti doctor` to check your toolchain. If a compiler needs a toolchain environment, use `wefti env --` before the command that needs it. [Toolchain setup](docs/TOOLING.md#toolchain-environment-with-wefti-env)

### Build and test with Wefti

Create a small C project with a sample test. For an existing project, start with the configure command from the directory that contains `CMakeLists.txt`.

```sh
wefti new hello --lang c --test
cd hello
wefti -S . -B build-wefti -G Ninja
wefti build build-wefti
wefti test build-wefti
```

Run `wefti explain --targets -B build-wefti` to list the targets. Use `wefti test build-wefti --failed` to rerun failed tests. Use `--slow` to see the tests that took the most time. [Build options](docs/TOOLING.md#build-with-the-built-in-ninja-executor) · [Test options](docs/TOOLING.md#run-tests-with-wefti-test)

### Select terminal progress

Set `WEFTI_PROGRESS` for `wefti build` or `wefti test`.

| Value | Scene |
| --- | --- |
| `cat` (default) | A kitten unwinds a ball of yarn as work finishes. |
| `cabin` | Lights come on in the cabin and along the path. |
| `train` | A train lays track as work finishes. A red signal shows a failure. |
| `weaver` | A bird builds a nest as work finishes. |
| `perch` | A small bird hops along its perch as work finishes. |

On macOS or Linux, run `WEFTI_PROGRESS=train wefti build build-wefti`. In PowerShell, run `$env:WEFTI_PROGRESS = 'train'` before the build command.

Use `ascii` for ASCII art. Use `--no-motion` for one run or `WEFTI_PROGRESS=off` for plain output. The scene appears after 150 ms of work. Animation uses standard error and turns off when you redirect that stream or set `CI`. [Terminal progress options](docs/TOOLING.md#terminal-progress)

### Use compatibility commands

Run `wefti shim enable`. This creates launchers for `cmake`, `ctest`, `cpack`, and `ccmake`. Run the command it prints to put the shim directory first on `PATH`. Check that `cmake --version` shows `wefti 0.4.2` on its second line.

Run these commands from the same project directory. Use a separate build directory to keep the two configurations independent.

```sh
cmake -S . -B build-cmake -G Ninja
cmake --build build-cmake
ctest --test-dir build-cmake --output-on-failure
```

If your project enables CPack, run `cpack --config CPackConfig.cmake` from `build-cmake` to package it. Run `wefti shim disable` to remove the launchers that Wefti created. [Shim setup](docs/TOOLING.md#run-cmake-through-shims-with-wefti-shim)

## Contents

[Compatibility and native tools](#compatibility-and-native-tools) · [Fixes in v0.4.2](#fixes-in-v042) · [Modes and troubleshooting](#modes-and-troubleshooting) · [Limits](#intentional-differences-and-limits) · [Verification results](#status) · [Reproduce verification](#reproduce-verification-locally) · [Documentation and licence](#documentation-and-licence)

## Compatibility and native tools

### CMake 4.5.1 compatibility

Wefti supports CMake Presets v13, the CMake File API, and projects that use `vcpkg` or Conan. The generators are `Ninja`, `Ninja Multi-Config`, `Unix Makefiles` on macOS and Linux, `NMake Makefiles` on Windows, `Xcode` on macOS, and `Visual Studio 17 2022` and `Visual Studio 18 2026` on Windows. [Supported generators, languages, and interfaces](docs/FAQ.md#which-generators-languages-and-cmake-451-interfaces-are-supported)

### Native `wefti` workflow tools

| Task | Command or tool |
| --- | --- |
| See where a target gets a flag, include path, or dependency | [`wefti explain`](docs/TOOLING.md#provenance-and-inspection-with-wefti-explain) |
| Compare two configured build directories | [`wefti diff-config`](docs/TOOLING.md#build-tree-comparison-with-wefti-diff-config) |
| Check CMake file formatting and run the linter | [`wefti fmt --check` and `wefti lint`](docs/TOOLING.md#lossless-formatting-and-static-linting) |
| Share compiler checks between builds or CI jobs | [Wefti cache](docs/CACHING.md#cache-between-ci-jobs) |
| Record and check project dependencies | [`wefti sbom` and `wefti audit`](docs/TOOLING.md#dependency-inventory-and-audit) |
| Inspect targets and packages in your editor | [`wefti-lsp`](docs/TOOLING.md#language-server) |

## Fixes in v0.4.2

- `wefti build` starts the ready edge on the longest dependency chain first, as Ninja 1.13.2 does. A failure prints the Ninja 1.13.2 `FAILED:` lines and the `ninja: build stopped:` reason.
- Configure checks a preset generator as it checks `-G`. A `.m` file compiles as Objective-C when the project enables `OBJC` after `C`. `-D` and preset cache entries get the CMake 4.5.1 help strings.
- File API reply names use SHA3-256, as CMake 4.5.1 does. Instrumentation JSON uses the CMake 4.5.1 layout. `cmake -E tar --mtime=` reads CMake free-form dates. An `install(EXPORT)` reinstall removes stale per-configuration export files.
- The progress scenes of `wefti build` and `wefti test` advance with the count of finished jobs. For example, the `weaver` bird adds to its nest as each job finishes.
- `--hermetic=strict` rejects a child configure, an unchecked child process, and an unchecked `cmake -E` tool. `file(DOWNLOAD)` and `file(UPLOAD)` accept only the `http`, `https`, `ftp`, `ftps`, and `file` schemes.
- The `setup-wefti` action keeps the runner token out of `GITHUB_ENV`. Set the `cache-token` output as `ACTIONS_RUNTIME_TOKEN` in each step that runs Wefti. The playground limits request size, configure time, and output size.

See the [release notes](https://github.com/wefti/wefti/releases/tag/v0.4.2) for more changes.

## Modes and troubleshooting

The command name selects the mode. Native `wefti` enables configure caches and extra commands. The compatibility commands use CMake 4.5.1 options and output rules. Set `WEFTI_ORACLE_MODE=1` to run a `wefti` configure command in compatibility mode. See the [mode and cache rules](docs/FAQ.md#what-is-the-difference-between-compatibility-mode-and-native-mode).

| Problem | What to check |
| --- | --- |
| `cmake --version` shows Kitware's maintainer line | Check `PATH` with `type -a cmake` in Bash or Zsh, or `Get-Command cmake -All` in PowerShell. Put the Wefti shim directory first. |
| A toolchain or cache value looks stale | Run `wefti doctor -B build-wefti` to check for changes in the toolchain. |
| A result differs from CMake 4.5.1 | Use [`wefti verify`](docs/TOOLING.md#side-by-side-parity-checks-with-wefti-verify) with your CMake 4.5.1 binary. Report differences with the [parity bug form](https://github.com/wefti/wefti/issues/new?template=bug_report.yml). |

## Intentional differences and limits

- Wefti provides `ccmake` for terminal cache editing. The desktop program `cmake-gui` is outside its scope.
- Wefti supports the generators listed above. Older Visual Studio versions and generators such as `MinGW Makefiles` are outside its scope.
- CPack installer generators require tools such as `makensis` for NSIS or `pkgbuild` and `productbuild` on macOS.
- Standard continuous integration runners have limited coverage of CUDA, HIP, and Swift builds because they lack GPU hardware or complete toolchains.
- Wefti runs compiler probes from `try_compile()` in process. Settings that apply only to MSBuild or Xcode do not apply to these probes.
- Wefti records user and group IDs of zero in `cmake -E tar` and CPack archives for reproducible output.

See the [full list of differences](docs/FAQ.md#what-is-intentionally-different-or-not-implemented-in-wefti).

## Status

The table records **v0.4.0** verification results from release commit <!-- METRIC:release_commit -->`a9c2289f20dd`<!-- /METRIC --> on <!-- METRIC:release_date -->`2026-12-04`<!-- /METRIC -->. These are historical measurements. The compatibility report includes the test scope and benchmark conditions. [Compatibility report](https://wefti.dev/dashboard.html)

<details>
<summary>v0.4.0 verification results</summary>

| Check | Result |
| --- | --- |
| 3-OS CI (`ubuntu-24.04`, `macos-15`, `windows-2025`) and corpus smoke (6 jobs) | <!-- METRIC:ci_jobs -->6 of 6 jobs green<!-- /METRIC --> |
| Upstream `Tests/RunCMake`, macOS arm64 (371 of 428 suites) | <!-- METRIC:runcmake_macos -->100.00% (371 / 371 suites, 9,706 / 9,706 cases)<!-- /METRIC --> |
| Upstream `Tests/RunCMake`, Linux (362 of 428 suites) | <!-- METRIC:runcmake_linux -->100.00% (362 / 362 suites, 9,373 / 9,373 cases)<!-- /METRIC --> |
| Upstream `Tests/RunCMake`, Windows (366 of 366 suites across 6 shards, `FindPkgConfig` on POSIX only) | <!-- METRIC:runcmake_windows -->100.00% (366 / 366 suites, 8,874 / 8,874 cases)<!-- /METRIC --> |
| Independent black-box differential suite (20 scenarios, 679 checks) | <!-- METRIC:independent_scenarios -->20 / 20 scenarios (679 / 679 checks passed)<!-- /METRIC --> |
| Large C++ projects, L1 configure, cache, File API, and graph-edge parity (10 projects) | <!-- METRIC:large_projects_l1 -->10 / 10 passed<!-- /METRIC --> |
| Large C++ projects, L2 Ninja dry-run command parity (10 projects) | <!-- METRIC:large_projects_l2 -->10 / 10 passed<!-- /METRIC --> |
| `vcpkg` ecosystem matrix (64 shards) | <!-- METRIC:vcpkg_matrix -->100.00% (1,518 / 1,518 scored CMake ports across 64 / 64 shards). 2,621 ports inspected<!-- /METRIC --> |
| Conan and ecosystem fixtures | <!-- METRIC:conan_ecosystem -->2 / 2 scenarios passed<!-- /METRIC --> |
| Silent `PATH` swap verification | <!-- METRIC:path_swap_eval -->pass (0 differences)<!-- /METRIC --> |
| Sealed unseen holdout (240 repositories, strict L1 parity on repositories that configured with CMake) | <!-- METRIC:unseen_holdout -->93.51% (72 / 77 repositories)<!-- /METRIC --> |
| Cold configure speedup over CMake 4.5.1 (synthetic 500-library C project, empty probe cache, median of 5 runs) | <!-- METRIC:bench_cold_configure -->1.43x<!-- /METRIC --> |
| New build tree speedup over CMake 4.5.1 (synthetic 24-probe project with shared probe cache) | <!-- METRIC:bench_warm_probe -->7.30x<!-- /METRIC --> |
| Leaf edit reconfigure (synthetic 64-directory project, p95 wall time of 5 runs) | <!-- METRIC:bench_incremental_leaf_p95 -->58.6 ms<!-- /METRIC --> |
| Seeded generative fuzzing, not coverage-guided (14 targets, 1,000,000 inputs each) | <!-- METRIC:fuzz_failures -->14,000,000 inputs, 0 failures<!-- /METRIC --> |
| WebAssembly and WASI checks (`wasm32-unknown-unknown` and `wasm32-wasip1`) | <!-- METRIC:wasm_smoke -->6 of 6 checks passed<!-- /METRIC --> |
| Additional parity gaps in the v0.4.0 scorecard | <!-- METRIC:known_parity_gaps -->none<!-- /METRIC --> |

L1 compares configure diagnostics, the cache, File API output, and Ninja graph edges against CMake 4.5.1. L2 compares Ninja dry-run commands. [Verification method](docs/BUILD_WRITEUP.md#the-differential-oracle-method)

</details>

## Reproduce verification locally

For a side-by-side check of your project, run this from the source directory. Replace `/path/to/cmake-4.5.1` with your CMake binary. The `wefti-verify` companion runs the comparison.

```sh
wefti verify --oracle /path/to/cmake-4.5.1 -- -S . -G Ninja
```

For repository-wide checks, see the [contributor guide](CONTRIBUTING.md) and the [scorecard commands](docs/BUILD_WRITEUP.md#one-command-for-each-claim).

## Documentation and licence

- Try configure, Ninja generation, or `wefti explain` in the [browser playground](https://wefti.dev/playground.html).
- Find command guides, CMake compatibility details, and design documents in the [documentation index](docs/README.md).
- Set up the [GitHub Action](actions/setup-wefti/README.md) for builds or the [editor extensions](editors/README.md) for CMake files.
- See the [security policy](SECURITY.md) for how to report a vulnerability.

Wefti code uses either the [MIT License](LICENSE-MIT) or the [Apache License, Version 2.0](LICENSE-APACHE). Bundled CMake data and CMake-derived files use the BSD 3-Clause License with their original notices. [Third-party notices](THIRD_PARTY_NOTICES.md)

Wefti is an independent project. CMake is a trademark of Kitware, Inc.
