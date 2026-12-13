# Setup Wefti

This action installs Wefti on Linux, macOS, and Windows. It runs on Node.js 24 and verifies the release archive against a SHA-256 checksum.

```yaml
- id: wefti
  uses: wefti/wefti/actions/setup-wefti@v0.4.1
  with:
    version: v0.4.1
- run: wefti -S . -B build
  env:
    ACTIONS_RUNTIME_TOKEN: ${{ steps.wefti.outputs.cache-token }}
- run: wefti cache status
```

Set `version` to pin the installed release. The `uses` tag pins the action code. Your workflow supplies the compiler and build tool.

| Input | Default | Effect |
| --- | --- | --- |
| `version` | `latest` | Install the latest release or an exact version, such as `v0.4.1`. |
| `sha256` | empty | Use this checksum for the runner's archive. If empty, use the published checksum. |
| `cache` | `true` | Enable the local probe cache and GitHub Actions Cache v2. |
| `cache-trust` | `scoped` | Use `scoped`, `pinned`, or `signed`. Signed mode uses `WEFTI_CACHE_REMOTE_KEY` from the configure step. |
| `cache-write` | `auto` | Allow writes on branch builds by default. Set `false` for read-only access or `true` to allow a `pull_request` run to save to its merge ref. |
| `drop-in` | `true` | Install the `cmake`, `ctest`, `cpack`, and `ccmake` aliases. |
| `install-prefix` | empty | Use a custom installation directory. The default is under the runner tool cache. |
| `cache-key-suffix` | empty | Select a separate cache scope. Use at most 128 letters, digits, periods, underscores, or hyphens. |

The action reports `version`, `prefix`, and `cache-token`. With `cache: 'true'`, it sets `WEFTI_PROBE_CACHE=on`, which also enables cached probes for `cmake` calls. Wefti restores packs during configure. Use `wefti cache status` after configure to see the result. The legacy `cache-hit` output is always `false`. See [Cache between CI jobs](../../docs/CACHING.md#cache-between-ci-jobs).

The action does not put the runner token `ACTIONS_RUNTIME_TOKEN` in `GITHUB_ENV`. Later steps and their child processes do not get the token. The masked `cache-token` output holds the token. Set it as `ACTIONS_RUNTIME_TOKEN` in the `env` of each step that runs Wefti, as the example shows. Do not write the output into a `run` script. A step without the token configures with the local cache only.

Fork pull requests can restore packs that GitHub permits their merge ref to read. On `pull_request_target` and `workflow_run`, the action disables GitHub Actions Cache and leaves `cache-token` empty. Keep secrets out of compiler output. Set `cache: "false"` to leave `cache-token` empty on other events.

MIT OR Apache-2.0.
