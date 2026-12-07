//! Fixture ACP agent. Speaks just enough of ACP v1 for pibot's tests and for
//! trying the daemon without an API key.
//!
//! Environment:
//! - `PIBOT_MOCK_FAIL=1` rejects every prompt with a rate-limit error
//! - `PIBOT_MOCK_SLEEP_MS` pauses before answering
//! - `PIBOT_MOCK_PERMISSION=1` asks `session/request_permission` first
//!   (with `PIBOT_MOCK_MODES=1`, only while the session is in mode `default`)
//! - `PIBOT_MOCK_MODES=1` advertises claude-agent-acp style session modes from
//!   `session/new`, starting in `auto`, and accepts `session/set_mode`
//! - `PIBOT_MOCK_CRASH_ONCE=/path` exits on the first prompt and answers after
//!
//! Prompt text:
//! - `FAIL ...` rate-limit error
//! - `READ <path>` calls `fs/read_text_file`
//! - `WRITE <path> <content>` calls `fs/write_text_file`
//! - `HANDOFF <agent> <title>` emits a pibot handoff directive
//! - `MODE` replies `mode:<currentModeId>` (`mode:none` without modes)
//! - anything else is echoed as `ack: <text>`

use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

struct Io {
    reader: BufReader<io::Stdin>,
    next_id: u64,
}

impl Io {
    fn send(&mut self, value: &Value) {
        let mut out = io::stdout().lock();
        serde_json::to_writer(&mut out, value).expect("encode");
        out.write_all(b"\n").expect("write");
        out.flush().expect("flush");
    }

    fn recv(&mut self) -> Option<Value> {
        let mut line = String::new();
        let read = self.reader.read_line(&mut line).ok()?;
        if read == 0 {
            return None;
        }
        let line = line.trim();
        if line.is_empty() {
            return self.recv();
        }
        match serde_json::from_str(line) {
            Ok(value) => Some(value),
            Err(err) => {
                eprintln!("mock-acp-agent: ignoring invalid json: {err}");
                self.recv()
            }
        }
    }

    fn rpc(&mut self, method: &str, params: Value) -> Result<Value, ()> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
        loop {
            let message = self.recv().ok_or(())?;
            if message.get("id").and_then(|v| v.as_u64()) == Some(id) {
                if message.get("error").is_some() {
                    return Err(());
                }
                return Ok(message.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }
}

fn main() {
    let mut io = Io {
        reader: BufReader::new(io::stdin()),
        next_id: 1,
    };
    let modes_enabled = env::var("PIBOT_MOCK_MODES").ok().as_deref() == Some("1");
    let mut mode = modes_enabled.then(|| "auto".to_string());
    eprintln!("mock-acp-agent ready");
    while let Some(message) = io.recv() {
        if message.get("method").is_none() {
            continue;
        }
        let Some(id) = message.get("id").cloned() else {
            continue;
        };
        let method = message["method"].as_str().unwrap_or("");
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "initialize" => io.send(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "loadSession": false,
                        "promptCapabilities": {"embeddedContext": true}
                    },
                    "agentInfo": {"name": "mock-acp-agent", "version": "0.1.0"}
                }
            })),
            "session/new" => {
                let mut result = json!({"sessionId": "sess-mock"});
                if let Some(current) = &mode {
                    result["modes"] = json!({
                        "currentModeId": current,
                        "availableModes": MODES
                            .iter()
                            .map(|(id, name)| json!({"id": id, "name": name}))
                            .collect::<Vec<_>>(),
                    });
                }
                io.send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
            }
            "session/set_mode" if mode.is_some() => {
                let requested = params["modeId"].as_str().unwrap_or("");
                if MODES.iter().any(|(id, _)| *id == requested) {
                    eprintln!("mock-acp-agent: mode set to {requested}");
                    mode = Some(requested.to_string());
                    io.send(&json!({"jsonrpc": "2.0", "id": id, "result": {}}));
                } else {
                    io.send(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32602, "message": format!("unknown mode: {requested}")}
                    }));
                }
            }
            "session/prompt" => handle_prompt(&mut io, id, &params, mode.as_deref()),
            _ => io.send(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": format!("method not found: {method}")}
            })),
        }
    }
}

/// Session modes as advertised by `@agentclientprotocol/claude-agent-acp`.
const MODES: &[(&str, &str)] = &[
    ("default", "Manual"),
    ("acceptEdits", "Accept Edits"),
    ("plan", "Plan Mode"),
    ("auto", "Auto"),
    ("bypassPermissions", "Bypass Permissions"),
];

/// `mode` is `None` when modes are not advertised.
fn handle_prompt(io: &mut Io, id: Value, params: &Value, mode: Option<&str>) {
    let session_id = params["sessionId"].as_str().unwrap_or("sess-mock");
    let raw = prompt_text(params);
    // pibot replays instructions on a fresh session. Commands are the new message.
    let text = user_command(&raw);

    if env::var("PIBOT_MOCK_FAIL").ok().as_deref() == Some("1") || text.starts_with("FAIL") {
        io.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32001, "message": "rate limit exceeded"}
        }));
        return;
    }

    if let Ok(path) = env::var("PIBOT_MOCK_CRASH_ONCE") {
        if !Path::new(&path).exists() {
            if let Some(parent) = Path::new(&path).parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::File::create(&path);
            std::process::exit(1);
        }
    }

    if let Ok(ms) = env::var("PIBOT_MOCK_SLEEP_MS") {
        if let Ok(ms) = ms.parse::<u64>() {
            thread::sleep(Duration::from_millis(ms));
        }
    }

    let mut prefix = String::new();
    // Like real agents, only the ask-first mode requests permission.
    let asks = matches!(mode, None | Some("default"));
    if asks && env::var("PIBOT_MOCK_PERMISSION").ok().as_deref() == Some("1") {
        let result = io.rpc(
            "session/request_permission",
            json!({
                "sessionId": session_id,
                "toolCall": {"toolCallId": "t1", "title": "read", "kind": "read"},
                "options": [
                    {"optionId": "reject", "name": "Reject", "kind": "reject_once"},
                    {"optionId": "allow", "name": "Allow", "kind": "allow_once"}
                ]
            }),
        );
        let option = result
            .ok()
            .and_then(|value| value["outcome"]["optionId"].as_str().map(str::to_string))
            .unwrap_or_else(|| "none".into());
        prefix = format!("permission:{option}\n");
    }

    let body = if text == "MODE" {
        format!("mode:{}", mode.unwrap_or("none"))
    } else if let Some(path) = text.strip_prefix("READ ") {
        match io.rpc(
            "fs/read_text_file",
            json!({"sessionId": session_id, "path": path.trim()}),
        ) {
            Ok(value) => format!("read:{}", value["content"].as_str().unwrap_or("")),
            Err(()) => "read-error".into(),
        }
    } else if let Some(rest) = text.strip_prefix("WRITE ") {
        let (path, content) = rest.split_once(' ').unwrap_or((rest, ""));
        match io.rpc(
            "fs/write_text_file",
            json!({"sessionId": session_id, "path": path, "content": content}),
        ) {
            Ok(_) => format!("wrote:{path}"),
            Err(()) => "write-error".into(),
        }
    } else if let Some(rest) = text.strip_prefix("HANDOFF ") {
        let (to, title) = rest.split_once(' ').unwrap_or((rest, "task"));
        format!("[[pibot:handoff to={to} title=\"{title}\"]]\nplease do this\n[[/pibot]]")
    } else {
        format!("ack: {text}")
    };

    io.send(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": format!("{prefix}{body}")}
            }
        }
    }));
    io.send(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {"stopReason": "end_turn"}
    }));
}

fn user_command(text: &str) -> &str {
    const MARK: &str = "Respond to this new message:\n";
    text.rfind(MARK)
        .map(|index| text[index + MARK.len()..].trim())
        .unwrap_or_else(|| text.trim())
}

fn prompt_text(params: &Value) -> String {
    params["prompt"]
        .as_array()
        .and_then(|blocks| {
            blocks.iter().find_map(|block| {
                block
                    .get("text")
                    .and_then(|text| text.as_str())
                    .map(str::to_string)
            })
        })
        .unwrap_or_default()
}
