//! A configuration replacement can take over the same process-owned SSH work.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use android_activity::AndroidApp;

use super::Client;

const RECREATION_WINDOW: Duration = Duration::from_secs(15);
static RECREATING: Mutex<Option<Client>> = Mutex::new(None);

impl Client {
    pub(super) fn resume_recreated(app: &AndroidApp) -> Option<Self> {
        let client = RECREATING
            .lock()
            .expect("configuration handoff lock")
            .take()?;
        let waker = app.create_waker();
        waker.wake();
        *client.repaint.waker.lock().expect("repaint waker lock") = Some(waker);
        Some(client)
    }

    /// Detach Activity-specific observers and retain the owner for a bounded handoff.
    pub(crate) fn retain_for_recreation(mut self) {
        self.observe(false);
        *self.repaint.waker.lock().expect("repaint waker lock") = None;
        let identity = Arc::downgrade(&self.repaint);
        let executor = self.runtime().clone();
        let previous = RECREATING
            .lock()
            .expect("configuration handoff lock")
            .replace(self);
        drop(previous);
        executor.spawn(async move {
            tokio::time::sleep(RECREATION_WINDOW).await;
            let expired = {
                let mut handoff = RECREATING.lock().expect("configuration handoff lock");
                if handoff.as_ref().is_some_and(|client| {
                    std::ptr::eq(Arc::as_ptr(&client.repaint), identity.as_ptr())
                }) {
                    handoff.take()
                } else {
                    None
                }
            };
            drop(expired);
        });
    }
}
