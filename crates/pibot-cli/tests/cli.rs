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
