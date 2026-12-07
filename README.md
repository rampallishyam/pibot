# pibot

pibot is a small, headless Rust daemon that runs a **team of AI coding agents** on a Raspberry Pi (or any x86_64 / arm64 Linux box). Each agent has a name, a role, its own workspace directory, and a conversation that survives restarts. Agents message each other, hand off tasks, and share files.

It has not been run on a physical Raspberry Pi, and the test suite drives the in-repo `mock-acp-agent` rather than a real ACP CLI.

The HTTP API, web UI, server-sent events, and websocket require a bearer token. The first start writes a random token to `~/.local/share/pibot/api-token` (mode `0600`) and prints that path. `--insecure` turns authentication off; do not use it on a machine you share. See [SECURITY.md](SECURITY.md).

| Project | License | How it runs |
| --- | --- | --- |
| [OpenBot](https://github.com/nightly-labs/openbot) | PolyForm Noncommercial | Desktop app, plus a headless Linux server you can install as a service, and an ARM image |
| [kwant](https://github.com/alexsergivan/kwant) | AGPL-3.0 | One self-hosted Rust binary, with hand-offs between bots |
| pibot | **MIT OR Apache-2.0** | Headless Rust daemon (systemd). Aimed at a Raspberry Pi and other x86_64 / arm64 Linux hosts. External ACP CLIs and any OpenAI-compatible HTTP API. Not yet tried on a physical Pi or against a real ACP CLI; tests use `mock-acp-agent` |

ACP is the [Agent Client Protocol](https://agentclientprotocol.com): JSON-RPC over the agent's stdin/stdout. The client is written to drive `claude-code-acp`, a Codex ACP adapter, `gemini --experimental-acp`, `goose acp`, or the in-repo `mock-acp-agent` (no API key). Those real CLIs have not been tested with pibot yet.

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

Open <http://127.0.0.1:7420/?access_token=TOKEN> to list agents, chat, and watch tasks. `TOKEN` is the contents of the `api-token` file printed at startup. The page is a single static file embedded in the binary.

Install a release binary (architecture is detected, the SHA-256 checksum is checked, and the binary lands in `/usr/local/bin` when that directory is writable, otherwise `~/.local/bin`):

```bash
curl -fsSL https://raw.githubusercontent.com/rampallishyam/pibot/main/install.sh | sh
```

That downloads the latest GitHub Release. No release exists until a `v*` tag is pushed; the workflow does not create tags itself. Build from source and install a user systemd unit (binary in `~/.local/bin`, config in `~/.config/pibot/config.toml`, data in `~/.local/share/pibot`) with:

```bash
./scripts/install.sh
systemctl --user enable --now pibot
```

`./scripts/test-arm64.sh` runs the tests in a container limited like a Pi 4 (arm64, 2 GB, 4 CPUs). It is not a run on a physical board. It needs Docker and, on an x86_64 host, QEMU user-mode plus binfmt (`--platform linux/arm64`) so the arm64 image can execute. `./scripts/install.sh --with-mock` also installs `mock-acp-agent`.

## Configuration

`~/.config/pibot/config.toml` (or `$PIBOT_CONFIG`). A commented copy lives in [`packaging/config.example.toml`](packaging/config.example.toml).

```toml
bind = "127.0.0.1:7420"
max_concurrent_agents = 2
worker_threads = 2
auto_approve_permissions = false
idle_shutdown_secs = 120
fallback_cooldown_secs = 600
# insecure = true              # disables authentication; do not use on a shared machine
# token = "change-me"          # or export PIBOT_TOKEN; otherwise see api-token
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
- **`auto_approve_permissions`** defaults to false: pibot switches each new ACP session to the agent's ask-first mode (`session/set_mode`, e.g. `default` for claude-agent-acp) when the agent advertises one, and cancels every `session/request_permission`. This only works if the agent honors modes and permission requests; an agent with no ask-first mode, or one that ignores requests, may still run tools unprompted (pibot logs a warning). `true` leaves the agent's mode alone and approves every request with nobody in the loop. A headless machine has no permission dialog.
- **pibot does not sandbox agents.** An ACP agent's own tools (Bash, Write, and so on) are not confined to its workspace. Only pibot's `fs/read_text_file` / `fs/write_text_file` handlers and `share` are path-confined. Treat every agent as able to run arbitrary commands as the daemon's user; run the daemon as an unprivileged user or in a container if that matters.
- If the active backend returns an error or a rate limit, pibot **switches that agent to its fallback**, keeps the workspace and the SQLite transcript, logs `backend.fallback`, and retries the turn once. After `fallback_cooldown_secs` (default 10 minutes) the next turn tries the primary again. `pibot agent reset NAME` or `POST /api/agents/NAME/reset-backend` switches back immediately. Agent list responses include `active_backend` (the backend in use) and `backend` (the configured primary).
- Put secrets in the environment (`api_key_env`, `PIBOT_TOKEN`). The data directory is mode `0700`. The database, `-wal`, and `-shm` files are mode `0600`.
- Workspaces default to `data_dir/workspaces/<name>`. An explicit path must be absolute after normalization, must not contain `..`, and must stay under the data directory unless `allow_any_workspace = true`. Paths under system directories such as `/etc`, `/proc`, `/sys`, `/dev`, and `/usr` are always rejected.

### Network exposure

Registering an ACP agent runs the command you supply. Authentication does not depend on the bind address: loopback is not an exemption. Every API route, the web UI, server-sent events, and the websocket require the bearer token.

On first start, if `token` and `PIBOT_TOKEN` are unset, the daemon writes a random token to `<data-dir>/api-token` (mode `0600`) and prints the path. The CLI reads `PIBOT_TOKEN`, then `token` in the config, then that file. If you start the daemon with `--data-dir`, point the CLI at the same directory with `PIBOT_DATA_DIR` or `data_dir` in the config.

`--insecure`, or `insecure = true`, disables authentication. Anyone who can open the port can register an agent and run a command. A non-loopback bind (`0.0.0.0`, a LAN IP, and so on) also logs a startup warning. Do not combine that bind with `--insecure`.

Clients send `Authorization: Bearer <token>`. Server-sent events, the websocket, and the web page accept `?access_token=` because browsers cannot set the header on those requests. A matching query sets an `HttpOnly` cookie so a later reload of the UI still authenticates. The page also keeps the token in `sessionStorage` and asks again if a call returns 401.

Every request's `Host` header must be `localhost`, `127.0.0.1`, `[::1]`, or a name in `allowed_hosts`. That blocks DNS rebinding onto the daemon. Add the hostname or IP you actually browse if it is not loopback. The host check stays on even with `--insecure`.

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

`--server URL` on the client commands points at a daemon that is not on the config bind address. It is not a `daemon` flag. `--insecure` on `daemon` disables API authentication. Repeat `--env KEY=VAL` to set environment variables for an ACP process. Under systemd, `command` should be an absolute path; the unit file does not import your shell `PATH` unless you uncomment `Environment=PATH=...`. The unit does not set `MemoryMax`, because that cap would cover the daemon and every child agent. Use `max_concurrent_agents` to limit how many run at once. The unit does not pass `--insecure`; the daemon writes `api-token` under the data directory on first start.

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
| `pibot-acp` | ACP v1 client: spawn in its own process group, `initialize`, `session/new`, `session/set_mode`, `session/prompt`, cancel, filesystem, permissions |
| `pibot-store` | SQLite via rusqlite (bundled), WAL, `synchronous=NORMAL` |
| `pibot-daemon` | Tokio runtime, axum API, SSE, websocket, static UI, OpenAI backend, process supervision |
| `pibot-cli` | `pibot` binary |
| `pibot-mock-agent` | ACP fixture so tests never need a real model |

SQLite is the source of truth. ACP session ids live only as long as the subprocess does. After a restart, a crash, an idle reap, or a fallback, pibot opens a new session and feeds the stored transcript back in. The workspace directory does not move.

Each ACP agent is started in its own process group. Shutdown closes the child's stdin, sends SIGTERM to the group, sends SIGKILL if the group is still alive after two seconds, and waits until the direct child has been reaped. Grandchildren that stay in that group are signaled with it. A grandchild that calls `setsid` leaves the group and is not tracked.

You need Rust 1.89 or newer to build pibot. `./scripts/test-arm64.sh` needs Docker. On x86_64 that image only runs if QEMU and binfmt are installed (`docker run --platform linux/arm64`). That container is a stand-in for a Pi-sized machine, not a test on Pi hardware.

## Testing

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

CI runs that on `ubuntu-latest` and on `ubuntu-24.04-arm`. Neither runner is a physical Raspberry Pi, and neither job launches a real ACP CLI.

A `v*` tag builds `pibot` and `mock-acp-agent` for `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` and publishes them on a GitHub Release with per-file SHA-256 checksums and a `SHA256SUMS` file. The arm64 binary is cross-compiled with `aarch64-linux-gnu-gcc`. Binaries link glibc (Raspberry Pi OS 64-bit and typical desktop Linux), not musl. [`install.sh`](install.sh) downloads the latest of those releases. The workflow does not push tags.

## Roadmap

- Workflows with human approval steps, instead of only auto-approve / cancel
- Tauri desktop app over the same daemon
- Mobile companion
- Multiplayer: more than one machine sharing a team

## What is not in this version

- ACP terminal methods, MCP server bridging, `session/load`, and login. Unknown agent requests get JSON-RPC "method not found". The client advertises filesystem read/write and not a terminal.
- OpenAI-compatible turns are one HTTP request, not a token stream. xAI's `https://api.x.ai/v1` endpoint is that shape; set `model` to the id you want (for example `grok-4-fast`) and `api_key_env` to the variable that holds the key.
- Sharing copies a single file, not a directory.

## License

MIT OR Apache-2.0. See [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE). Third-party crates keep their own licenses.
