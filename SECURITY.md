# Security policy

> **Archived at final release v0.4.3.**
> Wefti is archived and no longer actively maintained. There will be no further updates, patches, or security fixes, and security reports are no longer monitored.

The sections below document the historical design and protections of `v0.4.3` for reference.

## Protections

- 42 of the 43 workspace crates use `#![forbid(unsafe_code)]`. The one exception, `wefti-winproc`, allows `unsafe` only in the audited file `crates/wefti-winproc/src/ffi.rs` (ADR-056).
- Input that reaches Wefti produces an error instead of a crash. `wefti_base::Limits` caps recursion depth, variable expansion, loop counts, and file sizes.
- Archive extraction checks every member path and rejects directory traversal and symlink escapes.
- `scripts/install.sh` and `scripts/install.ps1` verify the SHA-256 digest of each downloaded archive. For a local archive, put `<archive>.sha256` next to the archive. If this file is missing, the installer gives a warning and continues without checking the digest.
- The language server evaluates your project in memory. It blocks external processes and keeps file writes in memory. The one file it writes to disk is `compile_commands.json` in the build directory, after you save.

## Debugger connection

`--debugger` starts a Debug Adapter Protocol (DAP) server for one IDE client. Wefti does not trust that client. It limits message sizes, JSON depth, breakpoint counts, and responses. If the client does not read a message for 30 seconds, the session ends.

On macOS and Linux, the server listens on an `AF_UNIX` socket at the `--debugger-pipe` path and removes the path after the client connects. The file permissions of the socket and its directory control who can connect.

On Windows, the server creates one named pipe with the CMake 4.5.1 settings (ADR-050).

- `first_pipe_instance(true)` stops the run if a pipe with that name already exists, so Wefti never shares a pipe that another process created first. It does not control which pipe the IDE opens.
- `max_instances(1)` allows only one client.
- `reject_remote_clients(true)` blocks clients on other computers.
- The pipe name must start with `\\.\pipe\` and have no NUL character.

The Windows pipe uses the default security descriptor, as CMake and libuv do. It gives full control to LocalSystem, administrators, and the creator owner, and read access to Everyone and the anonymous account. As a result, another local account can open the pipe for reading before your IDE connects. That account cannot send requests, but your IDE cannot connect either, and the run waits. A custom access list needs an `unsafe` Win32 call, so Wefti does not set one. Use a pipe name that other users cannot guess, as VS Code CMake Tools does.
