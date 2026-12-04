//! SQLite store for pibot. The database file is the source of truth for
//! agents, conversations, tasks, and the event log. SQLite runs in WAL mode
//! with `synchronous=NORMAL`, which is a better fit for a Raspberry Pi SD card
//! than the default full sync.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use pibot_core::{
    clamp_limit, now, ActiveSlot, Agent, BackendConfig, Error, Event, Message, Role, Store, Task,
    TaskStatus,
};
use rusqlite::{params, Connection, OptionalExtension};

const MIGRATION_SQL: &str = include_str!("../migrations/001_init.sql");

#[derive(Clone)]
pub struct SqliteStore {
    conn: Arc<Mutex<Connection>>,
    path: PathBuf,
}

impl SqliteStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::Message(e.to_string()))?;
            restrict_dir(parent)?;
        }
        let conn = with_private_umask(|| {
            let conn = Connection::open(&path).map_err(|e| Error::Message(e.to_string()))?;
            tune(&conn)?;
            migrate(&conn)?;
            Ok(conn)
        })?;
        restrict_db_files(&path);
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            path,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn with<T>(&self, f: impl FnOnce(&Connection) -> Result<T, Error>) -> Result<T, Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| Error::Message("sqlite lock poisoned".into()))?;
        f(&conn)
    }
}

fn with_private_umask<T>(body: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    #[cfg(unix)]
    {
        static LOCK: Mutex<()> = Mutex::new(());
        let _guard = LOCK
            .lock()
            .map_err(|_| Error::Message("umask lock poisoned".into()))?;
        let previous = rustix::process::umask(rustix::fs::Mode::from_bits_truncate(0o077));
        let result = body();
        rustix::process::umask(previous);
        result
    }
    #[cfg(not(unix))]
    body()
}

fn restrict_dir(path: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| Error::Message(e.to_string()))?;
    }
    let _ = path;
    Ok(())
}

fn restrict_db_files(db: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [db.to_path_buf(), wal_path(db), shm_path(db)] {
            if path.exists() {
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
    let _ = db;
}

fn wal_path(db: &Path) -> PathBuf {
    PathBuf::from(format!("{}-wal", db.display()))
}

fn shm_path(db: &Path) -> PathBuf {
    PathBuf::from(format!("{}-shm", db.display()))
}

fn tune(conn: &Connection) -> Result<(), Error> {
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| Error::Message(e.to_string()))?;
    let _: String = conn
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .map_err(|e| Error::Message(e.to_string()))?;
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")
        .map_err(|e| Error::Message(e.to_string()))?;
    Ok(())
}

fn migrate(conn: &Connection) -> Result<(), Error> {
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| Error::Message(e.to_string()))?;
    if version < 1 {
        conn.execute_batch(MIGRATION_SQL)
            .map_err(|e| Error::Message(format!("migration: {e}")))?;
        conn.execute_batch("PRAGMA user_version = 2;")
            .map_err(|e| Error::Message(e.to_string()))?;
    } else if version < 2 {
        conn.execute_batch(
            "ALTER TABLE agents ADD COLUMN fallback_since TEXT; PRAGMA user_version = 2;",
        )
        .map_err(|e| Error::Message(format!("migration: {e}")))?;
    }
    Ok(())
}

fn map_sql(err: rusqlite::Error) -> Error {
    match err {
        rusqlite::Error::SqliteFailure(info, _)
            if info.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            Error::AlreadyExists(info.to_string())
        }
        other => Error::Message(other.to_string()),
    }
}

fn map_agent(row: &rusqlite::Row<'_>) -> rusqlite::Result<Agent> {
    let backend_json: String = row.get(4)?;
    let fallback_json: Option<String> = row.get(5)?;
    let backend: BackendConfig = serde_json::from_str(&backend_json).map_err(|e| {
        rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::other(e.to_string())))
    })?;
    let fallback = match fallback_json {
        Some(json) => Some(serde_json::from_str(&json).map_err(|e| {
            rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::other(e.to_string())))
        })?),
        None => None,
    };
    let slot: String = row.get(6)?;
    Ok(Agent {
        id: row.get(0)?,
        name: row.get(1)?,
        role: row.get(2)?,
        workspace: PathBuf::from(row.get::<_, String>(3)?),
        backend,
        fallback,
        active_slot: ActiveSlot::parse(&slot),
        fallback_since: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

const AGENT_COLS: &str = "id, name, role, workspace, backend_json, fallback_json, active_slot, fallback_since, created_at, updated_at";

#[async_trait]
impl Store for SqliteStore {
    async fn insert_agent(&self, agent: &Agent) -> Result<(), Error> {
        let agent = agent.clone();
        self.with(move |conn| {
            let backend = serde_json::to_string(&agent.backend)
                .map_err(|e| Error::Message(e.to_string()))?;
            let fallback = match &agent.fallback {
                Some(backend) => Some(
                    serde_json::to_string(backend).map_err(|e| Error::Message(e.to_string()))?,
                ),
                None => None,
            };
            conn.execute(
                "INSERT INTO agents (id, name, role, workspace, backend_json, fallback_json, active_slot, fallback_since, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    agent.id,
                    agent.name,
                    agent.role,
                    agent.workspace.display().to_string(),
                    backend,
                    fallback,
                    agent.active_slot.as_str(),
                    agent.fallback_since,
                    agent.created_at,
                    agent.updated_at,
                ],
            )
            .map_err(map_sql)?;
            Ok(())
        })
    }

    async fn update_agent(&self, agent: &Agent) -> Result<(), Error> {
        let agent = agent.clone();
        self.with(move |conn| {
            let backend = serde_json::to_string(&agent.backend)
                .map_err(|e| Error::Message(e.to_string()))?;
            let fallback = match &agent.fallback {
                Some(backend) => Some(
                    serde_json::to_string(backend).map_err(|e| Error::Message(e.to_string()))?,
                ),
                None => None,
            };
            let changed = conn
                .execute(
                    "UPDATE agents SET role=?1, workspace=?2, backend_json=?3, fallback_json=?4, active_slot=?5, fallback_since=?6, updated_at=?7 WHERE name=?8",
                    params![
                        agent.role,
                        agent.workspace.display().to_string(),
                        backend,
                        fallback,
                        agent.active_slot.as_str(),
                        agent.fallback_since,
                        agent.updated_at,
                        agent.name,
                    ],
                )
                .map_err(map_sql)?;
            if changed == 0 {
                return Err(Error::NotFound(agent.name));
            }
            Ok(())
        })
    }

    async fn delete_agent(&self, name: &str) -> Result<(), Error> {
        let name = name.to_string();
        self.with(move |conn| {
            let changed = conn
                .execute("DELETE FROM agents WHERE name=?1", params![name])
                .map_err(map_sql)?;
            if changed == 0 {
                return Err(Error::NotFound(name));
            }
            Ok(())
        })
    }

    async fn get_agent(&self, name: &str) -> Result<Option<Agent>, Error> {
        let name = name.to_string();
        self.with(move |conn| {
            let sql = format!("SELECT {AGENT_COLS} FROM agents WHERE name=?1");
            conn.query_row(&sql, params![name], map_agent)
                .optional()
                .map_err(map_sql)
        })
    }

    async fn list_agents(&self) -> Result<Vec<Agent>, Error> {
        self.with(|conn| {
            let sql = format!("SELECT {AGENT_COLS} FROM agents ORDER BY name");
            let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
            let rows = stmt
                .query_map([], map_agent)
                .map_err(map_sql)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql)?;
            Ok(rows)
        })
    }

    async fn append_message(&self, message: &Message) -> Result<(), Error> {
        let message = message.clone();
        self.with(move |conn| {
            conn.execute(
                "INSERT INTO messages (id, agent_name, role, peer_name, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    message.id,
                    message.agent_name,
                    message.role.as_str(),
                    message.peer_name,
                    message.body,
                    message.created_at,
                ],
            )
            .map_err(map_sql)?;
            Ok(())
        })
    }

    async fn list_messages(&self, agent_name: &str, limit: u32) -> Result<Vec<Message>, Error> {
        let agent_name = agent_name.to_string();
        let limit = clamp_limit(limit);
        self.with(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, agent_name, role, peer_name, body, created_at FROM (
                        SELECT rowid AS rid, id, agent_name, role, peer_name, body, created_at
                        FROM messages WHERE agent_name=?1
                        ORDER BY rid DESC LIMIT ?2
                    ) ORDER BY rid ASC",
                )
                .map_err(map_sql)?;
            let rows = stmt
                .query_map(params![agent_name, limit], |row| {
                    let role: String = row.get(2)?;
                    Ok(Message {
                        id: row.get(0)?,
                        agent_name: row.get(1)?,
                        role: Role::parse(&role),
                        peer_name: row.get(3)?,
                        body: row.get(4)?,
                        created_at: row.get(5)?,
                    })
                })
                .map_err(map_sql)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql)?;
            Ok(rows)
        })
    }

    async fn insert_task(&self, task: &Task) -> Result<(), Error> {
        let task = task.clone();
        self.with(move |conn| {
            conn.execute(
                "INSERT INTO tasks (id, title, body, status, assignee, created_by, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    task.id,
                    task.title,
                    task.body,
                    task.status.as_str(),
                    task.assignee,
                    task.created_by,
                    task.created_at,
                    task.updated_at,
                ],
            )
            .map_err(map_sql)?;
            Ok(())
        })
    }

    async fn update_task_status(
        &self,
        id: &str,
        status: TaskStatus,
        updated_at: &str,
    ) -> Result<(), Error> {
        let id = id.to_string();
        let updated_at = updated_at.to_string();
        self.with(move |conn| {
            let changed = conn
                .execute(
                    "UPDATE tasks SET status=?1, updated_at=?2 WHERE id=?3",
                    params![status.as_str(), updated_at, id],
                )
                .map_err(map_sql)?;
            if changed == 0 {
                return Err(Error::NotFound(id));
            }
            Ok(())
        })
    }

    async fn list_tasks(&self) -> Result<Vec<Task>, Error> {
        self.with(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, title, body, status, assignee, created_by, created_at, updated_at
                     FROM tasks ORDER BY created_at",
                )
                .map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| {
                    let status: String = row.get(3)?;
                    Ok(Task {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        body: row.get(2)?,
                        status: TaskStatus::parse(&status),
                        assignee: row.get(4)?,
                        created_by: row.get(5)?,
                        created_at: row.get(6)?,
                        updated_at: row.get(7)?,
                    })
                })
                .map_err(map_sql)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql)?;
            Ok(rows)
        })
    }

    async fn append_event(&self, kind: &str, message: &str) -> Result<Event, Error> {
        let kind = kind.to_string();
        let message = message.to_string();
        self.with(move |conn| {
            let created_at = now();
            conn.execute(
                "INSERT INTO events (kind, message, created_at) VALUES (?1, ?2, ?3)",
                params![kind, message, created_at],
            )
            .map_err(map_sql)?;
            let id = conn.last_insert_rowid();
            Ok(Event {
                id,
                kind,
                message,
                created_at,
            })
        })
    }

    async fn list_events(&self, limit: u32) -> Result<Vec<Event>, Error> {
        let limit = clamp_limit(limit);
        self.with(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, kind, message, created_at FROM events ORDER BY id DESC LIMIT ?1",
                )
                .map_err(map_sql)?;
            let rows = stmt
                .query_map(params![limit], |row| {
                    Ok(Event {
                        id: row.get(0)?,
                        kind: row.get(1)?,
                        message: row.get(2)?,
                        created_at: row.get(3)?,
                    })
                })
                .map_err(map_sql)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql)?;
            Ok(rows)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pibot_core::{BackendConfig, NewAgent};

    struct TempDb(PathBuf);

    impl Drop for TempDb {
        fn drop(&mut self) {
            if let Some(parent) = self.0.parent() {
                let _ = std::fs::remove_dir_all(parent);
            }
        }
    }

    impl std::ops::Deref for TempDb {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl AsRef<Path> for TempDb {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    fn temp_db() -> TempDb {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "pibot-store-{}-{}-{}",
            std::process::id(),
            chrono_millis(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDb(dir.join("pibot.db"))
    }

    fn chrono_millis() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    }

    #[tokio::test]
    async fn crud_and_cascade() {
        let path = temp_db();
        let store = SqliteStore::open(&path).unwrap();
        let agent = NewAgent {
            name: "coder".into(),
            role: "writes code".into(),
            workspace: path.parent().unwrap().join("ws"),
            backend: BackendConfig::Acp {
                command: "mock-acp-agent".into(),
                args: vec!["--stdio".into()],
                env: Default::default(),
            },
            fallback: Some(BackendConfig::Openai {
                base_url: "http://127.0.0.1:11434/v1".into(),
                model: "qwen".into(),
                api_key: None,
                api_key_env: Some("OLLAMA_API_KEY".into()),
            }),
        }
        .into_agent()
        .unwrap();
        store.insert_agent(&agent).await.unwrap();
        assert!(store.insert_agent(&agent).await.is_err());
        store
            .append_message(&Message {
                id: "m1".into(),
                agent_name: "coder".into(),
                role: Role::User,
                peer_name: None,
                body: "hello".into(),
                created_at: now(),
            })
            .await
            .unwrap();
        store
            .insert_task(&Task {
                id: "t1".into(),
                title: "do it".into(),
                body: "now".into(),
                status: TaskStatus::Queued,
                assignee: "coder".into(),
                created_by: None,
                created_at: now(),
                updated_at: now(),
            })
            .await
            .unwrap();
        store
            .update_task_status("t1", TaskStatus::Done, &now())
            .await
            .unwrap();
        let event = store.append_event("agent.added", "coder").await.unwrap();
        assert!(event.id >= 1);
        assert_eq!(store.list_messages("coder", 10).await.unwrap().len(), 1);
        assert_eq!(
            store.list_tasks().await.unwrap()[0].status,
            TaskStatus::Done
        );
        let mut switched = agent.clone();
        switched.active_slot = ActiveSlot::Fallback;
        store.update_agent(&switched).await.unwrap();
        assert_eq!(
            store.get_agent("coder").await.unwrap().unwrap().active_slot,
            ActiveSlot::Fallback
        );
        store.delete_agent("coder").await.unwrap();
        assert!(store.list_messages("coder", 10).await.unwrap().is_empty());
        assert!(store.get_agent("coder").await.unwrap().is_none());
        let reloaded = SqliteStore::open(&path).unwrap();
        assert!(reloaded.get_agent("coder").await.unwrap().is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn database_files_and_directory_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_db();
        let _store = SqliteStore::open(&path).unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        assert_eq!(mode(&path), 0o600);
        let wal = std::path::PathBuf::from(format!("{}-wal", path.display()));
        let shm = std::path::PathBuf::from(format!("{}-shm", path.display()));
        assert!(wal.exists(), "wal file was not created");
        assert!(shm.exists(), "shm file was not created");
        assert_eq!(mode(&wal), 0o600);
        assert_eq!(mode(&shm), 0o600);
    }
}
