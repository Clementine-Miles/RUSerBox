//! Owns the independent remote terminals of one application workspace.

use std::{collections::BTreeMap, sync::Arc};

use ruserbox_ssh::{
    ConnectionFactory, ConnectionPolicy, ConnectionRoute, Login, PtyRequest, PtySize, SessionSlot,
};
use tokio::{
    runtime::Handle,
    sync::{oneshot, watch},
    task::JoinHandle,
};

use super::{
    terminal::{TerminalControl, TerminalTask},
    zellij::{self, Attach, AttachMode, Binary, Zellij},
};

/// Bounds active, inactive and retiring terminal tasks together.
pub const MAX_TABS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TabId(u64);

pub struct OpenTab {
    pub login: Login,
    pub route: ConnectionRoute,
    pub policy: ConnectionPolicy,
    pub terminal_type: String,
    pub size: PtySize,
    pub program: Program,
}

impl OpenTab {
    #[cfg(target_os = "android")]
    pub(crate) fn interactive(login: Login, program: Program) -> Self {
        Self {
            login,
            route: ConnectionRoute::default(),
            policy: ConnectionPolicy::default(),
            terminal_type: ruserbox_terminal::SSH_TERM.into(),
            size: PtySize {
                columns: 80,
                rows: 24,
                pixel_width: 0,
                pixel_height: 0,
            },
            program,
        }
    }
}

pub enum Program {
    Shell,
    Zellij {
        binary: Binary,
        name: String,
        mode: ZellijMode,
    },
}

pub enum ZellijMode {
    Existing,
    CreateIfAbsent { working_directory: Option<String> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenError {
    Ssh(ruserbox_ssh::Error),
    Zellij(zellij::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceFull;

#[derive(Clone)]
pub enum TabState {
    Opening,
    /// Retains the last grid and final status after the channel exits.
    Terminal(Arc<TerminalControl>),
    Cancelled,
    Failed(OpenError),
}

struct Tab {
    stop: Option<oneshot::Sender<()>>,
    connection: watch::Receiver<ruserbox_ssh::State>,
    state: watch::Receiver<TabState>,
    task: JoinHandle<()>,
}

impl Tab {
    fn disconnect(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

pub struct Workspace {
    runtime: Handle,
    factory: Arc<ConnectionFactory>,
    next_id: u64,
    focused: Option<TabId>,
    tabs: BTreeMap<TabId, Tab>,
    retiring: Vec<JoinHandle<()>>,
}

impl Workspace {
    #[cfg(target_os = "android")]
    pub(super) fn connection_factory(&self) -> Arc<ConnectionFactory> {
        self.factory.clone()
    }

    /// All sessions run on the application runtime supplied by the caller.
    pub fn new(runtime: Handle, factory: Arc<ConnectionFactory>) -> Self {
        Self {
            runtime,
            factory,
            next_id: 0,
            focused: None,
            tabs: BTreeMap::new(),
            retiring: Vec::new(),
        }
    }

    /// Starts a new verified connection without blocking the UI.
    /// Opening multiple tabs to the same host allocates independent session slots.
    pub fn open(&mut self, request: OpenTab) -> Result<TabId, WorkspaceFull> {
        self.retiring.retain(|task| !task.is_finished());
        if self.tabs.len() + self.retiring.len() >= MAX_TABS {
            return Err(WorkspaceFull);
        }
        let id = TabId(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("workspace IDs exhausted");

        let (disconnect, stop) = oneshot::channel();
        let (publish, state) = watch::channel(TabState::Opening);
        let slot = SessionSlot::default();
        let connection = slot.subscribe();
        let factory = self.factory.clone();
        let task = self
            .runtime
            .spawn(run_tab(factory, slot, request, stop, publish));
        self.tabs.insert(
            id,
            Tab {
                stop: Some(disconnect),
                connection,
                state,
                task,
            },
        );
        self.focused = Some(id);
        Ok(id)
    }

    pub fn tabs(&self) -> impl Iterator<Item = TabId> + '_ {
        self.tabs.keys().copied()
    }

    pub fn focused(&self) -> Option<TabId> {
        self.focused
    }

    pub fn focus(&mut self, id: TabId) -> bool {
        if !self.tabs.contains_key(&id) {
            return false;
        }
        self.focused = Some(id);
        true
    }

    pub fn connection(&self, id: TabId) -> Option<watch::Receiver<ruserbox_ssh::State>> {
        self.tabs.get(&id).map(|tab| tab.connection.clone())
    }

    pub fn state(&self, id: TabId) -> Option<watch::Receiver<TabState>> {
        self.tabs.get(&id).map(|tab| tab.state.clone())
    }

    /// Read the visible tab only. Inactive terminals keep consuming ordered output.
    pub fn focused_terminal(&self) -> Option<Arc<TerminalControl>> {
        let tab = self.tabs.get(&self.focused?)?;
        match &*tab.state.borrow() {
            TabState::Terminal(control) => Some(control.clone()),
            _ => None,
        }
    }

    /// Closes SSH while keeping the local tab and its final snapshot.
    pub fn disconnect(&mut self, id: TabId) -> bool {
        let Some(tab) = self.tabs.get_mut(&id) else {
            return false;
        };
        tab.disconnect();
        true
    }

    /// Removes the local tab and detaches its connection. The remote Zellij
    /// session is owned by the server and can subsequently be attached again.
    pub fn close(&mut self, id: TabId) -> bool {
        let Some(mut tab) = self.tabs.remove(&id) else {
            return false;
        };
        tab.disconnect();
        if !tab.task.is_finished() {
            self.retiring.push(tab.task);
        }
        if self.focused == Some(id) {
            self.focused = self
                .tabs
                .range(id..)
                .next()
                .or_else(|| self.tabs.last_key_value())
                .map(|(&id, _)| id);
        }
        true
    }
}

async fn run_tab(
    factory: Arc<ConnectionFactory>,
    slot: SessionSlot,
    request: OpenTab,
    mut stop: oneshot::Receiver<()>,
    publish: watch::Sender<TabState>,
) {
    let opened = tokio::select! {
        biased;
        _ = &mut stop => {
            publish.send_replace(TabState::Cancelled);
            return;
        }
        opened = open_terminal(&factory, &slot, request) => opened,
    };
    match opened {
        Ok((task, control)) => {
            publish.send_replace(TabState::Terminal(Arc::new(control)));
            let _ = task
                .run_until_disconnect(async {
                    let _ = stop.await;
                })
                .await;
        }
        Err(error) => {
            publish.send_replace(TabState::Failed(error));
        }
    }
}

async fn open_terminal(
    factory: &ConnectionFactory,
    slot: &SessionSlot,
    request: OpenTab,
) -> Result<(TerminalTask, TerminalControl), OpenError> {
    let OpenTab {
        login,
        route,
        policy,
        terminal_type,
        size,
        program,
    } = request;
    let terminal = PtyRequest {
        term: &terminal_type,
        size,
    };
    match program {
        Program::Shell => TerminalTask::open(factory, slot, login, route, &policy, terminal)
            .await
            .map_err(OpenError::Ssh),
        Program::Zellij { binary, name, mode } => {
            let mode = match &mode {
                ZellijMode::Existing => AttachMode::Existing,
                ZellijMode::CreateIfAbsent { working_directory } => AttachMode::CreateIfAbsent {
                    working_directory: working_directory.as_deref(),
                },
            };
            Zellij::new(factory, &policy)
                .attach(
                    slot,
                    login,
                    route,
                    &binary,
                    Attach {
                        name: &name,
                        mode,
                        terminal,
                    },
                )
                .await
                .map_err(OpenError::Zellij)
        }
    }
}
