use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use pibot_core::{BackendConfig, Error};
use serde::Deserialize;

fn default_bind() -> String {
    "127.0.0.1:7420".into()
}
fn default_conc() -> usize {
    2
}
fn default_workers() -> usize {
    2
}
fn default_true() -> bool {
    true
}
fn default_idle() -> u64 {
    120
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeclaredAgent {
    pub name: String,
    pub role: String,
    #[serde(default)]
    pub workspace: Option<String>,
    pub backend: BackendConfig,
    #[serde(default)]
    pub fallback: Option<BackendConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default)]
    pub data_dir: Option<PathBuf>,
    #[serde(default = "default_conc")]
    pub max_concurrent_agents: usize,
    #[serde(default = "default_workers")]
    pub worker_threads: usize,
    #[serde(default = "default_true")]
    pub auto_approve_permissions: bool,
    #[serde(default = "default_idle")]
    pub idle_shutdown_secs: u64,
    #[serde(default)]
    pub agents: Vec<DeclaredAgent>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: default_bind(),
            data_dir: None,
            max_concurrent_agents: default_conc(),
            worker_threads: default_workers(),
            auto_approve_permissions: true,
            idle_shutdown_secs: default_idle(),
            agents: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub bind: String,
    pub data_dir: PathBuf,
    pub max_concurrent_agents: usize,
    pub worker_threads: usize,
    pub auto_approve_permissions: bool,
    pub idle_shutdown_secs: u64,
    pub agents: Vec<DeclaredAgent>,
}

impl RuntimeConfig {
    pub fn from_config(config: Config) -> Self {
        let data_dir = config
            .data_dir
            .clone()
            .or_else(|| std::env::var_os("PIBOT_DATA_DIR").map(PathBuf::from))
            .unwrap_or_else(default_data_dir);
        Self {
            bind: config.bind,
            data_dir,
            max_concurrent_agents: config.max_concurrent_agents.max(1),
            worker_threads: config.worker_threads.max(1),
            auto_approve_permissions: config.auto_approve_permissions,
            idle_shutdown_secs: config.idle_shutdown_secs,
            agents: config.agents,
        }
    }

    pub fn ephemeral(data_dir: PathBuf) -> Self {
        Self {
            bind: "127.0.0.1:0".into(),
            data_dir,
            max_concurrent_agents: 2,
            worker_threads: 2,
            auto_approve_permissions: true,
            idle_shutdown_secs: 120,
            agents: Vec::new(),
        }
    }
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn default_config_path() -> PathBuf {
    if let Some(path) = std::env::var_os("PIBOT_CONFIG") {
        return PathBuf::from(path);
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join("pibot/config.toml");
    }
    home_dir().join(".config/pibot/config.toml")
}

pub fn default_data_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(xdg).join("pibot");
    }
    home_dir().join(".local/share/pibot")
}

pub fn load_config(explicit: Option<&Path>) -> Result<Config, Error> {
    let path = explicit
        .map(Path::to_path_buf)
        .unwrap_or_else(default_config_path);
    if !path.exists() {
        return Ok(Config::default());
    }
    let text = fs::read_to_string(&path)
        .map_err(|e| Error::Message(format!("read {}: {e}", path.display())))?;
    toml::from_str(&text).map_err(|e| Error::Message(format!("config {}: {e}", path.display())))
}

pub fn resolve_workspace(
    data_dir: &Path,
    name: &str,
    configured: Option<&str>,
) -> Result<PathBuf, Error> {
    match configured {
        Some(path) if Path::new(path).is_absolute() => Ok(PathBuf::from(path)),
        Some(path) => Ok(data_dir.join("workspaces").join(path)),
        None => Ok(data_dir.join("workspaces").join(name)),
    }
}

pub fn client_base_url(config: &Config, server: Option<&str>) -> Result<String, Error> {
    if let Some(server) = server {
        return Ok(server.trim_end_matches('/').to_string());
    }
    let addr: SocketAddr = config
        .bind
        .parse()
        .map_err(|e| Error::Message(format!("bind address: {e}")))?;
    let ip = if addr.ip().is_unspecified() {
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
    } else {
        addr.ip()
    };
    Ok(format!("http://{ip}:{}", addr.port()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_parses() {
        let text = include_str!("../../../packaging/config.example.toml");
        let config: Config = toml::from_str(text).unwrap();
        assert_eq!(config.max_concurrent_agents, 2);
        assert_eq!(config.idle_shutdown_secs, 120);
        assert!(config.auto_approve_permissions);
        assert_eq!(config.agents.len(), 2);
        assert_eq!(config.agents[0].name, "coder");
        assert!(config.agents[0].fallback.is_some());
    }

    #[test]
    fn unspecified_bind_is_localhost_for_the_cli() {
        let config = Config {
            bind: "0.0.0.0:7420".into(),
            ..Config::default()
        };
        let url = client_base_url(&config, None).unwrap();
        assert_eq!(url, "http://127.0.0.1:7420");
    }
}
