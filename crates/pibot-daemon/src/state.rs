use std::sync::Arc;

use pibot_core::{now, ActiveSlot, Error, NewAgent, Store, Team};
use pibot_store::SqliteStore;
use tokio::sync::broadcast;

use crate::config::{resolve_workspace, RuntimeConfig};
use crate::drivers::LiveDriver;

struct Inner {
    team: Team<SqliteStore, LiveDriver>,
    config: RuntimeConfig,
}

#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

impl AppState {
    pub fn team(&self) -> &Team<SqliteStore, LiveDriver> {
        &self.inner.team
    }

    pub fn config(&self) -> &RuntimeConfig {
        &self.inner.config
    }

    pub fn subscribe(&self) -> broadcast::Receiver<pibot_core::Event> {
        self.inner.team.bus.subscribe()
    }
}

pub async fn build_state(config: RuntimeConfig) -> Result<AppState, Error> {
    std::fs::create_dir_all(&config.data_dir).map_err(|e| Error::Message(e.to_string()))?;
    std::fs::create_dir_all(config.data_dir.join("workspaces"))
        .map_err(|e| Error::Message(e.to_string()))?;
    let store = SqliteStore::open(config.data_dir.join("pibot.db"))?;
    let (bus, _rx) = broadcast::channel(256);
    let driver = LiveDriver::new(
        store.clone(),
        bus.clone(),
        config.auto_approve_permissions,
        config.idle_shutdown_secs,
    );
    driver.spawn_reaper();
    let team = Team::with_cooldown(
        store,
        driver,
        config.max_concurrent_agents,
        bus,
        config.fallback_cooldown,
    );
    sync_declared(&team, &config).await?;
    Ok(AppState {
        inner: Arc::new(Inner { team, config }),
    })
}

async fn sync_declared(
    team: &Team<SqliteStore, LiveDriver>,
    config: &RuntimeConfig,
) -> Result<(), Error> {
    for declared in &config.agents {
        let workspace = resolve_workspace(
            &config.data_dir,
            &declared.name,
            declared.workspace.as_deref(),
            config.allow_any_workspace,
        )?;
        std::fs::create_dir_all(&workspace).map_err(|e| Error::Message(e.to_string()))?;
        if let Some(mut existing) = team.store().get_agent(&declared.name).await? {
            let same_backend =
                existing.backend == declared.backend && existing.fallback == declared.fallback;
            existing.role = declared.role.clone();
            existing.workspace = workspace;
            existing.backend = declared.backend.clone();
            existing.fallback = declared.fallback.clone();
            if !same_backend {
                existing.active_slot = ActiveSlot::Primary;
                existing.fallback_since = None;
            }
            existing.updated_at = now();
            team.store().update_agent(&existing).await?;
        } else {
            team.add_agent(NewAgent {
                name: declared.name.clone(),
                role: declared.role.clone(),
                workspace,
                backend: declared.backend.clone(),
                fallback: declared.fallback.clone(),
            })
            .await?;
        }
    }
    Ok(())
}
