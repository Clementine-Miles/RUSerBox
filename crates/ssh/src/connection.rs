//! An authenticated SSH transport that carries several independent channels.
//!
//! The connection is verified and authenticated once. Each operation opens
//! its own channel with its own lifetime, so one command finishing or
//! failing does not close another. A bounded number of channels can be open
//! at once; further operations wait for a permit within their deadline.

use std::sync::Arc;
use std::time::Duration;

use russh::client;
use tokio::sync::Semaphore;

use crate::attempt::Lease;
use crate::exec::{self, ExecError, ExecOutput};
use crate::{
    AttemptId, ConnectionFactory, ConnectionPolicy, ConnectionRoute, Error, Login, Phase,
    SessionSlot, Verifier,
};

/// Channels one shared connection carries at once.
pub const MAX_SHARED_CHANNELS: usize = 8;

/// A cloneable handle to one authenticated SSH connection.
#[derive(Clone)]
pub struct Connection(Arc<Shared>);

struct Shared {
    lease: Lease,
    handle: client::Handle<Verifier>,
    // Jump hosts stay open while the final hop uses their channels.
    _parents: Vec<client::Handle<Verifier>>,
    channels: Semaphore,
}

impl Drop for Shared {
    fn drop(&mut self) {
        // The lease shuts the physical socket; the drivers then finish.
        self.lease.0.finish(Phase::Disconnected);
    }
}

impl ConnectionFactory {
    /// Verify and authenticate a routed connection without opening a channel.
    pub async fn connect(
        &self,
        slot: &SessionSlot,
        target: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
    ) -> Result<Connection, Error> {
        let (lease, authenticated, ()) = self
            .start_connection(slot, target, route, policy, Ok(()), async |_, ()| Ok(()))
            .await?;
        Ok(Connection(Arc::new(Shared {
            lease,
            handle: authenticated.handle,
            _parents: authenticated.parents,
            channels: Semaphore::new(MAX_SHARED_CHANNELS),
        })))
    }
}

impl Connection {
    pub fn attempt_id(&self) -> AttemptId {
        self.0.lease.0.id
    }

    /// True once the transport ended or its slot was cancelled. A closed
    /// connection can still be referenced by in-flight operations.
    pub fn is_closed(&self) -> bool {
        self.0.lease.0.cancel.is_cancelled() || self.0.handle.is_closed()
    }

    /// Run one short command on its own channel.
    ///
    /// [`ExecError::Setup`] means the command was never sent: no channel was
    /// opened before the deadline, cancellation or transport loss. Other
    /// errors leave the remote outcome unconfirmed. Nothing is retried.
    pub async fn execute(
        &self,
        command: &str,
        deadline: Duration,
    ) -> Result<ExecOutput, ExecError> {
        exec::validate_command(command).map_err(ExecError::Setup)?;
        let cancel = self.0.lease.0.cancel.clone();
        let start = tokio::time::Instant::now();
        let setup = async {
            let permit = self
                .0
                .channels
                .acquire()
                .await
                .map_err(|_| Error::ChannelClosed)?;
            let channel = self.0.handle.channel_open_session().await?;
            Ok::<_, Error>((permit, channel))
        };
        let (_permit, mut channel) = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ExecError::Setup(Error::Cancelled)),
            opened = tokio::time::timeout(deadline, setup) => opened
                .unwrap_or(Err(Error::Timeout))
                .map_err(ExecError::Setup)?,
        };
        let remaining = deadline.saturating_sub(start.elapsed());
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(ExecError::Unconfirmed(Error::Cancelled)),
            output = tokio::time::timeout(remaining, exec::collect(&mut channel, command)) =>
                output.unwrap_or(Err(ExecError::Unconfirmed(Error::Timeout))),
        };
        let _ = channel.close().await;
        result
    }

    /// Close the transport for every holder of this connection.
    pub fn close(&self) {
        self.0.lease.0.finish(Phase::Disconnected);
        self.0.lease.0.cancel.cancel();
    }
}
