use std::sync::Arc;

use ruserbox_ssh::{
    ConnectionFactory, Error, HostIdentity, HostKeyPrompts, KnownHostKey, KnownHosts, PinScope,
};
use ruserbox_storage::{ClientStore, KnownHostEndpoint};

pub mod terminal;
pub mod workspace;
pub mod zellij;

#[cfg(target_os = "android")]
pub(crate) mod client;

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
        Storage::HostKeyReviewRequired => Error::HostTrustReview,
        Storage::HostTrustChanged => Error::HostTrustChanged,
        _ => Error::TrustStorage,
    }
}

impl KnownHosts for StoredHostKeys {
    fn algorithms(&self, host: &HostIdentity) -> Result<Vec<String>, Error> {
        self.0
            .host_key_algorithms(endpoint(host))
            .map_err(trust_error)
    }
    fn lookup(&self, scope: &PinScope) -> Result<Option<KnownHostKey>, Error> {
        if let Some(key) = self
            .0
            .host_key(endpoint(&scope.host), &scope.algorithm)
            .map_err(trust_error)?
        {
            return Ok(Some(KnownHostKey::PublicKey(key)));
        }
        self.0
            .imported_host_fingerprint(scope.host.profile_id(), &scope.algorithm)
            .map(|pin| pin.map(KnownHostKey::ImportedSha256))
            .map_err(trust_error)
    }
    fn remember(
        &self,
        scope: &PinScope,
        wire_key: &[u8],
        reviewed_import: Option<[u8; 32]>,
    ) -> Result<(), Error> {
        self.0
            .confirm_host_key(
                endpoint(&scope.host),
                &scope.algorithm,
                wire_key,
                reviewed_import,
            )
            .map_err(trust_error)
    }
}

/// Construct the client factory only after the application unlocks its store.
pub fn connection_factory(store: Arc<ClientStore>) -> (ConnectionFactory, HostKeyPrompts) {
    ConnectionFactory::new(Arc::new(StoredHostKeys(store)))
}

#[cfg(all(test, target_os = "linux"))]
mod openssh_tests;
