use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AttemptId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Connecting,
    VerifyingHostKey,
    Authenticating,
    OpeningChannel,
    Connected,
    Disconnected,
    Failed(Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub id: Option<AttemptId>,
    pub phase: Phase,
}

struct Active {
    id: AttemptId,
    cancel: CancellationToken,
    // russh owns the stream in a spawned task during key exchange. Retain
    // a descriptor so cancellation also wakes that task's socket reads.
    socket: Option<TcpStream>,
}

impl Drop for Active {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(socket) = &self.socket {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

struct Shared {
    active: Mutex<Option<Active>>,
    state: watch::Sender<State>,
}

/// Own one slot per workspace session. Replacing an attempt closes its transport.
pub struct SessionSlot(Arc<Shared>);

impl Default for SessionSlot {
    fn default() -> Self {
        Self(Arc::new(Shared {
            active: Mutex::new(None),
            state: watch::Sender::new(State {
                id: None,
                phase: Phase::Idle,
            }),
        }))
    }
}

impl SessionSlot {
    pub fn subscribe(&self) -> watch::Receiver<State> {
        self.0.state.subscribe()
    }

    pub fn cancel(&self) {
        let mut active = self.0.active.lock().unwrap();
        if let Some(old) = active.take() {
            self.0.state.send_replace(State {
                id: Some(old.id),
                phase: Phase::Disconnected,
            });
        }
    }

    pub(super) fn begin(&self) -> Lease {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = AttemptId(
            NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                .expect("SSH attempt IDs exhausted"),
        );
        let cancel = CancellationToken::new();
        let mut active = self.0.active.lock().unwrap();
        *active = Some(Active {
            id,
            cancel: cancel.clone(),
            socket: None,
        });
        self.0.state.send_replace(State {
            id: Some(id),
            phase: Phase::Connecting,
        });
        Lease(Attempt {
            id,
            cancel,
            shared: self.0.clone(),
        })
    }
}

impl Drop for SessionSlot {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[derive(Clone)]
pub(super) struct Attempt {
    pub id: AttemptId,
    pub cancel: CancellationToken,
    shared: Arc<Shared>,
}

impl Attempt {
    pub fn watch_socket(&self, socket: &TcpStream) -> Result<(), Error> {
        let mut active = self.shared.active.lock().unwrap();
        let current = active
            .as_mut()
            .filter(|a| a.id == self.id)
            .ok_or(Error::Cancelled)?;
        current.socket = Some(socket.try_clone().map_err(|_| Error::Network)?);
        Ok(())
    }

    pub fn phase(&self, phase: Phase) -> Result<(), Error> {
        let active = self.shared.active.lock().unwrap();
        if active.as_ref().map(|a| a.id) != Some(self.id) {
            return Err(Error::Cancelled);
        }
        self.shared.state.send_replace(State {
            id: Some(self.id),
            phase,
        });
        Ok(())
    }

    pub fn finish(&self, phase: Phase) -> bool {
        let mut active = self.shared.active.lock().unwrap();
        if active.as_ref().map(|a| a.id) == Some(self.id) {
            active.take();
            self.shared.state.send_replace(State {
                id: Some(self.id),
                phase,
            });
            return true;
        }
        false
    }
}

/// Also closes a half-open session if the caller drops its connecting future.
pub(super) struct Lease(pub Attempt);

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.finish(Phase::Disconnected);
    }
}
