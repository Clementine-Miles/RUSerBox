//! The service backends against real Dinit, s6, s6-rc and OpenRC.
//!
//! Each test runs the managers in a Linux root that has them installed (an
//! Alpine root with `dinit`, `s6`, `s6-rc` and `openrc`; see
//! docs/TESTING.md), through `chroot`, and drives them only with the
//! commands this crate generates: [`DETECT_SCRIPT`], [`listing_commands`]
//! and [`ServiceManagerType::command_for`] wrapped by [`as_root`]. No output
//! is faked.
//!
//! Ignored by default: they need root and `RUSERBOX_INIT_ROOT` naming that
//! root. They create their services under names starting with `rbx-` and
//! remove them, and the daemons they start, when they finish.
//!
//! `cargo test -p sbm_parser --test init_backends -- --ignored --test-threads=1`

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sbm_parser::output::CommandOutput;
use sbm_parser::service::*;

/// One manager setup at a time: they share `/run` paths detection looks at.
static SERIAL: Mutex<()> = Mutex::new(());

const IGNORE: &str = "requires root and RUSERBOX_INIT_ROOT (a root with dinit, s6, s6-rc, openrc)";

fn root() -> PathBuf {
    PathBuf::from(std::env::var_os("RUSERBOX_INIT_ROOT").expect("RUSERBOX_INIT_ROOT"))
}

/// `sh -c script` inside the root, with only the variables given.
fn run_in(env: &[(&str, &str)], script: &str) -> CommandOutput {
    let output = Command::new("chroot")
        .arg(root())
        .args(["/bin/sh", "-c", script])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("HOME", "/root")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()
        .expect("chroot");
    CommandOutput {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        succeeded: output.status.success(),
    }
}

fn must(env: &[(&str, &str)], script: &str) -> String {
    let output = run_in(env, script);
    assert!(output.succeeded, "{script}: {}", output.combined());
    output.stdout
}

/// A daemon inside the root, killed and reaped when the test ends, followed
/// by a cleanup script.
struct Daemons {
    children: Vec<Child>,
    cleanup: String,
}

impl Daemons {
    fn new(cleanup: &str) -> Self {
        Self {
            children: Vec::new(),
            cleanup: cleanup.to_string(),
        }
    }

    fn spawn(&mut self, env: &[(&str, &str)], argv: &[&str]) {
        let child = Command::new("chroot")
            .arg(root())
            .args(argv)
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("HOME", "/root")
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn daemon");
        self.children.push(child);
    }
}

impl Drop for Daemons {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = run_in(&[], &self.cleanup);
    }
}

fn wait_for(env: &[(&str, &str)], condition: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !run_in(env, condition).succeeded {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for: {condition}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn probe(env: &[(&str, &str)]) -> ServiceManagerProbe {
    parse_probe(&must(env, DETECT_SCRIPT))
}

fn listing(env: &[(&str, &str)], manager: &DetectedManager) -> ServiceListing {
    let outputs: HashMap<String, CommandOutput> = listing_commands(manager)
        .into_iter()
        .map(|(name, command)| (name.to_string(), run_in(env, &command)))
        .collect();
    parse_listing(manager, &outputs)
        .unwrap_or_else(|error| panic!("{:?}: {}", manager.kind, error.detail))
}

fn unit<'a>(listing: &'a ServiceListing, scope: ServiceScope, name: &str) -> &'a ServiceUnit {
    listing
        .units
        .iter()
        .find(|unit| unit.scope == scope && unit.name == name)
        .unwrap_or_else(|| panic!("{name} ({scope:?}) not listed: {:?}", listing.units))
}

/// Run one offered action the way the app does: refuse what is not offered,
/// wrap root actions.
fn act(
    env: &[(&str, &str)],
    manager: ServiceManagerType,
    unit: &ServiceUnit,
    action: ServiceAction,
) -> CommandOutput {
    assert!(
        unit.actions.contains(&action),
        "{} does not offer {}: {:?}",
        unit.name,
        action.as_str(),
        unit.actions
    );
    let command = manager
        .command_for(unit, action)
        .expect("a command for an offered action");
    let command = if manager.needs_root(unit) {
        as_root(&command)
    } else {
        command
    };
    run_in(env, &command)
}

fn done(output: CommandOutput) {
    assert!(
        output.succeeded,
        "the manager refused: {}",
        output.combined()
    );
}

fn write_file(path: &str, body: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let full = root().join(path.trim_start_matches('/'));
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(&full, body).unwrap();
    std::fs::set_permissions(&full, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
#[ignore = "requires root and RUSERBOX_INIT_ROOT (a root with dinit, s6, s6-rc, openrc)"]
fn dinit_system_and_user_daemons_list_and_act() {
    let _serial = SERIAL.lock().unwrap_or_else(|poison| poison.into_inner());
    let _ = IGNORE;
    let user_env: &[(&str, &str)] = &[
        ("XDG_RUNTIME_DIR", "/tmp/rbx-xdg"),
        ("XDG_CONFIG_HOME", "/tmp/rbx-cfg"),
    ];
    let mut daemons = Daemons::new("rm -rf /etc/dinit.d /tmp/rbx-xdg /tmp/rbx-cfg /run/dinitctl");

    // System daemon: a boot service with waits-for.d (what `dinitctl enable`
    // edits), one enabled service, one that fails, one that is only described.
    write_file(
        "/etc/dinit.d/boot",
        "type = internal\nwaits-for.d = boot.d\n",
        0o644,
    );
    write_file(
        "/etc/dinit.d/rbx-web",
        "type = process\ncommand = /bin/sleep 10000\n",
        0o644,
    );
    write_file(
        "/etc/dinit.d/rbx-broken",
        "type = process\ncommand = /bin/false\nrestart = false\n",
        0o644,
    );
    write_file(
        "/etc/dinit.d/rbx-idle",
        "type = process\ncommand = /bin/sleep 10000\n",
        0o644,
    );
    write_file(
        "/etc/dinit.d/rbx-tpl@",
        "type = process\ncommand = /bin/sleep 10000\n",
        0o644,
    );
    must(
        &[],
        "mkdir -p /etc/dinit.d/boot.d && ln -s ../rbx-web /etc/dinit.d/boot.d/rbx-web",
    );
    // User daemon: its own catalog, a boot service without waits-for.d, so
    // no enable/disable.
    write_file("/tmp/rbx-cfg/dinit.d/boot", "type = internal\n", 0o644);
    write_file(
        "/tmp/rbx-cfg/dinit.d/rbx-sync",
        "type = process\ncommand = /bin/sleep 10000\n",
        0o644,
    );
    must(&[], "mkdir -p /tmp/rbx-xdg && chmod 700 /tmp/rbx-xdg");

    daemons.spawn(
        &[],
        &[
            "/usr/sbin/dinit",
            "-s",
            "-q",
            "-d",
            "/etc/dinit.d",
            "-p",
            "/run/dinitctl",
            "boot",
        ],
    );
    daemons.spawn(
        user_env,
        &[
            "/usr/sbin/dinit",
            "-u",
            "-q",
            "-d",
            "/tmp/rbx-cfg/dinit.d",
            "-p",
            "/tmp/rbx-xdg/dinitctl",
        ],
    );
    wait_for(&[], "dinitctl -s list | grep -q 'rbx-web (pid'");
    wait_for(
        user_env,
        "test -S /tmp/rbx-xdg/dinitctl && dinitctl -u list >/dev/null",
    );
    must(&[], "dinitctl -s start rbx-broken >/dev/null 2>&1; true");
    wait_for(&[], "dinitctl -s list | grep -q 'rbx-broken (exit status'");

    let probe = probe(user_env);
    let manager = probe.select(None).expect("a manager").clone();
    assert_eq!(manager.kind, ServiceManagerType::Dinit, "{probe:?}");

    let listed = listing(user_env, &manager);
    assert_eq!(listed.notice, None, "{:?}", listed.detail);
    let web = unit(&listed, ServiceScope::System, "rbx-web");
    assert_eq!(web.state, ServiceState::Running);
    assert_eq!(web.enabled, Some(true));
    assert!(
        web.sub_state
            .as_deref()
            .is_some_and(|detail| detail.starts_with("pid: "))
    );
    let broken = unit(&listed, ServiceScope::System, "rbx-broken");
    assert_eq!(broken.state, ServiceState::Failed);
    assert_eq!(broken.result.as_deref(), Some("exit status: 1"));
    let idle = unit(&listed, ServiceScope::System, "rbx-idle").clone();
    assert_eq!(
        (idle.state, idle.enabled),
        (ServiceState::Stopped, Some(false))
    );
    assert!(
        !listed.units.iter().any(|unit| unit.name.ends_with('@')),
        "templates are not services"
    );
    let boot = unit(&listed, ServiceScope::System, "boot");
    assert_eq!(boot.enabled, None, "boot is what others are enabled into");
    let sync = unit(&listed, ServiceScope::User, "rbx-sync").clone();
    assert_eq!((sync.state, sync.enabled), (ServiceState::Stopped, None));
    assert!(!sync.actions.contains(&ServiceAction::Enable));

    // Actions, each confirmed by a fresh listing.
    done(act(user_env, manager.kind, &idle, ServiceAction::Start));
    done(act(user_env, manager.kind, &idle, ServiceAction::Enable));
    let listed = listing(user_env, &manager);
    let idle = unit(&listed, ServiceScope::System, "rbx-idle").clone();
    assert_eq!(
        (idle.state, idle.enabled),
        (ServiceState::Running, Some(true))
    );
    must(&[], "test -e /etc/dinit.d/boot.d/rbx-idle");
    done(act(user_env, manager.kind, &idle, ServiceAction::Disable));
    done(act(user_env, manager.kind, &idle, ServiceAction::Stop));
    let listed = listing(user_env, &manager);
    let idle = unit(&listed, ServiceScope::System, "rbx-idle");
    assert_eq!(
        (idle.state, idle.enabled),
        (ServiceState::Stopped, Some(false))
    );

    let pid_before = unit(&listed, ServiceScope::System, "rbx-web")
        .sub_state
        .clone();
    let web = unit(&listed, ServiceScope::System, "rbx-web").clone();
    done(act(user_env, manager.kind, &web, ServiceAction::Restart));
    let listed = listing(user_env, &manager);
    let web = unit(&listed, ServiceScope::System, "rbx-web");
    assert_eq!(web.state, ServiceState::Running);
    assert_ne!(web.sub_state, pid_before, "restart replaced the process");

    // The user daemon, without root.
    assert!(!manager.kind.needs_root(&sync));
    done(act(user_env, manager.kind, &sync, ServiceAction::Start));
    let listed = listing(user_env, &manager);
    assert_eq!(
        unit(&listed, ServiceScope::User, "rbx-sync").state,
        ServiceState::Running
    );

    // Without the user daemon's environment the user scope is a notice.
    let listed = listing(&[], &manager);
    assert_eq!(
        listed.notice,
        Some(ServiceListingNotice::UserScopeUnavailable)
    );
    assert!(
        listed
            .units
            .iter()
            .all(|unit| unit.scope == ServiceScope::System)
    );

    // A failure the manager reports is a failure, not a success.
    let mut missing = idle.clone();
    missing.name = "rbx-missing".into();
    missing.actions.insert(0, ServiceAction::Start);
    let failed = act(user_env, manager.kind, &missing, ServiceAction::Start);
    assert!(!failed.succeeded, "{}", failed.combined());
}

#[test]
#[ignore = "requires root and RUSERBOX_INIT_ROOT (a root with dinit, s6, s6-rc, openrc)"]
fn s6_supervision_and_s6_rc_are_told_apart_and_act() {
    let _serial = SERIAL.lock().unwrap_or_else(|poison| poison.into_inner());
    let mut daemons =
        Daemons::new("rm -rf /run/service /run/rbx-scan /run/s6-rc /tmp/rbx-src /tmp/rbx-compiled");

    // s6 supervision: up, normally-down, and a crash loop.
    let run = "#!/bin/sh\nexec /bin/sleep 10000\n";
    write_file("/run/service/rbx-up/run", run, 0o755);
    write_file("/run/service/rbx-down/run", run, 0o755);
    write_file("/run/service/rbx-down/down", "", 0o644);
    write_file(
        "/run/service/rbx-crash/run",
        "#!/bin/sh\nsleep 0.2\nexit 3\n",
        0o755,
    );
    // s6-rc: a longrun and a oneshot, compiled and initialized on their own
    // scan directory with the live state where detection looks.
    write_file("/tmp/rbx-src/rbx-lr/type", "longrun\n", 0o644);
    write_file("/tmp/rbx-src/rbx-lr/run", run, 0o755);
    write_file("/tmp/rbx-src/rbx-os/type", "oneshot\n", 0o644);
    write_file("/tmp/rbx-src/rbx-os/up", "true\n", 0o644);
    must(
        &[],
        "mkdir -p /run/rbx-scan && s6-rc-compile /tmp/rbx-compiled /tmp/rbx-src",
    );

    daemons.spawn(&[], &["/usr/bin/s6-svscan", "/run/service"]);
    daemons.spawn(&[], &["/usr/bin/s6-svscan", "/run/rbx-scan"]);
    wait_for(&[], "s6-svstat /run/service/rbx-up | grep -q '^up'");
    wait_for(&[], "test -d /run/rbx-scan/.s6-svscan");
    must(
        &[],
        "s6-rc-init -c /tmp/rbx-compiled -l /run/s6-rc /run/rbx-scan",
    );
    // Let the crash loop show.
    wait_for(
        &[],
        "s6-svstat -o up,exitcode /run/service/rbx-crash | grep -q '^false 3'",
    );

    let probe = probe(&[]);
    let s6 = DetectedManager {
        kind: ServiceManagerType::S6,
        location: Some("/run/service".into()),
    };
    let s6rc = DetectedManager {
        kind: ServiceManagerType::S6Rc,
        location: Some("/run/s6-rc".into()),
    };
    assert!(probe.available.contains(&s6), "{probe:?}");
    assert!(probe.available.contains(&s6rc), "{probe:?}");
    // The scan directory s6-rc runs on is not in a usual place: not listed.
    assert!(
        !probe
            .available
            .iter()
            .any(|found| found.location.as_deref() == Some("/run/rbx-scan"))
    );
    // s6-rc, when present, describes the machine better than its scan tree.
    assert_eq!(probe.select(None), Some(&s6rc));
    assert_eq!(probe.select(Some(ServiceManagerType::S6)), Some(&s6));

    // --- s6 ---
    let listed = listing(&[], &s6);
    assert_eq!(listed.notice, None);
    let up = unit(&listed, ServiceScope::System, "rbx-up").clone();
    assert_eq!(up.state, ServiceState::Running);
    assert_eq!(up.unit_file_state.as_deref(), Some("normally up"));
    assert_eq!(up.actions, [ServiceAction::Stop, ServiceAction::Restart]);
    let down = unit(&listed, ServiceScope::System, "rbx-down").clone();
    assert_eq!(down.state, ServiceState::Stopped);
    assert_eq!(down.unit_file_state.as_deref(), Some("normally down"));
    assert_eq!(down.actions, [ServiceAction::Start]);
    assert_eq!(
        unit(&listed, ServiceScope::System, "rbx-crash").state,
        ServiceState::Failed
    );

    done(act(
        &[],
        ServiceManagerType::S6,
        &down,
        ServiceAction::Start,
    ));
    wait_for(&[], "s6-svstat /run/service/rbx-down | grep -q '^up'");
    let pid = must(&[], "s6-svstat -o pid /run/service/rbx-up");
    done(act(
        &[],
        ServiceManagerType::S6,
        &up,
        ServiceAction::Restart,
    ));
    wait_for(
        &[],
        &format!(
            "p=$(s6-svstat -o pid /run/service/rbx-up); [ \"$p\" != {} ] && [ \"$p\" != -1 ]",
            pid.trim()
        ),
    );
    done(act(&[], ServiceManagerType::S6, &up, ServiceAction::Stop));
    wait_for(&[], "s6-svstat -o up /run/service/rbx-up | grep -q false");
    let listed = listing(&[], &s6);
    // Deliberately stopped (SIGTERM, no longer wanted up): stopped, not failed.
    assert_eq!(
        unit(&listed, ServiceScope::System, "rbx-up").state,
        ServiceState::Stopped
    );
    assert_eq!(
        unit(&listed, ServiceScope::System, "rbx-down").state,
        ServiceState::Running
    );

    // --- s6-rc ---
    let listed = listing(&[], &s6rc);
    let names: Vec<&str> = listed.units.iter().map(|unit| unit.name.as_str()).collect();
    assert!(
        !names.iter().any(|name| name.starts_with("s6rc-")),
        "{names:?}"
    );
    let lr = unit(&listed, ServiceScope::System, "rbx-lr").clone();
    let os = unit(&listed, ServiceScope::System, "rbx-os").clone();
    assert_eq!(
        (lr.unit_type, lr.state),
        (ServiceUnitType::Service, ServiceState::Stopped)
    );
    assert_eq!(
        (os.unit_type, os.state),
        (ServiceUnitType::Oneshot, ServiceState::Stopped)
    );
    assert_eq!(lr.actions, [ServiceAction::Start]);

    done(act(
        &[],
        ServiceManagerType::S6Rc,
        &lr,
        ServiceAction::Start,
    ));
    done(act(
        &[],
        ServiceManagerType::S6Rc,
        &os,
        ServiceAction::Start,
    ));
    let listed = listing(&[], &s6rc);
    let lr = unit(&listed, ServiceScope::System, "rbx-lr").clone();
    let os = unit(&listed, ServiceScope::System, "rbx-os").clone();
    assert_eq!(lr.state, ServiceState::Running);
    assert_eq!(os.state, ServiceState::Running);
    assert_eq!(lr.actions, [ServiceAction::Stop, ServiceAction::Restart]);
    assert_eq!(
        os.actions,
        [ServiceAction::Stop],
        "a oneshot has no process to restart"
    );

    let pid = must(&[], "s6-svstat -o pid /run/s6-rc/servicedirs/rbx-lr");
    done(act(
        &[],
        ServiceManagerType::S6Rc,
        &lr,
        ServiceAction::Restart,
    ));
    wait_for(
        &[],
        &format!(
            "p=$(s6-svstat -o pid /run/s6-rc/servicedirs/rbx-lr); [ \"$p\" != {} ] && [ \"$p\" != -1 ]",
            pid.trim()
        ),
    );
    done(act(&[], ServiceManagerType::S6Rc, &lr, ServiceAction::Stop));
    let listed = listing(&[], &s6rc);
    assert_eq!(
        unit(&listed, ServiceScope::System, "rbx-lr").state,
        ServiceState::Stopped
    );

    // An unknown name is refused by s6-rc (exit 3), not reported as done.
    let mut missing = lr.clone();
    missing.name = "rbx-missing".into();
    let failed = run_in(
        &[],
        &as_root(
            &ServiceManagerType::S6Rc
                .command_for(&missing, ServiceAction::Start)
                .unwrap(),
        ),
    );
    assert!(
        !failed.succeeded && failed.stderr.contains("not a recognized identifier"),
        "{}",
        failed.combined()
    );
    drop(daemons);
}

#[test]
#[ignore = "requires root and RUSERBOX_INIT_ROOT (a root with dinit, s6, s6-rc, openrc)"]
fn openrc_lists_and_acts_on_runlevel_registration() {
    let _serial = SERIAL.lock().unwrap_or_else(|poison| poison.into_inner());
    let _cleanup = Daemons::new(
        "rc-service rbx-rc stop >/dev/null 2>&1; rc-update --all delete rbx-rc >/dev/null 2>&1; rm -f /etc/init.d/rbx-rc",
    );
    write_file(
        "/etc/init.d/rbx-rc",
        "#!/sbin/openrc-run\ncommand=/bin/sleep\ncommand_args=10000\ncommand_background=yes\npidfile=/run/rbx-rc.pid\n",
        0o755,
    );
    must(&[], "mkdir -p /run/openrc && touch /run/openrc/softlevel");

    let probe = probe(&[]);
    let manager = probe
        .available
        .iter()
        .find(|found| found.kind == ServiceManagerType::Openrc)
        .unwrap_or_else(|| panic!("{probe:?}"))
        .clone();

    let listed = listing(&[], &manager);
    let rc = unit(&listed, ServiceScope::System, "rbx-rc").clone();
    assert_eq!((rc.state, rc.enabled), (ServiceState::Stopped, Some(false)));
    done(act(&[], manager.kind, &rc, ServiceAction::Start));
    done(act(&[], manager.kind, &rc, ServiceAction::Enable));
    let listed = listing(&[], &manager);
    let rc = unit(&listed, ServiceScope::System, "rbx-rc").clone();
    assert_eq!((rc.state, rc.enabled), (ServiceState::Running, Some(true)));
    done(act(&[], manager.kind, &rc, ServiceAction::Disable));
    done(act(&[], manager.kind, &rc, ServiceAction::Stop));
    let listed = listing(&[], &manager);
    let rc = unit(&listed, ServiceScope::System, "rbx-rc");
    assert_eq!((rc.state, rc.enabled), (ServiceState::Stopped, Some(false)));
}
