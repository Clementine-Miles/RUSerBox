//! One outstanding storage job for the Android workspace.

use std::io::{ErrorKind, Read};
use std::sync::Arc;
use std::time::Duration;

use android_activity::AndroidApp;
use ruserbox_storage::ClientStore;
use tokio::{
    runtime::Runtime,
    sync::{Semaphore, oneshot},
    task::AbortHandle,
};
use zeroize::Zeroizing;

use super::Repaint;
use crate::{
    services::{
        forwards::{self, ForwardRule, HostForwards},
        hosts::{
            self, HostPage, NewHost, ResolvedLogin, SavedHost,
            edit::{self as host_edit, HostDraft, HostFilter, TrustReview},
        },
        preferences, remote,
        terminal::font::FontProfile,
        workspace::Program,
    },
    theme::Theme,
};

pub(super) enum Work {
    List(Option<String>, HostFilter),
    Save(NewHost),
    Update(SavedHost, HostDraft),
    Delete(SavedHost),
    ReviewTrust(SavedHost),
    ReplaceTrust(TrustReview),
    /// Remembered Zellij sessions and forward rules of one machine.
    Details(String),
    RememberSession {
        host_id: String,
        session: String,
        working_directory: Option<String>,
    },
    ForgetSession(String, String),
    AddForward(ForwardRule),
    DeleteForward(String, String),
    /// Resolve a saved login to start one local-forward listener.
    ResolveForward(SavedHost, Option<Zeroizing<String>>, ForwardRule),
    ForgetPassword(SavedHost),
    Connect(SavedHost, Option<Zeroizing<String>>, Program),
    /// Resolve a saved login for a short remote operation.
    Resolve(SavedHost, Option<Zeroizing<String>>, remote::Request),
    SaveAppearance(Theme),
    SaveTerminalFont(FontProfile),
    SetAppLock(bool),
    ReloadAfterRestore,
}

pub(super) enum Update {
    Opened(
        Arc<ClientStore>,
        Result<Theme, String>,
        Result<FontProfile, String>,
        Result<bool, String>,
    ),
    List(HostPage),
    HostUpdated(SavedHost),
    HostDeleted(String),
    TrustReview(TrustReview),
    /// The host whose pins were forgotten, and how many.
    TrustReplaced(String, usize),
    Sessions(String, Vec<ruserbox_storage::ZellijSession>),
    Connect(String, Box<ResolvedLogin>, Program),
    Resolved(String, Box<ResolvedLogin>, remote::Request),
    Forwards(HostForwards),
    Details(String, Vec<ruserbox_storage::ZellijSession>, HostForwards),
    ForwardResolved(ForwardRule, Box<ResolvedLogin>),
    AppearanceSaved(Theme),
    TerminalFontSaved(FontProfile),
    AppLockSaved(Result<bool, String>),
    Reloaded(HostPage, Result<Theme, String>),
}

struct Pending {
    result: oneshot::Receiver<Result<Update, String>>,
    preparing_connection: bool,
    task: AbortHandle,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.task.abort();
    }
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
                    let font = preferences::terminal_font::load(&store);
                    let app_lock = preferences::app_lock::load(&store);
                    Update::Opened(Arc::new(store), appearance, font, app_lock)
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
        let preparing_connection = matches!(
            work,
            Work::Connect(..) | Work::Resolve(..) | Work::ResolveForward(..)
        );
        self.launch(preparing_connection, move || match work {
            Work::List(after, filter) => {
                host_edit::search(&store, after, &filter).map(Update::List)
            }
            Work::Save(new) => hosts::save(&store, new).map(Update::HostUpdated),
            Work::Update(host, draft) => {
                host_edit::update(&store, &host, draft).map(Update::HostUpdated)
            }
            Work::Delete(host) => {
                host_edit::delete(&store, &host).map(|()| Update::HostDeleted(host.id))
            }
            Work::ReviewTrust(host) => {
                host_edit::trust_review(&store, host).map(Update::TrustReview)
            }
            Work::ReplaceTrust(review) => {
                let host_id = review.host.id.clone();
                host_edit::replace_trust(&store, review)
                    .map(|count| Update::TrustReplaced(host_id, count))
            }
            Work::Details(host_id) => {
                let sessions = host_edit::sessions(&store, &host_id)?;
                forwards::list(&store, &host_id)
                    .map(|forwards| Update::Details(host_id, sessions, forwards))
            }
            Work::RememberSession {
                host_id,
                session,
                working_directory,
            } => host_edit::remember_session(
                &store,
                &host_id,
                &session,
                working_directory.as_deref(),
            )
            .and_then(|()| host_edit::sessions(&store, &host_id))
            .map(|sessions| Update::Sessions(host_id, sessions)),
            Work::ForgetSession(host_id, session) => {
                host_edit::forget_session(&store, &host_id, &session)
                    .and_then(|()| host_edit::sessions(&store, &host_id))
                    .map(|sessions| Update::Sessions(host_id, sessions))
            }
            Work::ForgetPassword(host) => {
                hosts::forget_password(&store, host).map(Update::HostUpdated)
            }
            Work::Connect(host, password, program) => hosts::login(&store, host, password)
                .map(|(name, login)| Update::Connect(name, Box::new(login), program)),
            Work::AddForward(rule) => forwards::add(&store, rule).map(Update::Forwards),
            Work::DeleteForward(host_id, id) => {
                forwards::delete(&store, &host_id, &id).map(Update::Forwards)
            }
            Work::ResolveForward(host, password, rule) => hosts::login(&store, host, password)
                .map(|(_, login)| Update::ForwardResolved(rule, Box::new(login))),
            Work::Resolve(host, password, request) => {
                let id = host.id.clone();
                hosts::login(&store, host, password)
                    .map(|(_, login)| Update::Resolved(id, Box::new(login), request))
            }
            Work::SaveAppearance(theme) => {
                preferences::save(&store, theme).map(|()| Update::AppearanceSaved(theme))
            }
            Work::SaveTerminalFont(font) => preferences::terminal_font::save(&store, font)
                .map(|()| Update::TerminalFontSaved(font)),
            Work::SetAppLock(enabled) => Ok(Update::AppLockSaved(
                preferences::app_lock::save(&store, enabled).map(|()| enabled),
            )),
            Work::ReloadAfterRestore => hosts::page(&store, None)
                .map(|page| Update::Reloaded(page, preferences::load(&store))),
        });
        Ok(())
    }

    pub fn save_with_key(&mut self, app: &AndroidApp, host: NewHost) -> Result<(), String> {
        self.with_key_document(app, move |store, key| {
            hosts::save_with_key(store, host, Some(key)).map(Update::HostUpdated)
        })
    }

    /// Replace a saved machine's credential with a key read through SAF.
    pub fn update_with_key(
        &mut self,
        app: &AndroidApp,
        host: SavedHost,
        mut draft: HostDraft,
    ) -> Result<(), String> {
        self.with_key_document(app, move |store, key| {
            draft.authentication = host_edit::AuthChange::ImportKey(key);
            host_edit::update(store, &host, draft).map(Update::HostUpdated)
        })
    }

    fn with_key_document(
        &mut self,
        app: &AndroidApp,
        apply: impl FnOnce(&ClientStore, Zeroizing<String>) -> Result<Update, String> + Send + 'static,
    ) -> Result<(), String> {
        if self.busy() {
            return Err("Client storage is busy".into());
        }
        let store = self.store.clone().ok_or("Client storage is locked")?;
        static KEY_READER: Semaphore = Semaphore::const_new(1);
        let permit = KEY_READER
            .try_acquire()
            .map_err(|_| "A prior key document read is still finishing")?;
        let picker = crate::DocumentPicker::new(app);
        self.launch_async(false, async move {
            let fd = picker.open_read("*/*").await.map_err(|error| match error {
                crate::SafError::Cancelled => "Key import cancelled".to_owned(),
                other => format!("Could not open key document: {other:?}"),
            })?;
            let reader = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let file = std::fs::File::from(fd);
                if !file.metadata()?.is_file() {
                    return Err(std::io::Error::new(
                        ErrorKind::InvalidInput,
                        "The selected key provider must supply a regular document",
                    ));
                }
                const MAX_KEY_FILE: usize = 64 * 1024;
                let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_KEY_FILE + 1));
                file.take((MAX_KEY_FILE + 1) as u64)
                    .read_to_end(&mut bytes)?;
                if bytes.len() > MAX_KEY_FILE {
                    return Err(std::io::Error::new(
                        ErrorKind::InvalidData,
                        "The selected key exceeds 64 KiB",
                    ));
                }
                let text = std::str::from_utf8(&bytes).map_err(|_| {
                    std::io::Error::new(ErrorKind::InvalidData, "The selected key is not UTF-8")
                })?;
                Ok(Zeroizing::new(text.to_owned()))
            });
            let key = tokio::time::timeout(Duration::from_secs(10), reader)
                .await
                .map_err(|_| "The key document provider did not respond in time")?
                .map_err(|_| "The key document reader stopped")?
                .map_err(|error| format!("Could not read key: {error}"))?;
            tokio::task::spawn_blocking(move || apply(&store, key))
                .await
                .map_err(|_| "Client storage worker stopped")?
        });
        Ok(())
    }

    fn launch(
        &mut self,
        preparing_connection: bool,
        run: impl FnOnce() -> Result<Update, String> + Send + 'static,
    ) {
        self.launch_async(preparing_connection, async move {
            tokio::task::spawn_blocking(run)
                .await
                .unwrap_or_else(|_| Err("Client storage worker stopped".into()))
        });
    }

    fn launch_async(
        &mut self,
        preparing_connection: bool,
        run: impl Future<Output = Result<Update, String>> + Send + 'static,
    ) {
        let repaint = self.repaint.clone();
        let (send, result) = oneshot::channel();
        let task = self.runtime.spawn(async move {
            let value = run.await;
            if send.send(value).is_ok() {
                repaint.signal();
            }
        });
        self.pending = Some(Pending {
            result,
            preparing_connection,
            task: task.abort_handle(),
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
