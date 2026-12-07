use std::convert::Infallible;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::StreamExt;
use pibot_core::{Agent, BackendConfig, Error, NewAgent};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_stream::wrappers::BroadcastStream;

use crate::config::{host_allowed, resolve_workspace};
use crate::state::AppState;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/favicon.ico", get(favicon))
        .route("/api/health", get(health))
        .route("/api/agents", get(list_agents).post(add_agent))
        .route("/api/agents/:name", get(get_agent).delete(remove_agent))
        .route(
            "/api/agents/:name/messages",
            get(list_messages).post(send_message),
        )
        .route("/api/agents/:name/handoff", post(handoff))
        .route("/api/agents/:name/share", post(share))
        .route("/api/agents/:name/cancel", post(cancel))
        .route("/api/agents/:name/reset-backend", post(reset_backend))
        .route("/api/tasks", get(list_tasks).post(add_task))
        .route("/api/logs", get(logs))
        .route("/api/events", get(events))
        .route("/ws", get(ws))
        .layer(axum::extract::DefaultBodyLimit::max(1024 * 1024))
        .layer(from_fn_with_state(state.clone(), authenticate))
        .with_state(state)
}

const TOKEN_COOKIE: &str = "pibot_token";

async fn authenticate(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let host = request
        .headers()
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !host_allowed(host, &state.config().allowed_hosts) {
        return (
            StatusCode::MISDIRECTED_REQUEST,
            Json(json!({"error": "host not allowed"})),
        )
            .into_response();
    }
    let query_token = query_access_token(request.uri().query());
    let token = state.config().token.as_deref();
    if !request_is_authorized(
        state.config().insecure,
        token,
        request.headers(),
        query_token.as_deref(),
    ) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    let set_cookie = token.is_some_and(|expected| {
        query_token
            .as_deref()
            .is_some_and(|presented| tokens_match(presented, expected))
    });
    let mut response = next.run(request).await;
    if set_cookie {
        if let Some(token) = token {
            let cookie = format!(
                "{TOKEN_COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age=2592000"
            );
            if let Ok(value) = axum::http::HeaderValue::from_str(&cookie) {
                response
                    .headers_mut()
                    .insert(axum::http::header::SET_COOKIE, value);
            }
        }
    }
    response
}

fn request_is_authorized(
    insecure: bool,
    token: Option<&str>,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> bool {
    if insecure {
        return true;
    }
    let Some(token) = token.filter(|value| !value.is_empty()) else {
        return false;
    };
    bearer_matches(token, headers)
        || cookie_matches(token, headers)
        || query_token.is_some_and(|presented| tokens_match(presented, token))
}

fn bearer_matches(token: &str, headers: &HeaderMap) -> bool {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|header| header.strip_prefix("Bearer "))
        .is_some_and(|presented| tokens_match(presented, token))
}

fn cookie_matches(token: &str, headers: &HeaderMap) -> bool {
    let Some(raw) = headers
        .get(axum::http::header::COOKIE)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    raw.split(';').any(|part| {
        part.trim()
            .strip_prefix(&format!("{TOKEN_COOKIE}="))
            .is_some_and(|presented| tokens_match(&percent_decode(presented), token))
    })
}

fn query_access_token(query: Option<&str>) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        if key == "access_token" {
            return Some(percent_decode(value));
        }
    }
    None
}

fn tokens_match(presented: &str, expected: &str) -> bool {
    let presented = presented.as_bytes();
    let expected = expected.as_bytes();
    if presented.len() != expected.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left, right) in presented.iter().zip(expected) {
        diff |= left ^ right;
    }
    diff == 0
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(
                std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or(""),
                16,
            ) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(if bytes[index] == b'+' {
            b' '
        } else {
            bytes[index]
        });
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn index() -> Html<&'static str> {
    Html(include_str!("../static/index.html"))
}

async fn favicon() -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn health(State(state): State<AppState>) -> Json<Value> {
    let agents = state.team().list_agents().await.unwrap_or_default().len();
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "max_concurrent_agents": state.config().max_concurrent_agents,
        "agents": agents,
    }))
}

fn view(agent: &Agent) -> Value {
    json!({
        "name": agent.name,
        "role": agent.role,
        "workspace": agent.workspace.display().to_string(),
        "active_slot": agent.active_slot,
        "backend": agent.backend.label(),
        "active_backend": agent.label(),
        "fallback": agent.fallback.as_ref().map(BackendConfig::label),
        "created_at": agent.created_at,
    })
}

async fn list_agents(State(state): State<AppState>) -> Result<Json<Vec<Value>>, ApiError> {
    let agents = state.team().list_agents().await?;
    Ok(Json(agents.iter().map(view).collect()))
}

async fn get_agent(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let agent = state
        .team()
        .list_agents()
        .await?
        .into_iter()
        .find(|agent| agent.name == name)
        .ok_or(Error::NotFound(name))?;
    Ok(Json(view(&agent)))
}

#[derive(Deserialize)]
struct AddBody {
    name: String,
    role: String,
    #[serde(default)]
    workspace: Option<String>,
    backend: BackendConfig,
    #[serde(default)]
    fallback: Option<BackendConfig>,
}

async fn add_agent(
    State(state): State<AppState>,
    Json(body): Json<AddBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let workspace = resolve_workspace(
        &state.config().data_dir,
        &body.name,
        body.workspace.as_deref(),
        state.config().allow_any_workspace,
    )?;
    let agent = state
        .team()
        .add_agent(NewAgent {
            name: body.name,
            role: body.role,
            workspace,
            backend: body.backend,
            fallback: body.fallback,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(view(&agent))))
}

async fn remove_agent(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.team().remove_agent(&name).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct LimitQuery {
    #[serde(default)]
    limit: u32,
}

async fn list_messages(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(query): Query<LimitQuery>,
) -> Result<Json<Vec<pibot_core::Message>>, ApiError> {
    Ok(Json(state.team().list_messages(&name, query.limit).await?))
}

#[derive(Deserialize)]
struct SendBody {
    text: String,
}

async fn send_message(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(body): Json<SendBody>,
) -> Result<Json<Value>, ApiError> {
    let outcome = state.team().send(&name, &body.text).await?;
    Ok(Json(json!({
        "agent": name,
        "reply": outcome.reply,
        "backend": outcome.backend,
    })))
}

#[derive(Deserialize)]
struct HandoffBody {
    to: String,
    title: String,
    #[serde(default)]
    body: String,
}

async fn handoff(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(body): Json<HandoffBody>,
) -> Result<Json<pibot_core::Task>, ApiError> {
    Ok(Json(
        state
            .team()
            .handoff(&name, &body.to, &body.title, &body.body)
            .await?,
    ))
}

#[derive(Deserialize)]
struct ShareBody {
    to: String,
    path: String,
}

async fn share(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(body): Json<ShareBody>,
) -> Result<Json<Value>, ApiError> {
    state.team().share(&name, &body.to, &body.path).await?;
    Ok(Json(json!({"ok": true})))
}

async fn cancel(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    state.team().cancel(&name).await?;
    Ok(Json(json!({"ok": true})))
}

async fn reset_backend(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let agent = state.team().reset_backend(&name).await?;
    Ok(Json(view(&agent)))
}

async fn list_tasks(
    State(state): State<AppState>,
) -> Result<Json<Vec<pibot_core::Task>>, ApiError> {
    Ok(Json(state.team().list_tasks().await?))
}

#[derive(Deserialize)]
struct TaskBody {
    assignee: String,
    title: String,
    #[serde(default)]
    body: String,
}

async fn add_task(
    State(state): State<AppState>,
    Json(body): Json<TaskBody>,
) -> Result<(StatusCode, Json<pibot_core::Task>), ApiError> {
    let task = state
        .team()
        .add_task(&body.assignee, &body.title, &body.body, None)
        .await?;
    Ok((StatusCode::CREATED, Json(task)))
}

async fn logs(
    State(state): State<AppState>,
    Query(query): Query<LimitQuery>,
) -> Result<Json<Vec<pibot_core::Event>>, ApiError> {
    Ok(Json(state.team().list_events(query.limit).await?))
}

async fn events(
    State(state): State<AppState>,
) -> Sse<impl futures::Stream<Item = Result<SseEvent, Infallible>>> {
    let rx = state.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|item| {
        futures::future::ready(match item {
            Ok(event) => Some(Ok(SseEvent::default()
                .json_data(event)
                .unwrap_or_else(|_| SseEvent::default().data("{}")))),
            Err(_) => None,
        })
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn ws(ws: axum::extract::ws::WebSocketUpgrade, State(state): State<AppState>) -> Response {
    let mut rx = state.subscribe();
    ws.on_upgrade(move |mut socket| async move {
        use axum::extract::ws::Message;
        loop {
            tokio::select! {
                incoming = socket.recv() => {
                    match incoming {
                        Some(Ok(Message::Close(_))) | None => break,
                        Some(Ok(Message::Ping(payload))) => {
                            if socket.send(Message::Pong(payload)).await.is_err() {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                event = rx.recv() => {
                    match event {
                        Ok(event) => {
                            let text = serde_json::to_string(&event).unwrap_or_else(|_| "{}".into());
                            if socket.send(Message::Text(text)).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    })
}

struct ApiError(Error);

impl From<Error> for ApiError {
    fn from(value: Error) -> Self {
        Self(value)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match &self.0 {
            Error::NotFound(_) => StatusCode::NOT_FOUND,
            Error::AlreadyExists(_) => StatusCode::CONFLICT,
            Error::InvalidName(_) | Error::BadPath(_) => StatusCode::BAD_REQUEST,
            Error::Driver(_) => StatusCode::BAD_GATEWAY,
            Error::Message(message)
                if message.contains("empty")
                    || message.contains("too long")
                    || message.contains("self") =>
            {
                StatusCode::BAD_REQUEST
            }
            Error::Message(_) => StatusCode::BAD_GATEWAY,
        };
        (status, Json(json!({"error": self.0.to_string()}))).into_response()
    }
}
