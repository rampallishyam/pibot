use async_trait::async_trait;

use crate::error::Error;
use crate::model::{Agent, Event, Message, Task, TaskStatus};

#[async_trait]
pub trait Store: Send + Sync {
    async fn insert_agent(&self, agent: &Agent) -> Result<(), Error>;
    async fn update_agent(&self, agent: &Agent) -> Result<(), Error>;
    async fn delete_agent(&self, name: &str) -> Result<(), Error>;
    async fn get_agent(&self, name: &str) -> Result<Option<Agent>, Error>;
    async fn list_agents(&self) -> Result<Vec<Agent>, Error>;
    async fn append_message(&self, message: &Message) -> Result<(), Error>;
    async fn list_messages(&self, agent_name: &str, limit: u32) -> Result<Vec<Message>, Error>;
    async fn insert_task(&self, task: &Task) -> Result<(), Error>;
    async fn update_task_status(
        &self,
        id: &str,
        status: TaskStatus,
        updated_at: &str,
    ) -> Result<(), Error>;
    async fn list_tasks(&self) -> Result<Vec<Task>, Error>;
    async fn append_event(&self, kind: &str, message: &str) -> Result<Event, Error>;
    async fn list_events(&self, limit: u32) -> Result<Vec<Event>, Error>;
}
