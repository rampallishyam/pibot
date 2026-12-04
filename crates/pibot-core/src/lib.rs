//! Domain types and team orchestration for pibot.
//!
//! Agents, messages, tasks, handoff directives, provider fallback, and the
//! per-host run gate live here. Process spawning and HTTP stay in the other crates.

mod directive;
mod driver;
mod error;
mod fallback;
mod model;
mod sandbox;
mod store;
mod team;

pub use directive::{parse_directives, Directive};
pub use driver::{Driver, DriverError, DriverErrorKind, TurnRequest, TurnResponse};
pub use error::Error;
pub use model::{
    clamp_limit, now, validate_name, ActiveSlot, Agent, BackendConfig, Event, Message, NewAgent,
    Role, Task, TaskStatus, MAX_DIRECTIVE_DEPTH,
};
pub use sandbox::{copy_shared_file, sandbox_path};
pub use store::Store;
pub use team::{Origin, SendOutcome, Team};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
