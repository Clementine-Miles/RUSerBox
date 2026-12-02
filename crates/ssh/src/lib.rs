//! Native SSH transport. All sessions run on the caller's Tokio runtime.
mod attempt;
mod auth;
mod exec;
mod forwarding;
mod local_forward;
mod pty;
mod route;
mod sftp;
mod trust;

use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

pub use russh::ChannelMsg;
use russh::{Channel, client};

use attempt::{Attempt, Lease};
pub use attempt::{AttemptId, Phase, SessionSlot, State};
#[cfg(unix)]
pub use auth::AgentBindingPolicy;
pub use auth::{Credential, KeyboardChallenge, KeyboardQuestion};
pub use exec::{ExecError, ExecOutput};
use forwarding::open_tcp_channel;
pub use forwarding::{DirectTcpip, ForwardError};
pub use local_forward::{LocalForward, LocalForwardConfig, LocalForwardError, LocalForwardEvent};
pub use pty::{PtyInput, PtyOutput, PtyRequest, PtySession, PtySize};
pub use route::{ConnectionRoute, Login, ProxyLogin, Socks5Proxy};
pub use sftp::{
    RemoteEntry, SftpError, SftpSession, UploadFailure, UploadMode, UploadOptions, UploadReceipt,
};
pub use tokio_util::sync::CancellationToken;
use trust::Verifier;
pub use trust::{HostAuthority, HostKeyPrompt, HostKeyPrompts, KnownHostKey, KnownHosts, PinScope};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid SSH profile")]
    InvalidProfile,
    #[error("SSH jump route contains a repeated profile or endpoint")]
    JumpCycle,
    #[error("SOCKS5 proxy authentication failed")]
    ProxyAuthentication,
    #[error("SSH network connection failed")]
    Network,
    #[error("SSH protocol failure")]
    Protocol,
    #[error("SSH host key differs from its pin")]
    HostKeyMismatch,
    #[error("imported SSH fingerprint requires explicit trust review")]
    HostTrustReview,
    #[error("stored SSH trust changed during confirmation")]
    HostTrustChanged,
    #[error("SSH host key was not approved")]
    HostKeyRejected,
    #[error("SSH host certificate verification failed")]
    HostCertificate,
    #[error("could not read or persist SSH host trust")]
    TrustStorage,
    #[error("SSH authentication failed")]
    Authentication,
    #[error("configured SSH agent is unavailable")]
    AgentUnavailable,
    #[error("SSH agent session binding failed")]
    AgentBinding,
    #[error("SSH agent refused the signing request")]
    AgentSigning,
    #[error("could not decode or unlock private key")]
    InvalidKey,
    #[error("SSH channel was refused")]
    ChannelRejected,
    #[error("invalid SSH terminal type or dimensions")]
    InvalidPty,
    #[error("SSH server refused the PTY request")]
    PtyRejected,
    #[error("SSH server refused the remote shell request")]
    ShellRejected,
    #[error("invalid SSH command")]
    InvalidCommand,
    #[error("SSH server refused the exec request")]
    ExecRejected,
    #[error("SSH server refused the SFTP subsystem request")]
    SftpRejected,
    #[error("SFTP server did not negotiate version 3")]
    SftpVersion,
    #[error("SSH channel closed")]
    ChannelClosed,
    #[error("SSH server exceeded the PTY startup output limit")]
    PtyStartupLimit,
    #[error("SSH connection attempt was cancelled")]
    Cancelled,
    #[error("SSH connection attempt timed out")]
    Timeout,
}

impl From<russh::Error> for Error {
    fn from(error: russh::Error) -> Self {
        use russh::Error as Source;
        match error {
            Source::IO(_)
            | Source::Disconnect
            | Source::HUP
            | Source::RecvError
            | Source::SendError => Self::Network,
            Source::ConnectionTimeout
            | Source::KeepaliveTimeout
            | Source::InactivityTimeout
            | Source::Elapsed(_) => Self::Timeout,
            Source::ChannelOpenFailure(_) => Self::ChannelRejected,
            Source::NoAuthMethod | Source::NotAuthenticated | Source::UnsupportedAuthMethod => {
                Self::Authentication
            }
            Source::UnknownKey => Self::HostKeyRejected,
            _ => Self::Protocol,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HostIdentity {
    profile_id: String,
    endpoint: Endpoint,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Endpoint {
    address: String,
    port: u16,
}

impl Endpoint {
    fn new(address: &str, port: u16) -> Result<Self, Error> {
        if port == 0
            || address.is_empty()
            || address.len() > 255
            || address.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(Error::InvalidProfile);
        }
        let address = if address.starts_with('[') || address.ends_with(']') {
            address
                .strip_prefix('[')
                .and_then(|a| a.strip_suffix(']'))
                .filter(|a| a.contains(':'))
                .ok_or(Error::InvalidProfile)?
        } else {
            address
        };
        let address = if let Some((ip, zone)) = address.split_once('%') {
            if zone.is_empty() {
                return Err(Error::InvalidProfile);
            }
            format!(
                "{}%{zone}",
                ip.parse::<Ipv6Addr>().map_err(|_| Error::InvalidProfile)?
            )
        } else if let Ok(ip) = address.parse::<IpAddr>() {
            ip.to_string()
        } else if address.is_empty() || address.contains([':', '[', ']']) {
            return Err(Error::InvalidProfile);
        } else {
            address.to_ascii_lowercase()
        };
        Ok(Self { address, port })
    }
}

impl HostIdentity {
    pub fn new(id: &str, address: &str, port: u16) -> Result<Self, Error> {
        if id.is_empty() || id.len() > 4096 {
            return Err(Error::InvalidProfile);
        }
        Ok(Self {
            profile_id: id.to_owned(),
            endpoint: Endpoint::new(address, port)?,
        })
    }
    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }
    pub fn address(&self) -> &str {
        &self.endpoint.address
    }
    pub fn port(&self) -> u16 {
        self.endpoint.port
    }
}

#[derive(Clone)]
pub struct ConnectionPolicy {
    pub timeout: Duration,
    pub keepalive: Option<Duration>,
    pub authorities: Vec<HostAuthority>,
}

impl Default for ConnectionPolicy {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            keepalive: None,
            authorities: Vec::new(),
        }
    }
}

pub struct ConnectionFactory {
    pins: Arc<dyn KnownHosts>,
    prompts: trust::PromptSender,
}

struct Authenticated {
    handle: client::Handle<Verifier>,
    parents: Vec<client::Handle<Verifier>>,
}

/// A confirmed SSH session channel. The application service consumes its
/// ordered messages and owns terminal input, output and backpressure.
pub struct Session {
    lifetime: SessionLifetime,
    channel: Channel<client::Msg>,
}

struct SessionLifetime {
    lease: Lease,
    observer: tokio::task::JoinHandle<()>,
}

impl Session {
    pub fn attempt_id(&self) -> AttemptId {
        self.lifetime.attempt_id()
    }
    pub fn channel(&mut self) -> &mut Channel<client::Msg> {
        &mut self.channel
    }
    /// Close the transport and wait until the SSH driver releases its resources.
    pub async fn disconnect(self) -> Result<(), Error> {
        self.lifetime.disconnect(self.channel).await
    }
}

impl SessionLifetime {
    fn attempt_id(&self) -> AttemptId {
        self.lease.0.id
    }

    async fn disconnect(self, channel_io: impl Send) -> Result<(), Error> {
        self.lease.0.finish(Phase::Disconnected);
        // The driver may be waiting to deliver to a full channel receive queue.
        drop(channel_io);
        self.observer.await.map_err(|_| Error::Protocol)
    }
}

impl ConnectionFactory {
    pub fn new(pins: Arc<dyn KnownHosts>) -> (Self, HostKeyPrompts) {
        let (prompts, receiver) = trust::PromptSender::new();
        (Self { pins, prompts }, receiver)
    }

    /// Opens a fresh connection and user session. No command or credential
    /// is sent again when an attempt is superseded or fails.
    pub async fn open(
        &self,
        slot: &SessionSlot,
        host: &HostIdentity,
        user: &str,
        credential: Credential,
        policy: &ConnectionPolicy,
    ) -> Result<Session, Error> {
        let target = Login {
            host: host.clone(),
            user: user.to_owned(),
            credential,
        };
        self.open_route(slot, target, ConnectionRoute::default(), policy)
            .await
    }

    pub async fn open_route(
        &self,
        slot: &SessionSlot,
        target: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
    ) -> Result<Session, Error> {
        let (lifetime, channel) = self
            .open_session(slot, target, route, policy, Ok(()), async |channel| {
                Ok(channel)
            })
            .await?;
        Ok(Session { lifetime, channel })
    }

    /// Opens a verified routed connection, allocates a PTY and starts a remote shell.
    /// Both channel requests must be acknowledged within the connection deadline.
    pub async fn open_pty(
        &self,
        slot: &SessionSlot,
        target: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
        request: PtyRequest<'_>,
    ) -> Result<PtySession, Error> {
        self.open_pty_with(slot, target, route, policy, request, None)
            .await
    }

    /// Allocate a PTY and execute an explicit command on the verified remote host.
    /// A timeout after submission can leave the remote operation's outcome unknown.
    pub async fn open_pty_command(
        &self,
        slot: &SessionSlot,
        target: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
        request: PtyRequest<'_>,
        command: &str,
    ) -> Result<PtySession, Error> {
        self.open_pty_with(slot, target, route, policy, request, Some(command))
            .await
    }

    async fn open_pty_with(
        &self,
        slot: &SessionSlot,
        target: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
        request: PtyRequest<'_>,
        command: Option<&str>,
    ) -> Result<PtySession, Error> {
        let validated = request
            .validate()
            .and_then(|()| command.map_or(Ok(()), exec::validate_command));
        let (lifetime, (channel, pending)) = self
            .open_session(
                slot,
                target,
                route,
                policy,
                validated,
                async |mut channel| {
                    let pending = pty::start(&mut channel, request, command).await?;
                    Ok((channel, pending))
                },
            )
            .await?;
        Ok(PtySession::new(Session { lifetime, channel }, pending))
    }

    /// Starts SFTP on its own verified connection. It shares the same route,
    /// authentication, trust decisions, cancellation and deadline as a remote shell.
    pub async fn open_sftp(
        &self,
        slot: &SessionSlot,
        target: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
    ) -> Result<SftpSession, Error> {
        let (lifetime, transport) = self
            .open_session(slot, target, route, policy, Ok(()), sftp::start)
            .await?;
        Ok(SftpSession::new(lifetime, transport))
    }

    /// Open one TCP channel through a verified SSH endpoint and its configured route.
    /// The SSH server resolves and connects to the destination. Protocols carried inside
    /// the channel own any further peer verification.
    pub async fn open_direct_tcpip(
        &self,
        slot: &SessionSlot,
        target: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
        address: &str,
        port: u16,
    ) -> Result<DirectTcpip, Error> {
        let (lifetime, channel) = self
            .open_channel(
                slot,
                target,
                route,
                policy,
                Endpoint::new(address, port),
                async |handle, destination| open_tcp_channel(handle, &destination, None).await,
            )
            .await?;
        Ok(DirectTcpip::new(lifetime, channel, policy.timeout))
    }

    async fn open_session<T>(
        &self,
        slot: &SessionSlot,
        target: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
        validated_request: Result<(), Error>,
        start: impl AsyncFnOnce(Channel<client::Msg>) -> Result<T, Error>,
    ) -> Result<(SessionLifetime, T), Error> {
        self.open_channel(
            slot,
            target,
            route,
            policy,
            validated_request,
            async |handle, ()| start(handle.channel_open_session().await?).await,
        )
        .await
    }

    async fn open_channel<Request, Output>(
        &self,
        slot: &SessionSlot,
        target: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
        validated_request: Result<Request, Error>,
        start: impl AsyncFnOnce(&client::Handle<Verifier>, Request) -> Result<Output, Error>,
    ) -> Result<(SessionLifetime, Output), Error> {
        let (lease, Authenticated { handle, parents }, started) = self
            .start_connection(slot, target, route, policy, validated_request, start)
            .await?;
        let completed = lease.0.clone();
        let observer = tokio::spawn(async move {
            let phase = match handle.await {
                Ok(()) => Phase::Disconnected,
                Err(error) => Phase::Failed(error),
            };
            completed.finish(phase);
            for parent in parents.into_iter().rev() {
                let _ = parent.await;
            }
        });
        Ok((SessionLifetime { lease, observer }, started))
    }

    async fn start_connection<Request, Output>(
        &self,
        slot: &SessionSlot,
        target: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
        validated_request: Result<Request, Error>,
        start: impl AsyncFnOnce(&client::Handle<Verifier>, Request) -> Result<Output, Error>,
    ) -> Result<(Lease, Authenticated, Output), Error> {
        let lease = slot.begin();
        let attempt = &lease.0;
        let establish = async {
            let request = validated_request?;
            let authenticated = self.establish(attempt, target, route, policy).await?;
            attempt.phase(Phase::OpeningChannel)?;
            let started = start(&authenticated.handle, request).await?;
            Ok((authenticated, started))
        };
        let result = tokio::select! {
            biased;
            _ = attempt.cancel.cancelled() => Err(Error::Cancelled),
            result = tokio::time::timeout(policy.timeout, establish) => result.unwrap_or(Err(Error::Timeout)),
        };
        let (authenticated, started) = match result {
            Ok(connection) => connection,
            Err(error) => {
                return Err(if attempt.finish(Phase::Failed(error)) {
                    error
                } else {
                    Error::Cancelled
                });
            }
        };
        attempt.phase(Phase::Connected)?;
        Ok((lease, authenticated, started))
    }

    async fn establish(
        &self,
        attempt: &Attempt,
        target: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
    ) -> Result<Authenticated, Error> {
        if policy.keepalive.is_some_and(|d| d.is_zero()) {
            return Err(Error::InvalidProfile);
        }
        route.validate(&target)?;
        let first = route.jumps.first().unwrap_or(&target);
        let mut stream: Box<dyn route::Transport> =
            Box::new(route.connect_first(attempt, &first.host.endpoint).await?);
        let mut parents = Vec::new();
        let mut jumps = route.jumps.into_iter().peekable();
        while let Some(jump) = jumps.next() {
            let handle = self.login(attempt, stream, jump, policy).await?;
            attempt.phase(Phase::OpeningChannel)?;
            let next = &jumps.peek().unwrap_or(&target).host;
            let tunnel = open_tcp_channel(&handle, &next.endpoint, None).await?;
            stream = Box::new(tunnel.into_stream());
            parents.push(handle);
        }
        let handle = self.login(attempt, stream, target, policy).await?;
        Ok(Authenticated { handle, parents })
    }

    async fn login(
        &self,
        attempt: &Attempt,
        stream: Box<dyn route::Transport>,
        login: Login,
        policy: &ConnectionPolicy,
    ) -> Result<client::Handle<Verifier>, Error> {
        attempt.phase(Phase::Connecting)?;
        let host = &login.host;
        let authorities: Vec<_> = policy
            .authorities
            .iter()
            .filter(|ca| ca.matches(host))
            .cloned()
            .collect();
        let mut config = client::Config {
            keepalive_interval: policy.keepalive,
            ..Default::default()
        };
        // russh 0.65 also advertises the legacy ssh-rsa signature by
        // default. The shipping client's default policy requires RSA/SHA-2.
        config
            .preferred
            .key
            .to_mut()
            .retain(|alg| !matches!(alg, russh::keys::Algorithm::Rsa { hash: None }));
        if !authorities.is_empty() {
            config.preferred.host_key_certificates = config.preferred.key.clone();
        } else {
            let (pins, scope) = (self.pins.clone(), host.clone());
            let pinned = tokio::task::spawn_blocking(move || pins.algorithms(&scope))
                .await
                .map_err(|_| Error::TrustStorage)??;
            config.preferred.key.to_mut().sort_by_key(|algorithm| {
                let key_type = if matches!(algorithm, russh::keys::Algorithm::Rsa { .. }) {
                    "ssh-rsa"
                } else {
                    algorithm.as_str()
                };
                !pinned.iter().any(|p| p == key_type)
            });
        }
        let verifier = Verifier {
            attempt: attempt.clone(),
            host: host.clone(),
            authorities,
            pins: self.pins.clone(),
            prompts: self.prompts.clone(),
        };
        let mut handle = client::connect_stream(Arc::new(config), stream, verifier).await?;
        attempt.phase(Phase::Authenticating)?;
        auth::authenticate(&mut handle, attempt, &login.user, login.credential).await?;
        Ok(handle)
    }
}
