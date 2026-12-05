use std::sync::Arc;

use ruserbox_ssh::{ConnectionFactory, Error, HostIdentity, HostKeyPrompts, KnownHosts, PinScope};
use ruserbox_storage::{ClientStore, KnownHostEndpoint};

pub mod admin;
pub mod connections;
pub mod remote;
pub mod terminal;
pub mod workspace;
pub mod zellij;

#[cfg(any(target_os = "android", all(test, target_os = "linux")))]
pub(crate) mod forwards;
#[cfg(any(target_os = "android", all(test, target_os = "linux")))]
pub(crate) mod hosts;

#[cfg(any(target_os = "android", all(test, target_os = "linux")))]
mod preferences;

#[cfg(any(target_os = "android", all(test, target_os = "linux")))]
fn timestamp_millis() -> Result<i64, &'static str> {
    use std::time::{SystemTime, UNIX_EPOCH};

    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| i64::try_from(time.as_millis()).ok())
        .ok_or("System time is unavailable")
}

#[cfg(target_os = "android")]
pub(crate) mod backup;
#[cfg(target_os = "android")]
pub(crate) mod client;
#[cfg(target_os = "android")]
pub(crate) mod files;
#[cfg(target_os = "android")]
pub(crate) mod monitor;

struct StoredHostKeys(Arc<ClientStore>);

fn endpoint(host: &HostIdentity) -> KnownHostEndpoint<'_> {
    KnownHostEndpoint {
        profile_id: host.profile_id(),
        address: host.address(),
        port: host.port(),
    }
}

fn trust_error(err: ruserbox_storage::Error) -> Error {
    use ruserbox_storage::Error as Storage;
    match err {
        Storage::HostKeyMismatch => Error::HostKeyMismatch,
        _ => Error::TrustStorage,
    }
}

impl KnownHosts for StoredHostKeys {
    fn algorithms(&self, host: &HostIdentity) -> Result<Vec<String>, Error> {
        self.0
            .host_key_algorithms(endpoint(host))
            .map_err(trust_error)
    }
    fn lookup(&self, scope: &PinScope) -> Result<Option<Vec<u8>>, Error> {
        self.0
            .host_key(endpoint(&scope.host), &scope.algorithm)
            .map_err(trust_error)
    }
    fn remember(&self, scope: &PinScope, wire_key: &[u8]) -> Result<(), Error> {
        self.0
            .remember_host_key(endpoint(&scope.host), &scope.algorithm, wire_key)
            .map_err(trust_error)
    }
}

/// Construct the client factory only after the application unlocks its store.
pub fn connection_factory(store: Arc<ClientStore>) -> (ConnectionFactory, HostKeyPrompts) {
    ConnectionFactory::new(Arc::new(StoredHostKeys(store)))
}

#[cfg(all(test, target_os = "linux"))]
mod openssh_tests;
