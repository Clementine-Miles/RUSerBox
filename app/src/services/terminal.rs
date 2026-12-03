//! Application ownership of one verified remote PTY and its terminal grid.

use std::{
    future::pending,
    sync::{Arc, OnceLock},
    time::Duration,
};

use ruserbox_ssh::{
    ChannelMsg, ConnectionFactory, ConnectionPolicy, ConnectionRoute, Login, PtyInput, PtyOutput,
    PtyRequest, PtySession, PtySize, SessionSlot,
};
use ruserbox_terminal::{
    Cell, Cursor, Dimensions, Key, MAX_SEARCH_BYTES, Modes, Modifiers, MouseEvent, SearchResults,
    Terminal, TerminalEvent, TextRange,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::Instant,
};

const INPUT_QUEUE: usize = 16;
const ACTION_QUEUE: usize = 4;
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
    pub input_error: Option<(u64, InteractionError)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InteractionError {
    Busy,
    Closed,
    InvalidSize,
    UnsupportedInput,
    TextTooLarge,
    InvalidSelection,
    StaleView,
}

pub struct Snapshot {
    pub revision: u64,
    pub dimensions: Dimensions,
    pub cursor: Cursor,
    pub modes: Modes,
    pub alternate_screen: bool,
    pub scrollback_rows: usize,
    /// Visible cells in row-major order. Wide cell continuations have width zero.
    pub cells: Vec<Cell>,
}

pub(crate) enum Input {
    Key(Key, Modifiers),
    Mouse(MouseEvent),
    Commit(String),
    Paste(String),
    #[cfg(target_os = "android")]
    Delete {
        before: usize,
        after: usize,
    },
}

struct InputRequest {
    event: Input,
    reply: Option<oneshot::Sender<Result<(), InteractionError>>>,
}

enum Action {
    Snapshot(oneshot::Sender<Option<Arc<Snapshot>>>),
    Copy(
        u64,
        TextRange,
        oneshot::Sender<Result<String, InteractionError>>,
    ),
    Find(
        u64,
        String,
        oneshot::Sender<Result<SearchResults, InteractionError>>,
    ),
}

pub struct TerminalControl {
    requests: mpsc::Sender<Action>,
    inputs: mpsc::Sender<InputRequest>,
    sizes: watch::Sender<PtySize>,
    status: watch::Receiver<Status>,
    final_view: Arc<OnceLock<Arc<Snapshot>>>,
}

impl TerminalControl {
    pub fn subscribe(&self) -> watch::Receiver<Status> {
        self.status.clone()
    }

    /// Read a text range from the revision used to position the selection.
    pub async fn copy_text(
        &self,
        revision: u64,
        range: TextRange,
    ) -> Result<String, InteractionError> {
        let (reply, result) = oneshot::channel();
        self.enqueue(Action::Copy(revision, range, reply))?;
        result.await.map_err(|_| InteractionError::Closed)?
    }

    pub async fn find_text(
        &self,
        revision: u64,
        query: String,
    ) -> Result<SearchResults, InteractionError> {
        if query.len() > MAX_SEARCH_BYTES {
            return Err(InteractionError::TextTooLarge);
        }
        let (reply, result) = oneshot::channel();
        self.enqueue(Action::Find(revision, query, reply))?;
        result.await.map_err(|_| InteractionError::Closed)?
    }

    /// Schedule the latest viewport size. A newer size replaces a queued one.
    /// The snapshot revision reports the size applied to the local grid.
    pub fn resize(&self, size: PtySize) -> Result<(), InteractionError> {
        dimensions(size).ok_or(InteractionError::InvalidSize)?;
        if self.sizes.is_closed() {
            return Err(InteractionError::Closed);
        }
        self.sizes.send_if_modified(|current| {
            if *current == size {
                return false;
            }
            *current = size;
            true
        });
        Ok(())
    }

    /// Success confirms queue admission. The remote program determines how to handle the key.
    pub async fn send_key(&self, key: Key, modifiers: Modifiers) -> Result<(), InteractionError> {
        self.input(Input::Key(key, modifiers)).await
    }

    pub async fn paste(&self, text: String) -> Result<(), InteractionError> {
        self.input(Input::Paste(text)).await
    }

    /// For text already committed by the platform. Send Enter and Tab as explicit key events.
    pub async fn commit_text(&self, text: String) -> Result<(), InteractionError> {
        self.input(Input::Commit(text)).await
    }

    pub async fn send_mouse(&self, event: MouseEvent) -> Result<(), InteractionError> {
        self.input(Input::Mouse(event)).await
    }

    async fn input(&self, input: Input) -> Result<(), InteractionError> {
        validate_input(&input)?;
        let (acknowledge, receipt) = oneshot::channel();
        self.inputs
            .send(InputRequest {
                event: input,
                reply: Some(acknowledge),
            })
            .await
            .map_err(|_| InteractionError::Closed)?;
        receipt.await.map_err(|_| InteractionError::Closed)?
    }

    #[cfg(target_os = "android")]
    pub(crate) fn try_input(&self, input: Input) -> Result<(), InteractionError> {
        if self.status.borrow().phase != Phase::Connected {
            return Err(InteractionError::Closed);
        }
        validate_input(&input)?;
        self.inputs
            .try_send(InputRequest {
                event: input,
                reply: None,
            })
            .map_err(queue_error)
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
        self.requests.try_send(action).map_err(queue_error)
    }
}

fn queue_error<T>(error: mpsc::error::TrySendError<T>) -> InteractionError {
    match error {
        mpsc::error::TrySendError::Full(_) => InteractionError::Busy,
        mpsc::error::TrySendError::Closed(_) => InteractionError::Closed,
    }
}

struct Inbox {
    requests: mpsc::Receiver<Action>,
    inputs: mpsc::Receiver<InputRequest>,
    sizes: watch::Receiver<PtySize>,
}

pub struct TerminalTask {
    pty: PtySession,
    terminal: Terminal,
    inbox: Inbox,
    initial_size: PtySize,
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
        let dimensions = dimensions(request.size).ok_or(ruserbox_ssh::Error::InvalidPty)?;
        let pty = factory
            .open_pty(slot, login, route, policy, request)
            .await?;
        Ok(Self::from_pty(pty, request.size, dimensions))
    }

    pub(super) async fn open_command(
        factory: &ConnectionFactory,
        slot: &SessionSlot,
        login: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
        request: PtyRequest<'_>,
        command: &str,
    ) -> Result<(Self, TerminalControl), ruserbox_ssh::Error> {
        let dimensions = dimensions(request.size).ok_or(ruserbox_ssh::Error::InvalidPty)?;
        let pty = factory
            .open_pty_command(slot, login, route, policy, request, command)
            .await?;
        Ok(Self::from_pty(pty, request.size, dimensions))
    }

    fn from_pty(pty: PtySession, size: PtySize, dimensions: Dimensions) -> (Self, TerminalControl) {
        let (controls, requests) = mpsc::channel(ACTION_QUEUE);
        let (input, inputs) = mpsc::channel(INPUT_QUEUE);
        let (viewport, sizes) = watch::channel(size);
        let (status, view) = watch::channel(Status {
            phase: Phase::Connected,
            revision: 0,
            bells: 0,
            title: None,
            input_error: None,
        });
        let final_view = Arc::new(OnceLock::new());
        (
            Self {
                pty,
                terminal: Terminal::new(dimensions),
                inbox: Inbox {
                    requests,
                    inputs,
                    sizes,
                },
                initial_size: size,
                status,
                final_view: final_view.clone(),
            },
            TerminalControl {
                requests: controls,
                inputs: input,
                sizes: viewport,
                status: view,
                final_view,
            },
        )
    }

    /// Runs on the application's Tokio runtime. Dropping the last control detaches the PTY.
    pub async fn run(self) -> Result<Exit, Failure> {
        self.run_until_disconnect(pending()).await
    }

    pub(super) async fn run_until_disconnect(
        mut self,
        disconnect: impl Future<Output = ()>,
    ) -> Result<Exit, Failure> {
        let (read, write) = self.pty.io();
        let (outgoing, bytes) = mpsc::channel(WRITE_QUEUE);
        let (window_change, resizes) = watch::channel(self.initial_size);
        let outcome = tokio::select! {
            () = disconnect => Ok(Exit::Detached),
            result = update_terminal(&mut self.terminal, read, &mut self.inbox, &outgoing, &window_change, &self.status) => result,
            failure = write_terminal(write, bytes, resizes, self.initial_size) => Err(failure),
        };
        self.terminal.finish(|_| {});
        let revision = self.status.borrow().revision.wrapping_add(1);
        let _ = self
            .final_view
            .set(Arc::new(snapshot(&self.terminal, revision)));
        drop(self.inbox);
        let close = self.pty.disconnect().await.map_err(Failure::Ssh);
        let outcome = outcome.and_then(|exit| close.map(|()| exit));
        self.status.send_modify(|status| {
            status.revision = revision;
            status.phase = match outcome {
                Ok(exit) => Phase::Finished(exit),
                Err(error) => Phase::Failed(error),
            };
        });
        outcome
    }
}

async fn write_terminal(
    write: &mut PtyInput,
    mut bytes: mpsc::Receiver<Vec<u8>>,
    mut resizes: watch::Receiver<PtySize>,
    mut remote_size: PtySize,
) -> Failure {
    loop {
        let result = tokio::select! {
            bytes = bytes.recv() => match bytes {
                Some(bytes) => write.send(&bytes).await,
                None => return Failure::Ssh(ruserbox_ssh::Error::ChannelClosed),
            },
            size = next_resize(&mut resizes) => {
                if size == remote_size {
                    continue;
                }
                remote_size = size;
                write.resize(size).await
            },
        };
        if let Err(error) = result {
            return Failure::Ssh(error);
        }
    }
}

enum Wake<'a> {
    Remote(Option<ChannelMsg>),
    Request(Option<Action>),
    Input(Option<InputRequest>),
    Resize(PtySize),
    InputReady(Option<mpsc::PermitIterator<'a, Vec<u8>>>),
    OutputSpace,
    Timer,
}

async fn update_terminal(
    terminal: &mut Terminal,
    read: &mut PtyOutput,
    inbox: &mut Inbox,
    outgoing: &mpsc::Sender<Vec<u8>>,
    window_change: &watch::Sender<PtySize>,
    status: &watch::Sender<Status>,
) -> Result<Exit, Failure> {
    let mut clock = Instant::now();
    let mut exit_status = None;
    let mut input = None;
    publish_damage(terminal, status);
    loop {
        let remaining = terminal.synchronized_update_remaining();
        let wake = tokio::select! {
            frame = read.wait(), if outgoing.capacity() > 0 => Wake::Remote(frame),
            action = inbox.requests.recv() => Wake::Request(action),
            event = inbox.inputs.recv(), if input.is_none() => Wake::Input(event),
            permits = outgoing.reserve_many(2), if input.is_some() => Wake::InputReady(permits.ok()),
            _ = outgoing.reserve(), if outgoing.capacity() == 0 => Wake::OutputSpace,
            size = next_resize(&mut inbox.sizes) => Wake::Resize(size),
            () = sync_timer(remaining) => Wake::Timer,
        };
        let now = Instant::now();
        terminal.advance_time(now - clock);
        clock = now;
        if remaining.is_some() && terminal.synchronized_update_remaining().is_none() {
            publish_damage(terminal, status);
        }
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
            Wake::Request(None) | Wake::Input(None) => return Ok(Exit::Detached),
            Wake::Input(event) => input = event,
            Wake::InputReady(Some(mut permits)) => {
                let InputRequest { event, reply } = input.take().expect("input is pending");
                if reply.as_ref().is_none_or(|reply| !reply.is_closed()) {
                    // Reserve one slot for input and leave the other for replies.
                    let result = encode_input(terminal, event).map(|bytes| {
                        permits.next().expect("two reserved slots").send(bytes);
                    });
                    if let Some(reply) = reply {
                        let _ = reply.send(result);
                    } else if let Err(error) = result {
                        status.send_modify(|status| {
                            let sequence = status
                                .input_error
                                .map_or(0, |(prior, _)| prior.wrapping_add(1));
                            status.input_error = Some((sequence, error));
                        });
                    }
                }
            }
            Wake::InputReady(None) => return Err(Failure::Ssh(ruserbox_ssh::Error::ChannelClosed)),
            Wake::OutputSpace if outgoing.is_closed() => {
                return Err(Failure::Ssh(ruserbox_ssh::Error::ChannelClosed));
            }
            Wake::Request(Some(Action::Snapshot(reply))) => {
                if !reply.is_closed() {
                    let frame = terminal
                        .synchronized_update_remaining()
                        .is_none()
                        .then(|| Arc::new(snapshot(terminal, status.borrow().revision)));
                    let _ = reply.send(frame);
                }
            }
            Wake::Request(Some(Action::Copy(revision, range, reply))) => {
                if !reply.is_closed() {
                    let value = verify_revision(terminal, status, revision).and_then(|()| {
                        terminal
                            .screen()
                            .selected_text(range)
                            .ok_or(InteractionError::InvalidSelection)
                    });
                    let _ = reply.send(value);
                }
            }
            Wake::Request(Some(Action::Find(revision, query, reply))) => {
                if !reply.is_closed() {
                    let value = verify_revision(terminal, status, revision).and_then(|()| {
                        terminal
                            .screen()
                            .find_text(&query)
                            .map_err(|_| InteractionError::TextTooLarge)
                    });
                    let _ = reply.send(value);
                }
            }
            Wake::Resize(size) => {
                terminal.resize(dimensions(size).expect("validated viewport size"));
                // Apply local dimensions before the server can react to the window change.
                window_change.send_replace(size);
            }
            Wake::Remote(Some(_)) | Wake::OutputSpace | Wake::Timer => {}
        }
        publish_damage(terminal, status);
    }
}

fn publish_damage(terminal: &mut Terminal, status: &watch::Sender<Status>) {
    if !terminal.take_damage().is_empty() {
        status.send_modify(|view| view.revision = view.revision.wrapping_add(1));
    }
}

fn verify_revision(
    terminal: &Terminal,
    status: &watch::Sender<Status>,
    revision: u64,
) -> Result<(), InteractionError> {
    if terminal.synchronized_update_remaining().is_some() || status.borrow().revision != revision {
        Err(InteractionError::StaleView)
    } else {
        Ok(())
    }
}

fn dimensions(size: PtySize) -> Option<Dimensions> {
    Dimensions::new(size.rows as usize, size.columns as usize)
}

async fn next_resize(receiver: &mut watch::Receiver<PtySize>) -> PtySize {
    if receiver.changed().await.is_err() {
        return pending().await;
    }
    *receiver.borrow_and_update()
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

fn validate_input(input: &Input) -> Result<(), InteractionError> {
    match input {
        Input::Paste(text) | Input::Commit(text) if text.len() > MAX_INPUT_BYTES => {
            Err(InteractionError::TextTooLarge)
        }
        Input::Commit(text) if text.chars().any(char::is_control) => {
            Err(InteractionError::UnsupportedInput)
        }
        #[cfg(target_os = "android")]
        Input::Delete { before, after } if *before > 64 || *after > 64 => {
            Err(InteractionError::TextTooLarge)
        }
        _ => Ok(()),
    }
}

fn encode_input(terminal: &Terminal, input: Input) -> Result<Vec<u8>, InteractionError> {
    Ok(match input {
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
        #[cfg(target_os = "android")]
        Input::Delete { before, after } => {
            let mut bytes = Vec::new();
            for (count, key) in [(before, Key::Backspace), (after, Key::Delete)] {
                let encoded = terminal
                    .encode_key(key, Modifiers::default())
                    .ok_or(InteractionError::UnsupportedInput)?;
                for _ in 0..count {
                    bytes.extend_from_slice(&encoded);
                }
            }
            bytes
        }
    })
}

pub(crate) fn snapshot(terminal: &Terminal, revision: u64) -> Snapshot {
    let screen = terminal.screen();
    let dimensions = screen.dimensions();
    let mut cells = Vec::with_capacity(dimensions.rows() * dimensions.columns());
    for index in 0..dimensions.rows() {
        cells.extend_from_slice(screen.row(index).expect("visible row exists"));
    }
    Snapshot {
        revision,
        dimensions,
        cursor: screen.cursor(),
        modes: terminal.modes(),
        alternate_screen: terminal.alternate_screen(),
        scrollback_rows: screen.scrollback_rows(),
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
            input_error: None,
        });
        let mut terminal = Terminal::new(Dimensions::new(2, 8).unwrap());
        let bytes = encode_input(&terminal, Input::Commit("first".into())).unwrap();
        writes
            .try_reserve_many(2)
            .unwrap()
            .next()
            .unwrap()
            .send(bytes);
        assert!(writes.try_reserve_many(2).is_err());
        assert_eq!(receive(&mut terminal, b"\x1b[6n", &writes, &status), Ok(()));
        assert_eq!(output.try_recv().unwrap(), b"first");
        assert_eq!(output.try_recv().unwrap(), b"\x1b[1;1R");
        assert!(output.try_recv().is_err());
    }
}
