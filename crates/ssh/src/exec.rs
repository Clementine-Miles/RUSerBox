use russh::{Channel, ChannelMsg, client};
use tokio::time::Instant;

use crate::{ConnectionFactory, ConnectionPolicy, ConnectionRoute, Error, Login, SessionSlot};

const MAX_COMMAND_BYTES: usize = 16 * 1024;
const MAX_OUTPUT_BYTES: usize = 256 * 1024;

pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_status: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExecError {
    #[error("SSH command could not start: {0}")]
    Setup(Error),
    #[error("SSH server refused the exec request")]
    Rejected,
    #[error("remote command outcome is unconfirmed: {0}")]
    Unconfirmed(Error),
    #[error("remote command exceeded the output budget and its outcome is unconfirmed")]
    OutputLimit,
    #[error("remote command was terminated by a signal")]
    Signalled,
}

impl ConnectionFactory {
    /// Run one short command on a fresh verified SSH connection. The connection policy
    /// sets the deadline for authentication and execution together. No command is retried.
    pub async fn execute(
        &self,
        slot: &SessionSlot,
        target: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
        command: &str,
    ) -> Result<ExecOutput, ExecError> {
        let start = Instant::now();
        let mut session = self
            .open_session(
                slot,
                target,
                route,
                policy,
                validate_command(command),
                async |channel| Ok(channel),
            )
            .await
            .map(|(lifetime, channel)| crate::Session { lifetime, channel })
            .map_err(ExecError::Setup)?;
        let cancelled = session.lifetime.lease.0.cancel.clone();
        let remaining = policy.timeout.saturating_sub(start.elapsed());
        let result = if remaining.is_zero() || cancelled.is_cancelled() {
            Err(ExecError::Setup(if cancelled.is_cancelled() {
                Error::Cancelled
            } else {
                Error::Timeout
            }))
        } else {
            tokio::select! {
                biased;
                _ = cancelled.cancelled() => Err(ExecError::Unconfirmed(Error::Cancelled)),
                output = tokio::time::timeout(remaining, collect(&mut session.channel, command)) =>
                    output.unwrap_or(Err(ExecError::Unconfirmed(Error::Timeout))),
            }
        };
        // Cleanup cannot change an exit status already delivered by the peer.
        let _ = session.disconnect().await;
        result
    }
}

pub(super) fn validate_command(command: &str) -> Result<(), Error> {
    if command.len() > MAX_COMMAND_BYTES || command.trim().is_empty() || command.contains('\0') {
        return Err(Error::InvalidCommand);
    }
    Ok(())
}

pub(super) async fn collect(
    channel: &mut Channel<client::Msg>,
    command: &str,
) -> Result<ExecOutput, ExecError> {
    let unconfirmed = |error| ExecError::Unconfirmed(Error::from(error));
    channel.exec(true, command).await.map_err(unconfirmed)?;
    channel.eof().await.map_err(unconfirmed)?;

    let mut acknowledged = false;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut status = None;
    while let Some(message) = channel.wait().await {
        let remaining = MAX_OUTPUT_BYTES - stdout.len() - stderr.len();
        let (destination, data) = match message {
            ChannelMsg::Success if !acknowledged => {
                acknowledged = true;
                continue;
            }
            ChannelMsg::Failure if !acknowledged => return Err(ExecError::Rejected),
            ChannelMsg::Data { data } => (&mut stdout, data),
            ChannelMsg::ExtendedData { data, ext: 1 } => (&mut stderr, data),
            ChannelMsg::ExitStatus { exit_status } if status.is_none() => {
                status = Some(exit_status);
                continue;
            }
            ChannelMsg::ExitSignal { .. } => return Err(ExecError::Signalled),
            ChannelMsg::Eof | ChannelMsg::WindowAdjusted { .. } => continue,
            ChannelMsg::Close => break,
            _ => return Err(ExecError::Unconfirmed(Error::Protocol)),
        };
        if data.len() > remaining {
            return Err(ExecError::OutputLimit);
        }
        destination.extend_from_slice(&data);
    }
    match (acknowledged, status) {
        (true, Some(exit_status)) => Ok(ExecOutput {
            stdout,
            stderr,
            exit_status,
        }),
        _ => Err(ExecError::Unconfirmed(Error::ChannelClosed)),
    }
}
