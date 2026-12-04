use async_trait::async_trait;

use crate::error::Error;
use crate::model::{Agent, Message};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverErrorKind {
    RateLimit,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverError {
    pub kind: DriverErrorKind,
    pub message: String,
}

impl DriverError {
    pub fn rate_limit(message: impl Into<String>) -> Self {
        Self {
            kind: DriverErrorKind::RateLimit,
            message: message.into(),
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            kind: DriverErrorKind::Failed,
            message: message.into(),
        }
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self {
            kind: DriverErrorKind::Cancelled,
            message: message.into(),
        }
    }

    pub fn is_process(&self) -> bool {
        let msg = self.message.to_ascii_lowercase();
        self.kind == DriverErrorKind::Failed
            && (msg.contains("process exited")
                || msg.contains("broken pipe")
                || msg.contains("unexpected eof"))
    }
}

impl From<DriverError> for Error {
    fn from(value: DriverError) -> Self {
        Error::Driver(value.message)
    }
}

#[derive(Debug, Clone)]
pub struct TurnRequest {
    pub agent: Agent,
    pub history: Vec<Message>,
    pub prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnResponse {
    pub text: String,
    pub backend_label: String,
}

#[async_trait]
pub trait Driver: Send + Sync {
    async fn run_turn(&self, request: TurnRequest) -> Result<TurnResponse, DriverError>;
    async fn cancel(&self, agent_name: &str) -> Result<(), DriverError>;
    async fn retire(&self, agent_name: &str) -> Result<(), DriverError>;
    async fn shutdown(&self) -> Result<(), DriverError>;
}
