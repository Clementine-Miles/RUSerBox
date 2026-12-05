use std::fmt::Write as _;

use ring::rand::{SecureRandom, SystemRandom};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio_util::sync::CancellationToken;

use super::*;

const SOURCE_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadMode {
    /// Publish only if the destination name is still unoccupied.
    CreateNew,
    /// Authorizes replacing the entry at this path at publication time. The server
    /// publishes the new inode and its metadata, so existing owner, mode, ACLs,
    /// extended attributes and hard links are not carried over.
    Replace,
    /// Replace a regular file only while it still matches what was read. The
    /// staged file receives the original's permission bits, owner and group
    /// before publication; when the server refuses any of them the upload stops
    /// with [`SftpError::Metadata`] and the original is untouched. ACLs, extended
    /// attributes and other hard links are not carried over, and SFTP v3 cannot
    /// detect them. The check and the rename are separate requests, so a writer
    /// racing between them is not detected.
    ReplaceUnchanged(RemoteStamp),
}

/// What a remote regular file looked like when it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteStamp {
    pub size: u64,
    pub modified_seconds: u32,
    /// Full `st_mode`, including the file type bits.
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// SHA-256 of the content that was read. SFTP v3 reports no inode and only
    /// whole-second times, so a same-size rewrite within one second is only
    /// detected through the content.
    pub sha256: Option<[u8; 32]>,
}

impl RemoteStamp {
    fn from_attrs(attrs: &FileAttributes) -> Result<Self, SftpError> {
        let mode = attrs.permissions.ok_or(SftpError::Metadata)?;
        if mode & 0o170000 != 0o100000 {
            return Err(SftpError::NotRegular);
        }
        Ok(Self {
            size: attrs.size.ok_or(SftpError::Metadata)?,
            modified_seconds: attrs.mtime.ok_or(SftpError::Metadata)?,
            mode,
            uid: attrs.uid.ok_or(SftpError::Metadata)?,
            gid: attrs.gid.ok_or(SftpError::Metadata)?,
            sha256: None,
        })
    }

    pub fn permissions(&self) -> u32 {
        self.mode & 0o7777
    }
}

pub struct UploadOptions<'a> {
    pub mode: UploadMode,
    pub max_bytes: u64,
    pub cancel: &'a CancellationToken,
}

#[derive(Debug, PartialEq, Eq)]
pub struct UploadReceipt {
    pub bytes: u64,
    /// A successful publish can require a separate removal of the staging link.
    pub remaining_staging: Option<Vec<u8>>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("SFTP upload failed: {cause}")]
pub struct UploadFailure {
    #[source]
    pub cause: SftpError,
    /// The server could have created this sibling when cleanup could not be confirmed.
    pub remaining_staging: Option<Vec<u8>>,
    /// A publish request may have reached the server. Reconcile before retrying.
    pub publication_uncertain: bool,
}

impl From<SftpError> for UploadFailure {
    fn from(cause: SftpError) -> Self {
        Self {
            cause,
            remaining_staging: None,
            publication_uncertain: false,
        }
    }
}

impl SftpSession {
    pub fn supports_upload(&self, mode: UploadMode) -> bool {
        match mode {
            UploadMode::CreateNew => self.extensions.hardlink,
            UploadMode::Replace | UploadMode::ReplaceUnchanged(_) => self.extensions.posix_rename,
        }
    }

    /// Describe a regular file without following a final symbolic link.
    pub async fn stamp(&mut self, path: &[u8]) -> Result<RemoteStamp, SftpError> {
        validate_path(path)?;
        let attrs = self.request(self.raw.lstat(path)).await??.attrs;
        RemoteStamp::from_attrs(&attrs)
    }

    /// Read a small regular file together with a stamp that covers its content.
    /// The file is described before and after the read, so a concurrent writer
    /// fails with [`SftpError::Changed`] instead of returning a torn copy.
    pub async fn read_stamped(
        &mut self,
        path: &[u8],
        max_bytes: u64,
        cancel: &CancellationToken,
    ) -> Result<(Vec<u8>, RemoteStamp), SftpError> {
        let mut stamp = self.stamp(path).await?;
        if stamp.size > max_bytes {
            return Err(SftpError::ByteLimit);
        }
        let mut data = Vec::new();
        self.download_cancellable(path, &mut data, max_bytes, cancel, |_| ())
            .await?;
        if self.stamp(path).await? != stamp || data.len() as u64 != stamp.size {
            return Err(SftpError::Changed);
        }
        stamp.sha256 = Some(sha256(&data));
        Ok((data, stamp))
    }

    /// Give the closed staging file the original's metadata, then confirm the
    /// original is unchanged. Nothing has been published when this fails.
    async fn prepare_replacement(
        &self,
        staging: &[u8],
        path: &[u8],
        expected: &RemoteStamp,
    ) -> Result<(), SftpError> {
        let attrs = FileAttributes {
            permissions: Some(expected.permissions()),
            uid: Some(expected.uid),
            gid: Some(expected.gid),
            ..FileAttributes::default()
        };
        match self.request(self.raw.setstat(staging, attrs)).await? {
            Ok(_) => (),
            Err(ClientError::Status(_)) => return Err(SftpError::Metadata),
            Err(error) => return Err(error.into()),
        }
        let staged = self.request(self.raw.lstat(staging)).await??.attrs;
        if staged.permissions.map(|mode| mode & 0o7777) != Some(expected.permissions())
            || staged.uid != Some(expected.uid)
            || staged.gid != Some(expected.gid)
        {
            return Err(SftpError::Metadata);
        }
        self.confirm_unchanged(path, expected).await
    }

    async fn confirm_unchanged(
        &self,
        path: &[u8],
        expected: &RemoteStamp,
    ) -> Result<(), SftpError> {
        let current = match self.request(self.raw.lstat(path)).await? {
            Ok(attrs) => RemoteStamp::from_attrs(&attrs.attrs),
            Err(error) => Err(error.into()),
        };
        let described = RemoteStamp {
            sha256: None,
            ..*expected
        };
        match current {
            Ok(current) if current == described => (),
            Ok(_) | Err(SftpError::Missing | SftpError::NotRegular) => {
                return Err(SftpError::Changed);
            }
            Err(error) => return Err(error),
        }
        let Some(digest) = expected.sha256 else {
            return Ok(());
        };
        let mut data = Vec::new();
        let read = self
            .read_into(path, &mut data, expected.size.saturating_add(1))
            .await;
        match read {
            Ok(_) if sha256(&data) == digest => Ok(()),
            Ok(_) | Err(SftpError::ByteLimit | SftpError::Missing) => Err(SftpError::Changed),
            Err(error) => Err(error),
        }
    }

    /// A bounded read through `&self`, for checks inside an upload.
    async fn read_into(
        &self,
        path: &[u8],
        sink: &mut Vec<u8>,
        max_bytes: u64,
    ) -> Result<u64, SftpError> {
        let mut lease = HandleLease(Some(&self.lifetime.lease.0));
        let handle = self
            .request(
                self.raw
                    .open(path, OpenFlags::READ, FileAttributes::default()),
            )
            .await??
            .handle;
        let result = self.copy_file(&handle, sink, max_bytes, &mut |_| ()).await;
        self.complete_handle(handle, &mut lease, result).await
    }

    /// Stream to an exclusive sibling file and publish it after successful close. To cancel
    /// and allow remote cleanup, signal `options.cancel` and await the result. Loss of the
    /// SSH transport can leave a staging file.
    pub async fn upload(
        &mut self,
        path: &[u8],
        source: &mut (impl AsyncRead + Unpin),
        options: UploadOptions<'_>,
        mut progress: impl FnMut(u64),
    ) -> Result<UploadReceipt, UploadFailure> {
        if options.cancel.is_cancelled() {
            return Err(SftpError::Cancelled.into());
        }
        let staging = staging_name(path)?;
        if !self.supports_upload(options.mode) {
            return Err(SftpError::Unsupported.into());
        }
        if options.mode == UploadMode::CreateNew && self.destination_exists(path).await? {
            return Err(SftpError::DestinationExists.into());
        }
        if let UploadMode::ReplaceUnchanged(expected) = &options.mode {
            self.confirm_unchanged(path, expected).await?;
        }

        let mut lease = HandleLease(Some(&self.lifetime.lease.0));
        let opened = self
            .request(self.raw.open(
                staging.as_slice(),
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                FileAttributes {
                    permissions: Some(0o600),
                    ..FileAttributes::default()
                },
            ))
            .await;
        let handle = match opened {
            Ok(Ok(opened)) => opened.handle,
            Ok(Err(ClientError::Status(status))) => {
                lease.0 = None;
                return Err(SftpError::from(ClientError::Status(status)).into());
            }
            failure => {
                // The request could have succeeded before the transport failed.
                let cause = failure
                    .and_then(|result| result.map_err(SftpError::from))
                    .expect_err("known open failure");
                return Err(UploadFailure {
                    cause,
                    remaining_staging: Some(staging),
                    publication_uncertain: false,
                });
            }
        };
        let copied = self
            .write_staging(&handle, source, &options, &mut progress)
            .await;
        let closed = self.complete_handle(handle, &mut lease, copied).await;
        let bytes = match closed {
            Ok(bytes) if !options.cancel.is_cancelled() => bytes,
            result => {
                return Err(UploadFailure {
                    cause: result.err().unwrap_or(SftpError::Cancelled),
                    remaining_staging: self.discard_staging(staging).await,
                    publication_uncertain: false,
                });
            }
        };

        if let UploadMode::ReplaceUnchanged(expected) = &options.mode
            && let Err(cause) = self.prepare_replacement(&staging, path, expected).await
        {
            return Err(UploadFailure {
                cause,
                remaining_staging: self.discard_staging(staging).await,
                publication_uncertain: false,
            });
        }

        let published = match options.mode {
            UploadMode::CreateNew => {
                self.request(self.raw.hardlink(staging.as_slice(), path))
                    .await
            }
            UploadMode::Replace | UploadMode::ReplaceUnchanged(_) => {
                self.request(self.raw.posix_rename(staging.as_slice(), path))
                    .await
            }
        };
        match published {
            Ok(Ok(_)) => Ok(UploadReceipt {
                bytes,
                remaining_staging: match options.mode {
                    UploadMode::CreateNew => self.discard_staging(staging).await,
                    UploadMode::Replace | UploadMode::ReplaceUnchanged(_) => None,
                },
            }),
            result => {
                let (mut cause, publication_uncertain) = match result {
                    Ok(Err(error @ ClientError::Status(_))) => (error.into(), false),
                    Ok(Err(error)) => (error.into(), true),
                    Err(error) => (error, true),
                    Ok(Ok(_)) => unreachable!(),
                };
                if !publication_uncertain
                    && cause == SftpError::Remote
                    && options.mode == UploadMode::CreateNew
                    && self.destination_exists(path).await == Ok(true)
                {
                    cause = SftpError::DestinationExists;
                }
                Err(UploadFailure {
                    cause,
                    // An unacknowledged rename can have removed this name already.
                    // Leave reconciliation to the caller instead of unlinking by name.
                    remaining_staging: if publication_uncertain {
                        Some(staging)
                    } else {
                        self.discard_staging(staging).await
                    },
                    publication_uncertain,
                })
            }
        }
    }

    async fn write_staging(
        &self,
        handle: &SftpHandle,
        source: &mut (impl AsyncRead + Unpin),
        options: &UploadOptions<'_>,
        progress: &mut impl FnMut(u64),
    ) -> Result<u64, SftpError> {
        let mut offset = 0u64;
        let mut buffer = vec![0; CHUNK_BYTES as usize];
        loop {
            let count = tokio::select! {
                biased;
                _ = options.cancel.cancelled() => return Err(SftpError::Cancelled),
                _ = self.lifetime.lease.0.cancel.cancelled() => return Err(SftpError::Cancelled),
                result = tokio::time::timeout(SOURCE_IDLE_TIMEOUT, source.read(&mut buffer)) => {
                    result
                        .map_err(|_| SftpError::LocalIo(io::ErrorKind::TimedOut))?
                        .map_err(|error| SftpError::LocalIo(error.kind()))?
                }
            };
            if count == 0 {
                break;
            }
            let next = offset
                .checked_add(count as u64)
                .filter(|&next| next <= options.max_bytes)
                .ok_or(SftpError::ByteLimit)?;
            self.request(
                self.raw
                    .write(handle.as_bytes(), offset, buffer[..count].to_vec()),
            )
            .await??;
            offset = next;
            progress(offset);
        }
        if options.cancel.is_cancelled() {
            return Err(SftpError::Cancelled);
        }
        if self.extensions.fsync {
            self.request(self.raw.fsync(handle.as_bytes())).await??;
        }
        Ok(offset)
    }

    async fn destination_exists(&self, path: &[u8]) -> Result<bool, SftpError> {
        match self
            .request(self.raw.lstat(path))
            .await?
            .map_err(SftpError::from)
        {
            Ok(_) => Ok(true),
            Err(SftpError::Missing) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn discard_staging(&self, path: Vec<u8>) -> Option<Vec<u8>> {
        match self.request(self.raw.remove(path.as_slice())).await {
            Ok(Ok(_)) => None,
            Ok(Err(ClientError::Status(status)))
                if status.status_code == StatusCode::NoSuchFile =>
            {
                None
            }
            _ => Some(path),
        }
    }
}

fn sha256(data: &[u8]) -> [u8; 32] {
    ring::digest::digest(&ring::digest::SHA256, data)
        .as_ref()
        .try_into()
        .expect("SHA-256 digests are 32 bytes")
}

fn staging_name(path: &[u8]) -> Result<Vec<u8>, SftpError> {
    validate_path(path)?;
    let parent_end = path
        .iter()
        .rposition(|&byte| byte == b'/')
        .map_or(0, |slash| slash + 1);
    if matches!(&path[parent_end..], b"" | b"." | b"..") {
        return Err(SftpError::Path);
    }
    let mut random = [0u8; 16];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| SftpError::Random)?;
    let mut name = String::from(".ruserbox-upload-");
    for byte in random {
        write!(name, "{byte:02x}").expect("String writes always work");
    }
    let mut staged = path[..parent_end].to_vec();
    staged.extend_from_slice(name.as_bytes());
    validate_path(&staged)?;
    Ok(staged)
}
