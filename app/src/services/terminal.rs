//! Application ownership of one verified remote PTY and its terminal grid.

use std::{
    future::pending,
    sync::{Arc, OnceLock},
    time::Duration,
};

use ruserbox_ssh::{
    ChannelMsg, ConnectionFactory, ConnectionPolicy, ConnectionRoute, Login, PtyInput, PtyOutput,
    PtyRequest, PtySession, SessionSlot,
};
use ruserbox_terminal::{
    Cell, Cursor, Dimensions, Key, Modes, Modifiers, MouseEvent, Terminal, TerminalEvent,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::Instant,
};

const INPUT_QUEUE: usize = 16;
const WRITE_QUEUE: usize = 8;
const MAX_INPUT_BYTES: usize = 64 * 1024;
const MAX_REPLY_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Detached,
    Remote(Option<u32>),
    TransportClosed(Option<u32>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Ssh(ruserbox_ssh::Error),
    ReplyBudget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Connected,
    Finished(Exit),
    Failed(Failure),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub phase: Phase,
    pub revision: u64,
    pub bells: u64,
    pub title: Option<Arc<str>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InteractionError {
    Busy,
    Closed,
    UnsupportedInput,
    TextTooLarge,
}

pub struct Snapshot {
    pub dimensions: Dimensions,
    pub cursor: Cursor,
    pub modes: Modes,
    pub alternate_screen: bool,
    /// Visible cells in row-major order. Wide cell continuations have width zero.
    pub cells: Vec<Cell>,
}

enum Input {
    Key(Key, Modifiers),
    Mouse(MouseEvent),
    Commit(String),
    Paste(String),
}

enum Action {
    Input(Input, oneshot::Sender<Result<(), InteractionError>>),
    Snapshot(oneshot::Sender<Option<Arc<Snapshot>>>),
}

pub struct TerminalControl {
    requests: mpsc::Sender<Action>,
    status: watch::Receiver<Status>,
    final_view: Arc<OnceLock<Arc<Snapshot>>>,
}

impl TerminalControl {
    pub fn subscribe(&self) -> watch::Receiver<Status> {
        self.status.clone()
    }

    /// Success confirms queue admission. The remote program determines how to handle the key.
    pub async fn send_key(&self, key: Key, modifiers: Modifiers) -> Result<(), InteractionError> {
        self.input(Input::Key(key, modifiers)).await
    }

    pub async fn paste(&self, text: String) -> Result<(), InteractionError> {
        if text.len() > MAX_INPUT_BYTES {
            return Err(InteractionError::TextTooLarge);
        }
        self.input(Input::Paste(text)).await
    }

    /// For text already committed by the platform. Send Enter and Tab as explicit key events.
    pub async fn commit_text(&self, text: String) -> Result<(), InteractionError> {
        if text.len() > MAX_INPUT_BYTES {
            return Err(InteractionError::TextTooLarge);
        }
        if text.chars().any(char::is_control) {
            return Err(InteractionError::UnsupportedInput);
        }
        self.input(Input::Commit(text)).await
    }

    pub async fn send_mouse(&self, event: MouseEvent) -> Result<(), InteractionError> {
        self.input(Input::Mouse(event)).await
    }

    async fn input(&self, input: Input) -> Result<(), InteractionError> {
        let (acknowledge, receipt) = oneshot::channel();
        self.enqueue(Action::Input(input, acknowledge))?;
        receipt.await.map_err(|_| InteractionError::Closed)?
    }

    /// Copies the current visible grid on demand. An active synchronized update yields `None`.
    /// The final grid remains available after the remote exits.
    pub async fn snapshot(&self) -> Result<Option<Arc<Snapshot>>, InteractionError> {
        if let Some(view) = self.final_view.get() {
            return Ok(Some(view.clone()));
        }
        let (reply, snapshot) = oneshot::channel();
        let result = match self.enqueue(Action::Snapshot(reply)) {
            Ok(()) => snapshot.await.map_err(|_| InteractionError::Closed),
            Err(error) => Err(error),
        };
        if result.is_err()
            && let Some(view) = self.final_view.get()
        {
            return Ok(Some(view.clone()));
        }
        result
    }

    fn enqueue(&self, action: Action) -> Result<(), InteractionError> {
        self.requests.try_send(action).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => InteractionError::Busy,
            mpsc::error::TrySendError::Closed(_) => InteractionError::Closed,
        })
    }
}

pub struct TerminalTask {
    pty: PtySession,
    terminal: Terminal,
    requests: mpsc::Receiver<Action>,
    status: watch::Sender<Status>,
    final_view: Arc<OnceLock<Arc<Snapshot>>>,
}

impl TerminalTask {
    pub async fn open(
        factory: &ConnectionFactory,
        slot: &SessionSlot,
        login: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
        request: PtyRequest<'_>,
    ) -> Result<(Self, TerminalControl), ruserbox_ssh::Error> {
        let dimensions = Dimensions::new(request.size.rows as usize, request.size.columns as usize)
            .ok_or(ruserbox_ssh::Error::InvalidPty)?;
        let pty = factory
            .open_pty(slot, login, route, policy, request)
            .await?;
        let (controls, requests) = mpsc::channel(INPUT_QUEUE);
        let (status, view) = watch::channel(Status {
            phase: Phase::Connected,
            revision: 0,
            bells: 0,
            title: None,
        });
        let final_view = Arc::new(OnceLock::new());
        Ok((
            Self {
                pty,
                terminal: Terminal::new(dimensions),
                requests,
                status,
                final_view: final_view.clone(),
            },
            TerminalControl {
                requests: controls,
                status: view,
                final_view,
            },
        ))
    }

    /// Runs on the application's Tokio runtime. Dropping the last control detaches the PTY.
    pub async fn run(mut self) -> Result<Exit, Failure> {
        let (read, write) = self.pty.io();
        let (outgoing, bytes) = mpsc::channel(WRITE_QUEUE);
        let outcome = tokio::select! {
            result = update_terminal(&mut self.terminal, read, &mut self.requests, &outgoing, &self.status) => result,
            failure = write_terminal(write, bytes) => Err(failure),
        };
        self.terminal.finish(|_| {});
        let _ = self.final_view.set(Arc::new(snapshot(&self.terminal)));
        drop(self.requests);
        let close = self.pty.disconnect().await.map_err(Failure::Ssh);
        let outcome = outcome.and_then(|exit| close.map(|()| exit));
        self.status.send_modify(|status| {
            status.revision = status.revision.wrapping_add(1);
            status.phase = match outcome {
                Ok(exit) => Phase::Finished(exit),
                Err(error) => Phase::Failed(error),
            };
        });
        outcome
    }
}

async fn write_terminal(write: &mut PtyInput, mut bytes: mpsc::Receiver<Vec<u8>>) -> Failure {
    while let Some(bytes) = bytes.recv().await {
        if let Err(error) = write.send(&bytes).await {
            return Failure::Ssh(error);
        }
    }
    Failure::Ssh(ruserbox_ssh::Error::ChannelClosed)
}

enum Wake {
    Remote(Option<ChannelMsg>),
    Request(Option<Action>),
    Timer,
}

async fn update_terminal(
    terminal: &mut Terminal,
    read: &mut PtyOutput,
    requests: &mut mpsc::Receiver<Action>,
    outgoing: &mpsc::Sender<Vec<u8>>,
    status: &watch::Sender<Status>,
) -> Result<Exit, Failure> {
    let mut clock = Instant::now();
    let mut exit_status = None;
    loop {
        let remaining = terminal.synchronized_update_remaining();
        let wake = tokio::select! {
            frame = read.wait() => Wake::Remote(frame),
            action = requests.recv() => Wake::Request(action),
            () = sync_timer(remaining) => Wake::Timer,
        };
        let now = Instant::now();
        terminal.advance_time(now - clock);
        clock = now;
        match wake {
            Wake::Remote(Some(
                ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. },
            )) => {
                receive(terminal, &data, outgoing, status)?;
            }
            Wake::Remote(Some(ChannelMsg::ExitStatus { exit_status: value })) => {
                exit_status = Some(value);
            }
            Wake::Remote(Some(ChannelMsg::Close)) => return Ok(Exit::Remote(exit_status)),
            Wake::Remote(None) => return Ok(Exit::TransportClosed(exit_status)),
            Wake::Request(None) => return Ok(Exit::Detached),
            Wake::Request(Some(Action::Input(input, acknowledge))) => {
                if !acknowledge.is_closed() {
                    let _ = acknowledge.send(queue_input(terminal, input, outgoing));
                }
            }
            Wake::Request(Some(Action::Snapshot(reply))) => {
                if !reply.is_closed() {
                    let frame = terminal
                        .synchronized_update_remaining()
                        .is_none()
                        .then(|| Arc::new(snapshot(terminal)));
                    let _ = reply.send(frame);
                }
            }
            Wake::Remote(Some(_)) | Wake::Timer => {}
        }
        if !terminal.take_damage().is_empty() {
            status.send_modify(|view| view.revision = view.revision.wrapping_add(1));
        }
    }
}

async fn sync_timer(remaining: Option<Duration>) {
    match remaining {
        Some(duration) => tokio::time::sleep(duration).await,
        None => pending().await,
    }
}

fn receive(
    terminal: &mut Terminal,
    bytes: &[u8],
    outgoing: &mpsc::Sender<Vec<u8>>,
    status: &watch::Sender<Status>,
) -> Result<(), Failure> {
    let mut replies = Vec::new();
    let mut exceeded = false;
    let mut bells = 0u64;
    let mut title = None;
    terminal.feed(bytes, |event| match event {
        TerminalEvent::Reply(reply) if replies.len() + reply.len() <= MAX_REPLY_BYTES => {
            replies.extend_from_slice(reply);
        }
        TerminalEvent::Reply(_) => exceeded = true,
        TerminalEvent::Bell => bells += 1,
        TerminalEvent::Title(value) => {
            title = Some(
                value
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(128)
                    .collect::<String>(),
            )
        }
    });
    if exceeded {
        return Err(Failure::ReplyBudget);
    }
    if !replies.is_empty() {
        outgoing.try_send(replies).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => Failure::ReplyBudget,
            mpsc::error::TrySendError::Closed(_) => {
                Failure::Ssh(ruserbox_ssh::Error::ChannelClosed)
            }
        })?;
    }
    if title.is_some() || bells > 0 {
        status.send_modify(|view| {
            view.bells = view.bells.wrapping_add(bells);
            if let Some(title) = title {
                view.title = Some(Arc::from(title));
            }
        });
    }
    Ok(())
}

fn queue_input(
    terminal: &Terminal,
    input: Input,
    outgoing: &mpsc::Sender<Vec<u8>>,
) -> Result<(), InteractionError> {
    if outgoing.is_closed() {
        return Err(InteractionError::Closed);
    }
    // Keep space for a protocol reply while a user's input is flow-controlled.
    if outgoing.capacity() <= 1 {
        return Err(InteractionError::Busy);
    }
    let bytes = match input {
        Input::Key(key, modifiers) => terminal
            .encode_key(key, modifiers)
            .ok_or(InteractionError::UnsupportedInput)?,
        Input::Mouse(event) => terminal
            .encode_mouse(event)
            .ok_or(InteractionError::UnsupportedInput)?,
        Input::Commit(text) => text.into_bytes(),
        Input::Paste(text) => terminal
            .encode_paste(&text)
            .map_err(|_| InteractionError::TextTooLarge)?,
    };
    outgoing.try_send(bytes).map_err(|error| match error {
        mpsc::error::TrySendError::Full(_) => InteractionError::Busy,
        mpsc::error::TrySendError::Closed(_) => InteractionError::Closed,
    })
}

fn snapshot(terminal: &Terminal) -> Snapshot {
    let screen = terminal.screen();
    let dimensions = screen.dimensions();
    let mut cells = Vec::with_capacity(dimensions.rows() * dimensions.columns());
    for index in 0..dimensions.rows() {
        cells.extend_from_slice(screen.row(index).expect("visible row exists"));
    }
    Snapshot {
        dimensions,
        cursor: screen.cursor(),
        modes: terminal.modes(),
        alternate_screen: terminal.alternate_screen(),
        cells,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_input_preserves_capacity_and_order_for_a_protocol_reply() {
        let (writes, mut output) = mpsc::channel(2);
        let (status, _) = watch::channel(Status {
            phase: Phase::Connected,
            revision: 0,
            bells: 0,
            title: None,
        });
        let mut terminal = Terminal::new(Dimensions::new(2, 8).unwrap());
        assert_eq!(
            queue_input(&terminal, Input::Commit("first".into()), &writes),
            Ok(())
        );
        assert_eq!(
            queue_input(&terminal, Input::Commit("rejected".into()), &writes),
            Err(InteractionError::Busy)
        );
        assert_eq!(receive(&mut terminal, b"\x1b[6n", &writes, &status), Ok(()));
        assert_eq!(output.try_recv().unwrap(), b"first");
        assert_eq!(output.try_recv().unwrap(), b"\x1b[1;1R");
        assert!(output.try_recv().is_err());
    }
}
