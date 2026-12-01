use std::collections::VecDeque;

use russh::{Channel, ChannelMsg, ChannelReadHalf, ChannelWriteHalf, client};
use tokio_util::sync::CancellationToken;

use crate::attempt::Attempt;
use crate::{AttemptId, Error, Phase, Session, SessionLifetime};

const MAX_STARTUP_MESSAGES: usize = 64;
const MAX_STARTUP_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PtySize {
    pub columns: u32,
    pub rows: u32,
    /// Zero signals an unknown pixel dimension.
    pub pixel_width: u32,
    pub pixel_height: u32,
}

impl PtySize {
    fn validate(self) -> Result<(), Error> {
        if self.columns == 0 || self.rows == 0 {
            return Err(Error::InvalidPty);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PtyRequest<'a> {
    /// Choose a terminfo entry that matches the capabilities of the terminal consuming the output.
    pub term: &'a str,
    pub size: PtySize,
}

impl PtyRequest<'_> {
    pub(super) fn validate(self) -> Result<(), Error> {
        self.size.validate()?;
        if self.term.is_empty()
            || self.term.len() > 128
            || !self
                .term
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_+.-".contains(&b))
        {
            return Err(Error::InvalidPty);
        }
        Ok(())
    }
}

/// A remote program with acknowledged PTY allocation, owned by the connection attempt.
pub struct PtySession {
    lifetime: SessionLifetime,
    output: PtyOutput,
    input: PtyInput,
}

impl PtySession {
    pub(super) fn new(session: Session, pending: StartupOutput) -> Self {
        let (reader, writer) = session.channel.split();
        let attempt = session.lifetime.lease.0.clone();
        let channel_closed = CancellationToken::new();
        Self {
            lifetime: session.lifetime,
            output: PtyOutput {
                reader,
                pending: pending.messages,
                channel_closed: channel_closed.clone(),
            },
            input: PtyInput {
                writer,
                attempt,
                channel_closed,
            },
        }
    }

    pub fn attempt_id(&self) -> AttemptId {
        self.lifetime.attempt_id()
    }

    /// Borrow both halves so the caller can consume output while a write is flow-controlled.
    pub fn io(&mut self) -> (&mut PtyOutput, &mut PtyInput) {
        (&mut self.output, &mut self.input)
    }

    pub async fn disconnect(self) -> Result<(), Error> {
        self.lifetime.disconnect((self.output, self.input)).await
    }
}

pub struct PtyOutput {
    reader: ChannelReadHalf,
    pending: VecDeque<ChannelMsg>,
    channel_closed: CancellationToken,
}

impl PtyOutput {
    /// Receive SSH channel messages in order, including data sent during startup.
    pub async fn wait(&mut self) -> Option<ChannelMsg> {
        let message = match self.pending.pop_front() {
            Some(message) => Some(message),
            None => self.reader.wait().await,
        };
        if matches!(message, Some(ChannelMsg::Close) | None) {
            self.channel_closed.cancel();
        }
        message
    }
}

pub struct PtyInput {
    writer: ChannelWriteHalf<client::Msg>,
    attempt: Attempt,
    channel_closed: CancellationToken,
}

impl PtyInput {
    /// Send ordered terminal bytes. Dropping a pending write closes the session because some
    /// bytes may have reached the server and russh may have already reserved channel window space.
    pub async fn send(&mut self, data: &[u8]) -> Result<(), Error> {
        let mut write = PendingWrite(Some(&self.attempt));
        let result = self.until_closed(self.writer.data(data)).await;
        write.0 = None;
        result
    }

    pub async fn resize(&mut self, size: PtySize) -> Result<(), Error> {
        size.validate()?;
        self.until_closed(self.writer.window_change(
            size.columns,
            size.rows,
            size.pixel_width,
            size.pixel_height,
        ))
        .await
    }

    async fn until_closed(
        &self,
        operation: impl Future<Output = Result<(), russh::Error>>,
    ) -> Result<(), Error> {
        tokio::select! {
            biased;
            _ = self.attempt.cancel.cancelled() => Err(Error::Cancelled),
            _ = self.channel_closed.cancelled() => Err(Error::ChannelClosed),
            result = operation => result.map_err(Error::from),
        }
    }
}

struct PendingWrite<'a>(Option<&'a Attempt>);

impl Drop for PendingWrite<'_> {
    fn drop(&mut self) {
        if let Some(attempt) = self.0 {
            attempt.finish(Phase::Disconnected);
        }
    }
}

#[derive(Default)]
pub(super) struct StartupOutput {
    messages: VecDeque<ChannelMsg>,
    bytes: usize,
}

pub(super) async fn start(
    channel: &mut Channel<client::Msg>,
    request: PtyRequest<'_>,
    command: Option<&str>,
) -> Result<StartupOutput, Error> {
    let size = request.size;
    let mut pending = StartupOutput::default();
    channel
        .request_pty(
            true,
            request.term,
            size.columns,
            size.rows,
            size.pixel_width,
            size.pixel_height,
            &[],
        )
        .await?;
    wait_for_reply(channel, &mut pending, Error::PtyRejected).await?;
    let rejected = if let Some(command) = command {
        channel.exec(true, command).await?;
        Error::ExecRejected
    } else {
        channel.request_shell(true).await?;
        Error::ShellRejected
    };
    wait_for_reply(channel, &mut pending, rejected).await?;
    Ok(pending)
}

async fn wait_for_reply(
    channel: &mut Channel<client::Msg>,
    pending: &mut StartupOutput,
    rejected: Error,
) -> Result<(), Error> {
    loop {
        let message = channel.wait().await.ok_or(Error::ChannelClosed)?;
        let bytes = match &message {
            ChannelMsg::Success => return Ok(()),
            ChannelMsg::Failure => return Err(rejected),
            ChannelMsg::Close => return Err(Error::ChannelClosed),
            ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => data.len(),
            ChannelMsg::ExitSignal {
                error_message,
                lang_tag,
                ..
            } => error_message.len() + lang_tag.len(),
            ChannelMsg::Eof
            | ChannelMsg::ExitStatus { .. }
            | ChannelMsg::WindowAdjusted { .. }
            | ChannelMsg::XonXoff { .. } => 0,
            _ => return Err(Error::Protocol),
        };
        if pending.messages.len() == MAX_STARTUP_MESSAGES
            || bytes > MAX_STARTUP_BYTES - pending.bytes
        {
            return Err(Error::PtyStartupLimit);
        }
        pending.bytes += bytes;
        pending.messages.push_back(message);
    }
}
