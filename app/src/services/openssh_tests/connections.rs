use super::*;
use crate::services::connections::ConnectionPool;

async fn finished(peer: tokio::task::JoinHandle<()>) {
    tokio::time::timeout(Duration::from_secs(10), peer)
        .await
        .expect("one-shot sshd exits")
        .unwrap();
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_pool_reuses_one_authenticated_connection_and_reconnects_after_loss() {
    let f = OpenSsh::new().await;
    f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    let dir = f.keys.path();
    let script = dir.join("pool-fixture.sh");
    fs::write(
        &script,
        r#"case "$SSH_ORIGINAL_COMMAND" in
  echo\ *) printf '%s' "${SSH_ORIGINAL_COMMAND#echo }" ;;
  slow) sleep 0.3; printf slow ;;
  drop) kill -TERM "$PPID"; sleep 5 ;;
  *) exit 99 ;;
esac"#,
    )
    .unwrap();
    f.force_command_script(&script);
    let store =
        Arc::new(ClientStore::create(&dir.join("client.redb"), &TestDevice::default()).unwrap());
    let (factory, prompts) = super::super::connection_factory(store);
    drop(prompts);
    let pool = ConnectionPool::new(Arc::new(factory));
    let run = async |command: &str| {
        pool.execute(
            f.login().await,
            ConnectionRoute::default(),
            &f.policy,
            command,
        )
        .await
    };

    // One accepted TCP connection serves sequential and concurrent commands.
    let peer = f.serve();
    for word in ["one", "two"] {
        let output = run(&format!("echo {word}")).await.unwrap();
        assert_eq!(
            (output.exit_status, output.stdout),
            (0, word.as_bytes().to_vec())
        );
    }
    let (slow, fast) = tokio::join!(run("slow"), run("echo three"));
    assert_eq!(slow.unwrap().stdout, b"slow");
    assert_eq!(fast.unwrap().stdout, b"three");
    assert_eq!(run("unknown").await.unwrap().exit_status, 99);
    assert_eq!(pool.open_connections(), 1);

    // Clearing the pool closes the transport; the next command authenticates again.
    pool.clear();
    finished(peer).await;
    let peer = f.serve();
    assert_eq!(run("echo again").await.unwrap().stdout, b"again");

    // A transport lost during a command leaves its outcome unconfirmed and
    // is not repeated. The next command connects afresh.
    let lost = run("drop").await;
    assert!(
        matches!(lost, Err(ExecError::Unconfirmed(_))),
        "unexpected outcome {:?}",
        lost.as_ref().err()
    );
    finished(peer).await;
    let peer = f.serve();
    assert_eq!(run("echo recovered").await.unwrap().stdout, b"recovered");
    // Forgetting another profile keeps the connection; forgetting this one
    // (credentials or trust changed) closes it, and the next command
    // authenticates again.
    pool.forget_profile("some-other-profile");
    assert_eq!(pool.open_connections(), 1);
    let profile = f.login().await.host.profile_id().to_owned();
    pool.forget_profile(&profile);
    assert_eq!(pool.open_connections(), 0);
    finished(peer).await;
    let peer = f.serve();
    assert_eq!(
        run("echo reauthenticated").await.unwrap().stdout,
        b"reauthenticated"
    );
    pool.clear();
    finished(peer).await;
}
