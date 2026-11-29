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
        let text = fs::read_to_string(&self.config).unwrap().replace(
            "DisableForwarding yes",
            &format!(
                "AllowTcpForwarding local\nPermitOpen 127.0.0.1:{}",
                next.host.port()
            ),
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
