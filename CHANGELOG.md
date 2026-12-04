# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Security

- API authentication is on by default for every bind address. The first start writes a random token to `<data-dir>/api-token` (mode `0600`) and the daemon requires it for the HTTP API, web UI, server-sent events, and websocket. `--insecure` or `insecure = true` is an explicit opt-out.
- `auto_approve_permissions` now defaults to false, so ACP permission requests are cancelled unless you opt in.

### Fixed

- Each ACP agent starts in its own process group. Shutdown sends SIGTERM to that group, SIGKILL if it is still alive after a short grace period, and waits until the direct child has been reaped.

### Added

- Tagged builds publish a GitHub Release with `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` binaries and SHA-256 checksums.
- `install.sh` downloads the latest release, checks the checksum, and installs to `/usr/local/bin` or `~/.local/bin`.
- `SECURITY.md` describes private vulnerability reports and the local-API threat model.

## [0.1.0] - 2026-12-04

### Added

- Headless daemon for a team of agents: ACP stdio CLIs and OpenAI-compatible HTTP backends, with fallback, a concurrency cap, and idle subprocess shutdown.
- SQLite store, CLI, embedded web UI, server-sent events, and a websocket.
- User systemd unit and a from-source install script.
- In-repo `mock-acp-agent` so tests do not need a model API key.
