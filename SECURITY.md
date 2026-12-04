# Security

## Reporting a vulnerability

Report security issues privately through [GitHub Security Advisories](https://github.com/rampallishyam/pibot/security/advisories/new).

Do not open a public issue for a vulnerability. Include the pibot version, how the daemon is bound, whether authentication is enabled, and a way to reproduce the problem. We will acknowledge the report and coordinate a fix before any public disclosure.

## Threat model

pibot is a local daemon that runs commands. Registering an agent starts the command you supply, with the environment you supply, in that agent's workspace. Treat the API as a command-execution interface for anyone who can call it.

- The daemon listens on `127.0.0.1:7420` by default. The bind address does not turn authentication off. Every API route, the web UI, the server-sent event stream, and the websocket require the bearer token, including clients on the same machine.
- On first start, if `token` and `PIBOT_TOKEN` are unset, pibot writes a random token to `<data-dir>/api-token` with mode `0600` and prints that path. The data directory is mode `0700`. The default data directory is `$XDG_DATA_HOME/pibot` or `~/.local/share/pibot`.
- Clients send `Authorization: Bearer <token>`. Browsers may use `?access_token=` on the page, the event stream, and the websocket. A matching query stores an `HttpOnly` cookie so a reload of the UI still authenticates.
- `--insecure`, or `insecure = true` in the config, disables authentication. That is an explicit opt-out. Do not use it on a shared machine or on a non-loopback bind. Anyone who can open the port can register an agent and run a command.
- Every request's `Host` header must be `localhost`, `127.0.0.1`, `[::1]`, or a name in `allowed_hosts`. That blocks DNS rebinding. It is not a substitute for the token.
- A non-loopback bind is reachable by other hosts. Keep the token set, terminate TLS in a proxy you trust if you need encryption, and list every hostname you browse in `allowed_hosts`.
- `auto_approve_permissions` defaults to false, so ACP `session/request_permission` calls are cancelled. Setting it true lets an agent proceed with tool use with nobody approving the prompt.
- API keys for OpenAI-compatible backends are read from the environment named by `api_key_env`. They are not stored in the database. Do not commit tokens, keys, or `api-token`.

pibot has not been run on a physical Raspberry Pi, and CI drives the in-repo `mock-acp-agent` rather than a real ACP CLI. Those gaps are coverage limits, not a reason to expose the API.
