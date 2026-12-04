use crate::driver::{DriverError, DriverErrorKind};
use crate::model::{ActiveSlot, Agent};

/// Move to the backup backend after a real backend failure, once.
///
/// Cancellation is a user action, not a provider failure, so it stays put.
/// A second failure on the backup is returned to the caller and logged.
pub fn should_fallback(agent: &Agent, err: &DriverError) -> bool {
    agent.fallback.is_some()
        && agent.active_slot == ActiveSlot::Primary
        && matches!(
            err.kind,
            DriverErrorKind::RateLimit | DriverErrorKind::Failed
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BackendConfig, NewAgent};
    use std::path::PathBuf;

    fn agent(with_fallback: bool, slot: ActiveSlot) -> Agent {
        let mut agent = NewAgent {
            name: "coder".into(),
            role: "write code".into(),
            workspace: PathBuf::from("/tmp/coder"),
            backend: BackendConfig::Acp {
                command: "claude-code-acp".into(),
                args: vec![],
                env: Default::default(),
            },
            fallback: None,
        }
        .into_agent()
        .unwrap();
        if with_fallback {
            agent.fallback = Some(BackendConfig::Openai {
                base_url: "http://127.0.0.1:11434/v1".into(),
                model: "qwen".into(),
                api_key: None,
                api_key_env: None,
            });
        }
        agent.active_slot = slot;
        agent
    }

    #[test]
    fn rate_limit_and_errors_fall_back_once() {
        let primary = agent(true, ActiveSlot::Primary);
        assert!(should_fallback(&primary, &DriverError::rate_limit("429")));
        assert!(should_fallback(&primary, &DriverError::failed("boom")));
        assert!(!should_fallback(&primary, &DriverError::cancelled("stop")));
        assert!(!should_fallback(
            &agent(true, ActiveSlot::Fallback),
            &DriverError::rate_limit("429")
        ));
        assert!(!should_fallback(
            &agent(false, ActiveSlot::Primary),
            &DriverError::failed("boom")
        ));
    }
}
