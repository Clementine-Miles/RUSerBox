//! Dedicated verified SSH connection and bounded document transfers for the file workspace.

use std::{fmt::Write as _, io, ops::ControlFlow, path::PathBuf, sync::Arc, time::Duration};

use android_activity::{AndroidApp, AndroidAppWaker};
use ruserbox_ssh::{
    CancellationToken, ConnectionFactory, ConnectionPolicy, ConnectionRoute, Login, RemoteEntry,
    RemoteStamp, SessionSlot, SftpError, SftpSession, UploadMode, UploadOptions,
};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncSeekExt, AsyncWriteExt},
    runtime::Handle,
    sync::{Semaphore, mpsc, oneshot, watch},
    task::JoinHandle,
    time::{Instant, timeout},
};

use crate::{
    DocumentPicker, SafError,
    platform::{
        foreground::{self, Kind, Lease, Status},
        saf::{DocumentIo, valid_filename},
    },
};

const MAX_PATH_BYTES: usize = 4096;
const MAX_DIRECTORY_ENTRIES: usize = 2048;
const MAX_DIRECTORY_NAME_BYTES: usize = 512 * 1024;
const MAX_TRANSFER_BYTES: u64 = 1024 * 1024 * 1024;
pub(crate) const MAX_TEXT_UNITS: usize = 4096;
const MAX_TEXT_BYTES: u64 = (3 * MAX_TEXT_UNITS) as u64;
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(30);
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
const MIME: &str = "application/octet-stream";

// The slot also covers a workspace that has been closed and is still retiring.
static FILE_SESSION: Semaphore = Semaphore::const_new(1);

#[derive(Clone)]
pub(crate) struct View {
    pub phase: Phase,
    pub directory: Option<Arc<Directory>>,
    pub progress: Option<Progress>,
    pub notice: Option<(bool, String)>,
    pub can_upload: bool,
    /// The server can atomically replace an existing file.
    pub can_replace: bool,
}

/// A remote text file and what it looked like when it was read.
pub(crate) struct TextDocument {
    pub text: String,
    pub stamp: RemoteStamp,
}

pub(crate) struct Directory {
    pub path: Vec<u8>,
    pub entries: Vec<RemoteEntry>,
    pub incomplete: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Connecting,
    Listing,
    SelectUpload,
    Uploading,
    Downloading,
    SelectDestination,
    SaveDocument,
    ReadingText,
    MakingDirectory,
    Removing,
    Ready,
    Closed,
}

#[derive(Clone, Copy)]
pub(crate) struct Progress {
    pub bytes: u64,
    pub total: Option<u64>,
}

enum Operation {
    List(Vec<u8>),
    Upload(Vec<u8>),
    Download {
        path: Vec<u8>,
        name: Vec<u8>,
        size: Option<u64>,
    },
    ReadText {
        path: Vec<u8>,
        publish: oneshot::Sender<TextDocument>,
    },
    Replace {
        directory: Vec<u8>,
        path: Vec<u8>,
        stamp: RemoteStamp,
        text: String,
    },
    WriteNew {
        directory: Vec<u8>,
        name: String,
        text: String,
    },
    MakeDirectory {
        directory: Vec<u8>,
        path: Vec<u8>,
    },
    Remove {
        path: Vec<u8>,
        directory: bool,
    },
}

struct Request {
    operation: Operation,
    cancel: CancellationToken,
    transfer_finished: Option<CancellationToken>,
}

struct Pending {
    cancel: CancellationToken,
    transfer_finished: Option<CancellationToken>,
}

pub(crate) struct FileWorkspace {
    state: watch::Receiver<View>,
    requests: mpsc::Sender<Request>,
    shutdown: CancellationToken,
    pending: Option<Pending>,
    background: Option<Lease>,
    worker: Option<JoinHandle<()>>,
    sender_closed: bool,
}

impl FileWorkspace {
    pub(crate) fn open(
        app: &AndroidApp,
        runtime: &Handle,
        factory: Arc<ConnectionFactory>,
        login: Login,
        route: ConnectionRoute,
        policy: ConnectionPolicy,
    ) -> Self {
        let (requests, incoming) = mpsc::channel(1);
        let shutdown = CancellationToken::new();
        let (state, view) = watch::channel(View {
            phase: Phase::Connecting,
            directory: None,
            progress: None,
            notice: None,
            can_upload: false,
            can_replace: false,
        });
        let worker = match FILE_SESSION.try_acquire() {
            Ok(permit) => {
                let mut browser = Browser {
                    state,
                    waker: app.create_waker(),
                    picker: DocumentPicker::new(app),
                    private_dir: app.internal_data_path(),
                };
                let shutdown = shutdown.clone();
                Some(runtime.spawn(async move {
                    let _permit = permit;
                    let slot = SessionSlot::default();
                    let connected = tokio::select! {
                        biased;
                        _ = shutdown.cancelled() => None,
                        result = factory.open_sftp(&slot, login, route, &policy) => Some(result),
                    };
                    match connected {
                        Some(Ok(session)) => browser.run(session, incoming, &shutdown).await,
                        Some(Err(error)) => browser.stopped(Some(error.to_string())),
                        None => browser.stopped(None),
                    }
                }))
            }
            Err(_) => {
                state.send_modify(|view| {
                    view.phase = Phase::Closed;
                    view.notice =
                        Some((true, "Another file connection is active or stopping".into()));
                });
                None
            }
        };
        Self {
            state: view,
            requests,
            shutdown,
            pending: None,
            background: None,
            worker,
            sender_closed: false,
        }
    }

    pub(crate) fn refresh(&mut self) -> bool {
        let background = self.background.as_mut().is_some_and(Lease::changed);
        // The last publication can be unread when the sender exits.
        match self.state.has_changed() {
            Ok(true) => {
                let phase = self.state.borrow_and_update().phase;
                if matches!(phase, Phase::Ready | Phase::Closed) {
                    self.pending = None;
                }
                true
            }
            Err(_) if !self.sender_closed => {
                self.sender_closed = true;
                self.pending = None;
                true
            }
            _ => background,
        }
    }

    pub(crate) fn snapshot(&self) -> View {
        self.state.borrow().clone()
    }

    pub(crate) fn ready(&self) -> bool {
        self.pending.is_none() && self.state.borrow().phase == Phase::Ready
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub(crate) fn cancellable(&self) -> bool {
        let phase = self.state.borrow().phase;
        !matches!(phase, Phase::Removing | Phase::MakingDirectory)
            && (self.pending.is_some() || matches!(phase, Phase::Connecting | Phase::Listing))
    }

    pub(crate) fn cancel(&self) {
        if let Some(pending) = &self.pending {
            pending.cancel.cancel();
        } else {
            self.shutdown.cancel();
        }
    }

    pub(crate) fn can_background_transfer(&self) -> bool {
        // A background service cannot launch a SAF picker. Only transfer
        // phases with an already granted document descriptor are eligible.
        matches!(
            self.state.borrow().phase,
            Phase::Uploading | Phase::SaveDocument
        ) && self.pending.as_ref().is_some_and(|pending| {
            !pending.cancel.is_cancelled() && pending.transfer_finished.is_some()
        })
    }

    pub(crate) fn start_background_transfer(
        &mut self,
        app: &AndroidApp,
        runtime: &Handle,
    ) -> Result<(), foreground::Error> {
        if !self.can_background_transfer() {
            return Err(foreground::Error::OperationEnded);
        }
        if self
            .background
            .as_ref()
            .is_some_and(|lease| !lease.status().finished())
        {
            return Err(foreground::Error::Busy);
        }
        self.background = None;
        let pending = self
            .pending
            .as_ref()
            .ok_or(foreground::Error::OperationEnded)?;
        let finished = pending
            .transfer_finished
            .clone()
            .ok_or(foreground::Error::OperationEnded)?;
        let waker = app.create_waker();
        let lease = Lease::start(
            app,
            runtime,
            Kind::Transfer,
            pending.cancel.clone(),
            finished,
            move || waker.wake(),
        )?;
        self.background = Some(lease);
        Ok(())
    }

    pub(crate) fn background_transfer_status(&self) -> Option<Status> {
        self.background.as_ref().map(Lease::status)
    }

    pub(crate) fn reload(&mut self, path: &[u8]) {
        self.enqueue(Operation::List(path.to_vec()));
    }

    pub(crate) fn up(&mut self, directory: &Directory) {
        if directory.path != b"/"
            && let Some(slash) = directory.path.iter().rposition(|byte| *byte == b'/')
        {
            self.reload(&directory.path[..slash.max(1)]);
        }
    }

    pub(crate) fn enter(&mut self, directory: &Directory, entry: &RemoteEntry) {
        if entry.is_directory()
            && let Ok(path) = child_path(&directory.path, &entry.name)
        {
            self.enqueue(Operation::List(path));
        }
    }

    pub(crate) fn upload(&mut self, directory: &Directory) {
        if self.state.borrow().can_upload {
            self.enqueue(Operation::Upload(directory.path.clone()));
        }
    }

    pub(crate) fn download(&mut self, directory: &Directory, entry: &RemoteEntry) {
        if entry.is_regular()
            && let Ok(path) = child_path(&directory.path, &entry.name)
        {
            self.enqueue(Operation::Download {
                path,
                name: entry.name.clone(),
                size: entry.size,
            });
        }
    }

    pub(crate) fn read_text(
        &mut self,
        directory: &Directory,
        entry: &RemoteEntry,
    ) -> Result<oneshot::Receiver<TextDocument>, String> {
        if !entry.is_regular() || entry.size.is_some_and(|size| size > MAX_TEXT_BYTES) {
            return Err("Only small regular UTF-8 files can be edited".into());
        }
        let path = child_path(&directory.path, &entry.name)?;
        let (publish, result) = oneshot::channel();
        self.enqueue(Operation::ReadText { path, publish })
            .then_some(result)
            .ok_or_else(|| "The file connection is busy or closed".into())
    }

    pub(crate) fn write_new(
        &mut self,
        directory: &Directory,
        name: &str,
        text: &str,
    ) -> Result<(), String> {
        if !self.state.borrow().can_upload {
            return Err("The server does not offer create-only file publication".into());
        }
        validate_new_name(name)?;
        validate_text(text)?;
        child_path(&directory.path, name.as_bytes())?;
        self.enqueue(Operation::WriteNew {
            directory: directory.path.clone(),
            name: name.to_owned(),
            text: text.to_owned(),
        })
        .then_some(())
        .ok_or_else(|| "The file connection is busy or closed".into())
    }

    /// Replace a file read into the editor, keeping its owner and mode. The
    /// server refuses when the file changed since it was read.
    pub(crate) fn replace(
        &mut self,
        directory: &Directory,
        source: &[u8],
        stamp: RemoteStamp,
        text: &str,
    ) -> Result<(), String> {
        if !self.state.borrow().can_replace {
            return Err("The server does not offer atomic file replacement".into());
        }
        validate_text(text)?;
        let path = child_path(&directory.path, source)?;
        self.enqueue(Operation::Replace {
            directory: directory.path.clone(),
            path,
            stamp,
            text: text.to_owned(),
        })
        .then_some(())
        .ok_or_else(|| "The file connection is busy or closed".into())
    }

    pub(crate) fn make_directory(
        &mut self,
        directory: &Directory,
        name: &str,
    ) -> Result<(), String> {
        validate_new_name(name)?;
        let path = child_path(&directory.path, name.as_bytes())?;
        self.enqueue(Operation::MakeDirectory {
            directory: directory.path.clone(),
            path,
        })
        .then_some(())
        .ok_or_else(|| "The file connection is busy or closed".into())
    }

    pub(crate) fn remove(&mut self, directory: &Directory, entry: &RemoteEntry) {
        if let Ok(path) = child_path(&directory.path, &entry.name) {
            self.enqueue(Operation::Remove {
                path,
                directory: entry.is_directory(),
            });
        }
    }

    fn enqueue(&mut self, operation: Operation) -> bool {
        if self.ready() {
            let cancel = self.shutdown.child_token();
            let transfer_finished =
                matches!(operation, Operation::Upload(_) | Operation::Download { .. })
                    .then(CancellationToken::new);
            if self
                .requests
                .try_send(Request {
                    operation,
                    cancel: cancel.clone(),
                    transfer_finished: transfer_finished.clone(),
                })
                .is_ok()
            {
                self.background = None;
                self.pending = Some(Pending {
                    cancel,
                    transfer_finished,
                });
                return true;
            }
        }
        false
    }
}

impl Drop for FileWorkspace {
    fn drop(&mut self) {
        // A mutation in flight is allowed to learn its outcome and finish cleanup.
        self.shutdown.cancel();
    }
}

struct Browser {
    state: watch::Sender<View>,
    waker: AndroidAppWaker,
    picker: DocumentPicker,
    private_dir: Option<PathBuf>,
}

impl Browser {
    async fn run(
        &mut self,
        mut session: SftpSession,
        mut requests: mpsc::Receiver<Request>,
        shutdown: &CancellationToken,
    ) {
        self.publish(|view| {
            view.can_upload = session.supports_upload(UploadMode::CreateNew);
            view.can_replace = session.supports_upload(UploadMode::Replace);
        });
        let opened = self.list(&mut session, b".", shutdown).await;
        self.ready(opened.map(|()| None));
        while !session.is_closed() {
            let request = tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                _ = session.closed() => break,
                request = requests.recv() => request,
            };
            let Some(Request {
                operation,
                cancel,
                transfer_finished,
            }) = request
            else {
                break;
            };
            let _retire_transfer = transfer_finished.map(CancellationToken::drop_guard);
            let outcome = match operation {
                Operation::List(path) => {
                    self.list(&mut session, &path, &cancel).await.map(|()| None)
                }
                Operation::Upload(parent) => self.upload(&mut session, &parent, &cancel).await,
                Operation::Download { path, name, size } => {
                    self.download(&mut session, &path, &name, size, &cancel)
                        .await
                }
                Operation::ReadText { path, publish } => self
                    .read_text(&mut session, &path, &cancel)
                    .await
                    .map(|document| {
                        let _ = publish.send(document);
                        None
                    }),
                Operation::Replace {
                    directory,
                    path,
                    stamp,
                    text,
                } => {
                    self.replace(
                        &mut session,
                        &directory,
                        &path,
                        stamp,
                        text.as_bytes(),
                        &cancel,
                    )
                    .await
                }
                Operation::WriteNew {
                    directory,
                    name,
                    text,
                } => {
                    self.send_new(&mut session, &directory, &name, text.as_bytes(), &cancel)
                        .await
                }
                Operation::MakeDirectory { directory, path } => {
                    self.make_directory(&mut session, &directory, &path, &cancel)
                        .await
                }
                Operation::Remove { path, directory } => {
                    self.remove(&mut session, &path, directory, &cancel).await
                }
            };
            self.ready(outcome);
        }
        self.stopped(None);
        let _ = session.disconnect().await;
    }

    fn publish(&self, change: impl FnOnce(&mut View)) {
        self.state.send_modify(change);
        self.waker.wake();
    }

    fn phase(&self, phase: Phase) {
        self.publish(|view| {
            view.phase = phase;
            view.progress = None;
        });
    }

    fn ready(&self, result: Result<Option<String>, String>) {
        self.publish(|view| {
            view.phase = Phase::Ready;
            view.progress = None;
            view.notice = match result {
                Ok(message) => message.map(|message| (false, message)),
                Err(error) => Some((true, error)),
            };
        });
    }

    fn stopped(&self, error: Option<String>) {
        self.publish(|view| {
            view.phase = Phase::Closed;
            if let Some(error) = error {
                view.notice = Some((true, error));
            }
        });
    }

    fn progress(&self, total: Option<u64>) -> impl FnMut(u64) + '_ {
        let mut last = None;
        move |bytes| {
            let now = Instant::now();
            if last.is_none_or(|last| now.duration_since(last) >= PROGRESS_INTERVAL) {
                last = Some(now);
                self.publish(|view| view.progress = Some(Progress { bytes, total }));
            }
        }
    }

    async fn list(
        &self,
        session: &mut SftpSession,
        path: &[u8],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.phase(Phase::Listing);
        let directory = cancellable(cancel, timeout(LIST_TIMEOUT, list_directory(session, path)))
            .await?
            .map_err(|_| "Directory listing timed out".to_owned())??;
        self.publish(|view| view.directory = Some(Arc::new(directory)));
        Ok(())
    }

    async fn upload(
        &self,
        session: &mut SftpSession,
        directory: &[u8],
        cancel: &CancellationToken,
    ) -> Result<Option<String>, String> {
        self.phase(Phase::SelectUpload);
        let (fd, name) = cancellable(cancel, self.picker.open_named("*/*"))
            .await?
            .map_err(saf_message)?;
        let source = DocumentIo::new(fd).map_err(document_error)?;
        self.send_new(session, directory, &name, source, cancel)
            .await
    }

    async fn send_new(
        &self,
        session: &mut SftpSession,
        directory: &[u8],
        name: &str,
        source: impl AsyncRead + Unpin,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, String> {
        let path = child_path(directory, name.as_bytes())?;
        let bytes = self
            .send(session, &path, UploadMode::CreateNew, source, cancel)
            .await?;
        let mut message = format!("Created remote file ({bytes} bytes)");
        self.reload_after_change(session, directory, cancel, &mut message)
            .await;
        Ok(Some(message))
    }

    async fn replace(
        &self,
        session: &mut SftpSession,
        directory: &[u8],
        path: &[u8],
        stamp: RemoteStamp,
        source: &[u8],
        cancel: &CancellationToken,
    ) -> Result<Option<String>, String> {
        let bytes = self
            .send(
                session,
                path,
                UploadMode::ReplaceUnchanged(stamp),
                source,
                cancel,
            )
            .await?;
        let mut message = format!(
            "Replaced {} ({bytes} bytes); owner, group and mode {:o} kept",
            display_path(path),
            stamp.permissions()
        );
        self.reload_after_change(session, directory, cancel, &mut message)
            .await;
        Ok(Some(message))
    }

    /// Stage and publish one upload. The returned count is the bytes published.
    async fn send(
        &self,
        session: &mut SftpSession,
        path: &[u8],
        mode: UploadMode,
        mut source: impl AsyncRead + Unpin,
        cancel: &CancellationToken,
    ) -> Result<u64, String> {
        self.phase(Phase::Uploading);
        let result = session
            .upload(
                path,
                &mut source,
                UploadOptions {
                    mode,
                    max_bytes: MAX_TRANSFER_BYTES,
                    cancel,
                },
                self.progress(None),
            )
            .await;
        drop(source);
        let receipt = result.map_err(|error| {
            let mut message = upload_message(error.cause);
            if error.publication_uncertain {
                message.push_str(
                    ". Publication outcome is unknown. Refresh the directory before retrying",
                );
            }
            staging_notice(&mut message, error.remaining_staging);
            message
        })?;
        if let Some(path) = receipt.remaining_staging {
            let mut message = format!("Published {} bytes", receipt.bytes);
            staging_notice(&mut message, Some(path));
            self.publish(|view| view.notice = Some((false, message)));
        }
        Ok(receipt.bytes)
    }

    async fn read_text(
        &self,
        session: &mut SftpSession,
        path: &[u8],
        cancel: &CancellationToken,
    ) -> Result<TextDocument, String> {
        self.phase(Phase::ReadingText);
        let (data, stamp) = session
            .read_stamped(path, MAX_TEXT_BYTES, cancel)
            .await
            .map_err(|error| match error {
                SftpError::Changed => {
                    "The remote file changed while it was read. Open it again".into()
                }
                SftpError::ByteLimit => "Only small regular UTF-8 files can be edited".into(),
                error => stamp_message(error),
            })?;
        let text = String::from_utf8(data).map_err(|_| "The remote file is not UTF-8")?;
        validate_text(&text)?;
        Ok(TextDocument { text, stamp })
    }

    async fn make_directory(
        &self,
        session: &mut SftpSession,
        parent: &[u8],
        path: &[u8],
        cancel: &CancellationToken,
    ) -> Result<Option<String>, String> {
        if cancel.is_cancelled() {
            return Err("Directory creation cancelled".into());
        }
        self.phase(Phase::MakingDirectory);
        session.make_directory(path).await.map_err(|error| {
            let mut message = error.to_string();
            if error.outcome_uncertain {
                message.push_str(". Creation outcome is unknown. Refresh before retrying");
            }
            message
        })?;
        let mut message = "Remote directory created".to_owned();
        self.reload_after_change(session, parent, cancel, &mut message)
            .await;
        Ok(Some(message))
    }

    async fn download(
        &self,
        session: &mut SftpSession,
        path: &[u8],
        name: &[u8],
        size: Option<u64>,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, String> {
        if size.is_some_and(|bytes| bytes > MAX_TRANSFER_BYTES) {
            return Err("Download exceeds the 1 GiB transfer limit".into());
        }
        let directory = self
            .private_dir
            .clone()
            .ok_or("Android app-private storage is unavailable")?;
        let staged = tokio::task::spawn_blocking(move || tempfile::tempfile_in(directory))
            .await
            .map_err(|_| "Download staging worker stopped")?
            .map_err(|error| format!("Could not open download staging ({})", error.kind()))?;
        let mut staged = File::from_std(staged);
        self.phase(Phase::Downloading);
        let bytes = session
            .download_cancellable(
                path,
                &mut staged,
                MAX_TRANSFER_BYTES,
                cancel,
                self.progress(size),
            )
            .await
            .map_err(|error| error.to_string())?;
        staged
            .rewind()
            .await
            .map_err(|error| format!("Could not read the staged download ({})", error.kind()))?;

        // Creating a provider destination can publish an empty file. Ask only after
        // receipt of the complete remote file and explicitly report partial local writes.
        self.phase(Phase::SelectDestination);
        let suggested = str::from_utf8(name)
            .ok()
            .filter(|name| valid_filename(name))
            .unwrap_or("download.bin");
        let fd = cancellable(cancel, self.picker.create(MIME, suggested))
            .await?
            .map_err(saf_message)?;
        let result = async {
            let mut destination = DocumentIo::new(fd).map_err(document_error)?;
            self.phase(Phase::SaveDocument);
            let mut progress = self.progress(Some(bytes));
            write_document(&mut staged, &mut destination, bytes, cancel, &mut progress).await
        }
        .await;
        result.map_err(|error| format!("{error}. The Android destination may be incomplete"))?;
        Ok(Some(format!("Downloaded {bytes} bytes")))
    }

    async fn remove(
        &self,
        session: &mut SftpSession,
        path: &[u8],
        directory: bool,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, String> {
        if cancel.is_cancelled() {
            return Err("Deletion cancelled".into());
        }
        self.phase(Phase::Removing);
        session
            .remove_entry(path, directory)
            .await
            .map_err(|error| {
                let mut message = error.to_string();
                if error.outcome_uncertain {
                    message.push_str(
                        ". Deletion outcome is unknown. Refresh the directory before retrying",
                    );
                }
                message
            })?;
        let mut message = "Remote entry deleted".to_owned();
        let path = self
            .state
            .borrow()
            .directory
            .as_ref()
            .map(|entry| entry.path.clone());
        if let Some(parent) = path {
            self.reload_after_change(session, &parent, cancel, &mut message)
                .await;
        }
        Ok(Some(message))
    }

    async fn reload_after_change(
        &self,
        session: &mut SftpSession,
        path: &[u8],
        cancel: &CancellationToken,
        message: &mut String,
    ) {
        if let Err(error) = self.list(session, path, cancel).await {
            let _ = write!(message, ". Directory refresh failed ({error})");
        }
    }
}

async fn list_directory(session: &mut SftpSession, path: &[u8]) -> Result<Directory, String> {
    let path = session
        .canonical_path(path)
        .await
        .map_err(|error| error.to_string())?;
    if !valid_absolute_path(&path) {
        return Err("SFTP server returned an invalid absolute path".into());
    }
    let mut entries = Vec::new();
    let mut name_bytes = 0;
    let result = session
        .visit_directory(&path, |entry| {
            name_bytes += entry.name.len();
            if entries.len() == MAX_DIRECTORY_ENTRIES || name_bytes > MAX_DIRECTORY_NAME_BYTES {
                return ControlFlow::Break(());
            }
            entries.push(entry);
            ControlFlow::Continue(())
        })
        .await
        .map_err(|error| error.to_string())?;
    entries.sort_unstable_by(|left, right| {
        right
            .is_directory()
            .cmp(&left.is_directory())
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(Directory {
        path,
        entries,
        incomplete: result.is_break(),
    })
}

async fn cancellable<T>(
    cancel: &CancellationToken,
    future: impl Future<Output = T>,
) -> Result<T, String> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err("Cancelled".into()),
        value = future => Ok(value),
    }
}

async fn write_document(
    staged: &mut File,
    destination: &mut DocumentIo,
    bytes: u64,
    cancel: &CancellationToken,
    progress: &mut impl FnMut(u64),
) -> Result<(), String> {
    use tokio::io::AsyncReadExt as _;
    let mut written = 0;
    let mut chunk = vec![0; 32 * 1024];
    while written < bytes {
        let count = (bytes - written).min(chunk.len() as u64) as usize;
        cancellable(
            cancel,
            timeout(PROVIDER_TIMEOUT, async {
                staged.read_exact(&mut chunk[..count]).await?;
                destination.write_all(&chunk[..count]).await
            }),
        )
        .await?
        .map_err(|_| "Document provider write timed out")?
        .map_err(document_error)?;
        written += count as u64;
        progress(written);
    }
    cancellable(cancel, timeout(PROVIDER_TIMEOUT, destination.shutdown()))
        .await?
        .map_err(|_| "Document provider flush timed out")?
        .map_err(document_error)
}

fn valid_absolute_path(path: &[u8]) -> bool {
    path == b"/"
        || path.strip_prefix(b"/").is_some_and(|rest| {
            path.len() <= MAX_PATH_BYTES && rest.split(|byte| *byte == b'/').all(valid_component)
        })
}

fn valid_component(name: &[u8]) -> bool {
    !matches!(name, b"" | b"." | b"..") && !name.iter().any(|byte| matches!(byte, 0 | b'/'))
}

fn validate_new_name(name: &str) -> Result<(), String> {
    valid_filename(name)
        .then_some(())
        .ok_or_else(|| "Enter a valid new remote name (up to 255 UTF-8 bytes)".into())
}

fn validate_text(text: &str) -> Result<(), String> {
    if text.encode_utf16().count() > MAX_TEXT_UNITS {
        return Err("The editor accepts up to 4,096 UTF-16 units".into());
    }
    if text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err("The file contains unsupported binary or control data".into());
    }
    Ok(())
}

fn child_path(parent: &[u8], name: &[u8]) -> Result<Vec<u8>, String> {
    if !valid_component(name)
        || parent.len() + usize::from(parent != b"/") + name.len() > MAX_PATH_BYTES
    {
        return Err("Remote path exceeds SFTP path limits".into());
    }
    let mut path = parent.to_vec();
    if parent != b"/" {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    Ok(path)
}

pub(crate) fn display_path(raw: &[u8]) -> String {
    let mut output = String::new();
    for chunk in raw.utf8_chunks() {
        for ch in chunk.valid().chars() {
            if ch.is_control()
                || matches!(ch, '\\' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                output.extend(ch.escape_default());
            } else {
                output.push(ch);
            }
        }
        for byte in chunk.invalid() {
            let _ = write!(output, "\\x{byte:02x}");
        }
    }
    output
}

fn stamp_message(cause: SftpError) -> String {
    match cause {
        SftpError::Metadata => "The server did not report the file's size, owner and mode".into(),
        SftpError::NotRegular => "Only regular files can be edited".into(),
        cause => cause.to_string(),
    }
}

fn upload_message(cause: SftpError) -> String {
    match cause {
        SftpError::Changed => {
            "The remote file changed since it was opened. Nothing was replaced; open it again \
             to see the current version"
                .into()
        }
        SftpError::Metadata => "The server would not keep the file's owner, group and mode. \
                                Nothing was replaced; save as a new file instead"
            .into(),
        SftpError::NotRegular => "Only regular files can be edited in place".into(),
        cause => format!("SFTP upload failed: {cause}"),
    }
}

fn staging_notice(message: &mut String, path: Option<Vec<u8>>) {
    if let Some(path) = path {
        let _ = write!(
            message,
            ". Check remote staging path {}",
            display_path(&path)
        );
    }
}

fn saf_message(error: SafError) -> String {
    match error {
        SafError::Cancelled => "Document selection cancelled",
        SafError::Busy => "Another document request is active",
        SafError::ActivityClosed => "The document selection Activity closed",
        SafError::Denied => "Android denied document access",
        SafError::Unavailable => "The document provider is unavailable",
        SafError::InvalidRequest => "The document name or type is invalid",
        SafError::MissingName => "The provider did not supply a valid file name",
    }
    .into()
}

fn document_error(error: io::Error) -> String {
    if error.kind() == io::ErrorKind::WouldBlock {
        "Another provider document is still in use".into()
    } else {
        format!("Android document I/O failed ({})", error.kind())
    }
}
