use std::os::unix::fs::PermissionsExt;

use sbm_parser::service::{ServiceAction, ServiceManagerType, ServiceState};
use sbm_virt::model::{GuestState, PowerAction};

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
    // A fake OpenRC on PATH: detection and listing need only these commands.
    let bin = dir.join("bin");
    fs::create_dir(&bin).unwrap();
    let log = dir.join("rc-service.log");
    executable(
        &bin.join("rc-status"),
        "printf ' fixture-web  [  started  ]\\n fixture-db [ stopped ]\\n'",
    );
    executable(&bin.join("rc-update"), "printf ' fixture-web | default\\n'");
    executable(
        &bin.join("rc-service"),
        &format!(
            "printf '%s\\n' \"$*\" >> {}\n[ \"$1\" = fixture-db ] && {{ echo 'fixture-db: failed to start' >&2; exit 3; }}\nexit 0",
            sbm_parser::script::shell_quote_unix(log.to_str().unwrap())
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
            "PATH={}:$PATH; export PATH\nexec sh -c \"$SSH_ORIGINAL_COMMAND\"\n",
            sbm_parser::script::shell_quote_unix(bin.to_str().unwrap())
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

    let Ok(Outcome::Status(status)) = run(Request::Status).await else {
        panic!("status reading failed");
    };
    assert!(status.cores > 0);
    assert!(status.memory.is_some_and(|(used, total)| used <= total));
    assert!(status.cpu_percent_since_boot().is_some());

    let Ok(Outcome::Services(services)) = run(Request::Services).await else {
        panic!("service listing failed");
    };
    assert_eq!(services.manager, ServiceManagerType::Openrc);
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
    assert_eq!(web.state, ServiceState::Running);
    assert_eq!(
        web.actions,
        [
            ServiceAction::Stop,
            ServiceAction::Restart,
            ServiceAction::Disable
        ]
    );
    let db = unit("fixture-db");
    assert_eq!(db.state, ServiceState::Stopped);

    // An action the unit does not offer never reaches the server.
    let refused = run(Request::ServiceAction(
        ServiceManagerType::Openrc,
        Box::new(web.clone()),
        ServiceAction::Start,
    ))
    .await;
    assert!(refused.is_err());
    assert!(!log.exists());

    let done = run(Request::ServiceAction(
        ServiceManagerType::Openrc,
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
        ServiceManagerType::Openrc,
        Box::new(db),
        ServiceAction::Start,
    ))
    .await
    .unwrap_err();
    assert!(failed.contains("status 3") && failed.contains("failed to start"));
    // Each confirmed action ran exactly once, all on one connection.
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "fixture-web restart\nfixture-db start\n"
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
