//! Bounded SFTP requests on a verified, independently owned SSH connection.

use std::{io, ops::ControlFlow, time::Duration};

use russh::{Channel, ChannelMsg, client};
use russh_sftp::{
    client::{Config, RawSftpSession, error::Error as ClientError},
    protocol::{FileAttributes, OpenFlags, SftpHandle, Status, StatusCode},
};
use tokio::io::{AsyncWrite, AsyncWriteExt};

use crate::{AttemptId, Error, Phase, SessionLifetime, attempt::Attempt};
use tokio_util::sync::CancellationToken;

mod upload;
pub use upload::{RemoteStamp, UploadFailure, UploadMode, UploadOptions, UploadReceipt};

const SFTP_VERSION: u32 = 3;
const MAX_PATH_BYTES: usize = 4096;
const MAX_PACKET_BYTES: u32 = 256 * 1024;
const MAX_DIRECTORY_ENTRIES: usize = 100_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const CHUNK_BYTES: u32 = 32 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    /// One remote path component, in its original bytes. Display it separately from path handling.
    pub name: Vec<u8>,
    pub size: Option<u64>,
    pub mode: Option<u32>,
    pub modified_seconds: Option<u32>,
}

impl RemoteEntry {
    pub fn is_directory(&self) -> bool {
        self.mode.is_some_and(|mode| mode & 0o170000 == 0o040000)
    }

    pub fn is_regular(&self) -> bool {
        self.mode.is_some_and(|mode| mode & 0o170000 == 0o100000)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SftpError {
    #[error("invalid remote SFTP path")]
    Path,
    #[error("SFTP transfer exceeds its byte limit")]
    ByteLimit,
    #[error("SFTP directory listing exceeds its entry limit")]
    DirectoryLimit,
    #[error("remote path does not exist")]
    Missing,
    #[error("remote access denied")]
    Permission,
    #[error("remote operation is unavailable")]
    Unsupported,
    #[error("the destination already exists")]
    DestinationExists,
    #[error("remote SFTP operation failed")]
    Remote,
    #[error("invalid SFTP response")]
    Protocol,
    #[error("SFTP request timed out")]
    Timeout,
    #[error("SFTP connection or transfer was cancelled")]
    Cancelled,
    #[error("local transfer I/O failed ({0:?})")]
    LocalIo(io::ErrorKind),
    #[error("failed to generate a staging name")]
    Random,
    #[error("the remote path is not a regular file")]
    NotRegular,
    #[error("the remote file changed since it was read")]
    Changed,
    #[error("the remote file's owner or mode cannot be preserved")]
    Metadata,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("SFTP mutation failed: {cause}")]
pub struct SftpMutationError {
    #[source]
    pub cause: SftpError,
    /// The request may have reached the server. Refresh before trying again.
    pub outcome_uncertain: bool,
}

pub struct SftpSession {
    lifetime: SessionLifetime,
    raw: RawSftpSession,
    extensions: UploadExtensions,
}

pub(super) struct NegotiatedSftp {
    raw: RawSftpSession,
    extensions: UploadExtensions,
}

struct UploadExtensions {
    hardlink: bool,
    posix_rename: bool,
    fsync: bool,
}

impl SftpSession {
    pub(super) fn new(lifetime: SessionLifetime, transport: NegotiatedSftp) -> Self {
        Self {
            lifetime,
            raw: transport.raw,
            extensions: transport.extensions,
        }
    }

    pub fn attempt_id(&self) -> AttemptId {
        self.lifetime.attempt_id()
    }

    pub fn is_closed(&self) -> bool {
        self.lifetime.lease.0.cancel.is_cancelled()
    }

    pub async fn closed(&self) {
        self.lifetime.lease.0.cancel.cancelled().await;
    }

    /// Resolve a server-side directory without converting its name to UTF-8.
    pub async fn canonical_path(&mut self, path: &[u8]) -> Result<Vec<u8>, SftpError> {
        validate_path(path)?;
        let mut response = self.request(self.raw.realpath(path)).await??.files;
        if response.len() != 1 {
            return Err(SftpError::Protocol);
        }
        let path = response
            .pop()
            .expect("single path response")
            .filename
            .into_bytes();
        validate_path(&path).map_err(|_| SftpError::Protocol)?;
        Ok(path)
    }

    /// Explicitly delete one named file or empty directory. There is no recursion.
    pub async fn remove_entry(
        &mut self,
        path: &[u8],
        directory: bool,
    ) -> Result<(), SftpMutationError> {
        validate_path(path).map_err(|cause| SftpMutationError {
            cause,
            outcome_uncertain: false,
        })?;
        if directory {
            self.mutation(self.raw.rmdir(path)).await
        } else {
            self.mutation(self.raw.remove(path)).await
        }
    }

    /// Create a private remote directory. Existing entries are left to the server's MKDIR check.
    pub async fn make_directory(&mut self, path: &[u8]) -> Result<(), SftpMutationError> {
        validate_path(path).map_err(|cause| SftpMutationError {
            cause,
            outcome_uncertain: false,
        })?;
        let attrs = FileAttributes {
            permissions: Some(0o700),
            ..FileAttributes::default()
        };
        self.mutation(self.raw.mkdir(path, attrs)).await
    }

    async fn mutation(
        &self,
        request: impl Future<Output = Result<Status, ClientError>>,
    ) -> Result<(), SftpMutationError> {
        match self.request(request).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error @ ClientError::Status(_))) => Err(SftpMutationError {
                cause: error.into(),
                outcome_uncertain: false,
            }),
            Ok(Err(error)) => Err(SftpMutationError {
                cause: error.into(),
                outcome_uncertain: true,
            }),
            Err(cause) => Err(SftpMutationError {
                cause,
                outcome_uncertain: true,
            }),
        }
    }

    /// Streams one directory entry at a time from bounded SFTP pages. The visitor can end the
    /// listing early with `Break(())`. Its return identifies whether the end was reached.
    pub async fn visit_directory(
        &mut self,
        path: &[u8],
        mut visit: impl FnMut(RemoteEntry) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, SftpError> {
        validate_path(path)?;
        let mut lease = HandleLease(Some(&self.lifetime.lease.0));
        let handle = self.request(self.raw.opendir(path)).await??.handle;
        let result = self.visit_entries(&handle, &mut visit).await;
        self.complete_handle(handle, &mut lease, result).await
    }

    async fn visit_entries(
        &self,
        handle: &SftpHandle,
        visit: &mut impl FnMut(RemoteEntry) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, SftpError> {
        let mut remaining = MAX_DIRECTORY_ENTRIES;
        loop {
            match self.request(self.raw.readdir(handle.as_bytes())).await? {
                Ok(page) if !page.files.is_empty() => {
                    remaining = remaining
                        .checked_sub(page.files.len())
                        .ok_or(SftpError::DirectoryLimit)?;
                    for file in page.files {
                        let name = file.filename.into_bytes();
                        if matches!(name.as_slice(), b"." | b"..") {
                            continue;
                        }
                        if validate_path(&name).is_err() || name.contains(&b'/') {
                            return Err(SftpError::Protocol);
                        }
                        if visit(RemoteEntry {
                            name,
                            size: file.attrs.size,
                            mode: file.attrs.permissions,
                            modified_seconds: file.attrs.mtime,
                        })
                        .is_break()
                        {
                            return Ok(ControlFlow::Break(()));
                        }
                    }
                }
                Err(error) if is_eof(&error) => return Ok(ControlFlow::Continue(())),
                Ok(_) => return Err(SftpError::Protocol),
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Reads a remote file into a caller-owned staging sink. On success the sink was flushed
    /// and the remote handle was closed. The caller publishes or discards the staged file.
    pub async fn download(
        &mut self,
        path: &[u8],
        sink: &mut (impl AsyncWrite + Unpin),
        max_bytes: u64,
        progress: impl FnMut(u64),
    ) -> Result<u64, SftpError> {
        self.download_cancellable(path, sink, max_bytes, &CancellationToken::new(), progress)
            .await
    }

    /// Cancel copying and close the remote handle without cancelling the connection.
    pub async fn download_cancellable(
        &mut self,
        path: &[u8],
        sink: &mut (impl AsyncWrite + Unpin),
        max_bytes: u64,
        cancel: &CancellationToken,
        mut progress: impl FnMut(u64),
    ) -> Result<u64, SftpError> {
        validate_path(path)?;
        if cancel.is_cancelled() {
            return Err(SftpError::Cancelled);
        }
        let mut lease = HandleLease(Some(&self.lifetime.lease.0));
        let handle = self
            .request(
                self.raw
                    .open(path, OpenFlags::READ, FileAttributes::default()),
            )
            .await??
            .handle;
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(SftpError::Cancelled),
            _ = self.lifetime.lease.0.cancel.cancelled() => Err(SftpError::Cancelled),
            result = self.copy_file(&handle, sink, max_bytes, &mut progress) => result,
        };
        self.complete_handle(handle, &mut lease, result).await
    }

    async fn copy_file(
        &self,
        handle: &SftpHandle,
        sink: &mut (impl AsyncWrite + Unpin),
        max_bytes: u64,
        progress: &mut impl FnMut(u64),
    ) -> Result<u64, SftpError> {
        let mut offset = 0u64;
        loop {
            let chunk = match self
                .request(self.raw.read(handle.as_bytes(), offset, CHUNK_BYTES))
                .await?
            {
                Ok(packet)
                    if !packet.data.is_empty() && packet.data.len() <= CHUNK_BYTES as usize =>
                {
                    packet.data
                }
                Err(error) if is_eof(&error) => break,
                Ok(_) => return Err(SftpError::Protocol),
                Err(error) => return Err(error.into()),
            };
            offset = offset
                .checked_add(chunk.len() as u64)
                .filter(|total| *total <= max_bytes)
                .ok_or(SftpError::ByteLimit)?;
            sink.write_all(&chunk)
                .await
                .map_err(|error| SftpError::LocalIo(error.kind()))?;
            progress(offset);
        }
        sink.flush()
            .await
            .map_err(|error| SftpError::LocalIo(error.kind()))?;
        Ok(offset)
    }

    async fn complete_handle<T>(
        &self,
        handle: SftpHandle,
        lease: &mut HandleLease<'_>,
        result: Result<T, SftpError>,
    ) -> Result<T, SftpError> {
        let close = self
            .request(self.raw.close(handle))
            .await
            .and_then(|status| status.map(|_| ()).map_err(SftpError::from));
        if close.is_ok() {
            lease.0 = None;
        }
        result.and_then(|value| close.map(|()| value))
    }

    async fn request<T>(&self, request: impl Future<Output = T>) -> Result<T, SftpError> {
        tokio::select! {
            biased;
            _ = self.lifetime.lease.0.cancel.cancelled() => Err(SftpError::Cancelled),
            result = tokio::time::timeout(REQUEST_TIMEOUT, request) => result.map_err(|_| SftpError::Timeout),
        }
    }

    pub async fn disconnect(self) -> Result<(), Error> {
        self.lifetime.disconnect(self.raw).await
    }
}

/// Dropping an unfinished operation closes its dedicated transport. A handle
/// may already have been allocated remotely even when its reply has not arrived.
struct HandleLease<'a>(Option<&'a Attempt>);

impl Drop for HandleLease<'_> {
    fn drop(&mut self) {
        if let Some(attempt) = self.0 {
            attempt.finish(Phase::Disconnected);
        }
    }
}

fn validate_path(path: &[u8]) -> Result<(), SftpError> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES || path.contains(&0) {
        return Err(SftpError::Path);
    }
    Ok(())
}

fn is_eof(error: &ClientError) -> bool {
    matches!(error, ClientError::Status(status) if status.status_code == StatusCode::Eof)
}

impl From<ClientError> for SftpError {
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Timeout => Self::Timeout,
            ClientError::Status(status) => match status.status_code {
                StatusCode::NoSuchFile => Self::Missing,
                StatusCode::PermissionDenied => Self::Permission,
                StatusCode::OpUnsupported => Self::Unsupported,
                StatusCode::BadMessage => Self::Protocol,
                _ => Self::Remote,
            },
            _ => Self::Protocol,
        }
    }
}

pub(super) async fn start(mut channel: Channel<client::Msg>) -> Result<NegotiatedSftp, Error> {
    channel.request_subsystem(true, "sftp").await?;
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => break,
            Some(ChannelMsg::WindowAdjusted { .. }) => (),
            Some(ChannelMsg::Failure) => return Err(Error::SftpRejected),
            Some(ChannelMsg::Close | ChannelMsg::Eof) | None => return Err(Error::ChannelClosed),
            Some(_) => return Err(Error::Protocol),
        }
    }
    let config = Config {
        max_packet_len: MAX_PACKET_BYTES,
        max_concurrent_reads: 1,
        max_concurrent_writes: 1,
        ..Config::default()
    };
    let raw = RawSftpSession::new_with_config(channel.into_stream(), config);
    let version = raw.init().await.map_err(|error| match error {
        ClientError::Timeout => Error::Timeout,
        _ => Error::Protocol,
    })?;
    if version.version != SFTP_VERSION {
        return Err(Error::SftpVersion);
    }
    let supports = |name| {
        version
            .extensions
            .get(name)
            .is_some_and(|value| value == "1")
    };
    Ok(NegotiatedSftp {
        raw,
        extensions: UploadExtensions {
            hardlink: supports("hardlink@openssh.com"),
            posix_rename: supports("posix-rename@openssh.com"),
            fsync: supports("fsync@openssh.com"),
        },
    })
}
