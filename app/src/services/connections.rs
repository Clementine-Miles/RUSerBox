//! Reuses authenticated SSH connections for short remote operations.
//!
//! Connections are keyed by the accounts and hops they authenticate
//! ([`RouteIdentity`]), never by credential, so a cached connection only
//! serves the same remote account through the same route. Each command runs
//! on its own channel, so commands for one identity proceed concurrently. A
//! command is retried on a fresh connection only when the reused connection
//! failed before the command was sent.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use ruserbox_ssh::{
    Connection, ConnectionFactory, ConnectionPolicy, ConnectionRoute, Error, ExecError, ExecOutput,
    Login, RouteIdentity, SessionSlot,
};

/// Distinct remote identities kept connected at once.
pub const MAX_POOLED: usize = 4;
/// Idle connections close after this long without a new operation.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

struct Pooled {
    /// Cancelling the slot closes the connection, even while it is in use.
    slot: SessionSlot,
    /// Held while connecting so one identity authenticates once.
    state: tokio::sync::Mutex<Option<Connection>>,
    last_used: Mutex<Instant>,
}

impl Pooled {
    fn touch(&self) {
        *self.last_used.lock().expect("pool clock") = Instant::now();
    }

    fn idle_for(&self) -> Duration {
        self.last_used.lock().expect("pool clock").elapsed()
    }
}

pub struct ConnectionPool {
    factory: Arc<ConnectionFactory>,
    entries: Mutex<HashMap<RouteIdentity, Arc<Pooled>>>,
    idle: Duration,
}

impl ConnectionPool {
    pub fn new(factory: Arc<ConnectionFactory>) -> Self {
        Self::with_idle_timeout(factory, IDLE_TIMEOUT)
    }

    pub fn with_idle_timeout(factory: Arc<ConnectionFactory>, idle: Duration) -> Self {
        Self {
            factory,
            entries: Mutex::new(HashMap::new()),
            idle,
        }
    }

    /// Run a short command, reusing an open connection for the same identity.
    /// The policy deadline covers connecting and execution. An unconfirmed
    /// outcome is returned to the caller and never repeated.
    pub async fn execute(
        &self,
        login: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
        command: &str,
    ) -> Result<ExecOutput, ExecError> {
        let deadline = Instant::now() + policy.timeout;
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let pooled = self.entry(route.identity(&login));
        let mut credentials = Some((login, route));
        loop {
            let (connection, fresh) = self
                .acquire(&pooled, &mut credentials, policy, remaining())
                .await?;
            let result = connection.execute(command, remaining()).await;
            Self::release_if_closed(&pooled, &connection, result.is_err()).await;
            match result {
                // The reused transport ended before a channel opened: the
                // command was never sent, so a fresh connection runs it once.
                Err(ExecError::Setup(error))
                    if !fresh && error != Error::Timeout && connection.is_closed() => {}
                result => return result,
            }
        }
    }

    /// Run several dependent commands on one pooled connection within one
    /// deadline. Nothing is retried, not even a command that was never sent:
    /// a batch that fails part-way returns that error.
    pub async fn execute_batch<T>(
        &self,
        login: Login,
        route: ConnectionRoute,
        policy: &ConnectionPolicy,
        batch: impl AsyncFnOnce(&Batch) -> Result<T, ExecError>,
    ) -> Result<T, ExecError> {
        let deadline = Instant::now() + policy.timeout;
        let pooled = self.entry(route.identity(&login));
        let mut credentials = Some((login, route));
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (connection, _) = self
            .acquire(&pooled, &mut credentials, policy, remaining)
            .await?;
        let runner = Batch {
            connection,
            deadline,
        };
        let result = batch(&runner).await;
        Self::release_if_closed(&pooled, &runner.connection, result.is_err()).await;
        result
    }

    async fn acquire(
        &self,
        pooled: &Pooled,
        credentials: &mut Option<(Login, ConnectionRoute)>,
        policy: &ConnectionPolicy,
        remaining: Duration,
    ) -> Result<(Connection, bool), ExecError> {
        let mut state = pooled.state.lock().await;
        let acquired = match state.as_ref() {
            Some(open) if !open.is_closed() && pooled.idle_for() < self.idle => {
                (open.clone(), false)
            }
            _ => {
                if let Some(stale) = state.take() {
                    stale.close();
                }
                let Some((login, route)) = credentials.take() else {
                    return Err(ExecError::Setup(Error::ChannelClosed));
                };
                let policy = ConnectionPolicy {
                    timeout: remaining,
                    ..policy.clone()
                };
                let opened = self
                    .factory
                    .connect(&pooled.slot, login, route, &policy)
                    .await
                    .map_err(ExecError::Setup)?;
                *state = Some(opened.clone());
                (opened, true)
            }
        };
        pooled.touch();
        Ok(acquired)
    }

    async fn release_if_closed(pooled: &Pooled, connection: &Connection, failed: bool) {
        if failed && connection.is_closed() {
            let mut state = pooled.state.lock().await;
            if state
                .as_ref()
                .is_some_and(|open| open.attempt_id() == connection.attempt_id())
            {
                *state = None;
            }
        }
    }

    /// Close every pooled connection, for example when the app locks.
    pub fn clear(&self) {
        let entries = std::mem::take(&mut *self.entries.lock().expect("pool lock"));
        for pooled in entries.into_values() {
            pooled.slot.cancel();
        }
    }

    /// Close every pooled connection that authenticates `profile_id` on any
    /// hop: after its credentials or trusted host keys change, or it is
    /// deleted, the next operation authenticates afresh. An operation in
    /// progress is cancelled.
    pub fn forget_profile(&self, profile_id: &str) {
        self.entries
            .lock()
            .expect("pool lock")
            .retain(|key, pooled| {
                let keep = !key.involves(profile_id);
                if !keep {
                    pooled.slot.cancel();
                }
                keep
            });
    }

    /// Identities with an open connection, for diagnostics and tests.
    pub fn open_connections(&self) -> usize {
        self.entries
            .lock()
            .expect("pool lock")
            .values()
            .filter(|pooled| {
                pooled
                    .state
                    .try_lock()
                    .is_ok_and(|state| state.as_ref().is_some_and(|open| !open.is_closed()))
            })
            .count()
    }

    fn entry(&self, key: RouteIdentity) -> Arc<Pooled> {
        let mut entries = self.entries.lock().expect("pool lock");
        if let Some(pooled) = entries.get(&key) {
            return pooled.clone();
        }
        entries.retain(|_, pooled| {
            let keep = pooled.idle_for() < self.idle;
            if !keep {
                pooled.slot.cancel();
            }
            keep
        });
        while entries.len() >= MAX_POOLED {
            // Only identities without an operation in progress are evicted.
            let Some(oldest) = entries
                .iter()
                .filter(|(_, pooled)| Arc::strong_count(pooled) == 1)
                .max_by_key(|(_, pooled)| pooled.idle_for())
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(pooled) = entries.remove(&oldest) {
                pooled.slot.cancel();
            }
        }
        let pooled = Arc::new(Pooled {
            slot: SessionSlot::default(),
            state: tokio::sync::Mutex::new(None),
            last_used: Mutex::new(Instant::now()),
        });
        entries.insert(key, pooled.clone());
        pooled
    }
}

/// One connection lent to [`ConnectionPool::execute_batch`].
pub struct Batch {
    connection: Connection,
    deadline: Instant,
}

impl Batch {
    pub async fn execute(&self, command: &str) -> Result<ExecOutput, ExecError> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        self.connection.execute(command, remaining).await
    }
}

impl Drop for ConnectionPool {
    fn drop(&mut self) {
        self.clear();
    }
}
