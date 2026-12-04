#[test]
fn help_and_version() {
    let bin = env!("CARGO_BIN_EXE_pibot");
    let help = std::process::Command::new(bin)
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    let text = String::from_utf8(help.stdout).unwrap();
    assert!(text.contains("daemon"));
    assert!(text.contains("agent"));
    assert!(text.contains("tasks"));
    let version = std::process::Command::new(bin)
        .arg("--version")
        .output()
        .unwrap();
    assert!(version.status.success());
    let daemon = std::process::Command::new(bin)
        .args(["daemon", "--help"])
        .output()
        .unwrap();
    assert!(daemon.status.success());
    let daemon_help = String::from_utf8(daemon.stdout).unwrap();
    assert!(!daemon_help.contains("--server"));
    assert!(daemon_help.contains("--insecure"));
    assert!(daemon_help.contains("Disable API authentication"));
    let agent = std::process::Command::new(bin)
        .args(["agent", "--help"])
        .output()
        .unwrap();
    let agent_help = String::from_utf8(agent.stdout).unwrap();
    assert!(agent_help.contains("--server"));
    let add = std::process::Command::new(bin)
        .args(["agent", "add", "--help"])
        .output()
        .unwrap();
    let add_help = String::from_utf8(add.stdout).unwrap();
    assert!(add_help.contains("--env"));
}

#[test]
fn daemon_requires_a_private_token_and_the_cli_reads_it() {
    let root = std::env::temp_dir().join(format!(
        "pibot-cli-auth-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let data = root.join("data");
    let config_home = root.join("config");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&config_home).unwrap();
    let bin = env!("CARGO_BIN_EXE_pibot");
    let daemon = start_daemon(bin, &data, &config_home, &root, false);
    let port = daemon.port;
    let token_path = data.join("api-token");
    let token = std::fs::read_to_string(&token_path).unwrap();
    let token = token.trim();
    assert_eq!(token.len(), 64);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&token_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(http_status(port, "/api/health", None), 401);
    assert_eq!(http_status(port, "/", None), 401);
    assert_eq!(http_status(port, "/api/events", None), 401);
    assert_eq!(http_status(port, "/api/health", Some(token)), 200);
    assert_eq!(http_status(port, "/", Some(token)), 200);

    let listed = std::process::Command::new(bin)
        .args([
            "agent",
            "--server",
            &format!("http://127.0.0.1:{port}"),
            "list",
        ])
        .env_remove("PIBOT_TOKEN")
        .env("HOME", &root)
        .env("XDG_CONFIG_HOME", &config_home)
        .env("PIBOT_DATA_DIR", &data)
        .output()
        .unwrap();
    assert!(
        listed.status.success(),
        "stdout {}\nstderr {}",
        String::from_utf8_lossy(&listed.stdout),
        String::from_utf8_lossy(&listed.stderr)
    );
    assert!(String::from_utf8_lossy(&listed.stdout).contains("no agents"));
    drop(daemon);

    let insecure = start_daemon(bin, &data, &config_home, &root, true);
    assert_eq!(http_status(insecure.port, "/api/health", None), 200);
    drop(insecure);
    let _ = std::fs::remove_dir_all(&root);
}

struct Daemon {
    child: Option<std::process::Child>,
    port: u16,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn start_daemon(
    bin: &str,
    data: &std::path::Path,
    config_home: &std::path::Path,
    home: &std::path::Path,
    insecure: bool,
) -> Daemon {
    let mut args = vec![
        "daemon".to_string(),
        "--bind".into(),
        "127.0.0.1:0".into(),
        "--data-dir".into(),
        data.display().to_string(),
    ];
    if insecure {
        args.push("--insecure".into());
    }
    let mut child = std::process::Command::new(bin)
        .args(&args)
        .env_remove("PIBOT_TOKEN")
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", config_home)
        .env("PIBOT_DATA_DIR", data)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let reader = std::io::BufReader::new(stderr);
        for line in std::io::BufRead::lines(reader) {
            let Ok(line) = line else { break };
            if line.contains("listening on http://") {
                let _ = tx.send(line);
            }
        }
    });
    let line = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .unwrap_or_else(|_| panic!("daemon did not listen"));
    let port = line
        .rsplit_once(':')
        .and_then(|(_, port)| port.trim().parse().ok())
        .expect("listen port");
    Daemon {
        child: Some(child),
        port,
    }
}

fn http_status(port: u16, path: &str, token: Option<&str>) -> u16 {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let auth = token
        .map(|token| format!("Authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Connection: close\r\n\r\n"
    )
    .unwrap();
    let mut buf = String::new();
    let _ = stream.read_to_string(&mut buf);
    buf.split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse()
        .unwrap_or(0)
}
