//! Provider descriptors can be regular files or pipes connected to remote providers.

use std::{
    io,
    os::fd::OwnedFd,
    pin::Pin,
    task::{Context, Poll, ready},
};

use rustix::fs::{FileType, OFlags, fcntl_getfl, fcntl_setfl, fstat};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncWrite, ReadBuf, unix::AsyncFd},
    sync::{Semaphore, SemaphorePermit},
};

/// Bound provider operations even if a provider's regular file I/O never returns.
static PROVIDER_IO: Semaphore = Semaphore::const_new(1);

pub(crate) struct DocumentIo {
    inner: Option<Io>,
    permit: Option<SemaphorePermit<'static>>,
}

enum Io {
    File(File),
    Stream(AsyncFd<OwnedFd>),
}

impl DocumentIo {
    /// Call inside the application runtime. File I/O uses Tokio's blocking workers.
    pub fn new(descriptor: OwnedFd) -> io::Result<Self> {
        let permit = PROVIDER_IO
            .try_acquire()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let stat = fstat(&descriptor)?;
        let inner = match FileType::from_raw_mode(stat.st_mode) {
            FileType::RegularFile => Io::File(File::from_std(descriptor.into())),
            FileType::Fifo | FileType::Socket => {
                let flags = fcntl_getfl(&descriptor)?;
                fcntl_setfl(&descriptor, flags | OFlags::NONBLOCK)?;
                Io::Stream(AsyncFd::new(descriptor)?)
            }
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        };
        Ok(Self {
            inner: Some(inner),
            permit: Some(permit),
        })
    }
}

impl AsyncRead for DocumentIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut().inner.as_mut().expect("open document") {
            Io::File(file) => Pin::new(file).poll_read(cx, buffer),
            Io::Stream(stream) => loop {
                let mut guard = ready!(stream.poll_read_ready(cx))?;
                match guard.try_io(|fd| {
                    rustix::io::read(fd.get_ref(), buffer.initialize_unfilled()).map_err(Into::into)
                }) {
                    Ok(Ok(count)) => {
                        buffer.advance(count);
                        return Poll::Ready(Ok(()));
                    }
                    Ok(Err(error)) => return Poll::Ready(Err(error)),
                    Err(_would_block) => continue,
                }
            },
        }
    }
}

impl AsyncWrite for DocumentIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut().inner.as_mut().expect("open document") {
            Io::File(file) => Pin::new(file).poll_write(cx, buffer),
            Io::Stream(stream) => loop {
                let mut guard = ready!(stream.poll_write_ready(cx))?;
                if let Ok(result) =
                    guard.try_io(|fd| rustix::io::write(fd.get_ref(), buffer).map_err(Into::into))
                {
                    return Poll::Ready(result);
                }
            },
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut().inner.as_mut().expect("open document") {
            Io::File(file) => Pin::new(file).poll_flush(cx),
            Io::Stream(_) => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}

impl Drop for DocumentIo {
    fn drop(&mut self) {
        if let Some(Io::File(file)) = self.inner.take() {
            let permit = self.permit.take();
            // Tokio can defer closing a regular file while a blocking worker uses it.
            // Keep the provider slot until that worker releases the descriptor.
            tokio::spawn(async move {
                drop(file.into_std().await);
                drop(permit);
            });
        }
    }
}
