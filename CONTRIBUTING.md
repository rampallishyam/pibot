# Contributing to pibot

pibot is dual-licensed under the MIT license and the Apache License 2.0. By
contributing, you agree that your contributions are licensed under both, and
that you have the right to license them that way.

## Development

You need Rust 1.89 or newer. No model API keys are required.

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`cargo test` builds `mock-acp-agent` and drives it over ACP. That is the
fixture CI uses. Point a real agent at the daemon only when you are checking
a specific CLI (`claude-code-acp`, `codex` ACP, `gemini --experimental-acp`,
`goose acp`, or an Ollama server).

An arm64 run that mimics a Pi 4 (2 GB, 4 CPUs) is:

```bash
./scripts/test-arm64.sh
```

That needs Docker with binfmt/QEMU on non-arm hosts. It is slow. The GitHub
Actions workflow also tests on `ubuntu-24.04-arm`.

## Scope

Keep changes focused. The MVP is a headless team daemon: agents, messages,
tasks, handoff, fallback, a concurrency limit, and the HTTP/UI/CLI surface.
Workflow approvals, a Tauri shell, mobile, and multiplayer are roadmap items,
not drive-by additions.

## Pull requests

- Use [conventional commits](https://www.conventionalcommits.org/) (`feat`, `fix`, `chore`, `docs`, `refactor`, `test`).
- Say what changed and how you tested it.
- Do not commit API keys, `.config/pibot` files from your machine, or `target/`.
