# Agent guide for Wefti

Wefti is a Rust replacement for CMake 4.5.1. One binary supplies `cmake`, `ctest`, `cpack`, and `ccmake`, and adds native `wefti` commands. Wefti must behave like the CMake 4.5.1 binary, which this repository calls the oracle. When the two tools give different results, Wefti has the bug. The only exceptions are an oracle crash and an oracle result that changes from run to run.

If `AGENTS.local.md` exists in the repository root, read it before you start. It specifies the limits and workflow for this workstation. `CLAUDE.md` imports this guide and `AGENTS.local.md` for Claude Code. Put personal Claude Code rules in `CLAUDE.local.md`. Git ignores both local files.

[`CONTRIBUTING.md`](CONTRIBUTING.md) is the full contributor guide. This file is the short version for coding agents.

## Repository map

| Path | Content |
| --- | --- |
| `crates/` | The Rust workspace. Each crate is `wefti-<name>`. The root `Cargo.toml` lists the crates. [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) gives the job of each crate. |
| `crates/wefti-cli/` | The `wefti` binary and all command-line dispatch. |
| `crates/wefti-commands/src/` | The CMake commands. One module for each command family, for example `string_math/`. |
| `crates/wefti-harness/` | The differential test runner. It is the only crate that runs the oracle. |
| `modules/cmake-4.5/` | The CMake 4.5.1 `Modules/` and `Templates/` files (`BSD-3-Clause`). Do not edit them. |
| `conformance/cases/*.case` | Recorded command-line cases. `conformance/baselines/` holds the oracle output for each suite. |
| `conformance/corpus/`, `conformance/ecosystem/` | Real-project test definitions. |
| `tools/measure/`, `tools/corpus/` | Python evaluators, benchmarks, the licence scanner, and their `test_*.py` files. |
| `tools/gen/` | Generators for the `generated_*.rs` files. Do not edit a generated file by hand. |
| `scripts/` | Entry points: `gate.sh`, `stage.sh`, `fetch-oracle.sh`, `dist.sh`, `install.sh`, `install.ps1`. |
| `env/env.sh` | The shell environment. `env/oracle/` and `env/corpus/` are local caches and are not in Git. |
| `site/` | The static website for `https://wefti.dev`. GitHub Pages serves this folder. |
| `docs/` | User and design documentation. [`docs/README.md`](docs/README.md) is the index. |
| `packaging/`, `completions/`, `editors/`, `actions/setup-wefti/` | Package manifests, shell completions, editor extensions, and the GitHub Action. |

## Set up

Install the Rust toolchain, Python, Ninja, and Node.js first. [`CONTRIBUTING.md`](CONTRIBUTING.md#set-up) gives the versions.

1. Load the environment in each new shell.

	```sh
	source env/env.sh
	```

2. Download the oracle one time. The differential tests need it.

	```sh
	scripts/fetch-oracle.sh
	```

`env/env.sh` sets the oracle variables, for example `WEFTI_ORACLE_CMAKE`. It also limits Cargo to 2 build jobs and 3 test threads. To use more, set `CARGO_BUILD_JOBS` and `RUST_TEST_THREADS` before you load the file.

## Build and test

The harness and the probe commands run the staged binary in `target/stage`, not your latest build. Run `scripts/stage.sh` after each code change, before you run the harness or a probe. This rule applies with `--offline` too.

`scripts/stage.sh` and the harness examples are for Linux and macOS. For Windows, use the `Stage Wefti` step in [`.github/workflows/ci.yml`](.github/workflows/ci.yml).

| Task | Command |
| --- | --- |
| Build `wefti` and `wefti-verify` and stage them with the modules in `target/stage` | `scripts/stage.sh` |
| Run the tests of one crate | `cargo test -p wefti-commands` |
| Run one test | `cargo test -p wefti-commands search_replace_and_join` |
| Run one recorded suite against the oracle | `cargo run --bin wefti-harness -- --suite string_math` |
| Run one case | `cargo run --bin wefti-harness -- --suite string_math --filter string-combine` |
| Compare with the recorded baselines, without the oracle | Add `--offline` to the harness command |
| Record a baseline from the oracle | Add `--record` to the harness command |
| Run the Python tool tests | `PYTHONPATH=tools/measure python3 -m unittest discover -s tools/measure -p 'test_*.py'` |
| Run the corpus tool tests | `PYTHONPATH=tools/measure:tools/corpus python3 -m unittest discover -s tools/corpus -p 'test_*.py'` |

A full workspace build is slow and uses much memory. Build and test the crate that you changed first. Run the workspace gates before you finish.

To compare one behavior with the oracle, run the same script with both tools in a temporary directory. Do not write probe files into the repository. `env/env.sh` sets `WEFTI_ROOT` to the repository root.

```sh
cd "$(mktemp -d)"
printf '%s\n' 'message(STATUS "probe")' > probe.cmake
"$WEFTI_ORACLE_CMAKE" -P probe.cmake > oracle.txt 2>&1
"$WEFTI_ROOT/target/stage/bin/cmake" -P probe.cmake > wefti.txt 2>&1
diff oracle.txt wefti.txt
```

An empty `diff` result means that the two tools agree. Compare the two exit codes also.

## Quality gates

`scripts/gate.sh` runs the full local gate: licence and hygiene scan, `cargo fmt`, Clippy, rustdoc, the workspace tests, a staged build, and all recorded suites. The last step needs the oracle.

To run the Rust gates one at a time, use these commands.

```sh
python3 tools/measure/licence_scan.py --check-hygiene
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo test --workspace
```

Some changes need one more check.

| If you change | Also run |
| --- | --- |
| `wefti-gen-xcode` or `wefti-gen-vs` | `cargo clippy -p wefti-cli --features vs-cross,xcode-cross --all-targets -- -D warnings` |
| A file in `site/`, or a number that the site shows | `python3 -m unittest discover -s tools/measure -p test_site_seo.py` and `node --test tools/measure/site_*.test.mjs` |
| A file in `tools/` or `scripts/` | The Python tool tests in the table above |
| A file in `packaging/` | `python3 -m unittest discover -s tools/measure -p test_generate_manifests.py` |
| Upstream `Tests/RunCMake` behavior | `tools/measure/runcmake_eval.py` for the affected suites |

## Rules that the gates enforce

- **No `unsafe`.** The workspace forbids `unsafe` code. The only exception is `crates/wefti-winproc/src/ffi.rs` (ADR-056).
- **All input is untrusted.** In library and binary code, do not call `unwrap()`, `expect()`, `panic!()`, `todo!()`, or `unimplemented!()`. Do not index a slice directly. Use `get()` and handle `None`. Unit tests can use all of these.
- **System access goes through `Host`.** The evaluator, the expression engines, the presets loader, and the generators do not call `std::fs`, `std::env`, `std::process`, or the system clock. They use the `wefti_host::Host` trait. `clippy.toml` lists the banned direct calls. Tests use `PureHost`, an in-memory host.
- **Public items have doc comments.** The gates make a `missing_docs` warning an error.
- **The oracle variables stay in `wefti-harness`.** In `crates/`, the licence scan permits `WEFTI_ORACLE_CMAKE`, `WEFTI_ORACLE_CTEST`, and `WEFTI_ORACLE_CPACK` only in `wefti-harness`.
- **No machine paths in tracked files.** The hygiene scan rejects an absolute path into a home directory in tracked text files and scripts. Write `<path>` or `$HOME` in examples.
- **File modes.** Outside `modules/`, a file that starts with `#!` has the executable bit, and no other file has it.
- **No `._*` or `.DS_Store` files in Git.**

A small number of files carry an explicit `#[allow(...)]` for one of these lints. Do not add a new `#[allow]` without a reason in a comment.

## Rules that need your judgment

- **Keep the holdout sealed.** Do not read a private candidate pool, sealed manifest, qualification ledger, or per-repository holdout result. This includes the `split = "holdout"` entries of `conformance/corpus/unseen.toml`, a private holdout manifest, and the output of `tools/corpus/unseen_eval.py --show-holdout-details`. Use only the aggregate holdout counts, and debug with the `dev` split.
- **Wefti does not run upstream `cmake`.** No gate checks process execution, so you must keep this rule. The only code that runs the oracle is `wefti-harness`, its `wefti-verify` binary (which `wefti verify` starts), and `tools/`.
- **Apply the limits.** Use the fields of `wefti_base::Limits` for recursion depth, value size, file reads, and regex steps. Check the time budget in evaluator loops.
- **Use absolute paths.** Give `Host` filesystem operations an absolute path. Do not read or change the process working directory. Use `Host::initial_cwd()` for the start directory, and set `RunRequest::cwd` for a child process.
- **Write from scratch.** Do not copy, translate, or adapt CMake C++ source code into `crates/` or `tools/`. You can read the CMake documentation and run the oracle to learn the behavior. Record the behavior in a test.
- **Implement the general rule.** Do not add a special case for one project, one test, or one file name. Find the rule that CMake 4.5.1 applies.
- **Each behavior change has a test.** [`CONTRIBUTING.md`](CONTRIBUTING.md#add-tests) shows which type of test fits each type of change.
- **Do not add copyleft files.** No GPL, LGPL, AGPL, or MPL content.
- **Check a claim before you write it.** A count, a default value, or a command in a document must agree with the code at the same commit.

## Common tasks

- **Add or change a CMake command.** Follow [the steps in `CONTRIBUTING.md`](CONTRIBUTING.md#add-or-change-a-cmake-command): handler, `registry.add`, `registry_tests.rs`, unit test, recorded case.
- **Add a native `wefti` subcommand.** Add the dispatch in `crates/wefti-cli/src/lib.rs`. Then update `crates/wefti-cli/help/native_usage.txt`, [`docs/TOOLING.md`](docs/TOOLING.md), the four scripts in `completions/`, and `docs/man/wefti.1`.
- **Add an environment variable.** Add it to [`docs/ENV_VARS.md`](docs/ENV_VARS.md).
- **Add a dependency.** Follow [the steps in `CONTRIBUTING.md`](CONTRIBUTING.md#add-a-dependency): licence check, `docs/PRIOR_ART.md`, a decision record, and regenerated notices.
- **Change a shared contract** in `wefti-base`, `wefti-diag`, `wefti-syntax`, `wefti-host`, or `wefti-model`. Add a decision record to [`docs/ADR.md`](docs/ADR.md).
- **Change the package manifests.** Do not edit `packaging/homebrew`, `packaging/scoop`, or `packaging/winget` by hand. Run `scripts/generate-manifests.py --version <version> --checksums <file>`, where `<file>` is the `SHA256SUMS.txt` of the release.
- **Change the playground engine.** Install Node.js, and run `rustup target add wasm32-wasip1`. Put the Binaryen `wasm-opt` program on `PATH` or in `env/oracle/binaryen/bin`. Then run `scripts/build-wasm.sh` and commit the new `site/wasm/wefti_wasm.wasm`. Tests read the committed file.

## Write documents

- Use short, direct sentences. Write an instruction as a command. Give one instruction in one sentence.
- Use one name for one thing. Write the real file, flag, or command name in code font.
- When you delete, move, or rename a file, search for its name with `git grep` and correct each reference.
- Delete a document when its job is complete. Do not keep plans, checklists, or status reports for finished work.

## Commits and pull requests

- Use [Conventional Commits](https://www.conventionalcommits.org/). The scope is the crate name without the `wefti-` prefix, for example `fix(gen-ninja): quote response file paths on Windows`.
- Write the title in the imperative mood, in 72 characters or fewer. In the body, say why the change is necessary and what CMake 4.5.1 does.
- When an AI model writes part of a change, add a `Co-authored-by:` trailer for the model account:
	- `Claude <81847+claude@users.noreply.github.com>`
	- `Codex <267193182+codex@users.noreply.github.com>`
	- `Gemini <200291788+gemini-code-assist@users.noreply.github.com>`
- Do not add `Claude-Session:` or `Generated with` lines.
- Do not force-push. Do not rewrite published history.
- Keep each pull request to one subject. Fill in the pull request template.
