use std::os::unix::fs::PermissionsExt;

use sbm_parser::{
    libvirt::{GuestState, PowerAction},
    service::{ServiceAction, ServiceManagerType, ServiceScope, ServiceState},
};

use super::*;
use crate::services::{
    connections::ConnectionPool,
    remote::{self, Outcome, Request},
};

fn executable(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_server_admin_reads_status_lists_services_and_guests_and_runs_confirmed_actions() {
    let f = OpenSsh::new().await;
    f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    let dir = f.keys.path();
    // A fake Dinit user instance: `dinitctl` on PATH, a control socket where
    // detection looks for one, and service descriptions in the user catalog
    // with a boot service whose `waits-for.d` makes enable/disable available.
    let bin = dir.join("bin");
    fs::create_dir(&bin).unwrap();
    let runtime = dir.join("runtime");
    fs::create_dir(&runtime).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(runtime.join("dinitctl")).unwrap();
    let catalog = dir.join("config/dinit.d");
    fs::create_dir_all(catalog.join("boot.d")).unwrap();
    fs::write(
        catalog.join("boot"),
        "type = internal\nwaits-for.d = boot.d\n",
    )
    .unwrap();
    fs::write(
        catalog.join("fixture-web"),
        "type = process\ncommand = /bin/true\n",
    )
    .unwrap();
    fs::write(
        catalog.join("fixture-db"),
        "type = process\ncommand = /bin/true\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("../fixture-web", catalog.join("boot.d/fixture-web")).unwrap();
    let log = dir.join("dinitctl.log");
    executable(
        &bin.join("dinitctl"),
        &format!(
            r#"case "$1 $2" in
  "-s list") echo 'dinitctl: connecting to socket /run/dinitctl: No such file or directory' >&2; exit 1 ;;
  "-u list") printf '[[+]     ] boot\n[{{+}}     ] fixture-web (pid: 4242)\n' ;;
  *) printf '%s\n' "$*" >> {log}
     [ "$3" = fixture-db ] && {{ echo 'dinitctl: service fixture-db failed to start' >&2; exit 1; }}
     exit 0 ;;
esac"#,
            log = sbm_parser::script::shell_quote_unix(log.to_str().unwrap())
        ),
    );
    // A fake virsh answering the overview script's five calls for one guest.
    let virsh_log = dir.join("virsh.log");
    executable(
        &bin.join("virsh"),
        &format!(
            r#"shift 3
uuid=6f1a2b3c-4d5e-4f60-8172-839405a6b7c8
case "$1 $2 $3 $4" in
  version*) echo 'Compiled against library: libvirt 10.0.0' ;;
  "list --all --uuid --name") echo "$uuid web" ;;
  "list --all --uuid --autostart"|"list --all --uuid --persistent") echo "$uuid" ;;
  domstats*) printf "Domain: 'web'\n  state.state=5\n  state.reason=1\n" ;;
  *) printf '%s\n' "$*" >> {log} ;;
esac"#,
            log = sbm_parser::script::shell_quote_unix(virsh_log.to_str().unwrap())
        ),
    );
    let script = dir.join("admin-fixture.sh");
    fs::write(
        &script,
        format!(
            "PATH={}:$PATH XDG_RUNTIME_DIR={} XDG_CONFIG_HOME={}; export PATH XDG_RUNTIME_DIR XDG_CONFIG_HOME\nexec sh -c \"$SSH_ORIGINAL_COMMAND\"\n",
            sbm_parser::script::shell_quote_unix(bin.to_str().unwrap()),
            sbm_parser::script::shell_quote_unix(runtime.to_str().unwrap()),
            sbm_parser::script::shell_quote_unix(dir.join("config").to_str().unwrap()),
        ),
    )
    .unwrap();
    f.force_command_script(&script);

    let store =
        Arc::new(ClientStore::create(&dir.join("client.redb"), &TestDevice::default()).unwrap());
    let (factory, prompts) = super::super::connection_factory(store);
    drop(prompts);
    let pool = ConnectionPool::new(Arc::new(factory));
    let run = async |request| {
        remote::run(
            &pool,
            f.login().await,
            ConnectionRoute::default(),
            &f.policy,
            request,
        )
        .await
    };
    let peer = f.serve();

    let status = match run(Request::Status).await {
        Ok(Outcome::Status(status)) => status,
        other => panic!("status reading failed: {other:?}"),
    };
    assert!(status.cores > 0);
    assert!(status.memory.is_some_and(|(used, total)| used <= total));
    assert!(status.cpu_percent_since_boot().is_some());

    let Ok(Outcome::Services(services)) = run(Request::Services(None)).await else {
        panic!("service listing failed");
    };
    assert_eq!(services.manager.kind, ServiceManagerType::Dinit);
    // The system daemon is not running: a notice, not a failure.
    assert!(services.listing.notice.is_some());
    let unit = |name: &str| {
        services
            .listing
            .units
            .iter()
            .find(|unit| unit.name == name)
            .cloned()
            .unwrap()
    };
    let web = unit("fixture-web");
    assert_eq!(web.scope, ServiceScope::User);
    assert_eq!(web.state, ServiceState::Running);
    assert_eq!(
        web.actions,
        [
            ServiceAction::Stop,
            ServiceAction::Restart,
            ServiceAction::Disable
        ]
    );
    // Described but not loaded: stopped, and not registered at boot.
    let db = unit("fixture-db");
    assert_eq!(db.state, ServiceState::Stopped);
    assert!(db.actions.contains(&ServiceAction::Enable));

    // An action the unit does not offer never reaches the server.
    let refused = run(Request::ServiceAction(
        ServiceManagerType::Dinit,
        Box::new(web.clone()),
        ServiceAction::Start,
    ))
    .await;
    assert!(refused.is_err());
    assert!(!log.exists());

    let done = run(Request::ServiceAction(
        ServiceManagerType::Dinit,
        Box::new(web),
        ServiceAction::Restart,
    ))
    .await;
    assert_eq!(
        done,
        Ok(Outcome::ServiceDone(
            "fixture-web.service".into(),
            ServiceAction::Restart
        ))
    );
    let failed = run(Request::ServiceAction(
        ServiceManagerType::Dinit,
        Box::new(db),
        ServiceAction::Start,
    ))
    .await
    .unwrap_err();
    assert!(failed.contains("status 1") && failed.contains("failed to start"));
    // Each confirmed action ran exactly once, unwrapped (user scope).
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "-u restart fixture-web\n-u start fixture-db\n"
    );

    let Ok(Outcome::Guests(guests)) = run(Request::Guests).await else {
        panic!("guest listing failed");
    };
    assert_eq!(guests.len(), 1);
    let web = guests[0].clone();
    assert_eq!(web.name, "web");
    assert_eq!(web.state, GuestState::Stopped);
    assert!(web.actions.contains(&PowerAction::Start));
    assert!(!web.actions.contains(&PowerAction::Shutdown));
    let refused = run(Request::GuestPower(
        Box::new(web.clone()),
        PowerAction::Shutdown,
    ))
    .await;
    assert!(refused.is_err());
    assert!(!virsh_log.exists());
    assert_eq!(
        run(Request::GuestPower(Box::new(web), PowerAction::Start)).await,
        Ok(Outcome::GuestPowered("web".into(), PowerAction::Start))
    );
    assert_eq!(
        fs::read_to_string(&virsh_log).unwrap(),
        "start --domain 6f1a2b3c-4d5e-4f60-8172-839405a6b7c8\n"
    );
    assert_eq!(pool.open_connections(), 1);
    pool.clear();
    tokio::time::timeout(Duration::from_secs(10), peer)
        .await
        .expect("one-shot sshd exits")
        .unwrap();
}
