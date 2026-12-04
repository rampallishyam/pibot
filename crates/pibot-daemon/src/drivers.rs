use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use pibot_acp::{AcpClient, AcpError, SpawnSpec};
use pibot_core::{
    BackendConfig, Driver, DriverError, Event, Message, Role, Store, TurnRequest, TurnResponse,
};
use pibot_store::SqliteStore;
use tokio::sync::{watch, Mutex, OwnedMutexGuard};

use crate::openai;

struct AcpSlot {
    fingerprint: String,
    client: Arc<AcpClient>,
    last_used: Arc<AtomicU64>,
}

struct Inner {
    acp: Mutex<HashMap<String, AcpSlot>>,
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    http: reqwest::Client,
    auto_approve: bool,
    idle: Duration,
    store: SqliteStore,
    bus: tokio::sync::broadcast::Sender<Event>,
    stop: watch::Sender<bool>,
}

#[derive(Clone)]
pub struct LiveDriver {
    inner: Arc<Inner>,
}

impl LiveDriver {
    pub fn new(
        store: SqliteStore,
        bus: tokio::sync::broadcast::Sender<Event>,
        auto_approve: bool,
        idle_shutdown_secs: u64,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(180))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let (stop, _rx) = watch::channel(false);
        Self {
            inner: Arc::new(Inner {
                acp: Mutex::new(HashMap::new()),
                locks: Mutex::new(HashMap::new()),
                http,
                auto_approve,
                idle: Duration::from_secs(idle_shutdown_secs),
                store,
                bus,
                stop,
            }),
        }
    }

    pub fn spawn_reaper(&self) {
        let inner = Arc::clone(&self.inner);
        let mut stop = inner.stop.subscribe();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(reap_interval(inner.idle));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = tick.tick() => reap(&inner).await,
                    result = stop.changed() => {
                        if result.is_err() || *stop.borrow() {
                            break;
                        }
                    }
                }
            }
        });
    }

    async fn prompt_lock(&self, name: &str) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.inner.locks.lock().await;
            locks
                .entry(name.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        lock.lock_owned().await
    }

    async fn remove_acp(&self, name: &str) {
        let slot = {
            let mut map = self.inner.acp.lock().await;
            map.remove(name)
        };
        if let Some(slot) = slot {
            slot.client.shutdown().await;
        }
    }

    async fn ensure_acp(
        &self,
        request: &TurnRequest,
        command: &str,
        args: &[String],
        env: &std::collections::BTreeMap<String, String>,
    ) -> Result<Arc<AcpClient>, DriverError> {
        let backend = request.agent.active_backend();
        let fingerprint = backend.fingerprint(
            request.agent.active_slot,
            &request.agent.workspace,
            &request.agent.role,
        );
        {
            let map = self.inner.acp.lock().await;
            if let Some(slot) = map.get(&request.agent.name) {
                if slot.fingerprint == fingerprint {
                    slot.last_used.store(now_ms(), Ordering::SeqCst);
                    return Ok(Arc::clone(&slot.client));
                }
            }
        }
        self.remove_acp(&request.agent.name).await;
        let client = AcpClient::spawn(SpawnSpec {
            command: command.to_string(),
            args: args.to_vec(),
            env: env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            cwd: request.agent.workspace.clone(),
            auto_approve: self.inner.auto_approve,
        })
        .await
        .map_err(map_acp)?;
        let mut map = self.inner.acp.lock().await;
        map.insert(
            request.agent.name.clone(),
            AcpSlot {
                fingerprint,
                client: Arc::clone(&client),
                last_used: Arc::new(AtomicU64::new(now_ms())),
            },
        );
        Ok(client)
    }

    async fn acp_turn(
        &self,
        request: &TurnRequest,
        command: &str,
        args: &[String],
        env: &std::collections::BTreeMap<String, String>,
    ) -> Result<TurnResponse, DriverError> {
        for attempt in 1..=3 {
            let client = self.ensure_acp(request, command, args, env).await?;
            let text = compose(
                &request.agent.name,
                &request.agent.role,
                &request.history,
                &request.prompt,
                client.is_fresh(),
            );
            match client.prompt(&text).await {
                Ok(answer) => {
                    if let Some(slot) = self.inner.acp.lock().await.get(&request.agent.name) {
                        slot.last_used.store(now_ms(), Ordering::SeqCst);
                    }
                    return Ok(TurnResponse {
                        text: answer,
                        backend_label: request.agent.label(),
                    });
                }
                Err(err) if err.is_process() && attempt < 3 => {
                    self.log_restart(&request.agent.name, attempt, &err.to_string())
                        .await;
                    self.remove_acp(&request.agent.name).await;
                }
                Err(err) => return Err(map_acp(err)),
            }
        }
        Err(DriverError::failed(
            "agent process exited after retries".to_string(),
        ))
    }

    async fn log_restart(&self, agent: &str, attempt: u32, err: &str) {
        let message = format!("restarted {agent} process (attempt {attempt}) after {err}");
        tracing::warn!("{message}");
        if let Ok(event) = self
            .inner
            .store
            .append_event("backend.restart", &message)
            .await
        {
            let _ = self.inner.bus.send(event);
        }
    }
}

#[async_trait]
impl Driver for LiveDriver {
    async fn run_turn(&self, request: TurnRequest) -> Result<TurnResponse, DriverError> {
        let _guard = self.prompt_lock(&request.agent.name).await;
        match request.agent.active_backend().clone() {
            BackendConfig::Acp { command, args, env } => {
                self.acp_turn(&request, &command, &args, &env).await
            }
            openai @ BackendConfig::Openai { .. } => {
                self.remove_acp(&request.agent.name).await;
                let text = openai::complete(
                    &self.inner.http,
                    &openai,
                    &request.agent.role,
                    &request.history,
                    &request.prompt,
                )
                .await?;
                Ok(TurnResponse {
                    text,
                    backend_label: request.agent.label(),
                })
            }
        }
    }

    async fn cancel(&self, agent_name: &str) -> Result<(), DriverError> {
        let client = {
            let map = self.inner.acp.lock().await;
            map.get(agent_name).map(|slot| Arc::clone(&slot.client))
        };
        if let Some(client) = client {
            client.cancel().await.map_err(map_acp)?;
        }
        Ok(())
    }

    async fn retire(&self, agent_name: &str) -> Result<(), DriverError> {
        let _guard = self.prompt_lock(agent_name).await;
        self.remove_acp(agent_name).await;
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), DriverError> {
        let _ = self.inner.stop.send(true);
        let names: Vec<String> = self.inner.acp.lock().await.keys().cloned().collect();
        for name in names {
            self.remove_acp(&name).await;
        }
        Ok(())
    }
}

fn map_acp(err: AcpError) -> DriverError {
    match err {
        AcpError::RateLimit(message) => DriverError::rate_limit(message),
        AcpError::Cancelled(message) => DriverError::cancelled(message),
        AcpError::Failed(message) => DriverError::failed(message),
        AcpError::Process(message) => {
            DriverError::failed(format!("agent process exited: {message}"))
        }
    }
}

fn compose(name: &str, role: &str, history: &[Message], prompt: &str, fresh: bool) -> String {
    if !fresh {
        return prompt.to_string();
    }
    let mut text =
        format!("You are {name}, a member of a pibot agent team.\nYour instructions:\n{role}\n\n");
    let start = history.len().saturating_sub(40);
    if start < history.len() {
        text.push_str("Conversation so far:\n");
        for message in &history[start..] {
            let who = match message.role {
                Role::User => "user".to_string(),
                Role::Agent => "assistant".to_string(),
                Role::System => "system".to_string(),
                Role::Peer => format!("peer {}", message.peer_name.as_deref().unwrap_or("agent")),
            };
            text.push_str(&format!("[{who}] {}\n", message.body));
        }
        text.push('\n');
    }
    text.push_str("Respond to this new message:\n");
    text.push_str(prompt);
    text
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) fn idle_expired(last_used_ms: u64, now_ms: u64, idle: Duration) -> bool {
    !idle.is_zero()
        && now_ms.saturating_sub(last_used_ms)
            >= u64::try_from(idle.as_millis()).unwrap_or(u64::MAX)
}

/// Sweep often enough to notice a short idle timeout, but never faster than
/// one second or slower than 15 seconds.
pub(crate) fn reap_interval(idle: Duration) -> Duration {
    if idle.is_zero() {
        return Duration::from_secs(15);
    }
    idle.checked_div(2)
        .unwrap_or(idle)
        .clamp(Duration::from_secs(1), Duration::from_secs(15))
}

async fn reap(inner: &Inner) {
    if inner.idle.is_zero() {
        return;
    }
    let names: Vec<String> = inner.acp.lock().await.keys().cloned().collect();
    let now = now_ms();
    for name in names {
        let lock = {
            let locks = inner.locks.lock().await;
            locks.get(&name).cloned()
        };
        let Some(lock) = lock else {
            continue;
        };
        let Ok(_guard) = lock.try_lock() else {
            continue;
        };
        let stale = {
            let map = inner.acp.lock().await;
            map.get(&name)
                .map(|slot| idle_expired(slot.last_used.load(Ordering::SeqCst), now, inner.idle))
                .unwrap_or(false)
        };
        if !stale {
            continue;
        }
        let slot = {
            let mut map = inner.acp.lock().await;
            map.remove(&name)
        };
        if let Some(slot) = slot {
            tracing::info!(agent = %name, "stopping idle ACP process");
            slot.client.shutdown().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_helper() {
        assert!(!idle_expired(1_000, 1_500, Duration::from_secs(0)));
        assert!(!idle_expired(1_000, 1_500, Duration::from_millis(600)));
        assert!(idle_expired(1_000, 1_700, Duration::from_millis(600)));
    }

    #[test]
    fn reap_interval_tracks_half_the_idle_timeout() {
        assert_eq!(reap_interval(Duration::ZERO), Duration::from_secs(15));
        assert_eq!(
            reap_interval(Duration::from_secs(120)),
            Duration::from_secs(15)
        );
        assert_eq!(
            reap_interval(Duration::from_secs(10)),
            Duration::from_secs(5)
        );
        assert_eq!(
            reap_interval(Duration::from_secs(1)),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn fresh_session_includes_role_and_history() {
        let history = vec![Message {
            id: "1".into(),
            agent_name: "coder".into(),
            role: Role::User,
            peer_name: None,
            body: "earlier".into(),
            created_at: "t".into(),
        }];
        let text = compose("coder", "write rust", &history, "now", true);
        assert!(text.contains("write rust"));
        assert!(text.contains("earlier"));
        assert!(text.contains("now"));
        assert_eq!(
            compose("coder", "write rust", &history, "now", false),
            "now"
        );
    }
}
