//! Connects the Android application to its encrypted repository and remote sessions.
use std::{
    collections::BTreeMap,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use android_activity::{AndroidApp, AndroidAppWaker};
use ruserbox_ssh::{ConnectionFactory, HostIdentity, HostKeyPrompt, HostKeyPrompts, PtySize};
use ruserbox_terminal::{Key, Modifiers};
use tokio::{
    runtime::Runtime,
    sync::{mpsc, watch},
    task::JoinHandle,
};
use zeroize::Zeroizing;

use crate::theme::Theme;

mod storage;

use storage::{Repository, Update, Work};

use super::{
    hosts::{HostPage, NewHost, SavedHost},
    terminal::{InteractionError, Phase, Snapshot, TerminalControl},
    workspace::{OpenTab, Program, TabId, TabState, Workspace},
};

const SNAPSHOT_INTERVAL: Duration = Duration::from_millis(16);
const INPUT_QUEUE: usize = 32;
type Input = (Arc<TerminalControl>, TerminalInput);

pub(crate) struct TerminalEditor {
    sender: mpsc::Sender<Input>,
    control: Arc<TerminalControl>,
}

impl TerminalEditor {
    pub fn send(&self, input: TerminalInput) -> bool {
        self.control.subscribe().borrow().phase == Phase::Connected
            && self.sender.try_send((self.control.clone(), input)).is_ok()
    }
}

pub(crate) enum TerminalInput {
    Key(Key, Modifiers),
    Commit(String),
    Paste(String),
    Delete { before: usize, after: usize },
}

pub(crate) struct Client {
    executor: &'static Runtime,
    repaint: Arc<Repaint>,
    repository: Repository,
    pub hosts: HostPage,
    pub updated_host: Option<SavedHost>,
    pub persisted_theme: Option<Result<Theme, String>>,
    workspace: Option<Workspace>,
    tabs: BTreeMap<TabId, Tab>,
    viewport: Option<PtySize>,
    observer: Option<Focus>,
    observing: bool,
    prompts: mpsc::Receiver<HostKeyPrompt>,
    prompt_sink: mpsc::Sender<HostKeyPrompt>,
    prompt_forwarder: Option<JoinHandle<()>>,
    pub prompt: Option<HostKeyPrompt>,
    pub error: Option<String>,
    input: mpsc::Sender<Input>,
    input_error: watch::Receiver<Option<InteractionError>>,
    input_worker: JoinHandle<()>,
}

struct Focus {
    tab: TabId,
    control: Arc<TerminalControl>,
    frames: watch::Receiver<Option<Arc<Snapshot>>>,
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
    observer: JoinHandle<()>,
}

impl Drop for Tab {
    fn drop(&mut self) {
        self.observer.abort();
    }
}

struct Repaint {
    dirty: AtomicBool,
    waker: AndroidAppWaker,
}

impl Repaint {
    fn signal(&self) {
        if !self.dirty.swap(true, Ordering::Release) {
            self.waker.wake();
        }
    }
}

impl Client {
    pub fn new(app: &AndroidApp) -> std::io::Result<Self> {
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
            waker: app.create_waker(),
        });
        let (prompt_sink, prompts) = mpsc::channel(1);
        let (input, mut actions) = mpsc::channel::<Input>(INPUT_QUEUE);
        let (errors, input_error) = watch::channel(None);
        let redraw = repaint.clone();
        let input_worker = executor.spawn(async move {
            while let Some((control, action)) = actions.recv().await {
                let result = match action {
                    TerminalInput::Key(key, modifiers) => control.send_key(key, modifiers).await,
                    TerminalInput::Commit(text) => control.commit_text(text).await,
                    TerminalInput::Paste(text) => control.paste(text).await,
                    TerminalInput::Delete { before, after } => {
                        delete_text(&control, before, after).await
                    }
                };
                if let Err(error) = result {
                    errors.send_replace(Some(error));
                    redraw.signal();
                }
            }
        });
        let mut client = Self {
            executor,
            repository: Repository::new(executor, repaint.clone()),
            repaint,
            hosts: HostPage::default(),
            updated_host: None,
            persisted_theme: None,
            workspace: None,
            tabs: BTreeMap::new(),
            observer: None,
            observing: false,
            viewport: None,
            prompts,
            prompt_sink,
            prompt_forwarder: None,
            prompt: None,
            error: None,
            input,
            input_error,
            input_worker,
        };
        client.unlock_storage(app);
        Ok(client)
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
        self.submit(Work::List(after));
    }

    pub fn save_host(&mut self, host: NewHost) -> bool {
        self.submit(Work::Save(host))
    }

    pub fn forget_password(&mut self, host: SavedHost) {
        self.submit(Work::ForgetPassword(host));
    }

    pub fn save_appearance(&mut self, theme: Theme) {
        self.submit(Work::SaveAppearance(theme));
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
                Ok(Update::Opened(store, appearance)) => {
                    let (factory, prompts) = super::connection_factory(store.clone());
                    self.repository.store = Some(store);
                    self.persisted_theme = Some(appearance);
                    self.start_workspace(factory, prompts);
                    self.load_hosts(None);
                }
                Ok(Update::List(page)) => self.hosts = page,
                Ok(Update::HostUpdated(host)) => {
                    self.updated_host = Some(host);
                    self.load_hosts(None);
                }
                Ok(Update::Connect(name, login, program)) => {
                    self.open_tab(name, OpenTab::interactive(login, program));
                }
                Ok(Update::AppearanceSaved(theme)) => self.persisted_theme = Some(Ok(theme)),
                Err(error) => self.error = Some(error),
            }
        }
        if self
            .prompt
            .as_ref()
            .is_some_and(|prompt| !prompt.is_active())
        {
            self.prompt = None;
        }
        self.next_prompt();
        self.attach_observer();
        if self.input_error.has_changed().unwrap_or(false) {
            let error = *self.input_error.borrow_and_update();
            if let Some(error) = error {
                self.error = Some(format!("Terminal input: {error:?}"));
            }
        }
        true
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
        self.workspace = Some(Workspace::new(
            self.executor.handle().clone(),
            Arc::new(factory),
        ));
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
        self.error = None;
        let Some(workspace) = &mut self.workspace else {
            self.error = Some("Client storage is locked".into());
            return false;
        };
        let host = request.login.host.clone();
        let Ok(id) = workspace.open(request) else {
            self.error = Some("The workspace has reached its tab limit".into());
            return false;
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
                observer,
            },
        );
        self.attach_observer();
        true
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
            sender: self.input.clone(),
            control: self.observer.as_ref().unwrap().control.clone(),
        })
    }

    pub fn send(&mut self, input: TerminalInput) -> bool {
        if !self.accepts_input() {
            return false;
        }
        let view = self.observer.as_ref().unwrap();
        if self.input.try_send((view.control.clone(), input)).is_err() {
            self.error = Some("Terminal input queue is full".into());
            return false;
        }
        true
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
        self.observer = Some(Focus {
            tab,
            control,
            frames,
            task,
            size: None,
        });
        self.set_viewport(self.viewport);
    }
}

async fn delete_text(
    control: &TerminalControl,
    before: usize,
    after: usize,
) -> Result<(), InteractionError> {
    for (count, key) in [(before, Key::Backspace), (after, Key::Delete)] {
        for _ in 0..count {
            control.send_key(key, Modifiers::default()).await?;
        }
    }
    Ok(())
}

impl Drop for Client {
    fn drop(&mut self) {
        self.input_worker.abort();
        if let Some(task) = self.prompt_forwarder.take() {
            task.abort();
        }
    }
}
