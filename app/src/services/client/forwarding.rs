//! Local-forward listeners started from saved machines.
//!
//! Each listener owns its verified SSH connection and session slot. Stopping
//! it or closing the app releases the loopback port and the transport.

use ruserbox_ssh::{
    ConnectionPolicy, LocalForward, LocalForwardConfig, LocalForwardError, SessionSlot,
};
use tokio::{sync::oneshot, task::JoinHandle};
use zeroize::Zeroizing;

use super::{Client, Work};
use crate::services::{forwards::ForwardRule, hosts::ResolvedLogin, hosts::SavedHost};

/// Listeners running at once across all machines.
pub(crate) const MAX_ACTIVE_FORWARDS: usize = 4;

type Started = Result<(SessionSlot, LocalForward), String>;

pub(super) enum ActiveForward {
    Starting {
        result: oneshot::Receiver<Started>,
        task: JoinHandle<()>,
    },
    Listening {
        // Dropping the slot closes the transport, so it lives with the listener.
        _slot: SessionSlot,
        forward: LocalForward,
    },
}

impl Drop for ActiveForward {
    fn drop(&mut self) {
        if let Self::Starting { task, .. } = self {
            task.abort();
        }
    }
}

impl Client {
    pub fn add_forward(&mut self, rule: ForwardRule) -> bool {
        self.submit(Work::AddForward(rule))
    }

    pub fn delete_forward(&mut self, host_id: String, id: String) -> bool {
        self.stop_forward(&id);
        self.submit(Work::DeleteForward(host_id, id))
    }

    pub fn start_forward(
        &mut self,
        host: SavedHost,
        entered: Option<Zeroizing<String>>,
        rule: ForwardRule,
    ) -> bool {
        if self.active_forwards.contains_key(&rule.id) {
            return false;
        }
        if self.active_forwards.len() >= MAX_ACTIVE_FORWARDS {
            self.error = Some(format!(
                "Stop a forward first; at most {MAX_ACTIVE_FORWARDS} run at once"
            ));
            return false;
        }
        self.submit(Work::ResolveForward(host, entered, rule))
    }

    pub fn stop_forward(&mut self, id: &str) {
        self.active_forwards.remove(id);
    }

    pub fn forward_status(&self, id: &str) -> Option<String> {
        Some(match self.active_forwards.get(id)? {
            ActiveForward::Starting { .. } => "Starting…".into(),
            ActiveForward::Listening { forward, .. } => {
                format!("Listening on {}", forward.local_addr())
            }
        })
    }

    pub(super) fn open_forward(&mut self, rule: ForwardRule, login: ResolvedLogin) {
        let Some(factory) = self.workspace.as_ref().map(|w| w.connection_factory()) else {
            self.error = Some("Client storage is locked".into());
            return;
        };
        let (send, result) = oneshot::channel();
        let repaint = self.repaint.clone();
        let bind = rule.bind();
        let task = self.executor.spawn(async move {
            let slot = SessionSlot::default();
            let opened = factory
                .open_local_forward(
                    &slot,
                    login.login,
                    login.route,
                    &ConnectionPolicy::default(),
                    LocalForwardConfig {
                        bind,
                        destination_host: &rule.destination,
                        destination_port: rule.destination_port,
                        max_connections: 8,
                    },
                )
                .await
                .map(|forward| (slot, forward))
                .map_err(forward_error);
            if send.send(opened).is_ok() {
                repaint.signal();
            }
        });
        self.active_forwards
            .insert(rule.id.clone(), ActiveForward::Starting { result, task });
    }

    /// Promote started listeners and drop ones whose transport ended.
    pub(super) fn poll_forwards(&mut self) {
        let mut failures = Vec::new();
        self.active_forwards.retain(|_, active| match active {
            ActiveForward::Starting { result, .. } => match result.try_recv() {
                Ok(Ok((slot, forward))) => {
                    *active = ActiveForward::Listening {
                        _slot: slot,
                        forward,
                    };
                    true
                }
                Ok(Err(error)) => {
                    failures.push(error);
                    false
                }
                Err(oneshot::error::TryRecvError::Empty) => true,
                Err(oneshot::error::TryRecvError::Closed) => false,
            },
            ActiveForward::Listening { forward, .. } => {
                if forward.is_finished() {
                    failures.push("A port forward stopped because its SSH connection ended".into());
                }
                !forward.is_finished()
            }
        });
        if let Some(error) = failures.pop() {
            self.error = Some(error);
        }
    }
}

fn forward_error(error: LocalForwardError) -> String {
    match error {
        LocalForwardError::Bind(error) => format!("Could not listen on the local port: {error}"),
        LocalForwardError::Ssh(error) => format!("SSH: {error}"),
        error => error.to_string(),
    }
}
