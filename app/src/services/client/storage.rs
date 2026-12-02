//! One outstanding storage job for the Android workspace.

use std::io::ErrorKind;
use std::sync::Arc;

use android_activity::AndroidApp;
use ruserbox_ssh::Login;
use ruserbox_storage::ClientStore;
use tokio::{runtime::Runtime, sync::oneshot};
use zeroize::Zeroizing;

use super::Repaint;
use crate::{
    services::{
        hosts::{self, HostPage, NewHost, SavedHost},
        preferences,
        workspace::Program,
    },
    theme::Theme,
};

pub(super) enum Work {
    List(Option<String>),
    Save(NewHost),
    ForgetPassword(SavedHost),
    Connect(SavedHost, Option<Zeroizing<String>>, Program),
    SaveAppearance(Theme),
}

pub(super) enum Update {
    Opened(Arc<ClientStore>, Result<Theme, String>),
    List(HostPage),
    HostUpdated(SavedHost),
    Connect(String, Login, Program),
    AppearanceSaved(Theme),
}

struct Pending {
    result: oneshot::Receiver<Result<Update, String>>,
    preparing_connection: bool,
}

pub(super) struct Repository {
    runtime: &'static Runtime,
    repaint: Arc<Repaint>,
    pending: Option<Pending>,
    pub store: Option<Arc<ClientStore>>,
}

impl Repository {
    pub fn new(runtime: &'static Runtime, repaint: Arc<Repaint>) -> Self {
        Self {
            runtime,
            repaint,
            pending: None,
            store: None,
        }
    }

    pub fn open(&mut self, app: &AndroidApp) -> Result<(), String> {
        if self.store.is_some() || self.busy() {
            return Ok(());
        }
        let path = app
            .internal_data_path()
            .ok_or("Android app-private storage is unavailable")?
            .join("client.redb");
        let keystore = crate::AndroidKeystore::new(app).map_err(|error| error.to_string())?;
        self.launch(false, move || {
            let opened = match std::fs::symlink_metadata(&path) {
                Ok(_) => ClientStore::open(&path, &keystore),
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    ClientStore::create(&path, &keystore)
                }
                Err(error) => Err(error.into()),
            };
            opened
                .map(|store| {
                    let appearance = preferences::load(&store);
                    Update::Opened(Arc::new(store), appearance)
                })
                .map_err(|error| format!("Client storage unavailable: {error}"))
        });
        Ok(())
    }

    pub fn submit(&mut self, work: Work) -> Result<(), String> {
        if self.busy() {
            return Err("Client storage is busy".into());
        }
        let store = self.store.clone().ok_or("Client storage is locked")?;
        let preparing_connection = matches!(work, Work::Connect(..));
        self.launch(preparing_connection, move || match work {
            Work::List(after) => hosts::page(&store, after).map(Update::List),
            Work::Save(new) => hosts::save(&store, new).map(Update::HostUpdated),
            Work::ForgetPassword(host) => {
                hosts::forget_password(&store, host).map(Update::HostUpdated)
            }
            Work::Connect(host, password, program) => hosts::login(&store, host, password)
                .map(|(name, login)| Update::Connect(name, login, program)),
            Work::SaveAppearance(theme) => {
                preferences::save(&store, theme).map(|()| Update::AppearanceSaved(theme))
            }
        });
        Ok(())
    }

    fn launch(
        &mut self,
        preparing_connection: bool,
        run: impl FnOnce() -> Result<Update, String> + Send + 'static,
    ) {
        let repaint = self.repaint.clone();
        let (send, result) = oneshot::channel();
        self.runtime.spawn(async move {
            let value = tokio::task::spawn_blocking(run)
                .await
                .unwrap_or_else(|_| Err("Client storage worker stopped".into()));
            if send.send(value).is_ok() {
                repaint.signal();
            }
        });
        self.pending = Some(Pending {
            result,
            preparing_connection,
        });
    }

    pub fn take(&mut self) -> Option<Result<Update, String>> {
        use oneshot::error::TryRecvError;
        let value = match self.pending.as_mut()?.result.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Closed) => Err("Client storage worker stopped".into()),
        };
        self.pending = None;
        Some(value)
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn preparing_connection(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|job| job.preparing_connection)
    }
}
