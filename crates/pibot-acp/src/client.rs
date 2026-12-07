use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use pibot_core::sandbox_path;

const INIT_TIMEOUT: Duration = Duration::from_secs(30);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_FILE_BYTES: usize = 1024 * 1024;
/// How long a process group may ignore SIGTERM before the daemon sends SIGKILL.
const TERM_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Error)]
pub enum AcpError {
    #[error("{0}")]
    RateLimit(String),
    #[error("{0}")]
    Failed(String),
    #[error("{0}")]
    Cancelled(String),
    #[error("agent process exited: {0}")]
    Process(String),
}

impl AcpError {
    pub fn is_process(&self) -> bool {
        matches!(self, Self::Process(_))
    }
}

#[derive(Debug, Clone)]
pub struct SpawnSpec {
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub auto_approve: bool,
}

enum RpcMessage {
    Ok(Value),
    Err(Value),
    ProcessExit,
}

struct Inner {
    stdin: Mutex<Option<ChildStdin>>,
    pending: Mutex<HashMap<u64, oneshot::Sender<RpcMessage>>>,
    next_id: AtomicU64,
    chunks: Mutex<String>,
    session_id: Mutex<String>,
    workspace: PathBuf,
    auto_approve: bool,
    prompted: AtomicBool,
}

pub struct AcpClient {
    inner: Arc<Inner>,
    child: Mutex<Option<Child>>,
    reader: Mutex<Option<JoinHandle<()>>>,
    stderr_task: Mutex<Option<JoinHandle<()>>>,
}

impl AcpClient {
    pub async fn spawn(spec: SpawnSpec) -> Result<Arc<Self>, AcpError> {
        std::fs::create_dir_all(&spec.cwd).map_err(|e| AcpError::Failed(e.to_string()))?;
        let mut command = Command::new(&spec.command);
        command
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        // New process group so shutdown can signal the agent and every
        // grandchild that did not leave the group. PGID 0 means the child's pid.
        #[cfg(unix)]
        {
            command.process_group(0);
        }
        let mut child = command
            .spawn()
            .map_err(|e| AcpError::Process(format!("failed to spawn {}: {e}", spec.command)))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AcpError::Process("agent stdin missing".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AcpError::Process("agent stdout missing".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| AcpError::Process("agent stderr missing".into()))?;

        let inner = Arc::new(Inner {
            stdin: Mutex::new(Some(stdin)),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            chunks: Mutex::new(String::new()),
            session_id: Mutex::new(String::new()),
            workspace: spec.cwd.clone(),
            auto_approve: spec.auto_approve,
            prompted: AtomicBool::new(false),
        });
        let reader_inner = Arc::clone(&inner);
        let reader = tokio::spawn(async move { read_loop(reader_inner, stdout).await });
        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!(target: "pibot_acp::stderr", "{line}");
            }
        });
        let client = Arc::new(Self {
            inner,
            child: Mutex::new(Some(child)),
            reader: Mutex::new(Some(reader)),
            stderr_task: Mutex::new(Some(stderr_task)),
        });
        if let Err(err) = client.initialize().await {
            client.shutdown().await;
            return Err(err);
        }
        if let Err(err) = client.open_session().await {
            client.shutdown().await;
            return Err(err);
        }
        Ok(client)
    }

    pub fn is_fresh(&self) -> bool {
        !self.inner.prompted.load(Ordering::SeqCst)
    }

    pub async fn prompt(&self, text: &str) -> Result<String, AcpError> {
        let session_id = self.inner.session_id.lock().await.clone();
        if session_id.is_empty() {
            return Err(AcpError::Failed("session is not open".into()));
        }
        {
            self.inner.chunks.lock().await.clear();
        }
        let result = self
            .request(
                "session/prompt",
                json!({
                    "sessionId": session_id,
                    "prompt": [{"type": "text", "text": text}],
                }),
                PROMPT_TIMEOUT,
            )
            .await?;
        let stop = result
            .get("stopReason")
            .and_then(|v| v.as_str())
            .unwrap_or("end_turn");
        let text = self.inner.chunks.lock().await.clone();
        if stop == "cancelled" {
            return Err(AcpError::Cancelled(if text.is_empty() {
                "prompt cancelled".into()
            } else {
                text
            }));
        }
        self.inner.prompted.store(true, Ordering::SeqCst);
        if stop == "refusal" && text.is_empty() {
            return Ok("(agent refusal)".into());
        }
        Ok(text)
    }

    pub async fn cancel(&self) -> Result<(), AcpError> {
        let session_id = self.inner.session_id.lock().await.clone();
        if session_id.is_empty() {
            return Ok(());
        }
        self.write_value(&json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": {"sessionId": session_id}
        }))
        .await
    }

    pub async fn shutdown(&self) {
        {
            let mut stdin = self.inner.stdin.lock().await;
            stdin.take();
        }
        if let Some(mut child) = self.child.lock().await.take() {
            reap_child(&mut child).await;
        }
        if let Some(reader) = self.reader.lock().await.take() {
            reader.abort();
        }
        if let Some(task) = self.stderr_task.lock().await.take() {
            task.abort();
        }
    }

    async fn initialize(&self) -> Result<(), AcpError> {
        let result = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {
                        "fs": {"readTextFile": true, "writeTextFile": true},
                        "terminal": false
                    },
                    "clientInfo": {"name": "pibot", "version": env!("CARGO_PKG_VERSION")}
                }),
                INIT_TIMEOUT,
            )
            .await?;
        let version = result.get("protocolVersion").and_then(|v| v.as_i64());
        if version != Some(1) {
            return Err(AcpError::Failed(format!(
                "unsupported ACP protocol version: {version:?}"
            )));
        }
        Ok(())
    }

    async fn open_session(&self) -> Result<(), AcpError> {
        let cwd = self.inner.workspace.display().to_string();
        let result = self
            .request(
                "session/new",
                json!({
                    "cwd": cwd,
                    "mcpServers": [],
                }),
                INIT_TIMEOUT,
            )
            .await?;
        let session_id = result
            .get("sessionId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AcpError::Failed("session/new returned no sessionId".into()))?
            .to_string();
        *self.inner.session_id.lock().await = session_id.clone();
        if !self.inner.auto_approve {
            if let Some(modes) = result.get("modes").filter(|m| !m.is_null()) {
                self.enter_ask_first_mode(&session_id, modes).await;
            }
        }
        Ok(())
    }

    /// Agents such as claude-agent-acp start in a mode that never sends
    /// `session/request_permission`. Switch to the agent's ask-first mode so
    /// pibot's cancel-every-request policy actually applies. Never fatal.
    async fn enter_ask_first_mode(&self, session_id: &str, modes: &Value) {
        let Some(mode_id) = pick_ask_first_mode(modes) else {
            tracing::warn!(
                "agent advertises no ask-first session mode; it may run tools without permission prompts"
            );
            return;
        };
        if current_mode_id(modes) == Some(mode_id.as_str()) {
            tracing::info!(mode = %mode_id, "agent session already in ask-first mode");
            return;
        }
        match self
            .request(
                "session/set_mode",
                json!({"sessionId": session_id, "modeId": mode_id}),
                INIT_TIMEOUT,
            )
            .await
        {
            Ok(_) => tracing::info!(mode = %mode_id, "switched agent session to ask-first mode"),
            Err(err) => tracing::warn!(
                mode = %mode_id,
                "session/set_mode failed ({err}); agent may run tools without permission prompts"
            ),
        }
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        limit: Duration,
    ) -> Result<Value, AcpError> {
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.inner.pending.lock().await.insert(id, tx);
        if let Err(err) = self
            .write_value(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            }))
            .await
        {
            self.inner.pending.lock().await.remove(&id);
            return Err(err);
        }
        match timeout(limit, rx).await {
            Ok(Ok(RpcMessage::Ok(value))) => Ok(value),
            Ok(Ok(RpcMessage::Err(err))) => Err(error_from_value(&err)),
            Ok(Ok(RpcMessage::ProcessExit)) | Ok(Err(_)) => Err(AcpError::Process(format!(
                "{method} failed: process exited"
            ))),
            Err(_) => {
                self.inner.pending.lock().await.remove(&id);
                Err(AcpError::Failed(format!("{method} timed out")))
            }
        }
    }

    async fn write_value(&self, value: &Value) -> Result<(), AcpError> {
        let mut line =
            serde_json::to_vec(value).map_err(|e| AcpError::Failed(format!("encode: {e}")))?;
        line.push(b'\n');
        let mut stdin = self.inner.stdin.lock().await;
        let Some(stdin) = stdin.as_mut() else {
            return Err(AcpError::Process("stdin is closed".into()));
        };
        stdin
            .write_all(&line)
            .await
            .map_err(|e| AcpError::Process(format!("write stdin: {e}")))?;
        stdin
            .flush()
            .await
            .map_err(|e| AcpError::Process(format!("flush stdin: {e}")))?;
        Ok(())
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        if let Ok(mut reader) = self.reader.try_lock() {
            if let Some(reader) = reader.take() {
                reader.abort();
            }
        }
        if let Ok(mut task) = self.stderr_task.try_lock() {
            if let Some(task) = task.take() {
                task.abort();
            }
        }
        if let Ok(mut slot) = self.child.try_lock() {
            if let Some(child) = slot.take() {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        let mut child = child;
                        reap_child(&mut child).await;
                    });
                } else {
                    reap_child_blocking(child);
                }
            }
        }
    }
}

/// SIGTERM the agent's process group, then SIGKILL if it is still alive,
/// and always `wait` the direct child so it cannot stay a zombie.
async fn reap_child(child: &mut Child) {
    let pid = child.id();
    // If this future is cancelled, the guard SIGKILLs the group. A finished
    // reap disarms it so a reused pid is not signaled later.
    let mut guard = GroupKill::arm(pid);
    signal_group(pid, GroupSignal::Term);
    let reaped = wait_for_exit(child, TERM_GRACE).await;
    if !reaped || group_alive(pid) {
        signal_group(pid, GroupSignal::Kill);
        if !reaped {
            let _ = child.start_kill();
            let exited = wait_for_exit(child, Duration::from_secs(5)).await;
            if !exited {
                let _ = child.wait().await;
            }
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while group_alive(pid) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    if !group_alive(pid) {
        guard.disarm();
    }
}

async fn wait_for_exit(child: &mut Child, limit: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return true,
            Ok(None) => {
                if tokio::time::Instant::now() >= deadline {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
}

fn reap_child_blocking(mut child: Child) {
    let pid = child.id();
    signal_group(pid, GroupSignal::Term);
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => break,
            Ok(None) if start.elapsed() >= TERM_GRACE => break,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let reaped = child.try_wait().ok().flatten().is_some();
    if !reaped || group_alive(pid) {
        signal_group(pid, GroupSignal::Kill);
        let _ = child.start_kill();
    }
    std::thread::spawn(move || loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => break,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    });
}

enum GroupSignal {
    Term,
    Kill,
}

struct GroupKill {
    pid: Option<u32>,
}

impl GroupKill {
    fn arm(pid: Option<u32>) -> Self {
        Self { pid }
    }

    fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for GroupKill {
    fn drop(&mut self) {
        signal_group(self.pid, GroupSignal::Kill);
    }
}

fn signal_group(pid: Option<u32>, signal: GroupSignal) {
    #[cfg(unix)]
    {
        let Some(pid) = pid else {
            return;
        };
        let Ok(raw) = i32::try_from(pid) else {
            return;
        };
        let Some(pid) = rustix::process::Pid::from_raw(raw) else {
            return;
        };
        let signal = match signal {
            GroupSignal::Term => rustix::process::Signal::Term,
            GroupSignal::Kill => rustix::process::Signal::Kill,
        };
        let _ = rustix::process::kill_process_group(pid, signal);
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, signal);
    }
}

fn group_alive(pid: Option<u32>) -> bool {
    #[cfg(unix)]
    {
        let Some(pid) = pid else {
            return false;
        };
        let Ok(raw) = i32::try_from(pid) else {
            return false;
        };
        let Some(pid) = rustix::process::Pid::from_raw(raw) else {
            return false;
        };
        rustix::process::test_kill_process_group(pid).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

async fn read_loop(inner: Arc<Inner>, stdout: tokio::process::ChildStdout) {
    let mut reader = BufReader::new(stdout);
    loop {
        let line = match read_line(&mut reader).await {
            Ok(Some(line)) => line,
            Ok(None) | Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!(error = %err, "ignoring non-JSON ACP stdout");
                continue;
            }
        };
        if value.get("method").is_some() {
            if value.get("id").is_some() {
                let response = dispatch_request(&inner, &value).await;
                if inner_write(&inner, &response).await.is_err() {
                    break;
                }
            } else {
                handle_notification(&inner, &value).await;
            }
        } else if let Some(id) = value.get("id").and_then(|id| id.as_u64()) {
            let message = if let Some(err) = value.get("error") {
                RpcMessage::Err(err.clone())
            } else {
                RpcMessage::Ok(value.get("result").cloned().unwrap_or(Value::Null))
            };
            if let Some(tx) = inner.pending.lock().await.remove(&id) {
                let _ = tx.send(message);
            }
        }
    }
    let pending = inner.pending.lock().await.drain().collect::<Vec<_>>();
    for (_, tx) in pending {
        let _ = tx.send(RpcMessage::ProcessExit);
    }
}

async fn inner_write(inner: &Inner, value: &Value) -> Result<(), AcpError> {
    let mut line = serde_json::to_vec(value).map_err(|e| AcpError::Failed(e.to_string()))?;
    line.push(b'\n');
    let mut stdin = inner.stdin.lock().await;
    let Some(stdin) = stdin.as_mut() else {
        return Err(AcpError::Process("stdin is closed".into()));
    };
    stdin
        .write_all(&line)
        .await
        .map_err(|e| AcpError::Process(e.to_string()))?;
    stdin
        .flush()
        .await
        .map_err(|e| AcpError::Process(e.to_string()))?;
    Ok(())
}

async fn dispatch_request(inner: &Inner, value: &Value) -> Value {
    let id = value.get("id").cloned().unwrap_or(Value::Null);
    let method = value.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = value.get("params").cloned().unwrap_or(Value::Null);
    match handle_agent_request(inner, method, &params).await {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, message)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": code, "message": message}
        }),
    }
}

async fn handle_agent_request(
    inner: &Inner,
    method: &str,
    params: &Value,
) -> Result<Value, (i64, String)> {
    match method {
        "fs/read_text_file" => {
            let path = params
                .get("path")
                .and_then(|p| p.as_str())
                .ok_or((-32602, "path is required".to_string()))?;
            let full = sandbox_path(&inner.workspace, path).map_err(|e| (-32000, e.to_string()))?;
            let bytes = tokio::fs::read(&full)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            if bytes.len() > MAX_FILE_BYTES {
                return Err((-32000, "file is too large".into()));
            }
            let content = String::from_utf8(bytes)
                .map_err(|_| (-32000, "file is not UTF-8 text".to_string()))?;
            Ok(json!({"content": content}))
        }
        "fs/write_text_file" => {
            let path = params
                .get("path")
                .and_then(|p| p.as_str())
                .ok_or((-32602, "path is required".to_string()))?;
            let content = params
                .get("content")
                .and_then(|c| c.as_str())
                .ok_or((-32602, "content is required".to_string()))?;
            if content.len() > MAX_FILE_BYTES {
                return Err((-32000, "content is too large".into()));
            }
            let full = sandbox_path(&inner.workspace, path).map_err(|e| (-32000, e.to_string()))?;
            if let Some(parent) = full.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|e| (-32000, e.to_string()))?;
            }
            tokio::fs::write(&full, content)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(json!({}))
        }
        "session/request_permission" => Ok(permission_outcome(inner.auto_approve, params)),
        _ => Err((-32601, format!("method not found: {method}"))),
    }
}

fn permission_outcome(auto_approve: bool, params: &Value) -> Value {
    if !auto_approve {
        return json!({"outcome": {"outcome": "cancelled"}});
    }
    let chosen = params
        .get("options")
        .and_then(|v| v.as_array())
        .and_then(|options| {
            options
                .iter()
                .find(|option| {
                    option
                        .get("kind")
                        .and_then(|k| k.as_str())
                        .unwrap_or("")
                        .starts_with("allow")
                })
                .or_else(|| options.first())
                .and_then(|option| option.get("optionId").and_then(|id| id.as_str()))
                .map(str::to_string)
        });
    match chosen {
        Some(option_id) => json!({"outcome": {"outcome": "selected", "optionId": option_id}}),
        None => json!({"outcome": {"outcome": "cancelled"}}),
    }
}

/// Ids/names (lowercase) of modes that ask before running tools.
const ASK_FIRST_MODES: &[&str] = &[
    "ask",
    "manual",
    "default",
    "ask-before-edits",
    "ask_before_edits",
    "always-ask",
];
/// Substrings that mark a mode as skipping or loosening permission prompts.
const PERMISSIVE_MARKERS: &[&str] = &["auto", "bypass", "yolo", "accept", "full", "dont"];

/// Choose the most restrictive ask-first mode from an ACP `SessionModeState`
/// (`{currentModeId, availableModes: [{id, name, description?}]}`).
/// Prefers the id `default`; returns `None` when nothing suitable is offered.
fn pick_ask_first_mode(modes: &Value) -> Option<String> {
    let available = modes.get("availableModes")?.as_array()?;
    let candidates: Vec<(String, String)> = available
        .iter()
        .filter_map(|mode| {
            let id = mode.get("id")?.as_str()?.to_string();
            let name = mode.get("name").and_then(|n| n.as_str()).unwrap_or("");
            Some((id, name.to_ascii_lowercase()))
        })
        .filter(|(id, name)| {
            let id = id.to_ascii_lowercase();
            !PERMISSIVE_MARKERS
                .iter()
                .any(|bad| id.contains(bad) || name.contains(bad))
        })
        .collect();
    candidates
        .iter()
        .find(|(id, _)| id == "default")
        .or_else(|| {
            candidates.iter().find(|(id, name)| {
                let id = id.to_ascii_lowercase();
                ASK_FIRST_MODES.contains(&id.as_str()) || ASK_FIRST_MODES.contains(&name.as_str())
            })
        })
        .map(|(id, _)| id.clone())
}

fn current_mode_id(modes: &Value) -> Option<&str> {
    modes.get("currentModeId").and_then(|v| v.as_str())
}

async fn handle_notification(inner: &Inner, value: &Value) {
    if value.get("method").and_then(|m| m.as_str()) != Some("session/update") {
        return;
    }
    if let Some(piece) = extract_chunk(value.get("params").unwrap_or(&Value::Null)) {
        inner.chunks.lock().await.push_str(&piece);
    }
}

fn extract_chunk(params: &Value) -> Option<String> {
    let update = params.get("update")?;
    let kind = update.get("sessionUpdate").and_then(|v| v.as_str())?;
    match kind {
        "agent_message_chunk" | "user_message_chunk" => content_text(update.get("content")?),
        "tool_call" => {
            let title = update
                .get("title")
                .and_then(|t| t.as_str())
                .unwrap_or("tool");
            Some(format!("[tool {title}]\n"))
        }
        _ => None,
    }
}

fn content_text(content: &Value) -> Option<String> {
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    content
        .get("text")
        .and_then(|t| t.as_str())
        .map(str::to_string)
}

pub fn classify_agent_error(code: i64, message: &str) -> AcpError {
    let lower = message.to_ascii_lowercase();
    if code == -32001
        || lower.contains("rate limit")
        || lower.contains("too many requests")
        || lower.contains("429")
    {
        AcpError::RateLimit(message.to_string())
    } else {
        AcpError::Failed(message.to_string())
    }
}

fn error_from_value(err: &Value) -> AcpError {
    let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
    let message = err
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("agent error");
    classify_agent_error(code, message)
}

async fn read_line<R>(reader: &mut R) -> std::io::Result<Option<String>>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    let mut buf = Vec::new();
    let n = reader.read_until(b'\n', &mut buf).await?;
    if n == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_rate_limits() {
        assert!(matches!(
            classify_agent_error(-32001, "slow down"),
            AcpError::RateLimit(_)
        ));
        assert!(matches!(
            classify_agent_error(-32603, "Rate Limit exceeded"),
            AcpError::RateLimit(_)
        ));
        assert!(matches!(
            classify_agent_error(-32603, "disk full"),
            AcpError::Failed(_)
        ));
    }

    #[test]
    fn auto_approve_picks_allow() {
        let params = json!({
            "options": [
                {"optionId": "reject", "kind": "reject_once"},
                {"optionId": "allow", "kind": "allow_once"}
            ]
        });
        let outcome = permission_outcome(true, &params);
        assert_eq!(outcome["outcome"]["optionId"], "allow");
        assert_eq!(
            permission_outcome(false, &params)["outcome"]["outcome"],
            "cancelled"
        );
    }

    fn claude_agent_modes(current: &str) -> Value {
        json!({
            "currentModeId": current,
            "availableModes": [
                {"id": "default", "name": "Manual", "description": "Ask before tools"},
                {"id": "acceptEdits", "name": "Accept Edits"},
                {"id": "plan", "name": "Plan Mode"},
                {"id": "auto", "name": "Auto"},
                {"id": "bypassPermissions", "name": "Bypass Permissions"}
            ]
        })
    }

    #[test]
    fn picks_default_from_claude_agent_modes() {
        let modes = claude_agent_modes("auto");
        assert_eq!(pick_ask_first_mode(&modes).as_deref(), Some("default"));
        assert_ne!(current_mode_id(&modes), Some("default"));
    }

    #[test]
    fn permissive_only_modes_pick_nothing() {
        let modes = json!({
            "currentModeId": "auto",
            "availableModes": [
                {"id": "auto", "name": "Auto"},
                {"id": "bypassPermissions", "name": "Bypass Permissions"},
                {"id": "x", "name": "Default (yolo)"}
            ]
        });
        assert_eq!(pick_ask_first_mode(&modes), None);
    }

    #[test]
    fn matches_ask_first_mode_by_name() {
        let modes = json!({
            "currentModeId": "code",
            "availableModes": [
                {"id": "code", "name": "Full Access"},
                {"id": "m1", "name": "Ask"}
            ]
        });
        assert_eq!(pick_ask_first_mode(&modes).as_deref(), Some("m1"));
    }

    #[test]
    fn already_in_default_needs_no_switch() {
        let modes = claude_agent_modes("default");
        let picked = pick_ask_first_mode(&modes);
        assert_eq!(picked.as_deref(), current_mode_id(&modes));
    }

    #[test]
    fn missing_or_malformed_modes_pick_nothing() {
        assert_eq!(pick_ask_first_mode(&Value::Null), None);
        assert_eq!(pick_ask_first_mode(&json!({})), None);
        assert_eq!(
            pick_ask_first_mode(&json!({"availableModes": "default"})),
            None
        );
        assert_eq!(
            pick_ask_first_mode(&json!({"availableModes": [{"name": "default"}, 7]})),
            None
        );
    }

    #[cfg(unix)]
    fn process_alive(pid: u32) -> bool {
        let Ok(raw) = i32::try_from(pid) else {
            return false;
        };
        let Some(pid) = rustix::process::Pid::from_raw(raw) else {
            return false;
        };
        rustix::process::test_kill_process(pid).is_ok()
    }

    #[cfg(unix)]
    async fn wait_for_pidfile(path: &std::path::Path) -> u32 {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    if pid > 0 {
                        return pid;
                    }
                }
            }
            if tokio::time::Instant::now() >= deadline {
                panic!("pid file was not written: {}", path.display());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_spawn_kills_the_process_group_and_reaps() {
        let dir = std::env::temp_dir().join(format!(
            "pibot-reap-fast-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let child_file = dir.join("child.pid");
        let grand_file = dir.join("grand.pid");
        let script = format!(
            "echo $$ > '{}'; sleep 300 >/dev/null 2>&1 & echo $! > '{}'; exit 0",
            child_file.display(),
            grand_file.display()
        );
        assert!(
            AcpClient::spawn(SpawnSpec {
                command: "sh".into(),
                args: vec!["-c".into(), script],
                env: vec![],
                cwd: dir.clone(),
                auto_approve: false,
            })
            .await
            .is_err(),
            "shell is not an ACP agent"
        );
        let child_pid = std::fs::read_to_string(&child_file)
            .unwrap()
            .trim()
            .parse::<u32>()
            .unwrap();
        let grand_pid = std::fs::read_to_string(&grand_file)
            .unwrap()
            .trim()
            .parse::<u32>()
            .unwrap();
        assert!(
            !process_alive(child_pid),
            "child {child_pid} was not reaped"
        );
        assert!(
            !process_alive(grand_pid),
            "grandchild {grand_pid} survived the process group"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reap_sigkills_a_group_that_ignores_sigterm() {
        let dir = std::env::temp_dir().join(format!(
            "pibot-reap-kill-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let child_file = dir.join("child.pid");
        let grand_file = dir.join("grand.pid");
        let script = format!(
            "echo $$ > '{child}'; trap '' TERM; sh -c 'trap \"\" TERM; echo $$ > \"{grand}\"; while true; do sleep 30; done' >/dev/null 2>&1 & while true; do sleep 30; done",
            child = child_file.display(),
            grand = grand_file.display()
        );
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(&script)
            .process_group(0)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn shell");
        let child_pid = wait_for_pidfile(&child_file).await;
        let grand_pid = wait_for_pidfile(&grand_file).await;
        reap_child(&mut child).await;
        assert!(!process_alive(child_pid), "child {child_pid} still alive");
        assert!(
            !process_alive(grand_pid),
            "grandchild {grand_pid} ignored SIGKILL"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
