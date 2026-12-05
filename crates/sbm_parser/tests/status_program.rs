//! The one-shot status program runs under a plain `sh -c` and parses.
#![cfg(target_os = "linux")]

use std::process::Command;

use sbm_parser::{
    SystemType, commands, parse_status,
    script::{CUSTOM_CMD_SEPARATOR, parse_script_output, status_program},
};

#[test]
fn status_program_runs_without_installation_and_parses() {
    let program = status_program(SystemType::Linux);
    assert!(
        !program.contains(CUSTOM_CMD_SEPARATOR),
        "no custom commands"
    );
    assert!(!program.contains("custom_cmds"));
    assert_eq!(status_program(SystemType::Windows), "");

    let home = tempfile::tempdir().unwrap();
    let output = Command::new("sh")
        .arg("-c")
        .arg(&program)
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let raw = parse_script_output(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(raw.get(commands::ECHO).map(|s| s.trim()), Some("__linux"));
    let status = parse_status(SystemType::Linux, &raw);
    assert!(!status.cpu.is_empty(), "cpu ticks parsed");
    assert!(status.mem.is_some(), "meminfo parsed");
    assert!(status.uptime.is_some() || raw.contains_key(commands::UPTIME));
}
