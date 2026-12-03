//! The Monitor terminal wire protocol and the attached Linux PTY lifetime.

mod pty;
mod tickets;

use std::{io, sync::Arc, time::Duration};

use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use hyper::{
    header::{self, HeaderMap},
    upgrade::{OnUpgrade, Upgraded},
};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    process::Child,
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    time::{self, Instant},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Error as SocketError, Message,
        protocol::{Role, WebSocketConfig},
    },
};

use crate::control::{Control, Error, OwnerLease, random};

pub(super) use tickets::Issued;

const PROTOCOL_PREFIX: &str = "sbm-ticket.";
const MAX_CONNECTIONS: usize = 8;
const MAX_FRAME: usize = 4 * 1024 * 1024;
const MAX_CONTROL: usize = 8 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const HEARTBEAT: Duration = Duration::from_secs(15);
const PEER_TIMEOUT: Duration = Duration::from_secs(45);

type Socket = WebSocketStream<TokioIo<Upgraded>>;

pub(super) struct Terminal {
    account: Option<Arc<pty::Account>>,
    slots: Arc<Semaphore>,
    tickets: tickets::Tickets,
}

impl Terminal {
    pub async fn load() -> Self {
        let account = time::timeout(IO_TIMEOUT, tokio::task::spawn_blocking(pty::Account::load))
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(Result::ok)
            .map(Arc::new);
        Self {
            account,
            slots: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            tickets: tickets::Tickets::default(),
        }
    }

    pub fn available(&self) -> bool {
        self.account.is_some()
    }

    pub fn issue(&self, owner: OwnerLease, generation: u64) -> Result<Issued, Error> {
        self.tickets.issue(owner, generation)
    }

    pub fn authorize(
        &self,
        protocol: &str,
        mut changes: watch::Receiver<u64>,
    ) -> Result<Authorized, Error> {
        let account = self.account.clone().ok_or(Error::Unauthorized)?;
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Worker)?;
        let generation = *changes.borrow_and_update();
        let ticket = protocol
            .strip_prefix(PROTOCOL_PREFIX)
            .ok_or(Error::Unauthorized)?;
        let owner = self.tickets.redeem(ticket, generation)?;
        Ok(Authorized {
            account,
            slot: Arc::new(slot),
            owner,
            changes,
            generation,
        })
    }
}

pub(super) fn subprotocol(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(',').map(str::trim))
        .find(|protocol| protocol.starts_with(PROTOCOL_PREFIX))
}

pub(super) fn origin_allowed(headers: &HeaderMap, tls: bool) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    if headers.get_all(header::ORIGIN).iter().count() != 1
        || headers.get_all(header::HOST).iter().count() != 1
    {
        return false;
    }
    let scheme = if tls { "https://" } else { "http://" };
    let authority = origin
        .to_str()
        .ok()
        .and_then(|value| value.strip_prefix(scheme));
    authority.is_some_and(|authority| {
        !authority.contains('@')
            && authority.parse::<hyper::http::uri::Authority>().is_ok()
            && headers
                .get(header::HOST)
                .and_then(|host| host.to_str().ok())
                .is_some_and(|host| host.eq_ignore_ascii_case(authority))
    })
}

pub(super) struct Authorized {
    account: Arc<pty::Account>,
    slot: Arc<OwnedSemaphorePermit>,
    pub owner: OwnerLease,
    changes: watch::Receiver<u64>,
    generation: u64,
}

impl Authorized {
    pub async fn run(self, upgrade: OnUpgrade, control: Arc<Control>) {
        let Ok(Ok(upgraded)) = time::timeout(IO_TIMEOUT, upgrade).await else {
            return;
        };
        let config = WebSocketConfig::default()
            .read_buffer_size(16 * 1024)
            .write_buffer_size(0)
            .max_write_buffer_size(64 * 1024)
            .max_message_size(Some(MAX_FRAME))
            .max_frame_size(Some(MAX_FRAME));
        let mut socket =
            WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, Some(config))
                .await;
        let mut changes = self.changes;
        let end = tokio::select! {
            biased;
            reason = revoked(&mut changes, self.generation, control.clone(), self.owner, self.slot.clone()) => reason,
            outcome = session(&mut socket, self.account, self.slot, control, self.owner) => {
                match outcome {
                    Ok(end) => end,
                    Err(_) => return,
                }
            }
        };
        match end {
            End::Exit(status) => {
                let _ = control_text(&mut socket, json!({"type":"exit", "status":status})).await;
            }
            End::Revoked(code) => {
                let _ = problem(
                    &mut socket,
                    code,
                    "Terminal authorization is no longer valid",
                )
                .await;
            }
            End::Close => {}
        }
        let _ = send(&mut socket, Message::Close(None)).await;
    }
}

enum End {
    Close,
    Exit(Option<u32>),
    Revoked(&'static str),
}

async fn revoked(
    changes: &mut watch::Receiver<u64>,
    generation: u64,
    control: Arc<Control>,
    owner: OwnerLease,
    slot: Arc<OwnedSemaphorePermit>,
) -> End {
    let remaining = owner
        .expires_at
        .saturating_mul(1000)
        .saturating_sub(Utc::now().timestamp_millis());
    let mut expires = std::pin::pin!(time::sleep(Duration::from_millis(remaining.max(0) as u64)));
    loop {
        tokio::select! {
            biased;
            result = changes.changed() => {
                if result.is_err() {
                    return End::Revoked("unauthorized");
                }
                if *changes.borrow_and_update() != generation {
                    return End::Revoked("password_changed");
                }
                if !still_authorized(control.clone(), owner, slot.clone()).await {
                    return End::Revoked("unauthorized");
                }
            }
            _ = &mut expires => return End::Revoked("unauthorized"),
        }
    }
}

async fn still_authorized(
    control: Arc<Control>,
    owner: OwnerLease,
    slot: Arc<OwnedSemaphorePermit>,
) -> bool {
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        control.check_owner_lease(owner)
    })
    .await
    .is_ok_and(|check| check.is_ok())
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum ControlFrame {
    Open {
        auth: Auth,
        target: Option<Value>,
        #[serde(default = "default_cols")]
        cols: u16,
        #[serde(default = "default_rows")]
        rows: u16,
        #[serde(default = "default_term")]
        term: String,
    },
    Attach,
    Resize {
        cols: u16,
        rows: u16,
    },
    Close,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum Auth {
    Local {},
}

fn default_cols() -> u16 {
    80
}
fn default_rows() -> u16 {
    24
}
fn default_term() -> String {
    "xterm-256color".to_owned()
}

fn dimensions(cols: u16, rows: u16) -> bool {
    (1..=4096).contains(&cols) && (1..=4096).contains(&rows)
}

fn parse_control(text: &str) -> Option<ControlFrame> {
    (text.len() <= MAX_CONTROL)
        .then(|| serde_json::from_str(text).ok())
        .flatten()
}

async fn session(
    socket: &mut Socket,
    account: Arc<pty::Account>,
    slot: Arc<OwnedSemaphorePermit>,
    control: Arc<Control>,
    owner: OwnerLease,
) -> Result<End, SocketError> {
    let deadline = Instant::now() + OPEN_TIMEOUT;
    while Instant::now() < deadline
        && let Ok(Some(message)) = time::timeout_at(deadline, socket.next()).await
    {
        match message? {
            Message::Text(text) => match parse_control(text.as_str()) {
                Some(ControlFrame::Open {
                    auth: Auth::Local {},
                    target,
                    cols,
                    rows,
                    term,
                }) => {
                    if target.is_some() {
                        problem(
                            socket,
                            "target_unavailable",
                            "Only the host login shell is available",
                        )
                        .await?;
                        continue;
                    }
                    if !dimensions(cols, rows)
                        || term.is_empty()
                        || term.len() > 64
                        || !term
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
                    {
                        problem(socket, "bad_request", "Invalid terminal dimensions or type")
                            .await?;
                        continue;
                    }
                    if !still_authorized(control.clone(), owner, slot.clone()).await {
                        return Ok(End::Revoked("unauthorized"));
                    }
                    let account = account.clone();
                    let spawn_slot = slot.clone();
                    let spawned = tokio::task::spawn_blocking(move || {
                        let _slot = spawn_slot;
                        if Instant::now() >= deadline {
                            return Err(io::ErrorKind::TimedOut.into());
                        }
                        pty::Master::spawn(&account, &term, cols, rows)
                    });
                    let Ok(Ok(Ok((master, child)))) = time::timeout_at(deadline, spawned).await
                    else {
                        problem(socket, "spawn_failed", "Could not start the login shell").await?;
                        return Ok(End::Close);
                    };
                    if !still_authorized(control.clone(), owner, slot.clone()).await {
                        return Ok(End::Revoked("unauthorized"));
                    }
                    let Ok(id) = random::<32>() else {
                        problem(socket, "internal", "Could not register the session").await?;
                        return Ok(End::Close);
                    };
                    control_text(
                        socket,
                        json!({"type":"ready", "session":hex::encode(id), "since":0}),
                    )
                    .await?;
                    return bridge(socket, master, child).await;
                }
                Some(ControlFrame::Attach) => {
                    problem(
                        socket,
                        "session_gone",
                        "That terminal session is no longer available",
                    )
                    .await?;
                }
                Some(ControlFrame::Close) => return Ok(End::Close),
                _ => problem(socket, "bad_request", "Unrecognised control message").await?,
            },
            Message::Close(_) => return Ok(End::Close),
            Message::Ping(_) => flush(socket).await?,
            _ => {}
        }
    }
    Ok(End::Close)
}

async fn bridge(
    socket: &mut Socket,
    master: pty::Master,
    mut child: Child,
) -> Result<End, SocketError> {
    let mut buffer = [0; 8 * 1024];
    let mut pending = hyper::body::Bytes::new();
    let mut heartbeat = time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
    let mut last_peer = Instant::now();
    let mut exit = None;
    let mut drain = std::pin::pin!(time::sleep(PEER_TIMEOUT));
    loop {
        tokio::select! {
            written = master.write(&pending), if !pending.is_empty() => {
                let written = written?;
                if written == 0 { return Ok(End::Close); }
                drop(pending.split_to(written));
            }
            message = socket.next(), if pending.is_empty() => {
                let Some(message) = message else { return Ok(End::Close) };
                last_peer = Instant::now();
                match message? {
                    Message::Binary(data) => pending = data,
                    Message::Text(text) => match parse_control(text.as_str()) {
                        Some(ControlFrame::Resize { cols, rows }) if dimensions(cols, rows) => master.resize(cols, rows)?,
                        Some(ControlFrame::Close) => return Ok(End::Close),
                        _ => problem(socket, "bad_request", "Invalid control message for an open session").await?,
                    },
                    Message::Ping(_) => flush(socket).await?,
                    Message::Close(_) => return Ok(End::Close),
                    _ => {}
                }
            }
            result = master.read(&mut buffer) => {
                let n = result?;
                if n == 0 {
                    let status = match exit {
                        Some(status) => status,
                        None => time::timeout(IO_TIMEOUT, child.wait()).await.ok().and_then(Result::ok)
                            .and_then(|status| status.code()).map(|code| code as u32),
                    };
                    return Ok(End::Exit(status));
                }
                send(socket, Message::Binary(hyper::body::Bytes::copy_from_slice(&buffer[..n]))).await?;
            }
            status = child.wait(), if exit.is_none() => {
                exit = Some(status.ok().and_then(|status| status.code()).map(|code| code as u32));
                drain.as_mut().reset(Instant::now() + Duration::from_millis(500));
            }
            _ = &mut drain, if exit.is_some() => return Ok(End::Exit(exit.flatten())),
            _ = heartbeat.tick() => {
                if last_peer.elapsed() >= PEER_TIMEOUT { return Ok(End::Close); }
                control_text(socket, json!({"type":"hb"})).await?;
                send(socket, Message::Ping(hyper::body::Bytes::new())).await?;
            }
        }
    }
}

async fn problem(socket: &mut Socket, code: &str, message: &str) -> Result<(), SocketError> {
    control_text(
        socket,
        json!({"type":"error", "code":code, "message":message}),
    )
    .await
}

async fn control_text(socket: &mut Socket, message: Value) -> Result<(), SocketError> {
    send(socket, Message::Text(message.to_string().into())).await
}

async fn send(socket: &mut Socket, message: Message) -> Result<(), SocketError> {
    time::timeout(IO_TIMEOUT, socket.send(message))
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

async fn flush(socket: &mut Socket) -> Result<(), SocketError> {
    time::timeout(IO_TIMEOUT, socket.flush())
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}
