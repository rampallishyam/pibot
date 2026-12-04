use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::driver::{DriverError, DriverErrorKind};
use crate::model::{ActiveSlot, Agent};

/// True when a fallback assignment is old enough that the primary should be tried again.
pub fn cooldown_elapsed(since: Option<&str>, cooldown: Duration, now: DateTime<Utc>) -> bool {
    if cooldown.is_zero() {
        return true;
    }
    let Some(since) = since else {
        return false;
    };
    let Ok(started) = DateTime::parse_from_rfc3339(since) else {
        return true;
    };
    let elapsed = now.signed_duration_since(started.with_timezone(&Utc));
    chrono::Duration::from_std(cooldown)
        .map(|limit| elapsed >= limit)
        .unwrap_or(true)
}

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

    #[test]
    fn cooldown_waits_then_elapses() {
        let now = Utc::now();
        let recent = (now - chrono::Duration::seconds(30)).to_rfc3339();
        let old = (now - chrono::Duration::minutes(30)).to_rfc3339();
        let ten_min = Duration::from_secs(600);
        assert!(!cooldown_elapsed(Some(&recent), ten_min, now));
        assert!(cooldown_elapsed(Some(&old), ten_min, now));
        assert!(!cooldown_elapsed(None, ten_min, now));
        assert!(cooldown_elapsed(Some(&recent), Duration::ZERO, now));
    }
}
