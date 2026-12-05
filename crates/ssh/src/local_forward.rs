use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use russh::{Channel, client};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio::task::{JoinError, JoinHandle, JoinSet};

use crate::attempt::Lease;
use crate::forwarding::{open_tcp_channel, relay_channel};
use crate::{
    Authenticated, CancellationToken, ConnectionFactory, ConnectionPolicy, ConnectionRoute,
    Endpoint, Error, Login, Phase, SessionSlot,
};

const MAX_CONNECTIONS: usize = 8;
const EVENT_CAPACITY: usize = 32;

pub struct LocalForwardConfig<'a> {
    /// IPv4 or IPv6 loopback. Use port zero for an ephemeral port.
    pub bind: SocketAddr,
    pub destination_host: &'a str,
    pub destination_port: u16,
    /// Simultaneous local connections, from 1 to 8.
    pub max_connections: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum LocalForwardError {
    #[error("SSH local forwarding requires a loopback bind address")]
    BindAddress,
    #[error("SSH local forwarding requires a connection limit from 1 to {MAX_CONNECTIONS}")]
    ConnectionLimit,
    #[error("could not bind the SSH local forwarding listener")]
    Bind(#[source] io::Error),
    #[error("could not accept a local forwarding connection")]
    Accept(#[source] io::Error),
    #[error(transparent)]
    Ssh(#[from] Error),
    #[error("SSH local forwarding task failed")]
    Task(#[from] JoinError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalForwardEvent {
    Opened(SocketAddr),
    AtCapacity(SocketAddr),
    ChannelRejected(SocketAddr),
    Completed {
        peer: SocketAddr,
        sent: u64,
        received: u64,
    },
    RelayFailed(SocketAddr),
}

/// An explicitly started loopback listener with an independently owned verified SSH transport.
/// Processes that can connect to its local port can reach the configured destination.
pub struct LocalForward {
    address: SocketAddr,
    cancel: CancellationToken,
    events: broadcast::Receiver<LocalForwardEvent>,
    worker: JoinHandle<Result<(), LocalForwardError>>,
}

impl LocalForward {
    pub fn local_addr(&self) -> SocketAddr {
        self.address
    }

    /// True once the listener stopped, for example after the SSH transport ended.
    pub fn is_finished(&self) -> bool {
        self.worker.is_finished()
    }

    /// A bounded event feed. Slow readers can observe lag without blocking the forwarding worker.
    pub fn subscribe(&self) -> broadcast::Receiver<LocalForwardEvent> {
        self.events.resubscribe()
    }

    /// Stop accepting, close active streams, and wait for the SSH route to release its resources.
    pub async fn shutdown(mut self) -> Result<(), LocalForwardError> {
        self.cancel.cancel();
        (&mut self.worker).await?
    }
}

impl Drop for LocalForward {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl ConnectionFactory {
    /// Bind an explicitly requested loopback listener and accept connections once the SSH route
    /// is verified. The destination is fixed for the listener's lifetime.
    pub async fn open_local_forward(
        &self,
        slot: &SessionSlot,
        target: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
        config: LocalForwardConfig<'_>,
    ) -> Result<LocalForward, LocalForwardError> {
        if !config.bind.ip().is_loopback() {
            return Err(LocalForwardError::BindAddress);
        }
        if !(1..=MAX_CONNECTIONS).contains(&config.max_connections) {
            return Err(LocalForwardError::ConnectionLimit);
        }
        let destination = Endpoint::new(config.destination_host, config.destination_port)?;
        let listener = TcpListener::bind(config.bind)
            .await
            .map_err(LocalForwardError::Bind)?;
        let address = listener.local_addr().map_err(LocalForwardError::Bind)?;
        let (lease, transport, ()) = self
            .start_connection(slot, target, route, policy, Ok(()), async |_, ()| Ok(()))
            .await?;
        let cancel = lease.0.cancel.clone();
        let (events, receiver) = broadcast::channel(EVENT_CAPACITY);
        let worker = tokio::spawn(serve_local_forward(
            lease,
            transport,
            listener,
            destination,
            config.max_connections,
            policy.timeout,
            events,
        ));
        Ok(LocalForward {
            address,
            cancel,
            events: receiver,
            worker,
        })
    }
}

async fn serve_local_forward(
    lease: Lease,
    Authenticated {
        mut handle,
        parents,
    }: Authenticated,
    listener: TcpListener,
    destination: Endpoint,
    max_connections: usize,
    timeout: Duration,
    events: broadcast::Sender<LocalForwardEvent>,
) -> Result<(), LocalForwardError> {
    let mut relays = JoinSet::new();
    let (transport_finished, result) = loop {
        let accepted = tokio::select! {
            biased;
            _ = lease.0.cancel.cancelled() => break (false, Ok(())),
            result = &mut handle => break (true, result.map_err(LocalForwardError::Ssh)),
            completed = relays.join_next(), if !relays.is_empty() => {
                match completed.expect("nonempty relay set") {
                    Ok(Ok(event)) => { let _ = events.send(event); }
                    Ok(Err(error)) => break (false, Err(LocalForwardError::Ssh(error))),
                    Err(error) => break (false, Err(LocalForwardError::Task(error))),
                }
                continue;
            }
            accepted = listener.accept() => accepted,
        };
        let (socket, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(error) => break (false, Err(LocalForwardError::Accept(error))),
        };
        if relays.len() >= max_connections {
            let _ = events.send(LocalForwardEvent::AtCapacity(peer));
            continue;
        }
        let channel = tokio::select! {
            biased;
            _ = lease.0.cancel.cancelled() => break (false, Ok(())),
            result = tokio::time::timeout(timeout, open_tcp_channel(&handle, &destination, Some(peer))) => {
                result.unwrap_or(Err(Error::Timeout))
            }
        };
        match channel {
            Ok(channel) => {
                relays.spawn(relay_local(channel, socket, peer, timeout));
                let _ = events.send(LocalForwardEvent::Opened(peer));
            }
            Err(Error::ChannelRejected) => {
                let _ = events.send(LocalForwardEvent::ChannelRejected(peer));
            }
            // A timed-out request can still be accepted on the server. Close the whole
            // listener transport so an untracked channel cannot outlive the worker.
            Err(error) => break (false, Err(LocalForwardError::Ssh(error))),
        }
    };

    drop(listener);
    lease.0.finish(match &result {
        Ok(()) => Phase::Disconnected,
        Err(LocalForwardError::Ssh(error)) => Phase::Failed(*error),
        Err(_) => Phase::Failed(Error::Network),
    });
    relays.shutdown().await;
    if !transport_finished {
        let _ = handle.await;
    }
    for parent in parents.into_iter().rev() {
        let _ = parent.await;
    }
    result
}

async fn relay_local(
    channel: Channel<client::Msg>,
    socket: TcpStream,
    peer: SocketAddr,
    timeout: Duration,
) -> Result<LocalForwardEvent, Error> {
    let (mut reader, writer) = channel.split();
    match relay_channel(&mut reader, &writer, socket, timeout).await {
        Ok((sent, received)) => Ok(LocalForwardEvent::Completed {
            peer,
            sent,
            received,
        }),
        Err(_) => {
            // Release a full receive queue before submitting CLOSE. If enqueueing fails, the
            // worker closes the transport along with every channel it owns.
            drop(reader);
            tokio::time::timeout(timeout, writer.close())
                .await
                .map_err(|_| Error::Timeout)??;
            Ok(LocalForwardEvent::RelayFailed(peer))
        }
    }
}
