use pibot_core::{BackendConfig, DriverError, Message, Role};
use serde_json::{json, Value};

pub async fn complete(
    client: &reqwest::Client,
    backend: &BackendConfig,
    role: &str,
    history: &[Message],
    prompt: &str,
) -> Result<String, DriverError> {
    let BackendConfig::Openai {
        base_url,
        model,
        api_key,
        api_key_env,
    } = backend
    else {
        return Err(DriverError::failed("not an OpenAI backend"));
    };

    let mut messages = vec![json!({"role": "system", "content": role})];
    let start = history.len().saturating_sub(40);
    for message in &history[start..] {
        let (msg_role, content) = match message.role {
            Role::Agent => ("assistant", message.body.clone()),
            Role::System => ("system", message.body.clone()),
            Role::Peer => (
                "user",
                format!(
                    "[from {}] {}",
                    message.peer_name.as_deref().unwrap_or("peer"),
                    message.body
                ),
            ),
            Role::User => ("user", message.body.clone()),
        };
        messages.push(json!({"role": msg_role, "content": content}));
    }
    messages.push(json!({"role": "user", "content": prompt}));

    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let mut request = client
        .post(url)
        .json(&json!({"model": model, "messages": messages}));
    if let Some(key) = resolve_key(api_key.as_deref(), api_key_env.as_deref()) {
        request = request.bearer_auth(key);
    }
    let response = request
        .send()
        .await
        .map_err(|err| DriverError::failed(format!("openai request failed: {err}")))?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if status.as_u16() == 429 || is_rate_limit(&body) {
        let message = error_message(&body).unwrap_or_else(|| "rate limit exceeded".into());
        return Err(DriverError::rate_limit(message));
    }
    if !status.is_success() {
        let message = error_message(&body).unwrap_or_else(|| format!("HTTP {status}"));
        return Err(DriverError::failed(message));
    }
    body["choices"][0]["message"]["content"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| DriverError::failed("openai response had no message content"))
}

fn resolve_key(api_key: Option<&str>, api_key_env: Option<&str>) -> Option<String> {
    if let Some(key) = api_key {
        if !key.is_empty() {
            return Some(key.to_string());
        }
    }
    if let Some(name) = api_key_env {
        if let Ok(value) = std::env::var(name) {
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

fn is_rate_limit(body: &Value) -> bool {
    let code = body["error"]["code"].as_str().unwrap_or("");
    let type_ = body["error"]["type"].as_str().unwrap_or("");
    let message = body["error"]["message"].as_str().unwrap_or("");
    code.contains("rate_limit")
        || type_.contains("rate_limit")
        || message.to_ascii_lowercase().contains("rate limit")
}

fn error_message(body: &Value) -> Option<String> {
    body["error"]["message"]
        .as_str()
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_rate_limit_body() {
        let body =
            serde_json::json!({"error": {"code": "rate_limit_exceeded", "message": "slow down"}});
        assert!(is_rate_limit(&body));
    }
}
