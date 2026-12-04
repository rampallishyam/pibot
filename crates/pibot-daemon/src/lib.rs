//! pibot daemon: one process that supervises a team of agents and exposes
//! an HTTP API, a server-sent event stream, a websocket, and a tiny web UI.

mod config;
mod drivers;
mod http;
mod openai;
mod serve;
mod state;

pub use config::{
    client_base_url, ensure_bind_is_authenticated, host_allowed, is_loopback_bind, load_config,
    resolve_token, resolve_workspace, Config, DeclaredAgent, RuntimeConfig,
};
pub use http::router;
pub use serve::{init_tracing, run};
pub use state::{build_state, AppState};
