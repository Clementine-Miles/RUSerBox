//! An independent peer. sshd services one already-accepted loopback socket
//! in inetd mode. It only authorizes ephemeral keys from the fixture directory.
use std::collections::HashMap;
use std::fs;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ruserbox_ssh::*;
use ruserbox_storage::{ClientStore, KeyError, KeyProvider};
use tokio::net::TcpListener;
use zeroize::Zeroizing;

mod forwarding;
mod workspace;
mod zellij;

// An opaque handle to process-local fixture keys. Android Keystore has its own device gate.
type DeviceKeyId = ([u8; 16], u32);
#[derive(Default)]
struct TestDevice(Mutex<HashMap<DeviceKeyId, Zeroizing<[u8; 32]>>>);

impl KeyProvider for TestDevice {
    fn wrap(&self, db: &[u8; 16], id: u32, key: &[u8; 32]) -> Result<Vec<u8>, KeyError> {
        self.0
            .lock()
            .unwrap()
            .insert((*db, id), Zeroizing::new(*key));
        Ok(b"fixture handle".to_vec())
    }
    fn unwrap(
        &self,
        db: &[u8; 16],
        id: u32,
        wrapped: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, KeyError> {
        if wrapped != b"fixture handle" {
            return Err(KeyError::Authentication);
        }
        self.0
            .lock()
            .unwrap()
            .get(&(*db, id))
            .cloned()
            .ok_or(KeyError::Missing)
    }
}

fn keygen(dir: &Path, args: &[&str]) {
    let output = Command::new("ssh-keygen")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "keygen: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_reopens_persisted_first_use_pin_and_rejects_rotation() {
    let f = OpenSsh::new().await;
    f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    let dir = f.keys.path();
    let policy = ConnectionPolicy {
        authorities: vec![],
        ..f.policy.clone()
    };
    let path = dir.join("client.redb");
    let device = TestDevice::default();
    let slot = SessionSlot::default();
    let fp = Command::new("ssh-keygen")
        .current_dir(dir)
        .args(["-E", "sha256", "-lf", "host.pub"])
        .output()
        .unwrap();
    assert!(fp.status.success());
    let fp = String::from_utf8(fp.stdout).unwrap();
    let expected = fp.split_whitespace().nth(1).unwrap();
    {
        let store = ClientStore::create(&path, &device).unwrap();
        let (factory, mut prompts) = super::connection_factory(Arc::new(store));
        let creds = f.login_key("ed25519").await;
        let peer = f.serve();
        let (result, ()) = tokio::join!(
            factory.open(&slot, &f.host, &f.user, creds, &policy),
            async {
                let prompt = tokio::time::timeout(Duration::from_secs(10), prompts.next())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(prompt.scope.host, f.host);
                assert_eq!(prompt.fingerprint(), expected);
                prompt.confirm(expected).unwrap();
            }
        );
        result.unwrap().disconnect().await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), peer)
            .await
            .unwrap()
            .unwrap();
    }
    let store = Arc::new(ClientStore::open(&path, &device).unwrap());
    let endpoint = super::endpoint(&f.host);
    let original = store.host_key(endpoint, "ssh-ed25519").unwrap().unwrap();
    let (factory, prompts) = super::connection_factory(store.clone());
    drop(prompts); // A reopen cannot rely on the UI to supply trust a second time.
    let peer = f.serve();
    let creds = Credential::decode_key(
        Zeroizing::new(fs::read_to_string(dir.join("ed25519")).unwrap()),
        Some(Zeroizing::new("test unlock".into())),
    )
    .await
    .unwrap();
    let session = factory
        .open(&slot, &f.host, &f.user, creds, &policy)
        .await
        .unwrap();
    session.disconnect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), peer)
        .await
        .unwrap()
        .unwrap();

    for name in ["host", "host.pub"] {
        fs::rename(dir.join(name), dir.join(format!("prior-{name}"))).unwrap();
    }
    keygen(dir, &["-q", "-t", "ed25519", "-N", "", "-f", "host"]);
    f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    let peer = f.serve();
    let rotated = factory
        .open(
            &slot,
            &f.host,
            &f.user,
            Credential::Password(Zeroizing::new("unused".into())),
            &policy,
        )
        .await;
    assert_eq!(rotated.err(), Some(Error::HostKeyMismatch));
    tokio::time::timeout(Duration::from_secs(10), peer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        store.host_key(endpoint, "ssh-ed25519").unwrap().unwrap(),
        original
    );
}

struct OpenSsh {
    keys: tempfile::TempDir,
    user: String,
    listener: Arc<TcpListener>,
    host: HostIdentity,
    config: PathBuf,
    policy: ConnectionPolicy,
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_v44_fingerprint_requires_endpoint_confirmation_and_survives_a_reopen() {
    let f = OpenSsh::new().await;
    f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    let fingerprint = |name: &str| {
        let out = Command::new("ssh-keygen")
            .current_dir(f.keys.path())
            .args(["-lf", name, "-E", "sha256"])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout)
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_owned()
    };
    let expected = fingerprint("host.pub");
    let policy = ConnectionPolicy {
        authorities: vec![],
        ..f.policy.clone()
    };
    let slot = SessionSlot::default();
    let path = f.keys.path().join("import.redb");
    let device = TestDevice::default();
    let store = Arc::new(ClientStore::create(&path, &device).unwrap());
    let persist = |fingerprint: Option<&str>| {
        let json = fingerprint.map_or_else(
            || "{}".to_owned(),
            |fp| format!(r#"{{"{}::ssh-ed25519":"{}"}}"#, f.host.profile_id(), fp),
        );
        store
            .put_setting(
                "sshKnownHostFingerprints",
                &ruserbox_storage::Setting {
                    json,
                    updated_at: 1357,
                },
            )
            .unwrap();
    };
    for (saved, error) in [
        (fingerprint("ca.pub"), Error::HostKeyMismatch),
        ("SHA256:AAAA".into(), Error::HostTrustReview),
    ] {
        persist(Some(&saved));
        let (factory, prompts) = super::connection_factory(store.clone());
        drop(prompts);
        let peer = f.serve();
        let result = factory
            .open(
                &slot,
                &f.host,
                &f.user,
                f.login_key("ed25519").await,
                &policy,
            )
            .await;
        assert_eq!(result.err(), Some(error));
        tokio::time::timeout(Duration::from_secs(10), peer)
            .await
            .unwrap()
            .unwrap();
    }
    let (factory, mut prompts) = super::connection_factory(store.clone());
    for remove_during_prompt in [true, false] {
        persist(Some(&expected));
        let peer = f.serve();
        let key = f.login_key("ed25519").await;
        let (result, ()) =
            tokio::join!(factory.open(&slot, &f.host, &f.user, key, &policy), async {
                let prompt = tokio::time::timeout(Duration::from_secs(10), prompts.next())
                    .await
                    .unwrap()
                    .unwrap();
                assert!(prompt.matches_imported_pin);
                assert_eq!(prompt.scope.host, f.host);
                if remove_during_prompt {
                    persist(None);
                }
                prompt.confirm(&expected).unwrap();
            });
        if remove_during_prompt {
            assert_eq!(result.err(), Some(Error::HostTrustChanged));
            assert!(
                store
                    .host_key(super::endpoint(&f.host), "ssh-ed25519")
                    .unwrap()
                    .is_none()
            );
        } else {
            result.unwrap().disconnect().await.unwrap();
        }
        tokio::time::timeout(Duration::from_secs(10), peer)
            .await
            .unwrap()
            .unwrap();
    }
    drop((factory, prompts, store));
    let (factory, prompts) =
        super::connection_factory(Arc::new(ClientStore::open(&path, &device).unwrap()));
    drop(prompts);
    let peer = f.serve();
    let session = factory
        .open(
            &slot,
            &f.host,
            &f.user,
            f.login_key("ed25519").await,
            &policy,
        )
        .await
        .unwrap();
    session.disconnect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), peer)
        .await
        .unwrap()
        .unwrap();
}

struct FixtureAgent(std::process::Child);

impl Drop for FixtureAgent {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-agent, ssh-add and ssh-keygen"]
async fn openssh_agent_enforces_destination_and_selected_identity() {
    let allowed = OpenSsh::new().await;
    let other = OpenSsh::new().await;
    let dir = allowed.keys.path();
    keygen(
        dir,
        &["-q", "-t", "ed25519", "-N", "", "-f", "agent-identity"],
    );
    for f in [&allowed, &other] {
        f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
        fs::copy(
            dir.join("agent-identity.pub"),
            f.keys.path().join("authorized_keys"),
        )
        .unwrap();
    }
    let host_pub = fs::read_to_string(dir.join("host.pub")).unwrap();
    fs::write(
        dir.join("agent-known-hosts"),
        format!("permitted-fixture {host_pub}"),
    )
    .unwrap();
    let socket = dir.join("agent.sock");
    let _agent = FixtureAgent(
        Command::new("ssh-agent")
            .args(["-D", "-a"])
            .arg(&socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while tokio::net::UnixStream::connect(&socket).await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let add = Command::new("ssh-add")
        .current_dir(dir)
        .env("SSH_AUTH_SOCK", &socket)
        .args([
            "-H",
            "agent-known-hosts",
            "-h",
            "permitted-fixture",
            "agent-identity",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "ssh-add: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    fs::remove_file(dir.join("agent-identity")).unwrap();
    let fingerprint = |path: &Path| -> String {
        let output = Command::new("ssh-keygen")
            .args(["-E", "sha256", "-lf"])
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout)
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_owned()
    };
    let identity = fingerprint(&dir.join("agent-identity.pub"));
    let store =
        Arc::new(ClientStore::create(&dir.join("pins.redb"), &TestDevice::default()).unwrap());
    let (factory, mut prompts) = super::connection_factory(store);
    let slot = SessionSlot::default();
    let policy = ConnectionPolicy {
        authorities: vec![],
        ..allowed.policy.clone()
    };
    for (f, permitted) in [(&allowed, true), (&other, false)] {
        let peer = f.serve();
        let key = Credential::Agent {
            socket: socket.clone(),
            binding: AgentBindingPolicy::Required,
            identity: Some(identity.parse().unwrap()),
        };
        let (result, ()) =
            tokio::join!(factory.open(&slot, &f.host, &f.user, key, &policy), async {
                let p = tokio::time::timeout(Duration::from_secs(10), prompts.next())
                    .await
                    .unwrap()
                    .unwrap();
                p.confirm(&fingerprint(&f.keys.path().join("host.pub")))
                    .unwrap();
            });
        if permitted {
            result.unwrap().disconnect().await.unwrap();
        } else {
            assert!(matches!(
                result,
                Err(Error::Authentication | Error::AgentSigning)
            ));
        }
        tokio::time::timeout(Duration::from_secs(10), peer)
            .await
            .unwrap()
            .unwrap();
    }
    drop(prompts);
    let peer = allowed.serve();
    let wrong = Credential::Agent {
        socket: socket.clone(),
        binding: AgentBindingPolicy::Required,
        identity: Some(fingerprint(&dir.join("ca.pub")).parse().unwrap()),
    };
    assert_eq!(
        factory
            .open(&slot, &allowed.host, &allowed.user, wrong, &policy)
            .await
            .err(),
        Some(Error::Authentication)
    );
    tokio::time::timeout(Duration::from_secs(10), peer)
        .await
        .unwrap()
        .unwrap();

    // A legacy agent refuses session-bind and otherwise speaks the regular agent protocol.
    // Record its first request so the test catches an automatic downgrade on refusal.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let legacy = dir.join("legacy.sock");
    let listener = tokio::net::UnixListener::bind(&legacy).unwrap();
    let relay = tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let len = client.read_u32().await.unwrap() as usize;
        assert!((2..4096).contains(&len));
        let mut request = vec![0; len];
        client.read_exact(&mut request).await.unwrap();
        assert_eq!(request[0], 27); // SSH_AGENTC_EXTENSION
        let name = b"session-bind@openssh.com";
        assert!(request[1..].windows(name.len()).any(|s| s == name));
        client.write_all(&[0, 0, 0, 1, 5]).await.unwrap(); // SSH_AGENT_FAILURE
        assert_eq!(client.read(&mut [0; 1]).await.unwrap(), 0);
        let (mut client, _) = listener.accept().await.unwrap();
        let mut request = [0; 5];
        client.read_exact(&mut request).await.unwrap();
        assert_eq!(request, [0, 0, 0, 1, 11]); // SSH_AGENTC_REQUEST_IDENTITIES
        let mut upstream = tokio::net::UnixStream::connect(socket).await.unwrap();
        upstream.write_all(&request).await.unwrap();
        tokio::io::copy_bidirectional(&mut client, &mut upstream)
            .await
            .unwrap();
    });
    keygen(
        dir,
        &["-q", "-t", "ed25519", "-N", "", "-f", "unrestricted"],
    );
    fs::copy(dir.join("unrestricted.pub"), dir.join("authorized_keys")).unwrap();
    let add = Command::new("ssh-add")
        .arg(dir.join("unrestricted"))
        .env("SSH_AUTH_SOCK", dir.join("agent.sock"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    fs::remove_file(dir.join("unrestricted")).unwrap();
    for binding in [
        AgentBindingPolicy::Required,
        AgentBindingPolicy::LegacyUnbound,
    ] {
        let peer = allowed.serve();
        let key = Credential::Agent {
            socket: legacy.clone(),
            binding,
            identity: Some(fingerprint(&dir.join("unrestricted.pub")).parse().unwrap()),
        };
        let result = factory
            .open(&slot, &allowed.host, &allowed.user, key, &policy)
            .await;
        match binding {
            AgentBindingPolicy::Required => assert_eq!(result.err(), Some(Error::AgentBinding)),
            AgentBindingPolicy::LegacyUnbound => result.unwrap().disconnect().await.unwrap(),
        }
        tokio::time::timeout(Duration::from_secs(10), peer)
            .await
            .unwrap()
            .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(10), relay)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_two_jumps_confirm_each_endpoint_and_stop_on_a_bad_middle_certificate() {
    let (mut a, mut b, mut dest) = (
        OpenSsh::new().await,
        OpenSsh::new().await,
        OpenSsh::new().await,
    );
    for (f, id) in [
        (&mut a, "bastion-a"),
        (&mut b, "bastion-b"),
        (&mut dest, "target"),
    ] {
        f.host = HostIdentity::new(id, "127.0.0.1", f.host.port()).unwrap();
        f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    }
    a.permit_hop_to(&b);
    b.permit_hop_to(&dest);
    let store = Arc::new(
        ClientStore::create(&a.keys.path().join("route.redb"), &TestDevice::default()).unwrap(),
    );
    let (factory, mut prompts) = super::connection_factory(store.clone());
    let slot = SessionSlot::default();
    let mut policy = ConnectionPolicy {
        authorities: vec![],
        ..a.policy.clone()
    };
    let route = ConnectionRoute {
        proxy: None,
        jumps: vec![a.login().await, b.login().await],
    };
    let target = dest.login().await;
    let servers = [a.serve(), b.serve(), dest.serve()];
    let (result, ()) = tokio::join!(factory.open_route(&slot, target, route, &policy), async {
        for f in [&a, &b, &dest] {
            let prompt = tokio::time::timeout(Duration::from_secs(10), prompts.next())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(prompt.scope.host, f.host);
            let fp = Command::new("ssh-keygen")
                .current_dir(f.keys.path())
                .args(["-E", "sha256", "-lf", "host.pub"])
                .output()
                .unwrap();
            assert!(fp.status.success());
            let fp = String::from_utf8(fp.stdout).unwrap();
            prompt
                .confirm(fp.split_whitespace().nth(1).unwrap())
                .unwrap();
        }
    });
    let mut session = result.unwrap();
    session.channel().exec(true, "fixture").await.unwrap();
    let mut stdout = Vec::new();
    while let Some(msg) = tokio::time::timeout(Duration::from_secs(10), session.channel().wait())
        .await
        .unwrap()
    {
        match msg {
            ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
            ChannelMsg::Close => break,
            _ => (),
        }
    }
    assert_eq!(stdout, b"fixture-openssh");
    tokio::time::timeout(Duration::from_secs(10), session.disconnect())
        .await
        .unwrap()
        .unwrap();
    for server in servers {
        tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
    }
    for f in [&a, &b, &dest] {
        assert_eq!(
            store.host_key_algorithms(super::endpoint(&f.host)).unwrap(),
            ["ssh-ed25519"]
        );
    }

    // Force certificate trust at the second hop with a different authority.
    let ca = fs::read_to_string(a.keys.path().join("ca.pub")).unwrap();
    policy.authorities =
        vec![HostAuthority::from_openssh(&format!("[127.0.0.1]:{}", b.host.port()), &ca).unwrap()];
    drop(prompts);
    let route = ConnectionRoute {
        proxy: None,
        jumps: vec![a.login().await, b.login().await],
    };
    let target = dest.login().await;
    let servers = [a.serve(), b.serve()];
    let failed = factory.open_route(&slot, target, route, &policy).await;
    assert_eq!(failed.err(), Some(Error::HostCertificate));
    for server in servers {
        tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(100), dest.listener.accept())
            .await
            .is_err()
    );
}

impl OpenSsh {
    fn force_command_script(&self, script: &Path) {
        let path = sbm_parser::script::shell_quote_unix(script.to_str().unwrap());
        let config = fs::read_to_string(&self.config).unwrap().replace(
            "ForceCommand printf fixture-openssh",
            &format!("ForceCommand sh {path}"),
        );
        fs::write(&self.config, config).unwrap();
    }

    fn enable_sftp(&self) {
        let config = fs::read_to_string(&self.config).unwrap().replace(
            "ForceCommand printf fixture-openssh",
            "Subsystem sftp internal-sftp",
        );
        fs::write(&self.config, config).unwrap();
    }

    async fn new() -> Self {
        let keys = tempfile::tempdir().unwrap();
        let dir = keys.path();
        for name in ["host", "ca"] {
            keygen(dir, &["-q", "-t", "ed25519", "-N", "", "-f", name]);
        }
        let user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout)
            .unwrap()
            .trim()
            .to_owned();
        let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
        let port = listener.local_addr().unwrap().port();
        let host = HostIdentity::new("openssh-fixture", "127.0.0.1", port).unwrap();
        let ca = fs::read_to_string(dir.join("ca.pub")).unwrap();
        let policy = ConnectionPolicy {
            timeout: Duration::from_secs(10),
            authorities: vec![
                HostAuthority::from_openssh(&format!("[127.0.0.1]:{port}"), &ca).unwrap(),
            ],
            ..Default::default()
        };
        let config = dir.join("sshd_config");
        fs::write(&config, format!(
            "HostKey {d}/host\nHostCertificate {d}/host-cert.pub\nAuthorizedKeysFile {d}/authorized_keys\n\
             PasswordAuthentication no\nKbdInteractiveAuthentication no\nPermitUserRC no\nStrictModes no\n\
             DisableForwarding yes\nForceCommand printf fixture-openssh\nLogLevel ERROR\n",
            d = dir.display()
        )).unwrap();
        Self {
            keys,
            user,
            listener,
            host,
            config,
            policy,
        }
    }

    fn certificate(&self, principals: &str, validity: &str, host_cert: bool, extra: &[&str]) {
        let mut args = vec![
            "-q", "-s", "ca", "-I", "fixture", "-n", principals, "-V", validity,
        ];
        if host_cert {
            args.push("-h");
        }
        args.extend_from_slice(extra);
        args.push("host.pub");
        keygen(self.keys.path(), &args);
    }

    async fn login_key(&self, algorithm: &str) -> Credential {
        let dir = self.keys.path();
        if !dir.join(algorithm).exists() {
            keygen(
                dir,
                &[
                    "-q",
                    "-t",
                    algorithm,
                    "-a",
                    "4",
                    "-N",
                    "test unlock",
                    "-f",
                    algorithm,
                ],
            );
        }
        fs::copy(
            dir.join(format!("{algorithm}.pub")),
            dir.join("authorized_keys"),
        )
        .unwrap();
        let encoded = Zeroizing::new(fs::read_to_string(dir.join(algorithm)).unwrap());
        assert!(matches!(
            Credential::decode_key(encoded.clone(), Some(Zeroizing::new("wrong".into()))).await,
            Err(Error::InvalidKey)
        ));
        Credential::decode_key(encoded, Some(Zeroizing::new("test unlock".into())))
            .await
            .unwrap()
    }

    fn permit_hop_to(&self, next: &Self) {
        self.permit_loopback_port(next.host.port());
    }

    fn permit_loopback_port(&self, port: u16) {
        let text = fs::read_to_string(&self.config).unwrap().replace(
            "DisableForwarding yes",
            &format!("AllowTcpForwarding local\nPermitOpen 127.0.0.1:{port}"),
        );
        fs::write(&self.config, text).unwrap();
    }

    async fn login(&self) -> Login {
        Login {
            host: self.host.clone(),
            user: self.user.clone(),
            credential: self.login_key("ed25519").await,
        }
    }

    fn serve(&self) -> tokio::task::JoinHandle<()> {
        let listener = self.listener.clone();
        let config = self.config.clone();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let socket = socket.into_std().unwrap();
            socket.set_nonblocking(false).unwrap();
            let stdin = OwnedFd::from(socket.try_clone().unwrap());
            let stdout = OwnedFd::from(socket);
            tokio::task::spawn_blocking(move || {
                let daemon =
                    std::env::var_os("RUSERBOX_SSHD").unwrap_or_else(|| "/usr/sbin/sshd".into());
                let output = Command::new(daemon)
                    .args(["-i", "-e", "-f"])
                    .arg(config)
                    .stdin(Stdio::from(stdin))
                    .stdout(Stdio::from(stdout))
                    .stderr(Stdio::piped())
                    .output()
                    .unwrap();
                if !output.status.success() && !output.stderr.is_empty() {
                    eprintln!("one-shot sshd: {}", String::from_utf8_lossy(&output.stderr));
                }
            })
            .await
            .unwrap();
        })
    }
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_exec_bounds_output_and_reports_cancellation_after_submission() {
    let f = OpenSsh::new().await;
    f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    let dir = f.keys.path();
    let marker = dir.join("executions");
    let script = dir.join("exec-fixture.sh");
    let quoted_marker = sbm_parser::script::shell_quote_unix(marker.to_str().unwrap());
    fs::write(
        &script,
        format!(
            r#"case "$SSH_ORIGINAL_COMMAND" in
  status) printf output; printf diagnostic >&2; exit 23 ;;
  oversize) exec head -c 262145 /dev/zero ;;
  interrupted) printf 'started\n' >> {quoted_marker}; exec sleep 2 ;;
  *) exit 99 ;;
esac"#
        ),
    )
    .unwrap();
    f.force_command_script(&script);
    let store =
        Arc::new(ClientStore::create(&dir.join("client.redb"), &TestDevice::default()).unwrap());
    let (factory, prompts) = super::connection_factory(store);
    drop(prompts);
    let slot = SessionSlot::default();
    let execute = async |command| {
        factory
            .execute(
                &slot,
                f.login().await,
                ConnectionRoute::default(),
                &f.policy,
                command,
            )
            .await
    };
    let wait_peer = async |peer| {
        tokio::time::timeout(Duration::from_secs(10), peer)
            .await
            .unwrap()
    };

    let peer = f.serve();
    let output = execute("status").await.unwrap();
    assert_eq!(output.exit_status, 23);
    assert_eq!(output.stdout, b"output");
    assert_eq!(output.stderr, b"diagnostic");
    wait_peer(peer).await.unwrap();

    let peer = f.serve();
    assert_eq!(
        execute("oversize").await.err(),
        Some(ExecError::OutputLimit)
    );
    wait_peer(peer).await.unwrap();

    let peer = f.serve();
    let (outcome, ()) = tokio::join!(execute("interrupted"), async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !marker.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        slot.cancel();
    });
    assert_eq!(
        outcome.err(),
        Some(ExecError::Unconfirmed(Error::Cancelled))
    );
    wait_peer(peer).await.unwrap();
    assert_eq!(fs::read_to_string(marker).unwrap(), "started\n");
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_pty_shell_transports_terminal_type_resize_and_input() {
    let f = OpenSsh::new().await;
    f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    let script = f.keys.path().join("pty-fixture.sh");
    fs::write(
        &script,
        "set -e\ntest -t 0\nstty -echo\nprintf 'ready\\n'\nIFS= read -r line\n\
         printf 'term=%s dims=%s input=%s\\n' \"$TERM\" \"$(stty size)\" \"$line\"\n",
    )
    .unwrap();
    let config = fs::read_to_string(&f.config).unwrap().replace(
        "ForceCommand printf fixture-openssh",
        &format!("ForceCommand sh {}", script.display()),
    );
    fs::write(&f.config, config).unwrap();
    let store = Arc::new(
        ClientStore::create(&f.keys.path().join("client.redb"), &TestDevice::default()).unwrap(),
    );
    let (factory, prompts) = super::connection_factory(store);
    drop(prompts);
    let slot = SessionSlot::default();
    let login = f.login().await;
    let sshd = f.serve();
    let mut session = factory
        .open_pty(
            &slot,
            login,
            ConnectionRoute::default(),
            &f.policy,
            PtyRequest {
                term: "vt100",
                size: PtySize {
                    columns: 80,
                    rows: 24,
                    pixel_width: 0,
                    pixel_height: 0,
                },
            },
        )
        .await
        .unwrap();
    let (output, input) = session.io();
    let mut bytes = Vec::new();
    let mut status = None;
    tokio::time::timeout(Duration::from_secs(10), async {
        while !bytes.ends_with(b"ready\r\n") {
            match output.wait().await.unwrap() {
                ChannelMsg::Data { data } => bytes.extend_from_slice(&data),
                ChannelMsg::WindowAdjusted { .. } => {}
                message => panic!("expected startup output, got {message:?}"),
            }
        }
        input
            .resize(PtySize {
                columns: 90,
                rows: 30,
                pixel_width: 900,
                pixel_height: 600,
            })
            .await
            .unwrap();
        input.send(b"fixture input\n").await.unwrap();
        while let Some(message) = output.wait().await {
            match message {
                ChannelMsg::Data { data } => bytes.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                ChannelMsg::Close => break,
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        bytes,
        b"ready\r\nterm=vt100 dims=30 90 input=fixture input\r\n"
    );
    assert_eq!(status, Some(0));
    session.disconnect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), sshd)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_pty_terminal_round_trip_uses_live_terminal_modes() {
    use super::terminal::{Exit, InteractionError, Phase, TerminalTask};
    use ruserbox_terminal::{Color, GridPoint, TextRange};

    let f = OpenSsh::new().await;
    f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    let script = f.keys.path().join("terminal-fixture.sh");
    fs::write(
        &script,
        r#"set -e
test -t 0
stty raw -echo
printf '\033[?2026h\033[?1049h\033[H\033[38;2;1;2;3m%s\033[?2004h\033[6n' '中'
reply=$(dd bs=1 count=6 2>/dev/null)
test "$reply" = "$(printf '\033[1;3R')"
printf '\033[?2026l'
attempts=0
until test "$(stty size)" = '12 60'; do
  attempts=$((attempts + 1))
  test "$attempts" -lt 100
  sleep 0.05
done
printf '\033]2;size-ready\007'
paste=$(dd bs=1 count=14 2>/dev/null)
test "$paste" = "$(printf '\033[200~ok\033[201~')"
commit=$(dd bs=1 count=3 2>/dev/null)
test "$commit" = '日'
printf '\r\nok'
"#,
    )
    .unwrap();
    let config = fs::read_to_string(&f.config).unwrap().replace(
        "ForceCommand printf fixture-openssh",
        &format!("ForceCommand sh {}", script.display()),
    );
    fs::write(&f.config, config).unwrap();
    let store = Arc::new(
        ClientStore::create(&f.keys.path().join("client.redb"), &TestDevice::default()).unwrap(),
    );
    let (factory, prompts) = super::connection_factory(store);
    drop(prompts);
    let slot = SessionSlot::default();
    let login = f.login().await;
    let sshd = f.serve();
    let (session, control) = TerminalTask::open(
        &factory,
        &slot,
        login,
        ConnectionRoute::default(),
        &f.policy,
        PtyRequest {
            term: "vt100",
            size: PtySize {
                columns: 80,
                rows: 24,
                pixel_width: 0,
                pixel_height: 0,
            },
        },
    )
    .await
    .unwrap();
    let mut status = control.subscribe();
    let session = tokio::spawn(session.run());
    let current = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(view) = control.snapshot().await.unwrap()
                && view.cells[0].text() == "中"
            {
                break view;
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(current.alternate_screen && current.modes.bracketed_paste);
    assert_eq!((current.cells[0].width(), current.cells[1].width()), (2, 0));
    assert_eq!(current.cells[0].rendition().foreground, Color::Rgb(1, 2, 3));
    let selected = TextRange {
        start: GridPoint {
            row: current.scrollback_rows,
            column: 0,
        },
        end: GridPoint {
            row: current.scrollback_rows,
            column: 2,
        },
    };
    let found = control
        .find_text(current.revision, "中".into())
        .await
        .unwrap();
    assert_eq!(found.matches, [selected]);
    assert_eq!(
        control
            .copy_text(current.revision, selected)
            .await
            .as_deref(),
        Ok("中")
    );
    let size = PtySize {
        columns: 60,
        rows: 12,
        pixel_width: 600,
        pixel_height: 360,
    };
    assert_eq!(
        control.resize(PtySize { rows: 0, ..size }),
        Err(InteractionError::InvalidSize),
    );
    control.resize(PtySize { rows: 20, ..size }).unwrap();
    control.resize(size).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        status
            .wait_for(|view| view.title.as_deref() == Some("size-ready"))
            .await
            .unwrap();
    })
    .await
    .unwrap();
    let resized = control.snapshot().await.unwrap().unwrap();
    assert_eq!(
        (resized.dimensions.rows(), resized.dimensions.columns()),
        (12, 60)
    );
    assert_eq!(resized.cells[0].text(), "中");
    assert_eq!(
        control.copy_text(current.revision, selected).await,
        Err(InteractionError::StaleView),
    );
    control.paste("ok".into()).await.unwrap();
    control.commit_text("日".into()).await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), session)
            .await
            .unwrap()
            .unwrap(),
        Ok(Exit::Remote(Some(0)))
    );
    assert_eq!(
        status.borrow().phase,
        Phase::Finished(Exit::Remote(Some(0)))
    );
    let final_view = control.snapshot().await.unwrap().unwrap();
    let second_line = final_view.dimensions.columns();
    assert_eq!(
        (
            final_view.cells[second_line].text(),
            final_view.cells[second_line + 1].text()
        ),
        ("o", "k")
    );
    tokio::time::timeout(Duration::from_secs(10), sshd)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_sftp_streams_files_and_directory_pages_and_cancels_a_blocked_sink() {
    use ruserbox_ssh::SftpError;
    use std::{ffi::OsStr, ops::ControlFlow, os::unix::ffi::OsStrExt};

    let f = OpenSsh::new().await;
    f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    f.enable_sftp();
    let directory = f.keys.path().join("sftp-fixture");
    fs::create_dir(&directory).unwrap();
    let name = b"file-\xff";
    let path = directory.join(OsStr::from_bytes(name));
    let expected: Vec<_> = (0..150_000).map(|value| (value % 251) as u8).collect();
    fs::write(&path, &expected).unwrap();
    for index in 0..130 {
        fs::write(directory.join(format!("entry-{index}")), [0]).unwrap();
    }
    let store = Arc::new(
        ClientStore::create(&f.keys.path().join("client.redb"), &TestDevice::default()).unwrap(),
    );
    let (factory, prompts) = super::connection_factory(store);
    drop(prompts);
    let slot = SessionSlot::default();
    let login = f.login().await;
    let sshd = f.serve();
    let mut session = factory
        .open_sftp(&slot, login, ConnectionRoute::default(), &f.policy)
        .await
        .unwrap();
    let directory = directory.as_os_str().as_bytes();
    let path = path.as_os_str().as_bytes();
    assert_eq!(
        session
            .visit_directory(directory, |_| ControlFlow::Break(()))
            .await
            .unwrap(),
        ControlFlow::Break(()),
    );
    let mut entries = Vec::new();
    assert_eq!(
        session
            .visit_directory(directory, |entry| {
                entries.push(entry);
                ControlFlow::Continue(())
            })
            .await
            .unwrap(),
        ControlFlow::Continue(()),
    );
    assert_eq!(entries.len(), 131);
    let entry = entries.iter().find(|entry| entry.name == name).unwrap();
    assert_eq!(entry.size, Some(expected.len() as u64));

    let mut destination = Vec::new();
    assert_eq!(
        session.download(path, &mut destination, 0, |_| {}).await,
        Err(SftpError::ByteLimit),
    );
    assert!(destination.is_empty());
    let mut bytes_copied = Vec::new();
    let total = session
        .download(path, &mut destination, expected.len() as u64, |value| {
            bytes_copied.push(value);
        })
        .await
        .unwrap();
    assert_eq!(total, expected.len() as u64);
    assert_eq!(destination, expected);
    assert!(bytes_copied.len() > 1 && bytes_copied.is_sorted());
    assert_eq!(bytes_copied.last(), Some(&total));

    let (mut blocked, _receiver) = tokio::io::duplex(1);
    let transfer = session.download(path, &mut blocked, total, |_| {});
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        slot.cancel();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(transfer, cancel)
    })
    .await
    .unwrap();
    assert_eq!(result, Err(SftpError::Cancelled));
    session.disconnect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), sshd)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_sftp_upload_publishes_atomically_and_cleans_failed_transfers() {
    use ruserbox_ssh::{CancellationToken, SftpError, UploadMode, UploadOptions};
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let f = OpenSsh::new().await;
    f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    f.enable_sftp();
    let directory = f.keys.path().join("upload-fixture");
    fs::create_dir(&directory).unwrap();
    let path = directory.join("destination");
    let target = path.as_os_str().as_bytes();
    let store = Arc::new(
        ClientStore::create(&f.keys.path().join("client.redb"), &TestDevice::default()).unwrap(),
    );
    let (factory, prompts) = super::connection_factory(store);
    drop(prompts);
    let slot = SessionSlot::default();
    let login = f.login().await;
    let sshd = f.serve();
    let mut session = factory
        .open_sftp(&slot, login, ConnectionRoute::default(), &f.policy)
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let options = |mode, max_bytes| UploadOptions {
        mode,
        max_bytes,
        cancel: &cancel,
    };

    let bytes: Vec<u8> = (0..150_000).map(|value| (value % 251) as u8).collect();
    // Simulate another caller claiming the filename while the upload is in progress.
    let error = session
        .upload(
            target,
            &mut bytes.as_slice(),
            options(UploadMode::CreateNew, bytes.len() as u64),
            |written| {
                if written == 32 * 1024 {
                    fs::write(&path, b"other writer").unwrap();
                }
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.cause, SftpError::DestinationExists);
    assert!(!error.publication_uncertain && error.remaining_staging.is_none());
    assert_eq!(fs::read(&path).unwrap(), b"other writer");

    let error = session
        .upload(
            target,
            &mut bytes.as_slice(),
            options(UploadMode::Replace, 12),
            |_| {},
        )
        .await
        .unwrap_err();
    assert_eq!(error.cause, SftpError::ByteLimit);
    assert!(error.remaining_staging.is_none());
    assert_eq!(fs::read(&path).unwrap(), b"other writer");

    let mut progress = Vec::new();
    let receipt = session
        .upload(
            target,
            &mut bytes.as_slice(),
            options(UploadMode::Replace, bytes.len() as u64),
            |written| {
                assert_eq!(fs::read(&path).unwrap(), b"other writer");
                progress.push(written);
            },
        )
        .await
        .unwrap();
    assert_eq!(receipt.bytes, bytes.len() as u64);
    assert!(receipt.remaining_staging.is_none());
    assert!(progress.len() > 1 && progress.is_sorted());
    assert_eq!(fs::read(&path).unwrap(), bytes);

    let created = directory.join(OsStr::from_bytes(b"another-file-\xff"));
    let receipt = session
        .upload(
            created.as_os_str().as_bytes(),
            &mut b"new data".as_slice(),
            options(UploadMode::CreateNew, 8),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(receipt.bytes, 8);
    assert!(receipt.remaining_staging.is_none());
    assert_eq!(fs::read(&created).unwrap(), b"new data");

    let (mut blocked, _producer) = tokio::io::duplex(1);
    let transfer = session.upload(
        target,
        &mut blocked,
        options(UploadMode::Replace, 100),
        |_| {},
    );
    let signal = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(transfer, signal)
    })
    .await
    .unwrap();
    let error = result.unwrap_err();
    assert_eq!(error.cause, SftpError::Cancelled);
    assert!(error.remaining_staging.is_none());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 2);
    session.disconnect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), sshd)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_host_ca_and_encrypted_ed25519_rsa_ecdsa_user_keys() {
    let f = OpenSsh::new().await;
    f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    let store = Arc::new(
        ClientStore::create(&f.keys.path().join("client.redb"), &TestDevice::default()).unwrap(),
    );
    let (factory, prompts) = super::connection_factory(store.clone());
    drop(prompts);
    let slot = SessionSlot::default();
    for algorithm in ["ed25519", "rsa", "ecdsa"] {
        let credential = f.login_key(algorithm).await;
        let sshd = f.serve();
        let mut session = factory
            .open(&slot, &f.host, &f.user, credential, &f.policy)
            .await
            .unwrap();
        session.channel().exec(true, "fixture").await.unwrap();
        let mut bytes = Vec::new();
        let mut status = None;
        while let Some(msg) =
            tokio::time::timeout(Duration::from_secs(10), session.channel().wait())
                .await
                .unwrap()
        {
            match msg {
                ChannelMsg::Data { data } => bytes.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        assert_eq!(
            (bytes.as_slice(), status),
            (b"fixture-openssh".as_slice(), Some(0)),
            "{algorithm}"
        );
        session.disconnect().await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), sshd)
            .await
            .unwrap()
            .unwrap();
    }
    assert!(
        store
            .host_key_algorithms(super::endpoint(&f.host))
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd and ssh-keygen"]
async fn openssh_rejects_wrong_principal_expiry_ca_and_missing_certificate() {
    let f = OpenSsh::new().await;
    let store =
        ClientStore::create(&f.keys.path().join("client.redb"), &TestDevice::default()).unwrap();
    let (factory, prompts) = super::connection_factory(Arc::new(store));
    drop(prompts);
    let slot = SessionSlot::default();
    for (principal, validity, issuer_trusted) in [
        ("other.example", "-1h:+1h", true),
        ("127.0.0.1", "-2h:-1h", true),
        ("127.0.0.1", "-1h:+1h", false),
        ("127.0.0.1", "-1h:+1h", true),
    ] {
        f.certificate(principal, validity, true, &[]);
        let mut policy = f.policy.clone();
        if !issuer_trusted {
            let unrelated = fs::read_to_string(f.keys.path().join("host.pub")).unwrap();
            policy.authorities = vec![HostAuthority::from_openssh("*", &unrelated).unwrap()];
        } else if principal == "127.0.0.1" && validity == "-1h:+1h" {
            // Plain key only. A configured CA cannot downgrade to first use.
            let config = fs::read_to_string(&f.config).unwrap();
            fs::write(
                &f.config,
                config
                    .lines()
                    .filter(|l| !l.starts_with("HostCertificate"))
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n",
            )
            .unwrap();
        }
        let peer = f.serve();
        let result = factory
            .open(
                &slot,
                &f.host,
                &f.user,
                Credential::Password(Zeroizing::new("unused".into())),
                &policy,
            )
            .await;
        assert_eq!(
            result.err(),
            Some(Error::HostCertificate),
            "{principal} {validity} {issuer_trusted}"
        );
        tokio::time::timeout(Duration::from_secs(10), peer)
            .await
            .unwrap()
            .unwrap();
    }
}
