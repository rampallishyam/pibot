# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0] - 2026-12-07

### Breaking

If you ran a pre-release build from main, update:

- **The API token is now required.** Every route needs it, including `/api/health`, which returns 401 without it. Health checks, scripts and `curl` calls, monitoring, and bookmarked UI URLs must send `Authorization: Bearer <token>` or add `?access_token=<token>`.
- **The CLI reads the token from `<data-dir>/api-token`.** If the daemon runs with `--data-dir`, set `PIBOT_DATA_DIR` or `data_dir` in the CLI's config to the same directory (or set `PIBOT_TOKEN`).
- **`auto_approve_permissions` now defaults to false.** Set it to `true` explicitly if you relied on permission requests being approved.

### Security

- API authentication is on by default for every bind address. The first start writes a random token to `<data-dir>/api-token` (mode `0600`) and the daemon requires it for the HTTP API, web UI, server-sent events, and websocket. `--insecure` or `insecure = true` is an explicit opt-out.
- `auto_approve_permissions` now defaults to false, so ACP permission requests are cancelled unless you opt in.
- With `auto_approve_permissions = false`, pibot now calls `session/set_mode` after `session/new` to switch the agent to its ask-first mode (for example `default` in claude-agent-acp, which otherwise starts in `auto` and never asks). If the agent advertises modes but none is ask-first, or `set_mode` fails, pibot logs a warning and continues. With `true`, the agent's mode is left alone.
- Documented that pibot does not confine an ACP agent's own tools to its workspace; only pibot's filesystem handlers and `share` are path-confined.

### Changed

- `install.sh` is now POSIX `sh` and works with `curl ... | sh` on dash.

### Fixed

- Each ACP agent starts in its own process group. Shutdown sends SIGTERM to that group, SIGKILL if it is still alive after a short grace period, and waits until the direct child has been reaped.

### Added

- Headless daemon for a team of agents: ACP stdio CLIs and OpenAI-compatible HTTP backends, with fallback, a concurrency cap, and idle subprocess shutdown.
- SQLite store, CLI, embedded web UI, server-sent events, and a websocket.
- User systemd unit and a from-source install script.
- In-repo `mock-acp-agent` so tests do not need a model API key.
- Tagged builds publish a GitHub Release with `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` binaries and SHA-256 checksums.
- `install.sh` downloads the latest release, checks the checksum, and installs to `/usr/local/bin` or `~/.local/bin`.
- `SECURITY.md` describes private vulnerability reports and the local-API threat model.
