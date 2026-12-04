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
}
