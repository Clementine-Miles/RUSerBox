//! Resolve the selected machine before opening a separate verified file connection.

use std::sync::Arc;

use android_activity::AndroidApp;
use ruserbox_ssh::{ConnectionFactory, ConnectionPolicy};
use tokio::{
    runtime::Handle,
    sync::{Semaphore, oneshot},
    task::AbortHandle,
};
use zeroize::Zeroizing;

use super::Client;
use crate::services::{
    files::FileWorkspace,
    hosts::{self, Endpoint, ResolvedLogin, SavedHost},
};

pub(crate) enum FileSource {
    Machine(Box<SavedHost>, Option<Zeroizing<String>>),
    Focused,
}

pub(crate) struct PendingFiles {
    result: oneshot::Receiver<Result<PreparedFiles, String>>,
    task: AbortHandle,
}

impl PendingFiles {
    pub(crate) fn take_result(&mut self) -> Option<Result<PreparedFiles, String>> {
        match self.result.try_recv() {
            Ok(prepared) => Some(prepared),
            Err(oneshot::error::TryRecvError::Empty) => None,
            Err(oneshot::error::TryRecvError::Closed) => {
                Some(Err("File connection preparation stopped".into()))
            }
        }
    }
}

impl Drop for PendingFiles {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) struct PreparedFiles {
    factory: Arc<ConnectionFactory>,
    login: ResolvedLogin,
}

impl PreparedFiles {
    pub(crate) fn open(self, app: &AndroidApp, runtime: &Handle) -> FileWorkspace {
        FileWorkspace::open(
            app,
            runtime,
            self.factory,
            self.login.login,
            self.login.route,
            ConnectionPolicy::default(),
        )
    }
}

impl Client {
    pub(crate) fn prepare_files(&self, source: FileSource) -> Result<PendingFiles, String> {
        if self.repository.busy() {
            return Err("Client storage is busy".into());
        }
        let store = self
            .repository
            .store
            .clone()
            .ok_or("Client storage is locked")?;
        let workspace = self.workspace.as_ref().ok_or("Client storage is locked")?;
        let factory = workspace.connection_factory();
        let focused = match source {
            FileSource::Machine(..) => None,
            FileSource::Focused => {
                let tab = workspace
                    .focused()
                    .and_then(|id| self.tabs.get(&id))
                    .ok_or("Select a terminal tab to open its files")?;
                Some(Endpoint {
                    host: tab.host.clone(),
                    user: tab.ssh_user.clone(),
                })
            }
        };

        // Dropping a queued job can abort it. A blocking job already inside redb
        // keeps the permit until it returns, so rapid reopen cannot pile up jobs.
        static PREPARING: Semaphore = Semaphore::const_new(1);
        let permit = PREPARING
            .try_acquire()
            .map_err(|_| "A previous file connection is still being prepared")?;
        let (send, result) = oneshot::channel();
        let repaint = self.repaint.clone();
        let worker = self.runtime().spawn_blocking(move || {
            let _permit = permit;
            if send.is_closed() {
                return;
            }
            let prepared = (|| {
                let from_focused = matches!(source, FileSource::Focused);
                let (host, entered) = match source {
                    FileSource::Machine(host, entered) => (*host, entered),
                    FileSource::Focused => {
                        let focused = focused.ok_or("Select a terminal tab to open its files")?;
                        let profile = store
                            .host_profile(focused.host.profile_id())
                            .map_err(|error| format!("Client storage: {error}"))?
                            .ok_or(
                                "Open Files from a saved machine to authorize a new connection",
                            )?;
                        let host = SavedHost::from_profile(profile);
                        if host.ssh.as_ref().is_none_or(|ssh| ssh.endpoint != focused) {
                            return Err(
                                "The saved machine changed. Open Files from Machines".into()
                            );
                        }
                        (host, None)
                    }
                };
                let (_, login) = hosts::login(&store, host, entered).map_err(|error| {
                    if from_focused {
                        format!("{error}. Open Files from Machines to provide SSH credentials")
                    } else {
                        error
                    }
                })?;
                Ok(PreparedFiles { factory, login })
            })();
            if send.send(prepared).is_ok() {
                repaint.signal();
            }
        });
        Ok(PendingFiles {
            result,
            task: worker.abort_handle(),
        })
    }
}
