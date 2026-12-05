//! Connects the Android application to its encrypted repository and remote sessions.
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use android_activity::{AndroidApp, AndroidAppWaker};
use ruserbox_ssh::{ConnectionFactory, HostIdentity, HostKeyPrompt, HostKeyPrompts, PtySize};
use tokio::{
    runtime::Runtime,
    sync::{mpsc, watch},
    task::JoinHandle,
};
use zeroize::Zeroizing;

use crate::theme::Theme;

mod backup;
mod files;
mod foreground;
mod forwarding;
mod lifecycle;
mod storage;

pub(crate) use backup::BackupAccess;
pub(crate) use files::{FileSource, PendingFiles};
use storage::{Repository, Update, Work};

use super::{
    hosts::{
        HostPage, NewHost, ResolvedLogin, SavedHost,
        edit::{HostDraft, HostFilter, TrustReview},
    },
    terminal::{
        InteractionError, Phase, Snapshot, TerminalControl, android_input::KeyModifiers,
        font::FontProfile,
    },
    connections::ConnectionPool,
    remote,
    workspace::{OpenTab, Program, TabId, TabState, Workspace, ZellijMode},
};

const SNAPSHOT_INTERVAL: Duration = Duration::from_millis(16);
pub(crate) use super::terminal::Input as TerminalInput;

pub(crate) struct TerminalEditor {
    control: Arc<TerminalControl>,
    modifiers: KeyModifiers,
    repaint: Arc<Repaint>,
}

impl TerminalEditor {
    pub fn send(&self, input: TerminalInput) -> Result<(), InteractionError> {
        let mut result = Ok(());
        self.modifiers.submit(input, |input| {
            result = self.control.try_input(input);
            result.is_ok()
        });
        if result.is_ok() {
            self.repaint.signal();
        }
        result
    }
}

pub(crate) struct Client {
    executor: &'static Runtime,
    repaint: Arc<Repaint>,
    repository: Repository,
    pub hosts: HostPage,
    pub updated_host: Option<SavedHost>,
    pub deleted_host: Option<String>,
    pub host_filter: HostFilter,
    pub trust_review: Option<TrustReview>,
    pub notice: Option<String>,
    /// Remembered Zellij sessions of the most recently requested machine.
    pub sessions: Option<(String, Vec<ruserbox_storage::ZellijSession>)>,
    pending_sessions: Vec<PendingSession>,
    pool: Option<Arc<ConnectionPool>>,
    remote_job: Option<RemoteJob>,
    /// The latest short remote operation's result for a saved machine.
    pub remote_result: Option<(String, Result<remote::Outcome, String>)>,
    /// Forward rules of the most recently requested machine.
    pub forwards: Option<super::forwards::HostForwards>,
    active_forwards: BTreeMap<String, forwarding::ActiveForward>,
    pub persisted_theme: Option<Result<Theme, String>>,
    pub persisted_font: Option<Result<FontProfile, String>>,
    pub app_lock_policy: Option<Result<bool, String>>,
    app_lock_write: Option<Result<(), String>>,
    restored_theme: Option<Theme>,
    workspace: Option<Workspace>,
    tabs: BTreeMap<TabId, Tab>,
    background_terminal: Option<foreground::BackgroundTerminal>,
    viewport: Option<PtySize>,
    observer: Option<Focus>,
    pub key_modifiers: KeyModifiers,
    observing: bool,
    prompts: mpsc::Receiver<HostKeyPrompt>,
    prompt_sink: mpsc::Sender<HostKeyPrompt>,
    prompt_forwarder: Option<JoinHandle<()>>,
    pub prompt: Option<HostKeyPrompt>,
    pub error: Option<String>,
}

/// A saved-machine Zellij tab to remember once its remote program starts.
struct PendingSession {
    tab: TabId,
    host_id: String,
    session: String,
    working_directory: Option<String>,
}

struct RemoteJob {
    host_id: String,
    result: tokio::sync::oneshot::Receiver<Result<remote::Outcome, String>>,
    task: JoinHandle<()>,
}

impl Drop for RemoteJob {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Focus {
    tab: TabId,
    control: Arc<TerminalControl>,
    frames: watch::Receiver<Option<Arc<Snapshot>>>,
    input_error: Option<(u64, InteractionError)>,
    task: JoinHandle<()>,
    size: Option<PtySize>,
}

impl Drop for Focus {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Tab {
    name: String,
    host: HostIdentity,
    ssh_user: String,
    observer: JoinHandle<()>,
}

impl Drop for Tab {
    fn drop(&mut self) {
        self.observer.abort();
    }
}

struct Repaint {
    dirty: AtomicBool,
    restore_reload: AtomicBool,
    waker: Mutex<Option<AndroidAppWaker>>,
}

impl Repaint {
    fn signal(&self) {
        if !self.dirty.swap(true, Ordering::Release)
            && let Some(waker) = &*self.waker.lock().expect("repaint waker lock")
        {
            waker.wake();
        }
    }
}

impl Client {
    pub fn new(app: &AndroidApp) -> std::io::Result<Self> {
        if let Some(client) = Self::resume_recreated(app) {
            return Ok(client);
        }
        static RUNTIME: OnceLock<Runtime> = OnceLock::new();
        // One runtime for the process, including across window and Activity lifetimes.
        // NativeActivity creates the client on one application thread at a time.
        let executor = if let Some(runtime) = RUNTIME.get() {
            runtime
        } else {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("ruserbox-network")
                .enable_all()
                .build()?;
            RUNTIME.get_or_init(|| runtime)
        };
        let repaint = Arc::new(Repaint {
            dirty: AtomicBool::new(false),
            restore_reload: AtomicBool::new(false),
            waker: Mutex::new(Some(app.create_waker())),
        });
        let (prompt_sink, prompts) = mpsc::channel(1);
        let mut client = Self {
            executor,
            repository: Repository::new(executor, repaint.clone()),
            repaint,
            hosts: HostPage::default(),
            updated_host: None,
            deleted_host: None,
            host_filter: HostFilter::default(),
            trust_review: None,
            notice: None,
            sessions: None,
            pending_sessions: Vec::new(),
            pool: None,
            remote_job: None,
            remote_result: None,
            forwards: None,
            active_forwards: BTreeMap::new(),
            persisted_theme: None,
            persisted_font: None,
            app_lock_policy: None,
            app_lock_write: None,
            restored_theme: None,
            workspace: None,
            tabs: BTreeMap::new(),
            background_terminal: None,
            observer: None,
            key_modifiers: KeyModifiers::default(),
            observing: false,
            viewport: None,
            prompts,
            prompt_sink,
            prompt_forwarder: None,
            prompt: None,
            error: None,
        };
        client.unlock_storage(app);
        Ok(client)
    }

    pub(crate) fn runtime(&self) -> &tokio::runtime::Handle {
        self.executor.handle()
    }

    pub fn unlock_storage(&mut self, app: &AndroidApp) {
        self.error = self.repository.open(app).err();
    }

    pub fn storage_ready(&self) -> bool {
        self.repository.store.is_some()
    }

    pub fn storage_busy(&self) -> bool {
        self.repository.busy()
    }

    pub fn load_hosts(&mut self, after: Option<String>) {
        self.submit(Work::List(after, self.host_filter.clone()));
    }

    pub fn update_host(&mut self, host: SavedHost, draft: HostDraft) -> bool {
        self.submit(Work::Update(host, draft))
    }

    pub fn update_host_with_key(
        &mut self,
        app: &AndroidApp,
        host: SavedHost,
        draft: HostDraft,
    ) -> bool {
        self.error = self.repository.update_with_key(app, host, draft).err();
        self.error.is_none()
    }

    pub fn delete_host(&mut self, host: SavedHost) -> bool {
        self.submit(Work::Delete(host))
    }

    pub fn review_trust(&mut self, host: SavedHost) -> bool {
        self.trust_review = None;
        self.submit(Work::ReviewTrust(host))
    }

    pub fn replace_trust(&mut self) -> bool {
        match self.trust_review.take() {
            Some(review) => self.submit(Work::ReplaceTrust(review)),
            None => false,
        }
    }

    fn forget_pooled(&self, profile_id: &str) {
        if let Some(pool) = &self.pool {
            pool.forget_profile(profile_id);
        }
    }

    /// Load remembered sessions and forward rules for the selected machine.
    pub fn load_details(&mut self, host_id: String) -> bool {
        if self.repository.busy() {
            return false;
        }
        self.submit(Work::Details(host_id))
    }

    /// Resolve the saved login, then run one short operation over a pooled connection.
    pub fn remote(
        &mut self,
        host: SavedHost,
        entered: Option<Zeroizing<String>>,
        request: remote::Request,
    ) -> bool {
        if self.remote_busy() {
            self.error = Some("A remote operation is still running".into());
            return false;
        }
        self.submit(Work::Resolve(host, entered, request))
    }

    pub fn remote_busy(&self) -> bool {
        self.remote_job.is_some()
    }

    fn start_remote(&mut self, host_id: String, login: ResolvedLogin, request: remote::Request) {
        let Some(pool) = self.pool.clone() else {
            self.error = Some("Client storage is locked".into());
            return;
        };
        let (send, result) = tokio::sync::oneshot::channel();
        let repaint = self.repaint.clone();
        let task = self.executor.spawn(async move {
            let policy = ruserbox_ssh::ConnectionPolicy::default();
            let outcome = remote::run(&pool, login.login, login.route, &policy, request).await;
            if send.send(outcome).is_ok() {
                repaint.signal();
            }
        });
        self.remote_job = Some(RemoteJob {
            host_id,
            result,
            task,
        });
    }

    fn poll_remote(&mut self) {
        use tokio::sync::oneshot::error::TryRecvError;
        let Some(job) = &mut self.remote_job else {
            return;
        };
        let value = match job.result.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Closed) => Err("The remote operation stopped".into()),
        };
        let job = self.remote_job.take().unwrap();
        self.remote_result = Some((job.host_id.clone(), value));
    }

    pub fn forget_session(&mut self, host_id: String, session: String) -> bool {
        self.submit(Work::ForgetSession(host_id, session))
    }

    pub fn save_host(&mut self, host: NewHost) -> bool {
        self.submit(Work::Save(host))
    }

    pub fn save_host_with_key(&mut self, app: &AndroidApp, host: NewHost) -> bool {
        self.error = self.repository.save_with_key(app, host).err();
        self.error.is_none()
    }

    pub fn forget_password(&mut self, host: SavedHost) {
        self.submit(Work::ForgetPassword(host));
    }

    pub fn save_appearance(&mut self, theme: Theme) {
        self.submit(Work::SaveAppearance(theme));
    }

    pub fn save_terminal_font(&mut self, font: FontProfile) {
        self.submit(Work::SaveTerminalFont(font));
    }

    pub fn save_app_lock(&mut self, enabled: bool) -> Result<(), String> {
        self.app_lock_write = None;
        self.repository.submit(Work::SetAppLock(enabled))
    }

    pub fn take_app_lock_write(&mut self) -> Option<Result<(), String>> {
        self.app_lock_write.take()
    }

    pub fn connect_saved(
        &mut self,
        host: SavedHost,
        entered: Option<Zeroizing<String>>,
        program: Program,
    ) -> bool {
        self.submit(Work::Connect(host, entered, program))
    }

    fn submit(&mut self, work: Work) -> bool {
        self.error = self.repository.submit(work).err();
        self.error.is_none()
    }

    pub fn refresh(&mut self) -> bool {
        let dirty = self.repaint.dirty.swap(false, Ordering::AcqRel);
        if !dirty {
            return false;
        }

        if let Some(result) = self.repository.take() {
            match result {
                Ok(Update::Opened(store, appearance, font, app_lock)) => {
                    let (factory, prompts) = super::connection_factory(store.clone());
                    self.repository.store = Some(store);
                    self.persisted_theme = Some(appearance);
                    self.persisted_font = Some(font);
                    self.app_lock_policy = Some(app_lock);
                    self.start_workspace(factory, prompts);
                    self.load_hosts(None);
                }
                Ok(Update::List(page)) => self.hosts = page,
                Ok(Update::HostUpdated(host)) => {
                    // Credentials may have changed: never reuse a connection
                    // authenticated before the change.
                    self.forget_pooled(&host.id);
                    self.updated_host = Some(host);
                    self.load_hosts(None);
                }
                Ok(Update::HostDeleted(id)) => {
                    self.forget_pooled(&id);
                    if self.sessions.as_ref().is_some_and(|(host, _)| host == &id) {
                        self.sessions = None;
                    }
                    self.deleted_host = Some(id);
                    self.load_hosts(None);
                }
                Ok(Update::TrustReview(review)) => self.trust_review = Some(review),
                Ok(Update::TrustReplaced(host_id, count)) => {
                    // A connection verified against a forgotten pin must not
                    // stand in for the confirmation of the new one.
                    self.forget_pooled(&host_id);
                    self.notice = Some(format!(
                        "Forgot {count} pinned host key(s). Confirm the new fingerprint on the next connection."
                    ));
                }
                Ok(Update::Sessions(host, sessions)) => self.sessions = Some((host, sessions)),
                Ok(Update::Forwards(forwards)) => self.forwards = Some(forwards),
                Ok(Update::Details(host, sessions, forwards)) => {
                    self.sessions = Some((host, sessions));
                    self.forwards = Some(forwards);
                }
                Ok(Update::ForwardResolved(rule, login)) => self.open_forward(rule, *login),
                Ok(Update::Resolved(host_id, login, request)) => {
                    self.start_remote(host_id, *login, request);
                }
                Ok(Update::Connect(name, login, program)) => {
                    let host_id = login.login.host.profile_id().to_owned();
                    let pending = match &program {
                        Program::Zellij { name, mode, .. } => Some((
                            name.clone(),
                            match mode {
                                ZellijMode::CreateIfAbsent { working_directory } => {
                                    working_directory.clone()
                                }
                                ZellijMode::Existing => None,
                            },
                        )),
                        Program::Shell => None,
                    };
                    let mut tab = OpenTab::interactive(login.login, program);
                    tab.route = login.route;
                    if let (Some(tab), Some((session, working_directory))) =
                        (self.open_tab_id(name, tab), pending)
                    {
                        self.pending_sessions.push(PendingSession {
                            tab,
                            host_id,
                            session,
                            working_directory,
                        });
                    }
                }
                Ok(Update::AppearanceSaved(theme)) => self.persisted_theme = Some(Ok(theme)),
                Ok(Update::TerminalFontSaved(font)) => self.persisted_font = Some(Ok(font)),
                Ok(Update::AppLockSaved(result)) => {
                    self.app_lock_write = Some(result.map(|enabled| {
                        self.app_lock_policy = Some(Ok(enabled));
                    }));
                }
                Ok(Update::Reloaded(page, appearance)) => {
                    self.hosts = page;
                    if self.persisted_theme.as_ref() != Some(&appearance) {
                        self.restored_theme = appearance.as_ref().ok().copied();
                    }
                    self.persisted_theme = Some(appearance);
                }
                Err(error) => self.error = Some(error),
            }
        }
        if !self.repository.busy()
            && self.repaint.restore_reload.swap(false, Ordering::AcqRel)
            && let Err(error) = self.repository.submit(Work::ReloadAfterRestore)
        {
            self.error = Some(error);
        }
        if self
            .prompt
            .as_ref()
            .is_some_and(|prompt| !prompt.is_active())
        {
            self.prompt = None;
        }
        self.next_prompt();
        self.remember_started_sessions();
        self.poll_remote();
        self.poll_forwards();
        self.attach_observer();
        if let Some(view) = &mut self.observer {
            let error = view.control.subscribe().borrow().input_error;
            if error != view.input_error
                && let Some((_, error)) = error
            {
                self.error = Some(format!("Terminal input: {error:?}"));
            }
            view.input_error = error;
        }
        true
    }

    /// Persist a saved machine's Zellij association after its remote program
    /// starts. Failed or closed tabs are not remembered.
    fn remember_started_sessions(&mut self) {
        let Some(workspace) = &self.workspace else {
            return;
        };
        self.pending_sessions
            .retain(|pending| match workspace.state(pending.tab) {
                Some(state) => matches!(*state.borrow(), TabState::Opening | TabState::Terminal(_)),
                None => false,
            });
        if self.repository.busy() {
            return;
        }
        let ready = self.pending_sessions.iter().position(|pending| {
            workspace
                .state(pending.tab)
                .is_some_and(|state| matches!(*state.borrow(), TabState::Terminal(_)))
        });
        if let Some(index) = ready {
            let pending = self.pending_sessions.remove(index);
            if let Err(error) = self.repository.submit(Work::RememberSession {
                host_id: pending.host_id,
                session: pending.session,
                working_directory: pending.working_directory,
            }) {
                self.error = Some(error);
            }
        }
    }

    fn next_prompt(&mut self) {
        if self.prompt.is_none() {
            while let Ok(prompt) = self.prompts.try_recv() {
                if prompt.is_active() {
                    self.prompt = Some(prompt);
                    break;
                }
            }
        }
    }

    pub fn decide(&mut self, accept: bool) {
        if let Some(prompt) = self.prompt.take() {
            if accept {
                let reviewed = prompt.fingerprint().to_owned();
                if let Err(error) = prompt.confirm(&reviewed) {
                    self.error = Some(error.to_string());
                }
            } else {
                prompt.reject();
            }
        }
        self.next_prompt();
    }

    fn start_workspace(&mut self, factory: ConnectionFactory, mut prompts: HostKeyPrompts) {
        let factory = Arc::new(factory);
        self.pool = Some(Arc::new(ConnectionPool::new(factory.clone())));
        self.workspace = Some(Workspace::new(self.executor.handle().clone(), factory));
        let sink = self.prompt_sink.clone();
        let repaint = self.repaint.clone();
        self.prompt_forwarder = Some(self.executor.spawn(async move {
            while let Some(prompt) = prompts.next().await {
                // Wait for the one-slot UI channel or discard a cancelled prompt.
                let permit = tokio::select! {
                    _ = prompt.cancelled() => continue,
                    permit = sink.reserve() => match permit {
                        Ok(permit) => permit,
                        Err(_) => break,
                    },
                };
                permit.send(prompt);
                repaint.signal();
            }
        }));
    }

    pub fn preparing_connection(&self) -> bool {
        self.repository.preparing_connection()
    }

    pub fn open_tab(&mut self, name: String, request: OpenTab) -> bool {
        self.open_tab_id(name, request).is_some()
    }

    fn open_tab_id(&mut self, name: String, request: OpenTab) -> Option<TabId> {
        self.error = None;
        let Some(workspace) = &mut self.workspace else {
            self.error = Some("Client storage is locked".into());
            return None;
        };
        let host = request.login.host.clone();
        let ssh_user = request.login.user.clone();
        let Ok(id) = workspace.open(request) else {
            self.error = Some("The workspace has reached its tab limit".into());
            return None;
        };
        let mut connection = workspace.connection(id).unwrap();
        let mut state = workspace.state(id).unwrap();
        let redraw = self.repaint.clone();
        let observer = self.executor.spawn(async move {
            let (mut opening, mut connecting) = (true, true);
            while opening || connecting {
                tokio::select! {
                    result = state.changed(), if opening => opening = result.is_ok(),
                    result = connection.changed(), if connecting => connecting = result.is_ok(),
                }
                redraw.signal();
            }
        });
        self.tabs.insert(
            id,
            Tab {
                name,
                host,
                ssh_user,
                observer,
            },
        );
        self.attach_observer();
        Some(id)
    }

    pub fn tabs(&self) -> impl Iterator<Item = (TabId, &str)> {
        self.tabs.iter().map(|(&id, tab)| (id, tab.name.as_str()))
    }

    pub fn host_name(&self, host: &HostIdentity) -> Option<&str> {
        self.tabs
            .values()
            .find(|tab| &tab.host == host)
            .map(|tab| tab.name.as_str())
    }

    pub fn focused(&self) -> Option<TabId> {
        self.workspace.as_ref()?.focused()
    }

    pub fn focus(&mut self, id: TabId) {
        if let Some(workspace) = &mut self.workspace {
            workspace.focus(id);
            self.attach_observer();
        }
    }

    pub fn disconnect(&mut self, id: TabId) {
        if let Some(workspace) = &mut self.workspace {
            workspace.disconnect(id);
        }
    }

    pub fn close(&mut self, id: TabId) {
        if let Some(workspace) = &mut self.workspace {
            workspace.close(id);
            self.tabs.remove(&id);
            self.attach_observer();
        }
    }

    pub fn focused_state(&self) -> Option<TabState> {
        let workspace = self.workspace.as_ref()?;
        Some(workspace.state(workspace.focused()?)?.borrow().clone())
    }

    pub fn connection_phase(&self) -> Option<ruserbox_ssh::Phase> {
        let workspace = self.workspace.as_ref()?;
        Some(workspace.connection(workspace.focused()?)?.borrow().phase)
    }

    pub fn set_viewport(&mut self, size: Option<PtySize>) {
        self.viewport = size;
        let mut retry = false;
        if let Some(view) = &mut self.observer
            && view.size != size
            && let Some(size) = size
        {
            match view.control.resize(size) {
                Ok(()) => view.size = Some(size),
                Err(_) => retry = true,
            }
        }
        if retry {
            self.viewport = None;
        }
    }

    pub fn accepts_input(&self) -> bool {
        self.prompt.is_none()
            && self
                .observer
                .as_ref()
                .is_some_and(|view| view.control.subscribe().borrow().phase == Phase::Connected)
    }

    pub fn terminal_editor(&self) -> Option<TerminalEditor> {
        self.accepts_input().then(|| TerminalEditor {
            control: self.observer.as_ref().unwrap().control.clone(),
            modifiers: self.key_modifiers.clone(),
            repaint: self.repaint.clone(),
        })
    }

    pub fn send(&mut self, input: TerminalInput) -> bool {
        if !self.accepts_input() {
            return false;
        }
        let view = self.observer.as_ref().unwrap();
        self.key_modifiers.submit(input, |input| {
            if let Err(error) = view.control.try_input(input) {
                self.error = Some(format!("Terminal input: {error:?}"));
                return false;
            }
            true
        })
    }

    pub fn snapshot(&self) -> Option<Arc<Snapshot>> {
        self.observer.as_ref()?.frames.borrow().clone()
    }

    /// Only the selected view asks the terminal worker for a render snapshot.
    pub fn observe(&mut self, active: bool) {
        self.observing = active;
        if !active {
            self.set_viewport(None);
            self.observer = None;
        } else {
            self.attach_observer();
        }
    }

    fn attach_observer(&mut self) {
        if !self.observing {
            return;
        }
        let Some(workspace) = &self.workspace else {
            return;
        };
        let (Some(tab), Some(control)) = (workspace.focused(), workspace.focused_terminal()) else {
            self.observer = None;
            return;
        };
        if self
            .observer
            .as_ref()
            .is_some_and(|view| view.tab == tab && Arc::ptr_eq(&view.control, &control))
        {
            return;
        }
        let (publish, frames) = watch::channel(None);
        let render = control.clone();
        let redraw = self.repaint.clone();
        let task = self.executor.spawn(async move {
            let mut state = render.subscribe();
            loop {
                let phase = state.borrow_and_update().phase;
                match render.snapshot().await {
                    Ok(Some(view)) => {
                        publish.send_replace(Some(view));
                        redraw.signal();
                    }
                    Err(InteractionError::Busy) => {
                        tokio::time::sleep(SNAPSHOT_INTERVAL).await;
                        continue;
                    }
                    _ => {}
                }
                if phase != Phase::Connected || state.changed().await.is_err() {
                    break;
                }
                tokio::time::sleep(SNAPSHOT_INTERVAL).await;
            }
        });
        let input_error = control.subscribe().borrow().input_error;
        self.observer = Some(Focus {
            tab,
            control,
            frames,
            input_error,
            task,
            size: None,
        });
        self.set_viewport(self.viewport);
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Some(task) = self.prompt_forwarder.take() {
            task.abort();
        }
    }
}
