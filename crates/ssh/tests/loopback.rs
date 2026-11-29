use std::borrow::Cow;
use std::collections::{HashMap, hash_map::Entry};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ruserbox_ssh::*;
use russh::keys::{HashAlg, PrivateKey, ssh_key::private::Ed25519Keypair};
use russh::{Channel, ChannelId, ChannelMsg, server};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

fn key(seed: u8) -> PrivateKey {
    Ed25519Keypair::from_seed(&[seed; 32]).into()
}

fn password() -> Credential {
    Credential::Password(Zeroizing::new("fixture password".to_owned()))
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("fixture timed out")
}

#[derive(Default)]
struct Pins {
    entries: Mutex<HashMap<PinScope, Vec<u8>>>,
    write_error: AtomicBool,
}

impl KnownHosts for Pins {
    fn algorithms(&self, host: &HostIdentity) -> Result<Vec<String>, Error> {
        Ok(self
            .entries
            .lock()
            .unwrap()
            .keys()
            .filter(|key| key.host == *host)
            .map(|key| key.algorithm.clone())
            .collect())
    }
    fn lookup(&self, scope: &PinScope) -> Result<Option<Vec<u8>>, Error> {
        Ok(self.entries.lock().unwrap().get(scope).cloned())
    }
    fn remember(&self, scope: &PinScope, wire: &[u8]) -> Result<(), Error> {
        if self.write_error.load(Ordering::SeqCst) {
            return Err(Error::TrustStorage);
        }
        match self.entries.lock().unwrap().entry(scope.clone()) {
            Entry::Vacant(e) => {
                e.insert(wire.to_vec());
                Ok(())
            }
            Entry::Occupied(e) if e.get() == wire => Ok(()),
            Entry::Occupied(_) => Err(Error::HostKeyMismatch),
        }
    }
}

#[derive(Default)]
struct Peer {
    auth_calls: Arc<AtomicUsize>,
    auth_gate: Option<Arc<Notify>>,
    open_gate: Option<Arc<Notify>>,
    refuse_channel: bool,
}

impl server::Handler for Peer {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, pass: &str) -> Result<server::Auth, Self::Error> {
        self.auth_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.auth_gate {
            gate.notified().await;
        }
        Ok(if user == "fixture" && pass == "fixture password" {
            server::Auth::Accept
        } else {
            server::Auth::reject()
        })
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        offered: server::VerifiedPublicKey<'_>,
    ) -> Result<server::Auth, Self::Error> {
        Ok(
            if user == "fixture" && offered.public_key.key_data() == key(7).public_key().key_data()
            {
                server::Auth::Accept
            } else {
                server::Auth::reject()
            },
        )
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        user: &str,
        _: &str,
        response: Option<server::Response<'a>>,
    ) -> Result<server::Auth, Self::Error> {
        if user != "fixture" {
            return Ok(server::Auth::reject());
        }
        Ok(match response {
            None => server::Auth::Partial {
                name: "Login".into(),
                instructions: "Fixture challenge".into(),
                prompts: Cow::Owned(vec![("Verification code".into(), false)]),
            },
            Some(mut r) => {
                if r.next().as_deref() == Some(b"123456") {
                    server::Auth::Accept
                } else {
                    server::Auth::reject()
                }
            }
        })
    }

    async fn channel_open_session(
        &mut self,
        _: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if let Some(gate) = &self.open_gate {
            gate.notified().await;
        }
        if !self.refuse_channel {
            reply.accept().await;
        }
        Ok(())
    }

    async fn exec_request(
        &mut self,
        ch: ChannelId,
        command: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if command != b"fixture" {
            return session.channel_failure(ch);
        }
        session.channel_success(ch)?;
        session.data(ch, b"first ".as_slice())?;
        session.data(ch, "界".as_bytes())?;
        session.exit_status_request(ch, 7)?;
        session.eof(ch)?;
        session.close(ch)
    }
}

struct Fixture {
    listener: Arc<TcpListener>,
    host: HostIdentity,
    pins: Arc<Pins>,
    factory: Arc<ConnectionFactory>,
    slot: Arc<SessionSlot>,
    prompts: HostKeyPrompts,
    policy: ConnectionPolicy,
}

impl Fixture {
    async fn new() -> Self {
        let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
        let port = listener.local_addr().unwrap().port();
        let host = HostIdentity::new("stable-id", "127.0.0.1", port).unwrap();
        let pins = Arc::new(Pins::default());
        let (factory, prompts) = ConnectionFactory::new(pins.clone());
        Self {
            listener,
            host,
            pins,
            factory: Arc::new(factory),
            slot: Arc::new(SessionSlot::default()),
            prompts,
            policy: ConnectionPolicy::default(),
        }
    }
    fn peer(&self, seed: u8, handler: Peer) -> JoinHandle<()> {
        let listener = self.listener.clone();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let config = server::Config {
                keys: vec![key(seed)],
                auth_rejection_time: Duration::ZERO,
                auth_rejection_time_initial: Some(Duration::ZERO),
                ..Default::default()
            };
            if let Ok(running) = server::run_stream(Arc::new(config), socket, handler).await {
                let _ = running.await;
            }
        })
    }
    fn open(&self, credential: Credential) -> JoinHandle<Result<Session, Error>> {
        let (factory, slot, host, policy) = (
            self.factory.clone(),
            self.slot.clone(),
            self.host.clone(),
            self.policy.clone(),
        );
        tokio::spawn(async move {
            factory
                .open(&slot, &host, "fixture", credential, &policy)
                .await
        })
    }
    fn pin(&self, seed: u8) {
        let scope = PinScope {
            host: self.host.clone(),
            algorithm: "ssh-ed25519".into(),
        };
        self.pins
            .remember(&scope, &key(seed).public_key().to_bytes().unwrap())
            .unwrap();
    }
    async fn approve(&mut self, seed: u8) -> AttemptId {
        let prompt = within(self.prompts.next()).await.unwrap();
        let id = prompt.attempt;
        assert_eq!(prompt.scope.host, self.host);
        prompt
            .confirm(
                &key(seed)
                    .public_key()
                    .fingerprint(HashAlg::Sha256)
                    .to_string(),
            )
            .unwrap();
        id
    }
}

#[tokio::test]
async fn confirmed_key_is_persisted_before_auth_and_channel_carries_ordered_bytes() {
    let mut f = Fixture::new().await;
    let first = f.peer(1, Peer::default());
    let open = f.open(password());
    let id = f.approve(1).await;
    let mut session = within(open).await.unwrap().unwrap();
    assert_eq!(session.attempt_id(), id);
    assert_eq!(f.slot.subscribe().borrow().phase, Phase::Connected);
    session
        .channel()
        .exec(true, b"fixture".as_slice())
        .await
        .unwrap();
    let mut bytes = Vec::new();
    let mut exit = None;
    while let Some(msg) = within(session.channel().wait()).await {
        match msg {
            ChannelMsg::Data { data } => bytes.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => exit = Some(exit_status),
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    assert_eq!(bytes, "first 界".as_bytes());
    assert_eq!(exit, Some(7));
    drop(session);
    within(first).await.unwrap();
    let next = f.peer(1, Peer::default());
    let again = within(f.open(Credential::Key(Arc::new(key(7)))))
        .await
        .unwrap()
        .unwrap();
    assert_ne!(again.attempt_id(), id);
    drop(again);
    within(next).await.unwrap();
}

#[tokio::test]
async fn changed_key_and_failed_pin_storage_precede_all_credentials() {
    let mut f = Fixture::new().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let peer = || Peer {
        auth_calls: calls.clone(),
        ..Default::default()
    };
    f.pins.write_error.store(true, Ordering::SeqCst);
    let failed = f.peer(1, peer());
    let open = f.open(password());
    f.approve(1).await;
    assert_eq!(within(open).await.unwrap().err(), Some(Error::TrustStorage));
    within(failed).await.unwrap();
    f.pins.write_error.store(false, Ordering::SeqCst);
    f.pin(1);
    let rotated = f.peer(2, peer());
    assert_eq!(
        within(f.open(password())).await.unwrap().err(),
        Some(Error::HostKeyMismatch)
    );
    within(rotated).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(f.pins.entries.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_new_attempt_invalidates_the_displayed_prompt_and_shuts_down_its_peer() {
    let mut f = Fixture::new().await;
    let old_peer = f.peer(1, Peer::default());
    let first = f.open(password());
    let stale = within(f.prompts.next()).await.unwrap();
    let new_peer = f.peer(2, Peer::default());
    let second = f.open(password());
    let id = f.approve(2).await;
    let session = within(second).await.unwrap().unwrap();
    within(stale.cancelled()).await;
    assert_eq!(
        stale.confirm(&key(1).public_key().fingerprint(HashAlg::Sha256).to_string()),
        Err(Error::Cancelled)
    );
    assert_eq!(within(first).await.unwrap().err(), Some(Error::Cancelled));
    within(old_peer).await.unwrap();
    assert_eq!(
        *f.slot.subscribe().borrow(),
        State {
            id: Some(id),
            phase: Phase::Connected
        }
    );
    drop(session);
    within(new_peer).await.unwrap();
}

#[tokio::test]
async fn explicit_rejection_and_abandoned_connect_never_persist_trust() {
    let mut f = Fixture::new().await;
    let server = f.peer(1, Peer::default());
    let attempt = f.open(password());
    within(f.prompts.next()).await.unwrap().reject();
    assert_eq!(
        within(attempt).await.unwrap().err(),
        Some(Error::HostKeyRejected)
    );
    within(server).await.unwrap();
    let server = f.peer(1, Peer::default());
    let attempt = f.open(password());
    let prompt = within(f.prompts.next()).await.unwrap();
    attempt.abort();
    assert!(
        within(attempt)
            .await
            .err()
            .is_some_and(|e| e.is_cancelled())
    );
    within(prompt.cancelled()).await;
    within(server).await.unwrap();
    assert!(f.pins.entries.lock().unwrap().is_empty());
}

#[tokio::test]
async fn auth_and_channel_failure_are_distinct_and_cancel_wakes_both_stages() {
    let f = Fixture::new().await;
    f.pin(1);
    let rejected = f.peer(1, Peer::default());
    assert_eq!(
        within(f.open(Credential::Key(Arc::new(key(99)))))
            .await
            .unwrap()
            .err(),
        Some(Error::Authentication)
    );
    within(rejected).await.unwrap();
    let refused = f.peer(
        1,
        Peer {
            refuse_channel: true,
            ..Default::default()
        },
    );
    assert_eq!(
        within(f.open(password())).await.unwrap().err(),
        Some(Error::ChannelRejected)
    );
    within(refused).await.unwrap();
    for phase in [Phase::Authenticating, Phase::OpeningChannel] {
        let gate = Arc::new(Notify::new());
        let peer = f.peer(
            1,
            Peer {
                auth_gate: (phase == Phase::Authenticating).then(|| gate.clone()),
                open_gate: (phase == Phase::OpeningChannel).then(|| gate.clone()),
                ..Default::default()
            },
        );
        let mut state = f.slot.subscribe();
        let attempt = f.open(password());
        within(state.wait_for(|s| s.phase == phase)).await.unwrap();
        f.slot.cancel();
        assert_eq!(within(attempt).await.unwrap().err(), Some(Error::Cancelled));
        gate.notify_one();
        within(peer).await.unwrap();
    }
}

#[tokio::test]
async fn keyboard_interactive_answers_are_scoped_to_one_attempt() {
    let f = Fixture::new().await;
    f.pin(1);
    for cancel in [true, false] {
        let server = f.peer(1, Peer::default());
        let (credential, mut questions) = Credential::keyboard_interactive();
        let open = f.open(credential);
        let q = within(questions.recv()).await.unwrap();
        assert_eq!(q.questions.len(), 1);
        assert_eq!(q.questions[0].text, "Verification code");
        assert!(!q.questions[0].echo);
        if cancel {
            f.slot.cancel();
            within(q.cancelled()).await;
            assert_eq!(
                q.answer(vec![Zeroizing::new("123456".into())]),
                Err(Error::Cancelled)
            );
            assert_eq!(within(open).await.unwrap().err(), Some(Error::Cancelled));
        } else {
            q.answer(vec![Zeroizing::new("123456".into())]).unwrap();
            drop(within(open).await.unwrap().unwrap());
        }
        within(server).await.unwrap();
    }
}

#[tokio::test]
async fn disposing_the_prompt_coordinator_rejects_an_already_displayed_question() {
    let mut f = Fixture::new().await;
    let peer = f.peer(1, Peer::default());
    let attempt = f.open(password());
    let prompt = within(f.prompts.next()).await.unwrap();
    drop(f.prompts);
    within(prompt.cancelled()).await;
    assert_eq!(prompt.confirm("discarded"), Err(Error::Cancelled));
    assert_eq!(
        within(attempt).await.unwrap().err(),
        Some(Error::HostKeyRejected)
    );
    within(peer).await.unwrap();
    assert!(f.pins.entries.lock().unwrap().is_empty());
}

#[tokio::test]
async fn stalled_key_exchange_socket_is_closed_on_timeout_and_cancellation() {
    for cancel in [true, false] {
        let mut f = Fixture::new().await;
        f.policy.timeout = if cancel {
            Duration::from_secs(10)
        } else {
            Duration::from_secs(1)
        };
        let listener = f.listener.clone();
        let (sent, banner_read) = oneshot::channel();
        let peer = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            socket
                .write_all(b"SSH-2.0-RUSerBoxFixture\r\n")
                .await
                .unwrap();
            let mut byte = [0];
            while byte != *b"\n" {
                socket.read_exact(&mut byte).await.unwrap();
            }
            // Wait for our real SSH_MSG_KEXINIT packet before stalling.
            socket.read_exact(&mut byte).await.unwrap();
            sent.send(()).unwrap();
            let mut remaining = Vec::new();
            socket.read_to_end(&mut remaining).await.unwrap();
        });
        let open = f.open(password());
        within(banner_read).await.unwrap();
        if cancel {
            f.slot.cancel();
        }
        let expected = if cancel {
            Error::Cancelled
        } else {
            Error::Timeout
        };
        assert_eq!(within(open).await.unwrap().err(), Some(expected));
        within(peer).await.unwrap();
    }
}
