use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_direct_tcpip_preserves_binary_stream_and_half_close_through_a_jump() {
    let mut gateway = OpenSsh::new().await;
    gateway.host = HostIdentity::new("forwarding-jump", "127.0.0.1", gateway.host.port()).unwrap();
    let remote = OpenSsh::new().await;
    for server in [&gateway, &remote] {
        server.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    gateway.permit_hop_to(&remote);
    remote.permit_loopback_port(port);
    let store = Arc::new(
        ClientStore::create(
            &remote.keys.path().join("client.redb"),
            &TestDevice::default(),
        )
        .unwrap(),
    );
    let (factory, prompts) = super::super::connection_factory(store);
    drop(prompts);
    let policy = ConnectionPolicy {
        authorities: [
            gateway.policy.authorities.clone(),
            remote.policy.authorities.clone(),
        ]
        .concat(),
        ..remote.policy.clone()
    };
    let route = ConnectionRoute {
        proxy: None,
        jumps: vec![gateway.login().await],
    };
    let login = remote.login().await;
    let servers = [gateway.serve(), remote.serve()];
    let slot = SessionSlot::default();
    let tunnel = factory
        .open_direct_tcpip(&slot, login, route, &policy, "127.0.0.1", port)
        .await
        .unwrap();
    assert_eq!(slot.subscribe().borrow().id, Some(tunnel.attempt_id()));
    assert_eq!(slot.subscribe().borrow().phase, Phase::Connected);

    let payload: Vec<_> = (0..=255u8).cycle().take(65_537).collect();
    let (forwarded, mut local) = tokio::io::duplex(512);
    let (counts, (), ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(
            tunnel.relay(forwarded),
            async {
                local.write_all(&payload).await.unwrap();
                local.shutdown().await.unwrap();
                let mut response = Vec::new();
                local.read_to_end(&mut response).await.unwrap();
                assert_eq!(
                    response,
                    payload.iter().map(|byte| !byte).collect::<Vec<_>>()
                );
            },
            async {
                let (mut peer, _) = listener.accept().await.unwrap();
                let mut received = Vec::new();
                peer.read_to_end(&mut received).await.unwrap();
                assert_eq!(received, payload);
                for byte in &mut received {
                    *byte = !*byte;
                }
                peer.write_all(&received).await.unwrap();
                peer.shutdown().await.unwrap();
            },
        )
    })
    .await
    .unwrap();
    assert_eq!(counts.unwrap(), (65_537, 65_537));
    assert_eq!(slot.subscribe().borrow().phase, Phase::Disconnected);
    for server in servers {
        tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_direct_tcpip_drains_outbound_after_destination_half_closes() {
    let remote = OpenSsh::new().await;
    remote.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    remote.permit_loopback_port(port);
    let store = Arc::new(
        ClientStore::create(
            &remote.keys.path().join("client.redb"),
            &TestDevice::default(),
        )
        .unwrap(),
    );
    let (factory, prompts) = super::super::connection_factory(store);
    drop(prompts);
    let slot = SessionSlot::default();
    let login = remote.login().await;
    let server = remote.serve();
    let tunnel = factory
        .open_direct_tcpip(
            &slot,
            login,
            ConnectionRoute::default(),
            &remote.policy,
            "127.0.0.1",
            port,
        )
        .await
        .unwrap();
    let (forwarded, mut local) = tokio::io::duplex(512);
    let payload = vec![42; 131_073];
    tokio::time::timeout(Duration::from_secs(10), async {
        let (counts, (), ()) = tokio::join!(
            tunnel.relay(forwarded),
            async {
                let mut response = Vec::new();
                local.read_to_end(&mut response).await.unwrap();
                assert_eq!(response, b"ready");
                local.write_all(&payload).await.unwrap();
                local.shutdown().await.unwrap();
            },
            async {
                let (mut peer, _) = listener.accept().await.unwrap();
                peer.write_all(b"ready").await.unwrap();
                peer.shutdown().await.unwrap();
                let mut received = Vec::new();
                peer.read_to_end(&mut received).await.unwrap();
                assert_eq!(received, payload);
            },
        );
        assert_eq!(counts.unwrap(), (131_073, 5));
        server.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_direct_tcpip_observes_allowlist_and_cancels_a_blocked_relay() {
    let remote = OpenSsh::new().await;
    remote.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    let allowed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let allowed_port = allowed.local_addr().unwrap().port();
    let denied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    remote.permit_loopback_port(allowed_port);
    let store = Arc::new(
        ClientStore::create(
            &remote.keys.path().join("client.redb"),
            &TestDevice::default(),
        )
        .unwrap(),
    );
    let (factory, prompts) = super::super::connection_factory(store);
    drop(prompts);
    let slot = SessionSlot::default();
    let login = remote.login().await;
    let server = remote.serve();
    assert_eq!(
        factory
            .open_direct_tcpip(
                &slot,
                login,
                ConnectionRoute::default(),
                &remote.policy,
                "127.0.0.1",
                denied.local_addr().unwrap().port(),
            )
            .await
            .err(),
        Some(Error::ChannelRejected),
    );
    assert_eq!(
        slot.subscribe().borrow().phase,
        Phase::Failed(Error::ChannelRejected)
    );
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .unwrap()
        .unwrap();

    let login = remote.login().await;
    let server = remote.serve();
    let tunnel = factory
        .open_direct_tcpip(
            &slot,
            login,
            ConnectionRoute::default(),
            &remote.policy,
            "127.0.0.1",
            allowed_port,
        )
        .await
        .unwrap();
    let (forwarded, mut local) = tokio::io::duplex(512);
    tokio::time::timeout(Duration::from_secs(10), async {
        let (mut peer, _) = allowed.accept().await.unwrap();
        let mut relay = std::pin::pin!(tunnel.relay(forwarded));
        tokio::select! {
            biased;
            result = &mut relay => panic!("idle relay ended early: {result:?}"),
            () = tokio::task::yield_now() => {}
        }
        slot.cancel();
        assert!(matches!(relay.await, Err(ForwardError::Interrupted)));
        assert_eq!(local.read(&mut [0u8]).await.unwrap(), 0);
        assert_eq!(peer.read(&mut [0u8]).await.unwrap(), 0);
        server.await.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(slot.subscribe().borrow().phase, Phase::Disconnected);
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_local_forward_reuses_verified_transport_limits_and_closes_listeners() {
    let remote = OpenSsh::new().await;
    remote.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    let destination = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination_port = destination.local_addr().unwrap().port();
    remote.permit_loopback_port(destination_port);
    let store = Arc::new(
        ClientStore::create(
            &remote.keys.path().join("client.redb"),
            &TestDevice::default(),
        )
        .unwrap(),
    );
    let (factory, prompts) = super::super::connection_factory(store);
    drop(prompts);
    let slot = SessionSlot::default();
    let login = remote.login().await;
    let server = remote.serve();
    let forward = factory
        .open_local_forward(
            &slot,
            login,
            ConnectionRoute::default(),
            &remote.policy,
            LocalForwardConfig {
                bind: "127.0.0.1:0".parse().unwrap(),
                destination_host: "127.0.0.1",
                destination_port,
                max_connections: 1,
            },
        )
        .await
        .unwrap();
    let address = forward.local_addr();
    assert!(address.ip().is_loopback());
    assert_eq!(slot.subscribe().borrow().phase, Phase::Connected);
    let mut events = forward.subscribe();
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut local = TcpStream::connect(address).await.unwrap();
        let peer = local.local_addr().unwrap();
        assert_eq!(
            events.recv().await.unwrap(),
            LocalForwardEvent::Opened(peer)
        );
        let (mut remote, _) = destination.accept().await.unwrap();

        let mut excess = TcpStream::connect(address).await.unwrap();
        assert_eq!(
            events.recv().await.unwrap(),
            LocalForwardEvent::AtCapacity(excess.local_addr().unwrap()),
        );
        assert_eq!(excess.read(&mut [0u8]).await.unwrap(), 0);

        local.write_all(b"ping").await.unwrap();
        local.shutdown().await.unwrap();
        let mut bytes = Vec::new();
        remote.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"ping");
        remote.write_all(b"pong").await.unwrap();
        remote.shutdown().await.unwrap();
        bytes.clear();
        local.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"pong");
        assert_eq!(
            events.recv().await.unwrap(),
            LocalForwardEvent::Completed {
                peer,
                sent: 4,
                received: 4
            },
        );

        let mut remaining = TcpStream::connect(address).await.unwrap();
        assert_eq!(
            events.recv().await.unwrap(),
            LocalForwardEvent::Opened(remaining.local_addr().unwrap()),
        );
        let (mut remaining_remote, _) = destination.accept().await.unwrap();
        forward.shutdown().await.unwrap();
        assert_eq!(remaining.read(&mut [0u8]).await.unwrap(), 0);
        assert_eq!(remaining_remote.read(&mut [0u8]).await.unwrap(), 0);
        assert!(TcpStream::connect(address).await.is_err());
        server.await.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(slot.subscribe().borrow().phase, Phase::Disconnected);
}
