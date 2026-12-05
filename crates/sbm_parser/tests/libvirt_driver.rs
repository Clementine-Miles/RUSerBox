//! The libvirt scripts against real libvirt: `virsh` with the built-in test
//! driver, which runs libvirt's own API code over an in-memory hypervisor
//! and needs no daemon. `tests/fixtures/libvirt/node.xml` defines a running,
//! a shut-off and a paused guest.
//!
//! The test driver's state lives in each `virsh` process, so every call
//! starts from the file: an action is checked by its own exit status and
//! error, not by a later listing.
//!
//! Ignored by default because they need `virsh` (libvirt-clients):
//! `cargo test -p sbm_parser --test libvirt_driver -- --ignored`

use std::process::{Command, Stdio};

use sbm_parser::libvirt::*;

fn uri() -> String {
    format!(
        "test://{}/tests/fixtures/libvirt/node.xml",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn run(script: &str, path: &str) -> String {
    let output = Command::new("/bin/sh")
        .args(["-c", script])
        .env("PATH", path)
        .stdin(Stdio::null())
        .output()
        .expect("sh");
    assert!(
        output.status.success(),
        "the script itself exits 0: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn sh(script: &str) -> String {
    run(script, &std::env::var("PATH").unwrap_or_default())
}

const WEB: &str = "6f1a2b3c-4d5e-4f60-8172-839405a6b7c8";
const DB: &str = "0b9e8d7c-6b5a-4c3d-9e2f-1a0b9c8d7e6f";
const PAUSED: &str = "11111111-2222-4333-8444-555555555555";

#[test]
#[ignore = "requires virsh (libvirt-clients)"]
fn the_overview_reads_every_guest_with_its_uuid_and_state() {
    let overview = parse_overview(&sh(&overview_script(&uri()))).expect("overview");
    let version = overview.version.clone().expect("virsh version");
    assert!(version.libvirt.is_some(), "{version:?}");
    assert_eq!(version.hypervisor.as_deref(), Some("TEST"));
    let guests = guests(&overview);
    let names: Vec<&str> = guests.iter().map(|guest| guest.name.as_str()).collect();
    assert_eq!(names, ["db", "paused one", "web"]);

    let by_id = |id: &str| guests.iter().find(|guest| guest.id == id).unwrap();
    let web = by_id(WEB);
    assert_eq!(web.state, GuestState::Running);
    assert!(web.persistent);
    assert_eq!(
        web.actions.iter().copied().collect::<Vec<_>>(),
        [
            PowerAction::Shutdown,
            PowerAction::Reboot,
            PowerAction::ForceStop,
            PowerAction::Suspend
        ]
    );
    let db = by_id(DB);
    assert_eq!(db.state, GuestState::Stopped);
    assert_eq!(
        db.actions.iter().copied().collect::<Vec<_>>(),
        [PowerAction::Start]
    );
    // A name with a space is still one guest, joined by UUID.
    let paused = by_id(PAUSED);
    assert_eq!(paused.state, GuestState::Paused);
    assert!(paused.actions.contains(&PowerAction::Resume));
}

#[test]
#[ignore = "requires virsh (libvirt-clients)"]
fn actions_succeed_or_fail_with_a_classified_error() {
    let act = |action, domain: &str| parse_action(&sh(&action_script(&uri(), action, domain)));
    assert_eq!(act(VirtAction::Start, DB), Ok(()));
    assert_eq!(act(VirtAction::ForceStop, WEB), Ok(()));
    assert_eq!(act(VirtAction::Suspend, WEB), Ok(()));
    assert_eq!(act(VirtAction::Resume, PAUSED), Ok(()));
    assert_eq!(act(VirtAction::Shutdown, WEB), Ok(()));
    // By name too, including one that needs quoting.
    assert_eq!(act(VirtAction::Resume, "paused one"), Ok(()));

    assert!(
        matches!(
            act(VirtAction::Start, WEB),
            Err(VirtError::InvalidState { .. })
        ),
        "{:?}",
        act(VirtAction::Start, WEB)
    );
    assert!(matches!(
        act(VirtAction::Start, "nope"),
        Err(VirtError::DomainNotFound { .. })
    ));
    // A name that looks like an option is still a domain name.
    assert!(matches!(
        act(VirtAction::Start, "--help"),
        Err(VirtError::DomainNotFound { .. })
    ));
}

#[test]
#[ignore = "requires virsh (libvirt-clients)"]
fn a_missing_virsh_or_an_unreachable_daemon_is_reported_as_such() {
    // No virsh on PATH: the script says so instead of failing obscurely.
    let missing = run(&overview_script(&uri()), "/nonexistent");
    assert_eq!(parse_overview(&missing), Err(VirtError::NotInstalled));
    let probe = parse_probe(&run(
        &probe_script(&uri(), "/nonexistent-root"),
        "/nonexistent",
    ))
    .expect("probe");
    assert_eq!(probe.libvirt, None);

    // A socket that is not there.
    let unreachable = sh(&overview_script(
        "qemu+unix:///system?socket=/nonexistent/libvirt-sock",
    ));
    assert!(
        matches!(
            parse_overview(&unreachable),
            Err(VirtError::ConnectFailed { .. })
        ),
        "{unreachable}"
    );

    // A reachable driver probes with its version.
    let probe = parse_probe(&sh(&probe_script(&uri(), "/nonexistent-root"))).expect("probe");
    assert!(probe.libvirt.is_some());
}
