use std::fs;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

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
fn default_idle() -> u64 {
    120
}
fn default_cooldown() -> u64 {
    600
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
    /// When false (the default), ACP permission requests are cancelled.
    /// True answers them with the first allow option, with nobody in the loop.
    #[serde(default)]
    pub auto_approve_permissions: bool,
    #[serde(default = "default_idle")]
    pub idle_shutdown_secs: u64,
    /// Bearer token. `PIBOT_TOKEN` overrides this when it is non-empty.
    /// When both are unset, the daemon loads or creates `<data_dir>/api-token`.
    #[serde(default)]
    pub token: Option<String>,
    /// Disable API authentication. Anyone who can reach `bind` can register an
    /// agent and run a command. The CLI flag `--insecure` sets the same opt-out.
    #[serde(default)]
    pub insecure: bool,
    /// Extra Host header names allowed besides localhost and loopback.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    /// How long to stay on a fallback backend before trying the primary again.
    #[serde(default = "default_cooldown")]
    pub fallback_cooldown_secs: u64,
    /// Allow workspaces outside the data directory. System directories stay forbidden.
    #[serde(default)]
    pub allow_any_workspace: bool,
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
            auto_approve_permissions: false,
            idle_shutdown_secs: default_idle(),
            token: None,
            insecure: false,
            allowed_hosts: Vec::new(),
            fallback_cooldown_secs: default_cooldown(),
            allow_any_workspace: false,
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
    pub token: Option<String>,
    pub allowed_hosts: Vec<String>,
    pub insecure: bool,
    pub fallback_cooldown: Duration,
    pub allow_any_workspace: bool,
    pub agents: Vec<DeclaredAgent>,
}

impl RuntimeConfig {
    pub fn from_config(config: Config) -> Self {
        let data_dir = resolve_data_dir(&config);
        let token = resolve_token(config.token.as_deref());
        Self {
            bind: config.bind,
            data_dir,
            max_concurrent_agents: config.max_concurrent_agents.max(1),
            worker_threads: config.worker_threads.max(1),
            auto_approve_permissions: config.auto_approve_permissions,
            idle_shutdown_secs: config.idle_shutdown_secs,
            token,
            allowed_hosts: config.allowed_hosts,
            insecure: config.insecure,
            fallback_cooldown: Duration::from_secs(config.fallback_cooldown_secs),
            allow_any_workspace: config.allow_any_workspace,
            agents: config.agents,
        }
    }

    /// `--insecure` opts out of authentication. It does not clear a config opt-out.
    pub fn insecure(mut self, insecure: bool) -> Self {
        self.insecure |= insecure;
        self
    }

    pub fn ephemeral(data_dir: PathBuf) -> Self {
        Self {
            bind: "127.0.0.1:0".into(),
            data_dir,
            max_concurrent_agents: 2,
            worker_threads: 2,
            auto_approve_permissions: true,
            idle_shutdown_secs: 120,
            token: None,
            allowed_hosts: Vec::new(),
            // Callers that serve this config without `run` must set a token or
            // opt out. Production `run` never uses this constructor.
            insecure: false,
            fallback_cooldown: Duration::from_secs(600),
            allow_any_workspace: false,
            agents: Vec::new(),
        }
    }
}

/// `PIBOT_TOKEN` wins over the config file so the secret can stay out of toml.
pub fn resolve_token(config_token: Option<&str>) -> Option<String> {
    if let Ok(value) = std::env::var("PIBOT_TOKEN") {
        let value = value.trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    config_token
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
}

pub fn resolve_data_dir(config: &Config) -> PathBuf {
    config
        .data_dir
        .clone()
        .or_else(|| std::env::var_os("PIBOT_DATA_DIR").map(PathBuf::from))
        .unwrap_or_else(default_data_dir)
}

pub fn api_token_path(data_dir: &Path) -> PathBuf {
    data_dir.join("api-token")
}

/// Token the CLI should send. Environment and config win; otherwise the file
/// the daemon writes on first start.
pub fn client_api_token(config: &Config) -> Result<Option<String>, Error> {
    if let Some(token) = resolve_token(config.token.as_deref()) {
        return Ok(Some(token));
    }
    read_api_token(&resolve_data_dir(config))
}

pub fn read_api_token(data_dir: &Path) -> Result<Option<String>, Error> {
    let path = api_token_path(data_dir);
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)
        .map_err(|err| Error::Message(format!("read {}: {err}", path.display())))?;
    let token = text.trim();
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        return Err(Error::Message(format!(
            "API token in {} is empty or invalid",
            path.display()
        )));
    }
    restrict_mode(&path, 0o600)?;
    Ok(Some(token.to_string()))
}

/// Load `<data_dir>/api-token`, or create it mode `0600` on first start.
pub fn load_or_create_api_token(data_dir: &Path) -> Result<String, Error> {
    if let Some(token) = read_api_token(data_dir)? {
        return Ok(token);
    }
    let token = generate_api_token()?;
    write_api_token(data_dir, &token)?;
    Ok(token)
}

fn generate_api_token() -> Result<String, Error> {
    let mut bytes = [0u8; 32];
    let mut file = fs::File::open("/dev/urandom")
        .map_err(|err| Error::Message(format!("open /dev/urandom: {err}")))?;
    std::io::Read::read_exact(&mut file, &mut bytes)
        .map_err(|err| Error::Message(format!("read /dev/urandom: {err}")))?;
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(token, "{byte:02x}");
    }
    Ok(token)
}

fn write_api_token(data_dir: &Path, token: &str) -> Result<(), Error> {
    fs::create_dir_all(data_dir)
        .map_err(|err| Error::Message(format!("create {}: {err}", data_dir.display())))?;
    restrict_mode(data_dir, 0o700)?;
    let path = api_token_path(data_dir);
    let tmp = data_dir.join(".api-token.tmp");
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&tmp)
            .map_err(|err| Error::Message(format!("write {}: {err}", tmp.display())))?;
        use std::io::Write;
        writeln!(file, "{token}")
            .map_err(|err| Error::Message(format!("write {}: {err}", tmp.display())))?;
    }
    restrict_mode(&tmp, 0o600)?;
    fs::rename(&tmp, &path)
        .map_err(|err| Error::Message(format!("rename {}: {err}", path.display())))?;
    restrict_mode(&path, 0o600)?;
    Ok(())
}

fn restrict_mode(path: &Path, mode: u32) -> Result<(), Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|err| Error::Message(format!("chmod {}: {err}", path.display())))?;
    }
    let _ = (path, mode);
    Ok(())
}

pub fn is_loopback_bind(bind: &str) -> bool {
    bind.parse::<SocketAddr>()
        .map(|addr| addr.ip().is_loopback())
        .unwrap_or(false)
}

/// Authentication is required on every bind address unless `insecure` is set.
pub fn ensure_api_is_authenticated(token: Option<&str>, insecure: bool) -> Result<(), Error> {
    if insecure || token.is_some_and(|value| !value.trim().is_empty()) {
        Ok(())
    } else {
        Err(Error::Message(
            "refusing to start without an API token. pibot writes one to the data directory on first start, or set `token` / PIBOT_TOKEN. Pass --insecure to disable authentication.".into(),
        ))
    }
}

pub fn host_allowed(host_header: &str, extra: &[String]) -> bool {
    let host = host_without_port(host_header);
    const LOOPBACK: &[&str] = &["localhost", "127.0.0.1", "::1", "[::1]"];
    LOOPBACK.iter().any(|item| item.eq_ignore_ascii_case(&host))
        || extra.iter().any(|item| item.eq_ignore_ascii_case(&host))
}

fn host_without_port(value: &str) -> String {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix('[') {
        if let Some((inside, _)) = rest.split_once(']') {
            return format!("[{inside}]");
        }
    }
    if value.matches(':').count() == 1 {
        value.split(':').next().unwrap_or(value).to_string()
    } else {
        value.to_string()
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
    allow_any_workspace: bool,
) -> Result<PathBuf, Error> {
    let path = match configured.map(str::trim).filter(|value| !value.is_empty()) {
        None => data_dir.join("workspaces").join(name),
        Some(raw) => {
            let raw_path = Path::new(raw);
            if raw_path
                .components()
                .any(|component| matches!(component, Component::ParentDir))
            {
                return Err(Error::BadPath(format!(
                    "workspace must not contain '..': {raw}"
                )));
            }
            if raw_path.is_absolute() {
                lexical_normalize(raw_path)?
            } else {
                data_dir.join("workspaces").join(raw_path)
            }
        }
    };
    let path = if path.is_absolute() {
        lexical_normalize(&path)?
    } else {
        lexical_normalize(
            &std::env::current_dir()
                .map_err(|e| Error::Message(e.to_string()))?
                .join(path),
        )?
    };
    if is_system_path(&path) {
        return Err(Error::BadPath(format!(
            "workspace is in a system directory: {}",
            path.display()
        )));
    }
    if !allow_any_workspace {
        let root = lexical_normalize(data_dir)?;
        if !path.starts_with(&root) {
            return Err(Error::BadPath(format!(
                "workspace must stay under {} (set allow_any_workspace = true to override)",
                root.display()
            )));
        }
    }
    Ok(path)
}

fn lexical_normalize(path: &Path) -> Result<PathBuf, Error> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(Error::BadPath(format!(
                    "workspace must not contain '..': {}",
                    path.display()
                )));
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if !out.is_absolute() {
        return Err(Error::BadPath(format!(
            "workspace must be absolute after normalization: {}",
            out.display()
        )));
    }
    Ok(out)
}

fn is_system_path(path: &Path) -> bool {
    const ROOTS: &[&str] = &[
        "/etc", "/proc", "/sys", "/dev", "/boot", "/root", "/bin", "/sbin", "/lib", "/lib64",
        "/usr", "/run",
    ];
    let text = path.to_string_lossy();
    ROOTS
        .iter()
        .any(|root| text == *root || text.starts_with(&format!("{root}/")))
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
        assert!(!config.auto_approve_permissions);
        assert!(!config.insecure);
        assert_eq!(config.agents.len(), 2);
        assert_eq!(config.agents[0].name, "coder");
        assert!(config.agents[0].fallback.is_some());
        assert_eq!(config.fallback_cooldown_secs, 600);
    }

    #[test]
    fn authentication_does_not_depend_on_the_bind_address() {
        assert!(is_loopback_bind("127.0.0.1:7420"));
        assert!(is_loopback_bind("[::1]:7420"));
        assert!(!is_loopback_bind("0.0.0.0:7420"));
        assert!(!is_loopback_bind("192.168.1.20:7420"));
        assert!(ensure_api_is_authenticated(None, false).is_err());
        assert!(ensure_api_is_authenticated(Some("  "), false).is_err());
        assert!(ensure_api_is_authenticated(Some("secret"), false).is_ok());
        assert!(ensure_api_is_authenticated(None, true).is_ok());
        assert!(!Config::default().auto_approve_permissions);
        assert!(!Config::default().insecure);
    }

    #[test]
    fn api_token_file_is_private_and_stable() {
        let dir = std::env::temp_dir().join(format!(
            "pibot-token-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        let first = load_or_create_api_token(&dir).unwrap();
        assert_eq!(first.len(), 64);
        assert!(first.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_eq!(load_or_create_api_token(&dir).unwrap(), first);
        assert_eq!(
            read_api_token(&dir).unwrap().as_deref(),
            Some(first.as_str())
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&api_token_path(&dir)), 0o600);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_allow_list_includes_loopback_and_configured_names() {
        assert!(host_allowed("localhost:7420", &[]));
        assert!(host_allowed("127.0.0.1:7420", &[]));
        assert!(host_allowed("[::1]:7420", &[]));
        assert!(host_allowed("pi.local:7420", &["pi.local".into()]));
        assert!(!host_allowed("evil.example", &[]));
        assert!(!host_allowed("127.0.0.1.evil.example", &[]));
    }

    #[test]
    fn workspace_paths_stay_in_the_data_dir() {
        let data = PathBuf::from("/var/lib/pibot");
        let inside = resolve_workspace(&data, "coder", None, false).unwrap();
        assert_eq!(inside, PathBuf::from("/var/lib/pibot/workspaces/coder"));
        let nested = resolve_workspace(&data, "coder", Some("notes"), false).unwrap();
        assert_eq!(nested, PathBuf::from("/var/lib/pibot/workspaces/notes"));
        assert!(resolve_workspace(&data, "coder", Some("../etc"), false).is_err());
        assert!(resolve_workspace(&data, "coder", Some("/etc"), false).is_err());
        assert!(resolve_workspace(&data, "coder", Some("/etc/passwd"), true).is_err());
        assert!(resolve_workspace(&data, "coder", Some("/tmp/work"), false).is_err());
        let outside = resolve_workspace(&data, "coder", Some("/tmp/work"), true).unwrap();
        assert_eq!(outside, PathBuf::from("/tmp/work"));
        let explicit = resolve_workspace(
            &data,
            "coder",
            Some("/var/lib/pibot/workspaces/coder"),
            false,
        )
        .unwrap();
        assert_eq!(explicit, PathBuf::from("/var/lib/pibot/workspaces/coder"));
    }

    #[test]
    fn packaging_does_not_cap_agents_at_512m() {
        let unit = include_str!("../../../packaging/pibot.service");
        assert!(!unit.contains("MemoryMax=512M"));
        assert!(unit.contains("# Environment=PATH="));
        assert!(unit.contains("ExecStart=@BIN@ daemon"));
        assert!(unit.contains("@BIN@ marker"));
        assert!(unit.contains("api-token"));
        assert!(!unit.contains("--insecure"));
        let script = include_str!("../../../scripts/install.sh");
        assert!(script.contains("^ExecStart=@BIN@ daemon"));
        assert!(script.contains("--with-mock"));
        assert!(!script.contains("s|@BIN@|"));
        let release = include_str!("../../../install.sh");
        assert!(release.contains("sha256sum"));
        assert!(release.contains("x86_64-unknown-linux-gnu"));
        assert!(release.contains("aarch64-unknown-linux-gnu"));
        assert!(release.contains("/usr/local/bin"));
        assert!(release.contains(".local/bin"));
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
