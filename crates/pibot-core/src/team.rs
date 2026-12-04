use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{broadcast, Semaphore};
use tracing::warn;

use crate::directive::{parse_directives, Directive};
use crate::driver::{Driver, DriverError, TurnRequest, TurnResponse};
use crate::error::Error;
use crate::fallback::{cooldown_elapsed, should_fallback};
use crate::model::{
    new_id, now, validate_name, ActiveSlot, Agent, Event, Message, NewAgent, Role, Task,
    TaskStatus, MAX_DIRECTIVE_DEPTH,
};
use crate::sandbox::copy_shared_file;
use crate::store::Store;

/// Who initiated a turn. Peer turns come from another agent.
#[derive(Debug, Clone)]
pub struct Origin {
    pub role: Role,
    pub peer_name: Option<String>,
    pub task_id: Option<String>,
}

impl Origin {
    pub fn user() -> Self {
        Self {
            role: Role::User,
            peer_name: None,
            task_id: None,
        }
    }

    pub fn peer(name: impl Into<String>, task_id: Option<String>) -> Self {
        Self {
            role: Role::Peer,
            peer_name: Some(name.into()),
            task_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendOutcome {
    pub reply: String,
    pub backend: String,
}

fn with_slot(agent: &Agent, slot: ActiveSlot) -> Agent {
    let mut copy = agent.clone();
    copy.active_slot = slot;
    copy
}

pub struct Team<S, D> {
    store: S,
    driver: D,
    gate: Arc<Semaphore>,
    pub bus: broadcast::Sender<Event>,
    fallback_cooldown: Duration,
}

impl<S, D> Team<S, D>
where
    S: Store,
    D: Driver,
{
    pub fn new(store: S, driver: D, max_concurrent: usize, bus: broadcast::Sender<Event>) -> Self {
        Self::with_cooldown(store, driver, max_concurrent, bus, Duration::from_secs(600))
    }

    pub fn with_cooldown(
        store: S,
        driver: D,
        max_concurrent: usize,
        bus: broadcast::Sender<Event>,
        fallback_cooldown: Duration,
    ) -> Self {
        let limit = max_concurrent.max(1);
        Self {
            store,
            driver,
            gate: Arc::new(Semaphore::new(limit)),
            bus,
            fallback_cooldown,
        }
    }

    pub fn store(&self) -> &S {
        &self.store
    }

    pub async fn add_agent(&self, new_agent: NewAgent) -> Result<Agent, Error> {
        validate_name(&new_agent.name)?;
        if self.store.get_agent(&new_agent.name).await?.is_some() {
            return Err(Error::AlreadyExists(new_agent.name));
        }
        std::fs::create_dir_all(&new_agent.workspace)
            .map_err(|e| Error::Message(format!("workspace: {e}")))?;
        let agent = new_agent.into_agent()?;
        self.store.insert_agent(&agent).await?;
        self.emit(
            "agent.added",
            &format!("added {} on {}", agent.name, agent.backend.label()),
        )
        .await?;
        Ok(agent)
    }

    pub async fn remove_agent(&self, name: &str) -> Result<(), Error> {
        let Some(agent) = self.store.get_agent(name).await? else {
            return Err(Error::NotFound(name.to_string()));
        };
        self.driver.retire(&agent.name).await.map_err(Error::from)?;
        self.store.delete_agent(&agent.name).await?;
        self.emit("agent.removed", &format!("removed {}", agent.name))
            .await?;
        Ok(())
    }

    pub async fn list_agents(&self) -> Result<Vec<Agent>, Error> {
        self.store.list_agents().await
    }

    pub async fn list_messages(&self, name: &str, limit: u32) -> Result<Vec<Message>, Error> {
        self.require(name).await?;
        self.store.list_messages(name, limit).await
    }

    pub async fn list_tasks(&self) -> Result<Vec<Task>, Error> {
        self.store.list_tasks().await
    }

    pub async fn list_events(&self, limit: u32) -> Result<Vec<Event>, Error> {
        self.store.list_events(limit).await
    }

    pub async fn cancel(&self, name: &str) -> Result<(), Error> {
        self.require(name).await?;
        self.driver.cancel(name).await.map_err(Error::from)
    }

    /// Move the agent back to its primary backend immediately.
    pub async fn reset_backend(&self, name: &str) -> Result<Agent, Error> {
        let mut agent = self.require(name).await?;
        agent.active_slot = ActiveSlot::Primary;
        agent.fallback_since = None;
        agent.updated_at = now();
        self.store.update_agent(&agent).await?;
        self.driver.retire(&agent.name).await.map_err(Error::from)?;
        self.emit(
            "backend.reset",
            &format!("{} returned to {}", agent.name, agent.backend.label()),
        )
        .await?;
        Ok(agent)
    }

    pub async fn shutdown(&self) -> Result<(), Error> {
        self.driver.shutdown().await.map_err(Error::from)
    }

    pub async fn send(&self, name: &str, text: &str) -> Result<SendOutcome, Error> {
        self.dispatch(name, text, Origin::user(), 0).await
    }

    pub async fn handoff(
        &self,
        from: &str,
        to: &str,
        title: &str,
        body: &str,
    ) -> Result<Task, Error> {
        self.require(from).await?;
        self.start_handoff(from, to, title, body, 0).await
    }

    pub async fn share(&self, from: &str, to: &str, path: &str) -> Result<(), Error> {
        let source = self.require(from).await?;
        let target = self.require(to).await?;
        if source.name == target.name {
            return Err(Error::Message(
                "an agent cannot share a file with itself".into(),
            ));
        }
        let dest = copy_shared_file(&source.workspace, &target.workspace, path)?;
        let note = format!("{} shared `{path}`", source.name);
        self.store
            .append_message(&Message {
                id: new_id(),
                agent_name: target.name.clone(),
                role: Role::Peer,
                peer_name: Some(source.name.clone()),
                body: note.clone(),
                created_at: now(),
            })
            .await?;
        self.emit(
            "file.shared",
            &format!(
                "{} shared {path} with {} ({})",
                source.name,
                target.name,
                dest.display()
            ),
        )
        .await?;
        Ok(())
    }

    pub async fn add_task(
        &self,
        assignee: &str,
        title: &str,
        body: &str,
        created_by: Option<String>,
    ) -> Result<Task, Error> {
        self.require(assignee).await?;
        if title.trim().is_empty() {
            return Err(Error::Message("task title must not be empty".into()));
        }
        let task = self.insert_task(assignee, title, body, created_by).await?;
        let prompt = format!("{title}\n\n{body}");
        let created_by = task.created_by.clone().unwrap_or_else(|| "user".into());
        match self
            .dispatch(
                assignee,
                &prompt,
                Origin::peer(created_by, Some(task.id.clone())),
                0,
            )
            .await
        {
            Ok(_) => Ok(self.reload_task(&task.id).await?),
            Err(err) => {
                self.store
                    .update_task_status(&task.id, TaskStatus::Failed, &now())
                    .await?;
                Err(err)
            }
        }
    }

    fn dispatch<'a>(
        &'a self,
        name: &'a str,
        prompt: &'a str,
        origin: Origin,
        depth: u32,
    ) -> Pin<Box<dyn Future<Output = Result<SendOutcome, Error>> + Send + 'a>> {
        Box::pin(self.dispatch_impl(name, prompt, origin, depth))
    }

    async fn dispatch_impl(
        &self,
        name: &str,
        prompt: &str,
        origin: Origin,
        depth: u32,
    ) -> Result<SendOutcome, Error> {
        if prompt.trim().is_empty() {
            return Err(Error::Message("message is empty".into()));
        }
        if prompt.chars().count() > 100_000 {
            return Err(Error::Message("message is too long".into()));
        }
        if depth > MAX_DIRECTIVE_DEPTH {
            return Err(Error::Message(
                "stopped nested handoffs at the depth limit".into(),
            ));
        }
        let agent = self.require(name).await?;
        let incoming = Message {
            id: new_id(),
            agent_name: agent.name.clone(),
            role: origin.role,
            peer_name: origin.peer_name.clone(),
            body: prompt.to_string(),
            created_at: now(),
        };
        self.store.append_message(&incoming).await?;
        let kind = match origin.role {
            Role::Peer => "message.peer",
            Role::System => "message.system",
            _ => "message.user",
        };
        self.emit(
            kind,
            &format!("{} received a {} message", agent.name, origin.role.as_str()),
        )
        .await?;

        if let Some(task_id) = &origin.task_id {
            self.store
                .update_task_status(task_id, TaskStatus::Running, &now())
                .await?;
        }

        let history = self
            .store
            .list_messages(&agent.name, 80)
            .await?
            .into_iter()
            .filter(|m| m.id != incoming.id)
            .collect::<Vec<_>>();

        let turn = {
            let permit = self
                .gate
                .acquire()
                .await
                .map_err(|_| Error::Message("run gate is closed".into()))?;
            let turn = self.execute(&agent, &history, prompt).await;
            drop(permit);
            turn
        };

        let turn = match turn {
            Ok(turn) => turn,
            Err(err) => {
                if let Some(task_id) = &origin.task_id {
                    self.store
                        .update_task_status(task_id, TaskStatus::Failed, &now())
                        .await?;
                    self.emit("task.failed", &format!("task {task_id} failed: {err}"))
                        .await?;
                }
                return Err(err);
            }
        };

        self.store
            .append_message(&Message {
                id: new_id(),
                agent_name: agent.name.clone(),
                role: Role::Agent,
                peer_name: None,
                body: turn.text.clone(),
                created_at: now(),
            })
            .await?;
        self.emit(
            "message.agent",
            &format!("{} replied via {}", agent.name, turn.backend_label),
        )
        .await?;
        if let Some(task_id) = &origin.task_id {
            self.store
                .update_task_status(task_id, TaskStatus::Done, &now())
                .await?;
            self.emit("task.done", &format!("task {task_id} done"))
                .await?;
        }

        self.enact(&agent.name, &turn.text, depth).await;
        Ok(SendOutcome {
            reply: turn.text,
            backend: turn.backend_label,
        })
    }

    fn primary_cooled(&self, agent: &Agent) -> bool {
        agent.active_slot == ActiveSlot::Fallback
            && agent.fallback.is_some()
            && cooldown_elapsed(
                agent.fallback_since.as_deref(),
                self.fallback_cooldown,
                chrono::Utc::now(),
            )
    }

    async fn attempt(
        &self,
        agent: &Agent,
        history: &[Message],
        prompt: &str,
    ) -> Result<TurnResponse, DriverError> {
        self.driver
            .run_turn(TurnRequest {
                agent: agent.clone(),
                history: history.to_vec(),
                prompt: prompt.to_string(),
            })
            .await
    }

    async fn mark_slot(
        &self,
        agent: &mut Agent,
        slot: ActiveSlot,
        since: Option<String>,
    ) -> Result<(), Error> {
        agent.active_slot = slot;
        agent.fallback_since = since;
        agent.updated_at = now();
        self.store.update_agent(agent).await
    }

    async fn execute(
        &self,
        agent: &Agent,
        history: &[Message],
        prompt: &str,
    ) -> Result<TurnResponse, Error> {
        let mut agent = agent.clone();
        let mut tried_primary = agent.active_slot == ActiveSlot::Primary;

        if self.primary_cooled(&agent) {
            tried_primary = true;
            let primary = with_slot(&agent, ActiveSlot::Primary);
            match self.attempt(&primary, history, prompt).await {
                Ok(response) => {
                    let label = primary.label();
                    self.mark_slot(&mut agent, ActiveSlot::Primary, None)
                        .await?;
                    self.emit(
                        "backend.restore",
                        &format!(
                            "{} primary cooled down and answered via {label}",
                            agent.name
                        ),
                    )
                    .await?;
                    return Ok(response);
                }
                Err(err) => {
                    self.mark_slot(&mut agent, ActiveSlot::Fallback, Some(now()))
                        .await?;
                    self.emit(
                        "backend.error",
                        &format!(
                            "{} primary still failing after cooldown: {}",
                            agent.name, err.message
                        ),
                    )
                    .await?;
                }
            }
        }

        match self.attempt(&agent, history, prompt).await {
            Ok(response) => Ok(response),
            Err(err) if should_fallback(&agent, &err) => {
                let from = agent.label();
                self.mark_slot(&mut agent, ActiveSlot::Fallback, Some(now()))
                    .await?;
                let to = agent.label();
                self.emit(
                    "backend.fallback",
                    &format!(
                        "{} switched from {from} to {to} because {}",
                        agent.name, err.message
                    ),
                )
                .await?;
                match self.attempt(&agent, history, prompt).await {
                    Ok(response) => Ok(response),
                    Err(err2) => self.fail_turn(&agent.name, err2).await,
                }
            }
            Err(err)
                if agent.active_slot == ActiveSlot::Fallback
                    && !tried_primary
                    && self.primary_cooled(&agent) =>
            {
                let primary = with_slot(&agent, ActiveSlot::Primary);
                match self.attempt(&primary, history, prompt).await {
                    Ok(response) => {
                        self.mark_slot(&mut agent, ActiveSlot::Primary, None)
                            .await?;
                        self.emit(
                            "backend.restore",
                            &format!(
                                "{} fallback failed ({}); primary cooldown elapsed and primary answered",
                                agent.name, err.message
                            ),
                        )
                        .await?;
                        Ok(response)
                    }
                    Err(err2) => self.fail_turn(&agent.name, err2).await,
                }
            }
            Err(err) => self.fail_turn(&agent.name, err).await,
        }
    }

    async fn fail_turn(&self, agent_name: &str, err: DriverError) -> Result<TurnResponse, Error> {
        let message = format!("{agent_name} backend error: {}", err.message);
        warn!("{message}");
        self.store
            .append_message(&Message {
                id: new_id(),
                agent_name: agent_name.to_string(),
                role: Role::System,
                peer_name: None,
                body: message.clone(),
                created_at: now(),
            })
            .await?;
        self.emit("backend.error", &message).await?;
        Err(Error::Driver(err.message))
    }

    async fn enact(&self, from: &str, text: &str, depth: u32) {
        for directive in parse_directives(text) {
            if let Err(err) = self.apply(from, directive, depth).await {
                warn!(agent = from, error = %err, "directive failed");
                let _ = self
                    .emit("backend.error", &format!("{from} directive failed: {err}"))
                    .await;
            }
        }
    }

    async fn apply(&self, from: &str, directive: Directive, depth: u32) -> Result<(), Error> {
        match directive {
            Directive::Message { to, body } => {
                if to == from {
                    return Err(Error::Message("refusing to message self".into()));
                }
                self.dispatch(&to, &body, Origin::peer(from, None), depth + 1)
                    .await?;
                Ok(())
            }
            Directive::Handoff { to, title, body } => {
                self.start_handoff(from, &to, &title, &body, depth).await?;
                Ok(())
            }
            Directive::Share { to, path } => self.share(from, &to, &path).await,
        }
    }

    async fn start_handoff(
        &self,
        from: &str,
        to: &str,
        title: &str,
        body: &str,
        depth: u32,
    ) -> Result<Task, Error> {
        if from == to {
            return Err(Error::Message("refusing to hand off to self".into()));
        }
        self.require(to).await?;
        let task = self
            .insert_task(to, title, body, Some(from.to_string()))
            .await?;
        let prompt = format!("Handoff from {from}: {title}\n\n{body}");
        match self
            .dispatch(
                to,
                &prompt,
                Origin::peer(from, Some(task.id.clone())),
                depth + 1,
            )
            .await
        {
            Ok(_) => self.reload_task(&task.id).await,
            Err(err) => {
                self.store
                    .update_task_status(&task.id, TaskStatus::Failed, &now())
                    .await?;
                Err(err)
            }
        }
    }

    async fn insert_task(
        &self,
        assignee: &str,
        title: &str,
        body: &str,
        created_by: Option<String>,
    ) -> Result<Task, Error> {
        let ts = now();
        let task = Task {
            id: new_id(),
            title: title.to_string(),
            body: body.to_string(),
            status: TaskStatus::Queued,
            assignee: assignee.to_string(),
            created_by,
            created_at: ts.clone(),
            updated_at: ts,
        };
        self.store.insert_task(&task).await?;
        self.emit(
            "task.created",
            &format!("task '{}' assigned to {assignee}", task.title),
        )
        .await?;
        Ok(task)
    }

    async fn reload_task(&self, id: &str) -> Result<Task, Error> {
        self.store
            .list_tasks()
            .await?
            .into_iter()
            .find(|task| task.id == id)
            .ok_or_else(|| Error::NotFound(id.to_string()))
    }

    async fn require(&self, name: &str) -> Result<Agent, Error> {
        self.store
            .get_agent(name)
            .await?
            .ok_or_else(|| Error::NotFound(name.to_string()))
    }

    async fn emit(&self, kind: &str, message: &str) -> Result<(), Error> {
        let event = self.store.append_event(kind, message).await?;
        let _ = self.bus.send(event);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clamp_limit;
    use crate::driver::{DriverError, TurnResponse};
    use crate::model::BackendConfig;
    use async_trait::async_trait;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Mutex;

    #[derive(Default)]
    struct Mem {
        agents: HashMap<String, Agent>,
        messages: Vec<Message>,
        tasks: Vec<Task>,
        events: Vec<Event>,
        next_event: i64,
    }

    #[derive(Clone, Default)]
    struct MemStore {
        inner: Arc<Mutex<Mem>>,
    }

    #[async_trait]
    impl Store for MemStore {
        async fn insert_agent(&self, agent: &Agent) -> Result<(), Error> {
            let mut mem = self.inner.lock().await;
            if mem.agents.contains_key(&agent.name) {
                return Err(Error::AlreadyExists(agent.name.clone()));
            }
            mem.agents.insert(agent.name.clone(), agent.clone());
            Ok(())
        }
        async fn update_agent(&self, agent: &Agent) -> Result<(), Error> {
            let mut mem = self.inner.lock().await;
            if !mem.agents.contains_key(&agent.name) {
                return Err(Error::NotFound(agent.name.clone()));
            }
            mem.agents.insert(agent.name.clone(), agent.clone());
            Ok(())
        }
        async fn delete_agent(&self, name: &str) -> Result<(), Error> {
            let mut mem = self.inner.lock().await;
            if mem.agents.remove(name).is_none() {
                return Err(Error::NotFound(name.to_string()));
            }
            mem.messages.retain(|m| m.agent_name != name);
            Ok(())
        }
        async fn get_agent(&self, name: &str) -> Result<Option<Agent>, Error> {
            Ok(self.inner.lock().await.agents.get(name).cloned())
        }
        async fn list_agents(&self) -> Result<Vec<Agent>, Error> {
            let mut agents: Vec<_> = self.inner.lock().await.agents.values().cloned().collect();
            agents.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(agents)
        }
        async fn append_message(&self, message: &Message) -> Result<(), Error> {
            self.inner.lock().await.messages.push(message.clone());
            Ok(())
        }
        async fn list_messages(&self, agent_name: &str, limit: u32) -> Result<Vec<Message>, Error> {
            let mem = self.inner.lock().await;
            let mut msgs: Vec<_> = mem
                .messages
                .iter()
                .filter(|m| m.agent_name == agent_name)
                .cloned()
                .collect();
            let limit = clamp_limit(limit) as usize;
            if msgs.len() > limit {
                msgs = msgs.split_off(msgs.len() - limit);
            }
            Ok(msgs)
        }
        async fn insert_task(&self, task: &Task) -> Result<(), Error> {
            self.inner.lock().await.tasks.push(task.clone());
            Ok(())
        }
        async fn update_task_status(
            &self,
            id: &str,
            status: TaskStatus,
            updated_at: &str,
        ) -> Result<(), Error> {
            let mut mem = self.inner.lock().await;
            let task = mem
                .tasks
                .iter_mut()
                .find(|t| t.id == id)
                .ok_or_else(|| Error::NotFound(id.to_string()))?;
            task.status = status;
            task.updated_at = updated_at.to_string();
            Ok(())
        }
        async fn list_tasks(&self) -> Result<Vec<Task>, Error> {
            Ok(self.inner.lock().await.tasks.clone())
        }
        async fn append_event(&self, kind: &str, message: &str) -> Result<Event, Error> {
            let mut mem = self.inner.lock().await;
            mem.next_event += 1;
            let event = Event {
                id: mem.next_event,
                kind: kind.to_string(),
                message: message.to_string(),
                created_at: now(),
            };
            mem.events.push(event.clone());
            Ok(event)
        }
        async fn list_events(&self, limit: u32) -> Result<Vec<Event>, Error> {
            let mem = self.inner.lock().await;
            let limit = clamp_limit(limit) as usize;
            Ok(mem.events.iter().rev().take(limit).cloned().collect())
        }
    }

    struct Script {
        calls: Arc<Mutex<Vec<ActiveSlot>>>,
    }

    #[async_trait]
    impl Driver for Script {
        async fn run_turn(&self, request: TurnRequest) -> Result<TurnResponse, DriverError> {
            self.calls.lock().await.push(request.agent.active_slot);
            if request.agent.active_slot == ActiveSlot::Primary && request.prompt.contains("FAIL") {
                return Err(DriverError::rate_limit("rate limit exceeded"));
            }
            let text = if request.agent.name == "alice" && request.prompt.contains("DELEGATE") {
                "[[pibot:handoff to=bob title=\"Review\"]]\nplease review\n[[/pibot]]".into()
            } else {
                format!("echo:{}", request.prompt)
            };
            Ok(TurnResponse {
                text,
                backend_label: request.agent.label(),
            })
        }
        async fn cancel(&self, _: &str) -> Result<(), DriverError> {
            Ok(())
        }
        async fn retire(&self, _: &str) -> Result<(), DriverError> {
            Ok(())
        }
        async fn shutdown(&self) -> Result<(), DriverError> {
            Ok(())
        }
    }

    fn acp(command: &str) -> BackendConfig {
        BackendConfig::Acp {
            command: command.into(),
            args: vec![],
            env: Default::default(),
        }
    }

    fn team(
        limit: usize,
    ) -> (
        Team<MemStore, Script>,
        Arc<Mutex<Vec<ActiveSlot>>>,
        MemStore,
    ) {
        let store = MemStore::default();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let script = Script {
            calls: calls.clone(),
        };
        let (bus, _rx) = broadcast::channel(32);
        let team = Team::new(store.clone(), script, limit, bus);
        (team, calls, store)
    }

    struct Workspace(PathBuf);

    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl Workspace {
        fn new(name: &str) -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "pibot-team-{name}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    async fn add(team: &Team<MemStore, Script>, name: &str, fallback: bool) -> Workspace {
        let workspace = Workspace::new(name);
        team.add_agent(NewAgent {
            name: name.into(),
            role: format!("{name} role"),
            workspace: workspace.0.clone(),
            backend: acp("primary"),
            fallback: fallback.then(|| acp("backup")),
        })
        .await
        .unwrap();
        workspace
    }

    #[tokio::test]
    async fn fallback_keeps_the_conversation_and_switches_once() {
        let (team, script, store) = team(2);
        let _ws = add(&team, "coder", true).await;
        let outcome = team.send("coder", "FAIL please").await.unwrap();
        assert!(outcome.reply.starts_with("echo:"));
        assert_eq!(outcome.backend, "acp:backup");
        let agent = store.get_agent("coder").await.unwrap().unwrap();
        assert_eq!(agent.active_slot, ActiveSlot::Fallback);
        let calls = script.lock().await.clone();
        assert_eq!(calls, vec![ActiveSlot::Primary, ActiveSlot::Fallback]);
        let events = store.list_events(20).await.unwrap();
        assert!(events.iter().any(|e| e.kind == "backend.fallback"));
        let messages = store.list_messages("coder", 20).await.unwrap();
        assert!(messages.iter().any(|m| m.role == Role::User));
        assert!(messages.iter().any(|m| m.role == Role::Agent));
    }

    #[tokio::test]
    async fn fallback_retries_primary_after_cooldown_and_reset() {
        let (team, script, store) = team(2);
        let _ws = add(&team, "coder", true).await;
        team.send("coder", "FAIL once").await.unwrap();
        team.send("coder", "FAIL twice").await.unwrap();
        assert_eq!(
            script.lock().await.clone(),
            vec![
                ActiveSlot::Primary,
                ActiveSlot::Fallback,
                ActiveSlot::Fallback
            ]
        );

        let mut agent = store.get_agent("coder").await.unwrap().unwrap();
        agent.fallback_since = Some("2000-01-01T00:00:00Z".into());
        store.update_agent(&agent).await.unwrap();
        let outcome = team.send("coder", "FAIL after cooldown").await.unwrap();
        assert!(outcome.reply.contains("FAIL after cooldown"));
        assert_eq!(
            script.lock().await.clone(),
            vec![
                ActiveSlot::Primary,
                ActiveSlot::Fallback,
                ActiveSlot::Fallback,
                ActiveSlot::Primary,
                ActiveSlot::Fallback,
            ]
        );

        let reset = team.reset_backend("coder").await.unwrap();
        assert_eq!(reset.active_slot, ActiveSlot::Primary);
        assert!(reset.fallback_since.is_none());
        let outcome = team.send("coder", "hello again").await.unwrap();
        assert_eq!(outcome.backend, "acp:primary");
        assert_eq!(
            store.get_agent("coder").await.unwrap().unwrap().active_slot,
            ActiveSlot::Primary
        );
    }

    #[tokio::test]
    async fn handoff_creates_a_task_and_wakes_the_assignee() {
        let (team, _, store) = team(2);
        let _alice = add(&team, "alice", false).await;
        let _bob = add(&team, "bob", false).await;
        team.send("alice", "DELEGATE this").await.unwrap();
        let tasks = store.list_tasks().await.unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].assignee, "bob");
        assert_eq!(tasks[0].status, TaskStatus::Done);
        assert_eq!(tasks[0].created_by.as_deref(), Some("alice"));
        let bob = store.list_messages("bob", 20).await.unwrap();
        assert!(bob.iter().any(|m| m.role == Role::Peer));
        assert!(bob
            .iter()
            .any(|m| m.role == Role::Agent && m.body.contains("please review")));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn run_gate_queues_past_the_limit() {
        let entered = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(AtomicBool::new(false));
        let driver = HoldDriver {
            entered: entered.clone(),
            release: release.clone(),
        };
        let store = MemStore::default();
        let (bus, _rx) = broadcast::channel(8);
        let gated = Arc::new(Team::new(store, driver, 2, bus));
        let mut _workspaces = Vec::new();
        for name in ["a", "b", "c"] {
            let workspace = Workspace::new(name);
            gated
                .add_agent(NewAgent {
                    name: name.into(),
                    role: "role".into(),
                    workspace: workspace.0.clone(),
                    backend: acp("primary"),
                    fallback: None,
                })
                .await
                .unwrap();
            _workspaces.push(workspace);
        }
        let mut joins = Vec::new();
        for name in ["a", "b", "c"] {
            let gated = gated.clone();
            let name = name.to_string();
            joins.push(tokio::spawn(async move {
                gated.send(&name, "HOLD").await.unwrap();
            }));
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            while entered.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("two runs should enter");
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(entered.load(Ordering::SeqCst), 2);
        release.store(true, Ordering::SeqCst);
        for join in joins {
            join.await.unwrap();
        }
        assert_eq!(entered.load(Ordering::SeqCst), 3);
    }

    struct HoldDriver {
        entered: Arc<AtomicUsize>,
        release: Arc<AtomicBool>,
    }

    #[async_trait]
    impl Driver for HoldDriver {
        async fn run_turn(&self, _: TurnRequest) -> Result<TurnResponse, DriverError> {
            self.entered.fetch_add(1, Ordering::SeqCst);
            while !self.release.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Ok(TurnResponse {
                text: "ok".into(),
                backend_label: "hold".into(),
            })
        }
        async fn cancel(&self, _: &str) -> Result<(), DriverError> {
            Ok(())
        }
        async fn retire(&self, _: &str) -> Result<(), DriverError> {
            Ok(())
        }
        async fn shutdown(&self) -> Result<(), DriverError> {
            Ok(())
        }
    }
}
