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

fn temp_dir(label: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "pibot-suite-{}-{}-{}",
        label,
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).unwrap();
    path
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
    let client = reqwest::Client::new();
    let mut req = client.request(method.parse().unwrap(), url);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
}
