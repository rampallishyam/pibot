//! Minimal Agent Client Protocol client.
//!
//! Speaks ACP v1 over newline-delimited JSON-RPC on a subprocess stdio pipe:
//! `initialize`, `session/new`, `session/prompt`, `session/cancel`, and
//! `session/update` notifications. Incoming `fs/read_text_file`,
//! `fs/write_text_file`, and `session/request_permission` calls are answered
//! inline so a headless Raspberry Pi can drive real CLIs
//! (`claude-code-acp`, Codex ACP, `gemini --experimental-acp`, `goose acp`).
//!
//! Not implemented: terminal methods, MCP server bridging, `session/load`,
//! authentication. Those are rejected or skipped; conversation replay is the
//! daemon's job when a process is respawned.

mod client;

pub use client::{classify_agent_error, AcpClient, AcpError, SpawnSpec};
