# pibot

pibot is a small, headless Rust daemon that runs a **team of AI coding agents** on a Raspberry Pi (or any x86_64 / arm64 Linux box). Each agent has a name, a role, its own workspace directory, and a conversation that survives restarts. Agents message each other, hand off tasks, and share files.

It is an open-source alternative to [OpenBot](https://openbot.run): same idea of a team of coding agents, different shape.

| | OpenBot | pibot |
| --- | --- | --- |
| License | PolyForm Noncommercial | **MIT OR Apache-2.0** |
| How it runs | Desktop GUI | **Headless daemon**, systemd, always on |
| Where it runs | Desktop | **Raspberry Pi** (arm64) and x86_64 Linux |
| Implementation | — | **Rust**, SQLite, a concurrency cap, idle subprocess shutdown |
| Agents | Bundled GUI product | **External ACP CLIs** plus any **OpenAI-compatible HTTP** API (including Ollama) |

ACP is the [Agent Client Protocol](https://agentclientprotocol.com): JSON-RPC over the agent's stdin/stdout. pibot can drive `claude-code-acp`, a Codex ACP adapter, `gemini --experimental-acp`, `goose acp`, or the in-repo `mock-acp-agent` (no API key).

## Quick start

```bash
cargo build --release -p pibot-cli -p pibot-mock-agent
./target/release/pibot daemon
```

In another shell, using the mock agent so you do not need a key:

```bash
./target/release/pibot agent add coder \
  --role "You write Rust in your workspace." \
  --command "$PWD/target/release/mock-acp-agent"

./target/release/pibot agent add reviewer \
  --role "You review code handed to you." \
  --command "$PWD/target/release/mock-acp-agent" \
  --fallback-openai-url http://127.0.0.1:11434/v1 \
  --fallback-model qwen2.5-coder:7b

./target/release/pibot send coder "HANDOFF reviewer Check the parser"
./target/release/pibot tasks
./target/release/pibot logs
```

Open <http://127.0.0.1:7420> to list agents, chat, and watch tasks. The page is a single static file embedded in the binary.

Install for a user systemd unit (binary in `~/.local/bin`, config in `~/.config/pibot/config.toml`, data in `~/.local/share/pibot`):

```bash
./scripts/install.sh
systemctl --user enable --now pibot
```

A Pi 4-shaped test (arm64, 2 GB, 4 CPUs) is `./scripts/test-arm64.sh`. It needs Docker. On x86_64 that means QEMU user-mode (`--platform linux/arm64`).

## Configuration

`~/.config/pibot/config.toml` (or `$PIBOT_CONFIG`). A commented copy lives in [`packaging/config.example.toml`](packaging/config.example.toml).

```toml
bind = "127.0.0.1:7420"
max_concurrent_agents = 2
worker_threads = 2
auto_approve_permissions = true
idle_shutdown_secs = 120

[[agents]]
name = "coder"
role = "You write and edit code in your workspace."

[agents.backend]
kind = "acp"
command = "claude-code-acp"
args = []

[agents.fallback]
kind = "openai"
base_url = "http://127.0.0.1:11434/v1"
model = "qwen2.5-coder:7b"
api_key_env = "OLLAMA_API_KEY"
```

- **Data** lives under `~/.local/share/pibot` (`$XDG_DATA_HOME/pibot`, or `$PIBOT_DATA_DIR`): `pibot.db` plus `workspaces/<name>/`.
- **`max_concurrent_agents`** (default 2) queues turns instead of spawning every CLI at once.
- **`idle_shutdown_secs`** (default 120) stops an ACP process that has gone quiet. The next turn starts a fresh session and replays the stored conversation. `0` keeps processes warm.
- **`auto_approve_permissions`** answers ACP `session/request_permission` with the first allow option. A headless Pi has no dialog. Set it false to cancel those asks.
- If the active backend returns an error or a rate limit, pibot **switches that agent to its fallback**, keeps the workspace and the SQLite transcript, logs `backend.fallback`, and retries the turn once.
- Put secrets in the environment (`api_key_env`). The database file is created mode `0600`.

### How agents talk to each other

The model reply can include blocks. pibot runs them after the turn:

```text
[[pibot:message to=reviewer]]
please look at src/lib.rs
[[/pibot]]

[[pibot:handoff to=reviewer title="Check edge cases"]]
empty input still panics
[[/pibot]]

[[pibot:share to=reviewer path=src/lib.rs]]
```

`message` and `handoff` start a turn on the other agent (handoff also creates a task). `share` copies one relative file between workspaces. Paths that escape a workspace are rejected. Nesting stops at 4 levels.

The same actions exist as HTTP: `POST /api/agents/:name/messages`, `/handoff`, `/share`, plus `GET /api/tasks` and `GET /api/logs`. `GET /api/events` is server-sent events. `GET /ws` is a websocket with the same JSON events.

### CLI

```text
pibot daemon [--bind ADDR] [--data-dir DIR]
pibot agent add NAME --role ROLE (--command CMD [--arg A]... | --openai-url URL --model M)
pibot agent list
pibot agent rm NAME
pibot send NAME TEXT
pibot tasks
pibot tasks add --assignee NAME --title TITLE [--body BODY]
pibot logs [-n 50]
```

`--server URL` points the client at a daemon that is not on the config bind address.

## Architecture

```mermaid
flowchart LR
  subgraph clients
    CLI["pibot CLI"]
    UI["embedded web UI"]
  end
  CLI --> API["axum HTTP + SSE + websocket"]
  UI --> API
  API --> Team["pibot-core team"]
  Team --> Store["pibot-store SQLite"]
  Team --> Gate["concurrency gate"]
  Gate --> ACP["pibot-acp stdio"]
  Gate --> HTTP["OpenAI-compatible HTTP"]
  ACP --> CLIs["claude-code-acp / codex / gemini / goose / mock"]
  HTTP --> Ollama["Ollama or other /v1 server"]
```

| Crate | Role |
| --- | --- |
| `pibot-core` | Agents, messages, tasks, handoff directives, fallback, run gate |
| `pibot-acp` | ACP v1 client: spawn, `initialize`, `session/new`, `session/prompt`, cancel, filesystem, permissions |
| `pibot-store` | SQLite via rusqlite (bundled), WAL, `synchronous=NORMAL` |
| `pibot-daemon` | Tokio runtime, axum API, SSE, websocket, static UI, OpenAI backend, process supervision |
| `pibot-cli` | `pibot` binary |
| `pibot-mock-agent` | ACP fixture so tests never need a real model |

SQLite is the source of truth. ACP session ids live only as long as the subprocess does. After a restart, a crash, an idle reap, or a fallback, pibot opens a new session and feeds the stored transcript back in. The workspace directory does not move.

## Testing

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

CI runs that on `ubuntu-latest` and on `ubuntu-24.04-arm`. Tagged releases upload `pibot` and `mock-acp-agent` for `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`. The arm64 artifact is cross-compiled with `aarch64-linux-gnu-gcc`. Binaries link glibc (Raspberry Pi OS 64-bit and typical desktop Linux), not musl.

## Roadmap

- Workflows with human approval steps, instead of only auto-approve / cancel
- Tauri desktop app over the same daemon
- Mobile companion
- Multiplayer: more than one machine sharing a team, with an authenticated API

## What is not in this version

- ACP terminal methods, MCP server bridging, `session/load`, and login. Unknown agent requests get JSON-RPC "method not found". The client advertises filesystem read/write and not a terminal.
- OpenAI-compatible turns are one HTTP request, not a token stream.
- The HTTP API has no authentication. It binds to `127.0.0.1` unless you change `bind`.
- Sharing copies a single file, not a directory.
- Killing an ACP process does not always reap grandchildren the CLI spawned. Idle shutdown and daemon shutdown close stdin, then `SIGTERM` / `SIGKILL` the direct child.

## License

MIT OR Apache-2.0. See [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE). Third-party crates keep their own licenses.
