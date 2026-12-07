use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures::StreamExt;

use pibot_daemon::{build_state, router, RuntimeConfig};
use serde_json::{json, Value};

fn mock_bin() -> String {
    if let Ok(path) = std::env::var("CARGO_BIN_EXE_mock_acp_agent") {
        if PathBuf::from(&path).is_file() {
            return path;
        }
    }
    let mut dir = std::env::current_exe().expect("current_exe");
    loop {
        let candidate = dir.join("mock-acp-agent");
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
        if !dir.pop() {
            break;
        }
    }
    panic!("mock-acp-agent was not built next to the test binary");
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for TempDir {
    type Target = std::path::Path;
    fn deref(&self) -> &std::path::Path {
        &self.0
    }
}

impl AsRef<std::path::Path> for TempDir {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

fn temp_dir(label: &str) -> TempDir {
    static N: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "pibot-suite-{}-{}-{}",
        label,
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).unwrap();
    TempDir(path)
}

fn acp(env: &[(&str, &str)]) -> Value {
    let mut map = serde_json::Map::new();
    for (key, value) in env {
        map.insert((*key).to_string(), json!(value));
    }
    json!({
        "kind": "acp",
        "command": mock_bin(),
        "args": [],
        "env": map,
    })
}

async fn boot(dir: &std::path::Path, max_concurrent: usize) -> String {
    let mut config = RuntimeConfig::ephemeral(dir.to_path_buf());
    config.max_concurrent_agents = max_concurrent;
    // Functional tests opt out of the default token. Auth tests leave this false.
    config.insecure = true;
    boot_config(config).await
}

async fn boot_config(config: RuntimeConfig) -> String {
    let state = build_state(config).await.expect("state");
    let app = router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Err(err) = axum::serve(listener, app).await {
            eprintln!("server stopped: {err}");
        }
    });
    format!("http://{addr}")
}

async fn request(method: &str, url: &str, body: Option<Value>) -> (u16, Value) {
    request_as(method, url, body, None, None).await
}

async fn request_as(
    method: &str,
    url: &str,
    body: Option<Value>,
    token: Option<&str>,
    host: Option<&str>,
) -> (u16, Value) {
    let client = reqwest::Client::new();
    let mut req = client.request(method.parse().unwrap(), url);
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    if let Some(host) = host {
        req = req.header("host", host);
    }
    if let Some(body) = body {
        req = req.json(&body);
    }
    let response = req.send().await.unwrap();
    let status = response.status().as_u16();
    if status == 204 {
        return (status, Value::Null);
    }
    let text = response.text().await.unwrap();
    if text.is_empty() {
        return (status, Value::Null);
    }
    let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
    (status, value)
}

async fn add_agent(base: &str, name: &str, role: &str, backend: Value, fallback: Option<Value>) {
    let (status, body) = request(
        "POST",
        &format!("{base}/api/agents"),
        Some(json!({
            "name": name,
            "role": role,
            "backend": backend,
            "fallback": fallback,
        })),
    )
    .await;
    assert_eq!(status, 201, "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ui_health_and_echo() {
    let dir = temp_dir("echo");
    let base = boot(&dir, 2).await;
    let (status, health) = request("GET", &format!("{base}/api/health"), None).await;
    assert_eq!(status, 200);
    assert_eq!(health["ok"], true);
    assert_eq!(health["max_concurrent_agents"], 2);

    let html = reqwest::get(format!("{base}/")).await.unwrap();
    assert!(html.status().is_success());
    let page = html.text().await.unwrap();
    assert!(page.contains("pibot"));
    assert!(page.contains("EventSource"));

    add_agent(&base, "coder", "write rust", acp(&[]), None).await;
    let (status, reply) = request(
        "POST",
        &format!("{base}/api/agents/coder/messages"),
        Some(json!({"text": "hello pi"})),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    let text = reply["reply"].as_str().unwrap();
    assert!(text.contains("ack:"), "{text}");
    assert!(text.contains("hello pi"), "{text}");
    assert!(reply["backend"].as_str().unwrap().starts_with("acp:"));

    let (status, messages) =
        request("GET", &format!("{base}/api/agents/coder/messages"), None).await;
    assert_eq!(status, 200);
    assert!(messages.as_array().unwrap().len() >= 2);

    let (status, _) = request("POST", &format!("{base}/api/agents/coder/cancel"), None).await;
    assert_eq!(status, 200);
    let (status, _) = request("DELETE", &format!("{base}/api/agents/coder"), None).await;
    assert_eq!(status, 204);
    let (status, _) = request("GET", &format!("{base}/api/agents/coder"), None).await;
    assert_eq!(status, 404);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rate_limit_switches_to_fallback_and_keeps_workspace() {
    let dir = temp_dir("fallback");
    let base = boot(&dir, 2).await;
    add_agent(
        &base,
        "coder",
        "write rust",
        acp(&[("PIBOT_MOCK_FAIL", "1")]),
        Some(acp(&[])),
    )
    .await;
    let (status, reply) = request(
        "POST",
        &format!("{base}/api/agents/coder/messages"),
        Some(json!({"text": "still there"})),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    assert!(reply["reply"].as_str().unwrap().contains("still there"));
    let (status, agent) = request("GET", &format!("{base}/api/agents/coder"), None).await;
    assert_eq!(status, 200);
    assert_eq!(agent["active_slot"], "fallback");
    assert!(agent["active_backend"]
        .as_str()
        .unwrap()
        .starts_with("acp:"));
    let (status, logs) = request("GET", &format!("{base}/api/logs?limit=50"), None).await;
    assert_eq!(status, 200);
    let logs = logs.as_array().unwrap();
    assert!(logs.iter().any(|event| event["kind"] == "backend.fallback"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn handoff_share_and_crash_restart() {
    let dir = temp_dir("team");
    let base = boot(&dir, 2).await;
    add_agent(&base, "alice", "planner", acp(&[]), None).await;
    add_agent(&base, "bob", "worker", acp(&[]), None).await;

    let (status, alice) = request("GET", &format!("{base}/api/agents/alice"), None).await;
    assert_eq!(status, 200);
    let alice_ws = PathBuf::from(alice["workspace"].as_str().unwrap());
    std::fs::write(alice_ws.join("notes.txt"), "shared-notes").unwrap();
    let (status, _) = request(
        "POST",
        &format!("{base}/api/agents/alice/share"),
        Some(json!({"to": "bob", "path": "notes.txt"})),
    )
    .await;
    assert_eq!(status, 200);
    let (status, bob) = request("GET", &format!("{base}/api/agents/bob"), None).await;
    assert_eq!(status, 200);
    let bob_ws = PathBuf::from(bob["workspace"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(bob_ws.join("notes.txt")).unwrap(),
        "shared-notes"
    );

    let (status, reply) = request(
        "POST",
        &format!("{base}/api/agents/alice/messages"),
        Some(json!({"text": "HANDOFF bob Check the notes"})),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    assert!(reply["reply"].as_str().unwrap().contains("[[pibot:handoff"));
    let (status, tasks) = request("GET", &format!("{base}/api/tasks"), None).await;
    assert_eq!(status, 200);
    let tasks = tasks.as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["assignee"], "bob");
    assert_eq!(tasks[0]["status"], "done");
    let (status, bob_messages) =
        request("GET", &format!("{base}/api/agents/bob/messages"), None).await;
    assert_eq!(status, 200);
    let blob = bob_messages.to_string();
    assert!(blob.contains("please do this"), "{blob}");

    let crash = dir.join("crashed");
    add_agent(
        &base,
        "fragile",
        "sometimes dies",
        acp(&[("PIBOT_MOCK_CRASH_ONCE", crash.to_str().unwrap())]),
        None,
    )
    .await;
    let (status, reply) = request(
        "POST",
        &format!("{base}/api/agents/fragile/messages"),
        Some(json!({"text": "after crash"})),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    assert!(reply["reply"].as_str().unwrap().contains("after crash"));
    assert!(crash.exists());
    let (_, logs) = request("GET", &format!("{base}/api/logs?limit=80"), None).await;
    assert!(logs
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["kind"] == "backend.restart"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn filesystem_permission_and_sandbox() {
    let dir = temp_dir("fs");
    let base = boot(&dir, 2).await;
    add_agent(
        &base,
        "coder",
        "files",
        acp(&[("PIBOT_MOCK_PERMISSION", "1")]),
        None,
    )
    .await;
    let (status, agent) = request("GET", &format!("{base}/api/agents/coder"), None).await;
    assert_eq!(status, 200);
    let workspace = PathBuf::from(agent["workspace"].as_str().unwrap());
    std::fs::write(workspace.join("notes.txt"), "pineapples").unwrap();

    let (status, reply) = request(
        "POST",
        &format!("{base}/api/agents/coder/messages"),
        Some(json!({"text": "READ notes.txt"})),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    let text = reply["reply"].as_str().unwrap();
    assert!(text.contains("permission:allow"), "{text}");
    assert!(text.contains("read:pineapples"), "{text}");

    let (status, reply) = request(
        "POST",
        &format!("{base}/api/agents/coder/messages"),
        Some(json!({"text": "WRITE out.txt saved-by-agent"})),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    assert!(reply["reply"].as_str().unwrap().contains("wrote:out.txt"));
    assert_eq!(
        std::fs::read_to_string(workspace.join("out.txt")).unwrap(),
        "saved-by-agent"
    );

    let (status, reply) = request(
        "POST",
        &format!("{base}/api/agents/coder/messages"),
        Some(json!({"text": "READ /etc/passwd"})),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    let text = reply["reply"].as_str().unwrap();
    assert!(text.contains("read-error"), "{text}");
    assert!(!text.contains("root:"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

async fn reply_text(base: &str, agent: &str, text: &str) -> String {
    let (status, reply) = request(
        "POST",
        &format!("{base}/api/agents/{agent}/messages"),
        Some(json!({"text": text})),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    reply["reply"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manual_permissions_switch_agent_to_ask_first_mode() {
    let dir = temp_dir("modes-ask");
    let mut config = RuntimeConfig::ephemeral(dir.to_path_buf());
    config.auto_approve_permissions = false;
    config.insecure = true;
    let base = boot_config(config).await;
    let env = [("PIBOT_MOCK_MODES", "1"), ("PIBOT_MOCK_PERMISSION", "1")];
    add_agent(&base, "coder", "files", acp(&env), None).await;

    let text = reply_text(&base, "coder", "MODE").await;
    assert!(text.contains("mode:default"), "{text}");
    // In mode `default` the agent asks first, and pibot cancels the request.
    let text = reply_text(&base, "coder", "WRITE out.txt hi").await;
    assert!(text.contains("permission:none"), "{text}");

    // Agents without modes are unchanged: no mode, request still cancelled.
    add_agent(
        &base,
        "plain",
        "files",
        acp(&[("PIBOT_MOCK_PERMISSION", "1")]),
        None,
    )
    .await;
    let text = reply_text(&base, "plain", "MODE").await;
    assert!(text.contains("permission:none"), "{text}");
    assert!(text.contains("mode:none"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_approve_leaves_agent_mode_alone() {
    let dir = temp_dir("modes-auto");
    let base = boot(&dir, 2).await;
    let env = [("PIBOT_MOCK_MODES", "1"), ("PIBOT_MOCK_PERMISSION", "1")];
    add_agent(&base, "coder", "files", acp(&env), None).await;

    let text = reply_text(&base, "coder", "MODE").await;
    assert!(text.contains("mode:auto"), "{text}");
    // Mode `auto` never asks, so no permission prefix at all.
    let text = reply_text(&base, "coder", "WRITE out.txt hi").await;
    assert!(!text.contains("permission:"), "{text}");
    assert!(text.contains("wrote:out.txt"), "{text}");

    add_agent(&base, "plain", "echo", acp(&[]), None).await;
    let text = reply_text(&base, "plain", "MODE").await;
    assert!(text.contains("mode:none"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn openai_backend_and_rate_limit_fallback() {
    let dir = temp_dir("openai");
    let base = boot(&dir, 2).await;

    let ok_app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(|| async {
            axum::Json(json!({
                "choices": [{"message": {"role": "assistant", "content": "ollama-ok"}}]
            }))
        }),
    );
    let ok_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ok_addr = ok_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(ok_listener, ok_app).await;
    });

    add_agent(
        &base,
        "local",
        "local model",
        json!({
            "kind": "openai",
            "base_url": format!("http://{ok_addr}/v1"),
            "model": "qwen",
        }),
        None,
    )
    .await;
    let (status, reply) = request(
        "POST",
        &format!("{base}/api/agents/local/messages"),
        Some(json!({"text": "ping"})),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["reply"], "ollama-ok");
    assert_eq!(reply["backend"], "openai:qwen");

    let limited = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(|| async {
            (
                axum::http::StatusCode::TOO_MANY_REQUESTS,
                axum::Json(json!({
                    "error": {"message": "rate limit exceeded", "code": "rate_limit_exceeded"}
                })),
            )
        }),
    );
    let limited_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let limited_addr = limited_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(limited_listener, limited).await;
    });
    add_agent(
        &base,
        "hybrid",
        "try local first",
        json!({
            "kind": "openai",
            "base_url": format!("http://{limited_addr}/v1"),
            "model": "busy",
        }),
        Some(acp(&[])),
    )
    .await;
    let (status, reply) = request(
        "POST",
        &format!("{base}/api/agents/hybrid/messages"),
        Some(json!({"text": "use the backup"})),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    assert!(reply["reply"].as_str().unwrap().contains("use the backup"));
    let (_, agent) = request("GET", &format!("{base}/api/agents/hybrid"), None).await;
    assert_eq!(agent["active_slot"], "fallback");
    assert_eq!(agent["backend"], "openai:busy");
    assert!(agent["active_backend"]
        .as_str()
        .unwrap()
        .starts_with("acp:"));
    let (status, reset) = request(
        "POST",
        &format!("{base}/api/agents/hybrid/reset-backend"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{reset}");
    assert_eq!(reset["active_slot"], "primary");
    assert_eq!(reset["active_backend"], "openai:busy");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sse_and_websocket_emit_events() {
    let dir = temp_dir("events");
    let base = boot(&dir, 2).await;
    let client = reqwest::Client::new();
    let sse = client
        .get(format!("{base}/api/events"))
        .send()
        .await
        .unwrap();
    let content_type = sse
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        content_type.starts_with("text/event-stream"),
        "{content_type}"
    );
    drop(sse);

    let ws_url = base.replacen("http", "ws", 1) + "/ws";
    let (mut socket, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("websocket");
    tokio::time::sleep(Duration::from_millis(50)).await;
    add_agent(&base, "coder", "write rust", acp(&[]), None).await;
    let frame = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await
        .expect("timed out waiting for a websocket event")
        .expect("socket closed")
        .expect("websocket error");
    let text = frame.to_text().unwrap();
    assert!(text.contains("agent.added"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn token_and_host_guard_block_unauthenticated_and_rebind() {
    let dir = temp_dir("auth");
    let mut config = RuntimeConfig::ephemeral(dir.to_path_buf());
    config.token = Some("s3cret".into());
    config.insecure = false;
    config.allowed_hosts = vec!["pi.local".into()];
    let base = boot_config(config).await;
    let (status, _) = request("GET", &format!("{base}/api/health"), None).await;
    assert_eq!(status, 401);
    let (status, _) = request("GET", &format!("{base}/"), None).await;
    assert_eq!(status, 401);
    let (status, _) = request("GET", &format!("{base}/api/events"), None).await;
    assert_eq!(status, 401);
    let (status, _) = request("GET", &format!("{base}/favicon.ico"), None).await;
    assert_eq!(status, 401);
    let ws_url = base.replacen("http", "ws", 1) + "/ws";
    let ws_error = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect_err("websocket without a token");
    let ws_error = ws_error.to_string();
    assert!(
        ws_error.contains("401") || ws_error.to_ascii_lowercase().contains("unauthorized"),
        "{ws_error}"
    );
    let (status, health) = request_as(
        "GET",
        &format!("{base}/api/health"),
        None,
        Some("s3cret"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{health}");
    assert_eq!(health["ok"], true);
    let (status, denied) = request_as(
        "GET",
        &format!("{base}/api/health"),
        None,
        Some("s3cret"),
        Some("evil.example"),
    )
    .await;
    assert_eq!(status, 421, "{denied}");
    let page = reqwest::get(format!("{base}/?access_token=s3cret"))
        .await
        .unwrap();
    assert!(page.status().is_success());
    let cookie = page
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(cookie.contains("pibot_token=s3cret"));
    assert!(cookie.to_ascii_lowercase().contains("httponly"));
    let authed = reqwest::Client::new()
        .get(format!("{base}/api/events?access_token=s3cret"))
        .send()
        .await
        .unwrap();
    assert_eq!(authed.status(), 200);
    assert!(authed
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("text/event-stream"));
    let via_cookie = reqwest::Client::new()
        .get(format!("{base}/api/health"))
        .header("cookie", "pibot_token=s3cret")
        .send()
        .await
        .unwrap();
    assert_eq!(via_cookie.status(), 200);
    let ws_ok = base.replacen("http", "ws", 1) + "/ws?access_token=s3cret";
    tokio_tungstenite::connect_async(&ws_ok)
        .await
        .expect("websocket with access_token");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn insecure_opt_out_skips_the_token_and_keeps_the_host_check() {
    let dir = temp_dir("insecure");
    let mut config = RuntimeConfig::ephemeral(dir.to_path_buf());
    config.insecure = true;
    config.token = None;
    let base = boot_config(config).await;
    let (status, health) = request("GET", &format!("{base}/api/health"), None).await;
    assert_eq!(status, 200, "{health}");
    let (status, denied) = request_as(
        "GET",
        &format!("{base}/api/health"),
        None,
        None,
        Some("evil.example"),
    )
    .await;
    assert_eq!(status, 421, "{denied}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspace_rejects_system_dirs_and_parent_segments() {
    let dir = temp_dir("ws");
    let base = boot(&dir, 2).await;
    let (status, body) = request(
        "POST",
        &format!("{base}/api/agents"),
        Some(json!({
            "name": "coder",
            "role": "files",
            "workspace": "/etc",
            "backend": acp(&[]),
        })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    let (status, body) = request(
        "POST",
        &format!("{base}/api/agents"),
        Some(json!({
            "name": "coder",
            "role": "files",
            "workspace": "../outside",
            "backend": acp(&[]),
        })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    let (status, created) = request(
        "POST",
        &format!("{base}/api/agents"),
        Some(json!({
            "name": "coder",
            "role": "files",
            "workspace": "safe",
            "backend": acp(&[]),
        })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let workspace = created["workspace"].as_str().unwrap();
    assert!(workspace.contains("/workspaces/safe"), "{workspace}");
    assert!(!workspace.contains(".."), "{workspace}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn xai_compatible_backend_sends_model_and_env_api_key() {
    let dir = temp_dir("xai");
    let base = boot(&dir, 2).await;
    let seen = std::sync::Arc::new(tokio::sync::Mutex::new(Value::Null));
    let seen_auth = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
    let body_slot = seen.clone();
    let auth_slot = seen_auth.clone();
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
                let body_slot = body_slot.clone();
                let auth_slot = auth_slot.clone();
                async move {
                    *body_slot.lock().await = body.clone();
                    if let Some(value) = headers.get(axum::http::header::AUTHORIZATION) {
                        *auth_slot.lock().await = value.to_str().unwrap_or("").to_string();
                    }
                    axum::Json(json!({
                        "choices": [{"message": {"role": "assistant", "content": "grok-ok"}}]
                    }))
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    std::env::set_var("XAI_API_KEY", "test-xai-key");
    add_agent(
        &base,
        "grok",
        "You are Grok.",
        json!({
            "kind": "openai",
            "base_url": format!("http://{addr}/v1"),
            "model": "grok-4-fast",
            "api_key_env": "XAI_API_KEY",
        }),
        None,
    )
    .await;
    let (status, reply) = request(
        "POST",
        &format!("{base}/api/agents/grok/messages"),
        Some(json!({"text": "hello grok"})),
    )
    .await;
    std::env::remove_var("XAI_API_KEY");
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["reply"], "grok-ok");
    assert_eq!(reply["backend"], "openai:grok-4-fast");
    let captured = seen.lock().await.clone();
    assert_eq!(captured["model"], "grok-4-fast");
    assert_eq!(seen_auth.lock().await.as_str(), "Bearer test-xai-key");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retired_agent_processes_are_not_zombies() {
    let dir = temp_dir("reap");
    let base = boot(&dir, 2).await;
    add_agent(&base, "coder", "write rust", acp(&[]), None).await;
    let (status, _) = request(
        "POST",
        &format!("{base}/api/agents/coder/messages"),
        Some(json!({"text": "hello"})),
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = request("DELETE", &format!("{base}/api/agents/coder"), None).await;
    assert_eq!(status, 204);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(zombie_mocks(), 0, "mock-acp-agent left a zombie");
}

fn zombie_mocks() -> usize {
    let mut count = 0;
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return 0;
    };
    for entry in entries.flatten() {
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((comm, rest)) = stat.split_once(')') else {
            continue;
        };
        let state = rest.split_whitespace().next().unwrap_or("");
        if state == "Z" && comm.contains("mock-acp") {
            count += 1;
        }
    }
    count
}
