use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use russh::{Channel, ChannelMsg, ChannelReadHalf, ChannelWriteHalf, client};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::oneshot;

use crate::{AttemptId, Endpoint, Error, SessionLifetime, Verifier};

#[derive(Debug, thiserror::Error)]
pub enum ForwardError {
    #[error("SSH attempt ended during the TCP relay")]
    Interrupted,
    #[error("SSH server did not confirm closure of the TCP channel before the deadline")]
    CloseTimeout,
    #[error("TCP relay I/O failed")]
    Io(#[source] io::Error),
    #[error("SSH TCP relay cleanup failed")]
    Cleanup(#[source] Error),
}

/// One direct-tcpip channel with an independently owned verified SSH transport.
pub struct DirectTcpip {
    lifetime: SessionLifetime,
    channel: Channel<client::Msg>,
    close_timeout: Duration,
}

impl DirectTcpip {
    pub(super) fn new(
        lifetime: SessionLifetime,
        channel: Channel<client::Msg>,
        close_timeout: Duration,
    ) -> Self {
        Self {
            lifetime,
            channel,
            close_timeout,
        }
    }

    pub fn attempt_id(&self) -> AttemptId {
        self.lifetime.attempt_id()
    }

    /// Relay bytes in both directions, forwarding a half-close once its buffered bytes drain.
    /// Returns the byte counts toward the destination and toward the local stream respectively.
    /// Cancelling the session slot or dropping the relay future closes the SSH transport.
    pub async fn relay(
        self,
        local: impl AsyncRead + AsyncWrite + Unpin,
    ) -> Result<(u64, u64), ForwardError> {
        let Self {
            lifetime,
            channel,
            close_timeout,
        } = self;
        let (mut reader, writer) = channel.split();
        let result = tokio::select! {
            biased;
            _ = lifetime.lease.0.cancel.cancelled() => Err(ForwardError::Interrupted),
            result = relay_channel(&mut reader, &writer, local, close_timeout) => result,
        };
        let cleanup = lifetime.disconnect((reader, writer)).await;
        let bytes = result?;
        cleanup.map_err(ForwardError::Cleanup)?;
        Ok(bytes)
    }

    /// Release the channel and wait for the underlying SSH transport to close.
    pub async fn disconnect(self) -> Result<(), Error> {
        self.lifetime.disconnect(self.channel).await
    }
}

pub(super) async fn relay_channel(
    reader: &mut ChannelReadHalf,
    writer: &ChannelWriteHalf<client::Msg>,
    local: impl AsyncRead + AsyncWrite + Unpin,
    close_timeout: Duration,
) -> Result<(u64, u64), ForwardError> {
    let (mut input, mut output) = tokio::io::split(local);
    let (wrote_eof, mut outbound_eof) = oneshot::channel();
    let outbound = async {
        let mut remote = writer.make_writer();
        let bytes = tokio::io::copy(&mut input, &mut remote).await?;
        remote.shutdown().await?;
        let _ = wrote_eof.send(());
        Ok(bytes)
    };
    let inbound = async {
        let mut bytes = 0u64;
        let mut local_finished = false;
        let mut remote_finished = false;
        while !local_finished || !remote_finished {
            tokio::select! {
                biased;
                Ok(()) = &mut outbound_eof, if !local_finished => local_finished = true,
                message = reader.wait() => match message {
                    Some(ChannelMsg::Data { data }) if !remote_finished => {
                        output.write_all(&data).await?;
                        bytes += data.len() as u64;
                    }
                    Some(ChannelMsg::Eof) if !remote_finished => {
                        output.shutdown().await?;
                        remote_finished = true;
                    }
                    Some(ChannelMsg::WindowAdjusted { .. }) => {}
                    Some(ChannelMsg::Close) if local_finished => {
                        if !remote_finished {
                            output.shutdown().await?;
                        }
                        return Ok((bytes, true));
                    }
                    Some(ChannelMsg::Close) | None => return Err(channel_closed()),
                    _ => return Err(invalid_message()),
                },
            }
        }
        Ok((bytes, false))
    };
    let (sent, (received, already_closed)) =
        tokio::try_join!(outbound, inbound).map_err(ForwardError::Io)?;
    if !already_closed {
        tokio::time::timeout(close_timeout, wait_for_close(reader))
            .await
            .map_err(|_| ForwardError::CloseTimeout)?
            .map_err(ForwardError::Io)?;
    }
    Ok((sent, received))
}

async fn wait_for_close(reader: &mut ChannelReadHalf) -> io::Result<()> {
    // Reads stay open after both EOF messages so the peer can finish processing TCP writes.
    // russh acknowledges a peer's CLOSE and removes channels immediately on a local CLOSE.
    loop {
        match reader.wait().await {
            Some(ChannelMsg::Close) => return Ok(()),
            Some(ChannelMsg::WindowAdjusted { .. }) => {}
            None => return Err(channel_closed()),
            _ => return Err(invalid_message()),
        }
    }
}

fn channel_closed() -> io::Error {
    io::Error::new(
        io::ErrorKind::BrokenPipe,
        "SSH TCP channel closed during relay",
    )
}

fn invalid_message() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "unexpected SSH TCP channel message",
    )
}

pub(super) async fn open_tcp_channel(
    handle: &client::Handle<Verifier>,
    destination: &Endpoint,
    originator: Option<SocketAddr>,
) -> Result<Channel<client::Msg>, Error> {
    // Application-initiated channels have no accepted TCP originator to report.
    let (address, port) = originator.map_or_else(
        || ("127.0.0.1".to_owned(), 0),
        |peer| (peer.ip().to_string(), u32::from(peer.port())),
    );
    handle
        .channel_open_direct_tcpip(&destination.address, destination.port.into(), address, port)
        .await
        .map_err(Error::from)
}
