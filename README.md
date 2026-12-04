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

Rust **1.89** or newer is required.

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
  --env "REVIEWER_MODE=strict" \
  --fallback-openai-url http://127.0.0.1:11434/v1 \
  --fallback-model qwen2.5-coder:7b

# The fallback URL above expects Ollama already listening on port 11434.
# Drop the two --fallback-* flags if you do not have it running.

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

A Pi 4-shaped test (arm64, 2 GB, 4 CPUs) is `./scripts/test-arm64.sh`. It needs Docker and, on an x86_64 host, QEMU user-mode plus binfmt (`--platform linux/arm64`) so the arm64 image can execute. `./scripts/install.sh --with-mock` also installs `mock-acp-agent`.

## Configuration

`~/.config/pibot/config.toml` (or `$PIBOT_CONFIG`). A commented copy lives in [`packaging/config.example.toml`](packaging/config.example.toml).

```toml
bind = "127.0.0.1:7420"
max_concurrent_agents = 2
worker_threads = 2
auto_approve_permissions = true
idle_shutdown_secs = 120
fallback_cooldown_secs = 600
# token = "change-me"          # or export PIBOT_TOKEN
# allowed_hosts = ["pi.local"]
# allow_any_workspace = false

[[agents]]
name = "coder"
role = "You write and edit code in your workspace."

[agents.backend]
kind = "acp"
# Under systemd, use an absolute path. The unit does not load your shell PATH.
command = "/usr/local/bin/claude-code-acp"
args = []

[agents.fallback]
kind = "openai"
base_url = "http://127.0.0.1:11434/v1"
model = "qwen2.5-coder:7b"
api_key_env = "OLLAMA_API_KEY"

[[agents]]
name = "grok"
role = "You are a coding partner. Prefer small, tested changes."

[agents.backend]
kind = "openai"
base_url = "https://api.x.ai/v1"
model = "grok-4-fast"
api_key_env = "XAI_API_KEY"
```

The Grok block calls xAI's OpenAI-compatible API. The key is read from the environment at request time (`XAI_API_KEY`); it is not stored in the database. The same `api_key_env` field works for Ollama or any other `/v1` server. The quick-start fallback URL assumes Ollama is already running.

- **Data** lives under `~/.local/share/pibot` (`$XDG_DATA_HOME/pibot`, or `$PIBOT_DATA_DIR`): `pibot.db` plus `workspaces/<name>/`.
- **`max_concurrent_agents`** (default 2) queues turns instead of spawning every CLI at once.
- **`idle_shutdown_secs`** (default 120) stops an ACP process that has gone quiet. The reaper wakes every `min(15s, idle/2)` (at least 1s). The next turn starts a fresh session and replays the stored conversation. `0` keeps processes warm.
- **`auto_approve_permissions`** answers ACP `session/request_permission` with the first allow option. A headless Pi has no dialog. Set it false to cancel those asks.
- If the active backend returns an error or a rate limit, pibot **switches that agent to its fallback**, keeps the workspace and the SQLite transcript, logs `backend.fallback`, and retries the turn once. After `fallback_cooldown_secs` (default 10 minutes) the next turn tries the primary again. `pibot agent reset NAME` or `POST /api/agents/NAME/reset-backend` switches back immediately. Agent list responses include `active_backend` (the backend in use) and `backend` (the configured primary).
- Put secrets in the environment (`api_key_env`, `PIBOT_TOKEN`). The data directory is mode `0700`. The database, `-wal`, and `-shm` files are mode `0600`.
- Workspaces default to `data_dir/workspaces/<name>`. An explicit path must be absolute after normalization, must not contain `..`, and must stay under the data directory unless `allow_any_workspace = true`. Paths under system directories such as `/etc`, `/proc`, `/sys`, `/dev`, and `/usr` are always rejected.

### Network exposure

Registering an ACP agent runs the command you supply. On the default loopback bind that is limited to local users. If you bind a non-loopback address (`0.0.0.0`, a LAN IP, and so on) the daemon **refuses to start** unless `token` or `PIBOT_TOKEN` is set. `--insecure` overrides that check; do not use it on a shared network. A non-loopback bind also logs a startup warning.

Clients send `Authorization: Bearer <token>`. The CLI reads the same config value and `PIBOT_TOKEN`. Server-sent events and the websocket accept `?access_token=` because browsers cannot set that header. The embedded page asks for the token if a call returns 401 and keeps it in `sessionStorage`.

Every request's `Host` header must be `localhost`, `127.0.0.1`, `[::1]`, or a name in `allowed_hosts`. That blocks DNS rebinding onto the daemon. Add the hostname or IP you actually browse if it is not loopback.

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
pibot daemon [--bind ADDR] [--data-dir DIR] [--insecure]
pibot agent add NAME --role ROLE (--command CMD [--arg A]... [--env KEY=VAL]... | --openai-url URL --model M [--api-key-env NAME])
pibot agent list
pibot agent rm NAME
pibot agent reset NAME
pibot send NAME TEXT
pibot tasks
pibot tasks add --assignee NAME --title TITLE [--body BODY]
pibot logs [-n 50]
```

`--server URL` on the client commands points at a daemon that is not on the config bind address. It is not a `daemon` flag. Repeat `--env KEY=VAL` to set environment variables for an ACP process. Under systemd, `command` should be an absolute path; the unit file does not import your shell `PATH` unless you uncomment `Environment=PATH=...`. The unit does not set `MemoryMax`, because that cap would cover the daemon and every child agent. Use `max_concurrent_agents` to limit how many run at once.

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

You need Rust 1.89 or newer to build pibot. `./scripts/test-arm64.sh` needs Docker. On x86_64 that image only runs if QEMU and binfmt are installed (`docker run --platform linux/arm64`).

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
- OpenAI-compatible turns are one HTTP request, not a token stream. xAI's `https://api.x.ai/v1` endpoint is that shape; set `model` to the id you want (for example `grok-4-fast`) and `api_key_env` to the variable that holds the key.
- Sharing copies a single file, not a directory.
- Shutdown closes the child's stdin, then signals and waits on that direct child so it is reaped. Grandchildren a CLI spawned on its own are not tracked.

## License

MIT OR Apache-2.0. See [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE). Third-party crates keep their own licenses.
