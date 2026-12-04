use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Error;

/// How many nested handoffs / peer messages one turn may trigger.
pub const MAX_DIRECTIVE_DEPTH: u32 = 4;

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn validate_name(name: &str) -> Result<(), Error> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(Error::InvalidName(name.to_string()));
    };
    let ok = name.len() <= 32
        && first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if ok {
        Ok(())
    } else {
        Err(Error::InvalidName(name.to_string()))
    }
}

pub fn clamp_limit(limit: u32) -> u32 {
    if limit == 0 {
        100
    } else {
        limit.min(500)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActiveSlot {
    Primary,
    Fallback,
}

impl ActiveSlot {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Fallback => "fallback",
        }
    }

    pub fn parse(value: &str) -> Self {
        if value.eq_ignore_ascii_case("fallback") {
            Self::Fallback
        } else {
            Self::Primary
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Agent,
    Peer,
    System,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent => "agent",
            Self::Peer => "peer",
            Self::System => "system",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "agent" => Self::Agent,
            "peer" => Self::Peer,
            "system" => Self::System,
            _ => Self::User,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Queued,
    Running,
    Done,
    Failed,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "running" => Self::Running,
            "done" => Self::Done,
            "failed" => Self::Failed,
            _ => Self::Queued,
        }
    }
}

/// Where an agent's turns are executed.
///
/// `Acp` spawns an external Agent Client Protocol CLI. `Openai` calls any
/// OpenAI-compatible HTTP API, including Ollama.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum BackendConfig {
    Acp {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    Openai {
        base_url: String,
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_key_env: Option<String>,
    },
}

impl std::fmt::Debug for BackendConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Acp { command, args, env } => f
                .debug_struct("Acp")
                .field("command", command)
                .field("args", args)
                .field("env_keys", &env.keys().collect::<Vec<_>>())
                .finish(),
            Self::Openai {
                base_url,
                model,
                api_key,
                api_key_env,
            } => f
                .debug_struct("Openai")
                .field("base_url", base_url)
                .field("model", model)
                .field(
                    "has_api_key",
                    &api_key.as_ref().is_some_and(|k| !k.is_empty()),
                )
                .field("api_key_env", api_key_env)
                .finish(),
        }
    }
}

impl BackendConfig {
    pub fn label(&self) -> String {
        match self {
            Self::Acp { command, .. } => {
                let name = Path::new(command)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(command);
                format!("acp:{name}")
            }
            Self::Openai { model, .. } => format!("openai:{model}"),
        }
    }

    /// Stable identity used to decide when a subprocess must be respawned.
    pub fn fingerprint(&self, slot: ActiveSlot, workspace: &Path, role: &str) -> String {
        match self {
            Self::Acp { command, args, env } => {
                format!(
                    "{slot:?}|acp|{command}|{args:?}|{env:?}|{}|{role}",
                    workspace.display()
                )
            }
            Self::Openai {
                base_url, model, ..
            } => format!(
                "{slot:?}|openai|{base_url}|{model}|{}|{role}",
                workspace.display()
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub role: String,
    pub workspace: PathBuf,
    pub backend: BackendConfig,
    pub fallback: Option<BackendConfig>,
    pub active_slot: ActiveSlot,
    /// When the agent moved to its fallback. `None` while the primary is active.
    pub fallback_since: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl Agent {
    pub fn active_backend(&self) -> &BackendConfig {
        match self.active_slot {
            ActiveSlot::Fallback => self.fallback.as_ref().unwrap_or(&self.backend),
            ActiveSlot::Primary => &self.backend,
        }
    }

    pub fn label(&self) -> String {
        self.active_backend().label()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAgent {
    pub name: String,
    pub role: String,
    pub workspace: PathBuf,
    pub backend: BackendConfig,
    pub fallback: Option<BackendConfig>,
}

impl NewAgent {
    pub fn into_agent(self) -> Result<Agent, Error> {
        validate_name(&self.name)?;
        if self.role.trim().is_empty() {
            return Err(Error::Message("role must not be empty".into()));
        }
        let ts = now();
        Ok(Agent {
            id: new_id(),
            name: self.name,
            role: self.role,
            workspace: self.workspace,
            backend: self.backend,
            fallback: self.fallback,
            active_slot: ActiveSlot::Primary,
            fallback_since: None,
            created_at: ts.clone(),
            updated_at: ts,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub agent_name: String,
    pub role: Role,
    pub peer_name: Option<String>,
    pub body: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub body: String,
    pub status: TaskStatus,
    pub assignee: String,
    pub created_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub id: i64,
    pub kind: String,
    pub message: String,
    pub created_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(validate_name("coder").is_ok());
        assert!(validate_name("a").is_ok());
        assert!(validate_name("review_bot").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name("1bot").is_err());
        assert!(validate_name("has space").is_err());
        assert!(validate_name(&"a".repeat(33)).is_err());
    }

    #[test]
    fn labels_hide_secrets() {
        let backend = BackendConfig::Openai {
            base_url: "http://127.0.0.1:11434/v1".into(),
            model: "qwen".into(),
            api_key: Some("super-secret".into()),
            api_key_env: Some("OLLAMA_API_KEY".into()),
        };
        let rendered = format!("{backend:?}");
        assert!(!rendered.contains("super-secret"));
        assert!(rendered.contains("has_api_key"));
        assert_eq!(backend.label(), "openai:qwen");
    }
}
