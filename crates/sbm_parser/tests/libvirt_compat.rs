//! The libvirt parsers on captured `virsh` output, and container detection
//! against a filesystem root the test controls. Always run; the scripts
//! against real libvirt are in libvirt_driver.rs.

use std::process::{Command, Stdio};

use sbm_parser::libvirt::*;
use sbm_parser::script::cmd_marker;

/// An overview as the script prints it, from `virsh` 10.0 on the test driver.
fn captured_overview() -> String {
    format!(
        "{version}\nCompiled against library: libvirt 10.0.0\nUsing library: libvirt 10.0.0\nUsing API: TEST 10.0.0\nRunning hypervisor: TEST 0.0.2\n\nSbVirtRc=0\n\
         {list}\n6f1a2b3c-4d5e-4f60-8172-839405a6b7c8 web\n11111111-2222-4333-8444-555555555555 paused one\n0b9e8d7c-6b5a-4c3d-9e2f-1a0b9c8d7e6f db\n\nSbVirtRc=0\n\
         {autostart}\n\nSbVirtRc=0\n\
         {persistent}\n6f1a2b3c-4d5e-4f60-8172-839405a6b7c8\n11111111-2222-4333-8444-555555555555\n0b9e8d7c-6b5a-4c3d-9e2f-1a0b9c8d7e6f\n\nSbVirtRc=0\n\
         {stats}\nDomain: 'db'\n  state.state=6\n  state.reason=1\n\nDomain: 'paused one'\n  state.state=7\n  state.reason=1\n\nDomain: 'web'\n  state.state=1\n  state.reason=1\n  balloon.current=524288\n  balloon.maximum=524288\n  vcpu.current=2\n  vcpu.maximum=2\n\nSbVirtRc=0\n",
        version = cmd_marker(KEY_VERSION),
        list = cmd_marker(KEY_LIST),
        autostart = cmd_marker(KEY_AUTOSTART),
        persistent = cmd_marker(KEY_PERSISTENT),
        stats = cmd_marker(KEY_STATS),
    )
}

#[test]
fn the_overview_joins_names_uuids_and_states() {
    let overview = parse_overview(&captured_overview()).expect("overview");
    let guests = guests(&overview);
    assert_eq!(guests.len(), 3);
    let web = guests.iter().find(|guest| guest.name == "web").unwrap();
    assert_eq!(web.id, "6f1a2b3c-4d5e-4f60-8172-839405a6b7c8");
    assert_eq!(
        (web.vcpu, web.mem_bytes),
        (Some(2), Some(512 * 1024 * 1024))
    );
    assert!(!web.autostart && web.persistent);

    // Crashed: stopped, force stop offered, and starting destroys it first.
    let db = guests.iter().find(|guest| guest.name == "db").unwrap();
    assert_eq!(
        (db.state, db.state_reason.as_deref()),
        (GuestState::Stopped, Some("crashed"))
    );
    assert!(db.actions.contains(&PowerAction::ForceStop));
    assert_eq!(
        power_plan(db, PowerAction::Start),
        Some(vec![VirtAction::ForceStop, VirtAction::Start])
    );

    // PM-suspended: paused, but `resume` does not wake it.
    let paused = guests
        .iter()
        .find(|guest| guest.name == "paused one")
        .unwrap();
    assert_eq!(paused.state, GuestState::Paused);
    assert!(!paused.actions.contains(&PowerAction::Resume));
    assert_eq!(power_plan(paused, PowerAction::Resume), None);
}

#[test]
fn a_cut_off_or_failed_section_is_an_error_not_an_empty_list() {
    let full = captured_overview();
    let cut = &full[..full.find("SbVirtRc=0\n").unwrap() + 3];
    assert!(
        matches!(parse_overview(cut), Err(VirtError::Malformed { .. })),
        "{:?}",
        parse_overview(cut)
    );

    let refused = format!(
        "{}\nerror: failed to connect to the hypervisor\nerror: authentication unavailable: no polkit agent available to authenticate action 'org.libvirt.unix.manage'\n\nSbVirtRc=1\n",
        cmd_marker(KEY_LIST)
    );
    assert!(matches!(
        parse_overview(&refused),
        Err(VirtError::PermissionDenied { .. })
    ));
    assert_eq!(
        parse_overview(&format!("{}\n", cmd_marker(KEY_MISSING))),
        Err(VirtError::NotInstalled)
    );
    assert!(parse_overview("").is_err());
}

#[test]
fn virsh_errors_are_classified_by_what_helps() {
    let cases = [
        (
            "error: failed to connect to the hypervisor\nerror: Failed to connect socket to '/var/run/libvirt/libvirt-sock': Permission denied",
            "permission",
        ),
        (
            "error: failed to connect to the hypervisor\nerror: Failed to connect socket to '/var/run/libvirt/libvirt-sock': No such file or directory",
            "connect",
        ),
        ("error: failed to get domain 'nope'", "missing"),
        ("error: Domain is already active", "state"),
        (
            "error: Requested operation is not valid: domain is not running",
            "state",
        ),
        ("error: internal error: something else", "other"),
    ];
    for (text, kind) in cases {
        let got = match classify_error(text) {
            VirtError::PermissionDenied { .. } => "permission",
            VirtError::ConnectFailed { .. } => "connect",
            VirtError::DomainNotFound { .. } => "missing",
            VirtError::InvalidState { .. } => "state",
            _ => "other",
        };
        assert_eq!(got, kind, "{text}");
    }
}

#[test]
fn guest_states_follow_libvirt_codes() {
    assert_eq!(GuestState::from_libvirt(1, 0), GuestState::Running);
    assert_eq!(GuestState::from_libvirt(3, 11), GuestState::Starting);
    assert_eq!(GuestState::from_libvirt(3, 2), GuestState::Migrating);
    assert_eq!(GuestState::from_libvirt(4, 1), GuestState::Stopping);
    assert_eq!(GuestState::from_libvirt(5, 1), GuestState::Stopped);
    assert_eq!(GuestState::from_libvirt(0, 0), GuestState::Unknown);
    assert_eq!(GuestState::from_libvirt(42, 0), GuestState::Unknown);
    assert!(offered_actions(GuestState::Migrating, true).is_empty());
    assert!(PowerAction::ForceStop.destructive() && !PowerAction::Shutdown.destructive());
}

/// The probe reads container markers under a root the test builds, so the
/// answer never depends on the machine running the tests (`/.dockerenv`,
/// `/run/systemd/container` of a CI container).
fn probe_under(root: &std::path::Path) -> VirtHostProbe {
    // The tools the probe reads files with, and no virsh.
    let bin = tempfile::tempdir().unwrap();
    for tool in ["cat", "tr", "sed"] {
        let found = ["/usr/bin", "/bin"]
            .iter()
            .map(|dir| std::path::Path::new(dir).join(tool))
            .find(|path| path.exists())
            .unwrap();
        std::os::unix::fs::symlink(found, bin.path().join(tool)).unwrap();
    }
    let output = Command::new("/bin/sh")
        .args([
            "-c",
            &probe_script("test:///default", root.to_str().unwrap()),
        ])
        .env("PATH", bin.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    parse_probe(&String::from_utf8_lossy(&output.stdout)).unwrap()
}

#[test]
fn container_detection_reads_only_the_given_root() {
    let bare = tempfile::tempdir().unwrap();
    assert_eq!(
        probe_under(bare.path()),
        VirtHostProbe {
            container: None,
            libvirt: None
        }
    );

    let lxc = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(lxc.path().join("run/systemd")).unwrap();
    std::fs::write(lxc.path().join("run/systemd/container"), "lxc\n").unwrap();
    assert_eq!(probe_under(lxc.path()).container.as_deref(), Some("lxc"));

    let docker = tempfile::tempdir().unwrap();
    std::fs::write(docker.path().join(".dockerenv"), "").unwrap();
    assert_eq!(
        probe_under(docker.path()).container.as_deref(),
        Some("docker")
    );

    let podman = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(podman.path().join("run")).unwrap();
    std::fs::write(podman.path().join("run/.containerenv"), "").unwrap();
    assert_eq!(
        probe_under(podman.path()).container.as_deref(),
        Some("podman")
    );

    let environ = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(environ.path().join("proc/1")).unwrap();
    std::fs::write(
        environ.path().join("proc/1/environ"),
        "HOME=/\0container=systemd-nspawn\0",
    )
    .unwrap();
    assert_eq!(
        probe_under(environ.path()).container.as_deref(),
        Some("systemd-nspawn")
    );
}

#[test]
fn domain_names_are_one_literal_argument() {
    let script = action_script(SYSTEM_URI, VirtAction::Start, "a'b; rm -rf /");
    assert!(
        script.contains("start --domain 'a'\\''b; rm -rf /'"),
        "{script}"
    );
    let console = console_command(SYSTEM_URI, "-x");
    assert_eq!(
        console,
        "virsh --connect 'qemu:///system' console --force --domain '-x'"
    );
}
