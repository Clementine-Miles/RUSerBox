use redb::{ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition, TableError};
use rkyv::rancor::Error as ArchiveError;
use std::collections::HashSet;
use zeroize::{Zeroize, Zeroizing};

use crate::{
    ClientStore, Error, db_error, private_keys,
    record::{RecordType, validate_name},
};

mod forwards;
mod jumps;
pub use forwards::PortForward;
pub use jumps::{HostJump, MAX_HOST_JUMPS};

const HOSTS: TableDefinition<&str, &[u8]> = TableDefinition::new("host_profiles");
const CREDENTIALS: TableDefinition<&str, &[u8]> = TableDefinition::new("credentials");
pub const MAX_HOST_TAGS: usize = 1024;
pub const MAX_HOST_FIELD_BYTES: usize = 256 * 1024;
const HOST: RecordType = RecordType {
    purpose: b"RUSerBox/client/host_profiles/v1",
    max_archive: MAX_HOST_FIELD_BYTES,
};
const CREDENTIAL: RecordType = RecordType {
    purpose: b"RUSerBox/client/credentials/v1",
    max_archive: 64 * 1024,
};

/// Persisted SSH configuration. Transport and authentication policies are
/// resolved by the application before dialing a profile.
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize, Default, PartialEq, Eq)]
pub struct SshSettings {
    pub address: Option<String>,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub password_id: Option<String>,
    pub private_key_id: Option<String>,
    pub key_path: Option<String>,
    pub alternate_url: Option<String>,
    pub proxy_command: Option<String>,
    pub file_transport: Option<String>,
    pub identity_agent: Option<String>,
    pub control_path: Option<String>,
    pub allow_legacy_algorithms: bool,
    pub forward_agent: bool,
    pub enabled: bool,
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize, Default, PartialEq, Eq)]
pub struct MonitorSettings {
    pub address: Option<String>,
    pub fallback_address: Option<String>,
    pub user: Option<String>,
    pub password_id: Option<String>,
    pub cert_sha256: Option<String>,
    pub allow_insecure: Option<bool>,
    pub enabled: bool,
}

/// Client repository record. Stable ID and modification metadata are supplied
/// by the caller. Historical settings can be retained for a disabled transport.
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize, PartialEq, Eq)]
pub struct HostProfile {
    pub id: String,
    pub name: String,
    pub system_type: Option<String>,
    pub auto_connect: bool,
    pub is_local: bool,
    pub preferred_transport: Option<String>,
    pub ssh: SshSettings,
    pub monitor: MonitorSettings,
    pub tags: Vec<String>,
    pub updated_at: i64,
    pub rev: i64,
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize, Clone, Copy, PartialEq, Eq)]
pub enum CredentialKind {
    SshPassword,
    MonitorPassword,
}

pub struct Credential {
    pub id: String,
    pub kind: CredentialKind,
    pub secret: Zeroizing<String>,
    pub updated_at: i64,
    pub rev: i64,
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct CredentialV1 {
    kind: CredentialKind,
    secret: String,
    updated_at: i64,
    rev: i64,
}

impl ClientStore {
    pub fn host_profile(&self, id: &str) -> Result<Option<HostProfile>, Error> {
        self.profile_record(HOSTS, id, |bytes| {
            self.cipher
                .read_archive(HOST, id.as_bytes(), bytes, |archive| {
                    let profile = rkyv::from_bytes::<HostProfile, ArchiveError>(archive)
                        .map_err(|_| Error::Archive)?;
                    if profile.id != id {
                        return Err(Error::Archive);
                    }
                    Ok(profile)
                })
        })
    }

    pub fn host_count(&self) -> Result<u64, Error> {
        self.profile_record_count(HOSTS)
    }

    pub fn credential_count(&self) -> Result<u64, Error> {
        self.profile_record_count(CREDENTIALS)
    }

    fn profile_record_count(&self, definition: TableDefinition<&str, &[u8]>) -> Result<u64, Error> {
        let read = self.db.begin_read().map_err(db_error)?;
        match read.open_table(definition) {
            Ok(table) => table.len().map_err(db_error),
            Err(TableError::TableDoesNotExist(_)) => Ok(0),
            Err(error) => Err(db_error(error)),
        }
    }

    pub fn credential(&self, id: &str) -> Result<Option<Credential>, Error> {
        self.profile_record(CREDENTIALS, id, |bytes| self.open_credential(id, bytes))
    }

    fn profile_record<T>(
        &self,
        definition: TableDefinition<&str, &[u8]>,
        id: &str,
        decode: impl FnOnce(&[u8]) -> Result<T, Error>,
    ) -> Result<Option<T>, Error> {
        validate_name(id)?;
        let read = self.db.begin_read().map_err(db_error)?;
        let table = match read.open_table(definition) {
            Ok(table) => table,
            Err(TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(error) => return Err(db_error(error)),
        };
        let value = table.get(id).map_err(db_error)?;
        value.map(|record| decode(record.value())).transpose()
    }

    fn open_credential(&self, id: &str, bytes: &[u8]) -> Result<Credential, Error> {
        self.cipher
            .read_archive(CREDENTIAL, id.as_bytes(), bytes, |archive| {
                let record = rkyv::from_bytes::<CredentialV1, ArchiveError>(archive)
                    .map_err(|_| Error::Archive)?;
                Ok(Credential {
                    id: id.to_owned(),
                    kind: record.kind,
                    secret: Zeroizing::new(record.secret),
                    updated_at: record.updated_at,
                    rev: record.rev,
                })
            })
    }

    /// A reusable password keeps its kind across updates so all referring
    /// profiles continue to point to the same type of authentication.
    pub fn put_credential(&self, credential: &Credential) -> Result<(), Error> {
        let id = &credential.id;
        validate_name(id)?;
        if credential.secret.len() > CREDENTIAL.max_archive - 128 {
            return Err(Error::Bounds);
        }
        let mut value = CredentialV1 {
            kind: credential.kind,
            secret: credential.secret.to_string(),
            updated_at: credential.updated_at,
            rev: credential.rev,
        };
        let archive = rkyv::to_bytes::<ArchiveError>(&value);
        value.secret.zeroize();
        let record = self.cipher.seal_archive(
            CREDENTIAL,
            id.as_bytes(),
            archive.map_err(|_| Error::Archive)?,
        )?;
        let write = self.db.begin_write().map_err(db_error)?;
        {
            let mut table = write.open_table(CREDENTIALS).map_err(db_error)?;
            if let Some(previous) = table.get(id.as_str()).map_err(db_error)?
                && self.open_credential(id, previous.value())?.kind != credential.kind
            {
                return Err(Error::CredentialKind);
            }
            table
                .insert(id.as_str(), record.as_slice())
                .map_err(db_error)?;
        }
        write.commit().map_err(db_error)
    }

    /// Store the host and its tags together. Referenced keys and passwords are
    /// checked in the same write transaction as the host.
    pub fn put_host_profile(&self, host: &HostProfile) -> Result<(), Error> {
        let id = host.id.as_str();
        validate_name(id)?;
        if host.ssh.address.is_none() && host.monitor.address.is_none() && !host.is_local {
            return Err(Error::HostTransport);
        }
        if host.ssh.port == Some(0) {
            return Err(Error::HostPort);
        }
        if host.tags.len() > MAX_HOST_TAGS {
            return Err(Error::Bounds);
        }
        let values = [
            Some(&host.id),
            Some(&host.name),
            host.system_type.as_ref(),
            host.preferred_transport.as_ref(),
            host.ssh.address.as_ref(),
            host.ssh.user.as_ref(),
            host.ssh.password_id.as_ref(),
            host.ssh.private_key_id.as_ref(),
            host.ssh.key_path.as_ref(),
            host.ssh.alternate_url.as_ref(),
            host.ssh.proxy_command.as_ref(),
            host.ssh.file_transport.as_ref(),
            host.ssh.identity_agent.as_ref(),
            host.ssh.control_path.as_ref(),
            host.monitor.address.as_ref(),
            host.monitor.fallback_address.as_ref(),
            host.monitor.user.as_ref(),
            host.monitor.password_id.as_ref(),
            host.monitor.cert_sha256.as_ref(),
        ];
        let bytes = values
            .into_iter()
            .flatten()
            .chain(&host.tags)
            .fold(0usize, |sum, value| sum.saturating_add(value.len()));
        if bytes > HOST.max_archive {
            return Err(Error::Bounds);
        }
        let mut tags = HashSet::new();
        if host.tags.iter().any(|tag| !tags.insert(tag)) {
            return Err(Error::HostTags);
        }
        let archive = rkyv::to_bytes::<ArchiveError>(host).map_err(|_| Error::Archive)?;
        let record = self.cipher.seal_archive(HOST, id.as_bytes(), archive)?;
        let write = self.db.begin_write().map_err(db_error)?;
        {
            let credentials = write.open_table(CREDENTIALS).map_err(db_error)?;
            for (password, kind) in [
                (host.ssh.password_id.as_deref(), CredentialKind::SshPassword),
                (
                    host.monitor.password_id.as_deref(),
                    CredentialKind::MonitorPassword,
                ),
            ] {
                if let Some(password) = password {
                    validate_name(password)?;
                    let found = credentials
                        .get(password)
                        .map_err(db_error)?
                        .ok_or(Error::CredentialReference)?;
                    if self.open_credential(password, found.value())?.kind != kind {
                        return Err(Error::CredentialReference);
                    }
                }
            }
            if let Some(key) = host.ssh.private_key_id.as_deref() {
                validate_name(key)?;
                let keys = write.open_table(private_keys::KEYS).map_err(db_error)?;
                if keys.get(key).map_err(db_error)?.is_none() {
                    return Err(Error::CredentialReference);
                }
            }
            write
                .open_table(HOSTS)
                .map_err(db_error)?
                .insert(id, record.as_slice())
                .map_err(db_error)?;
        }
        write.commit().map_err(db_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::HostProvider;

    fn host(id: &str) -> HostProfile {
        HostProfile {
            id: id.into(),
            name: "Test host".into(),
            system_type: Some("windows".into()),
            auto_connect: false,
            is_local: false,
            preferred_transport: Some("ssh".into()),
            ssh: SshSettings {
                address: Some("example.test".into()),
                password_id: Some("shared".into()),
                ..Default::default()
            },
            monitor: MonitorSettings::default(),
            tags: vec!["示例".into()],
            updated_at: 178,
            rev: 3,
        }
    }

    #[test]
    fn host_references_committed_credentials_without_activating_legacy_policies() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.redb");
        let provider = HostProvider([7; 32]);
        let store = ClientStore::create(&path, &provider).unwrap();
        assert_eq!(store.host_count().unwrap(), 0);
        assert!(matches!(
            store.put_host_profile(&host("a")),
            Err(Error::CredentialReference)
        ));
        assert_eq!(store.host_count().unwrap(), 0);
        let mut credential = Credential {
            id: "shared".into(),
            kind: CredentialKind::SshPassword,
            secret: Zeroizing::new("test secret bytes".into()),
            updated_at: 175,
            rev: 2,
        };
        store.put_credential(&credential).unwrap();
        store.put_host_profile(&host("a")).unwrap();
        store.put_host_profile(&host("b")).unwrap();
        store.put_host_profile(&host("a")).unwrap();
        credential.kind = CredentialKind::MonitorPassword;
        assert!(matches!(
            store.put_credential(&credential),
            Err(Error::CredentialKind)
        ));
        let mut invalid = host("c");
        invalid.ssh.private_key_id = Some("missing".into());
        assert!(matches!(
            store.put_host_profile(&invalid),
            Err(Error::CredentialReference)
        ));
        drop(store);
        let reopened = ClientStore::open(&path, &provider).unwrap();
        assert_eq!(reopened.host_count().unwrap(), 2);
        assert_eq!(reopened.credential_count().unwrap(), 1);
        for id in ["a", "b"] {
            assert!(reopened.host_profile(id).unwrap().unwrap() == host(id));
        }
        let stored = reopened.credential("shared").unwrap().unwrap();
        assert!(stored.kind == CredentialKind::SshPassword);
        assert_eq!(
            (stored.secret.as_str(), stored.updated_at, stored.rev),
            ("test secret bytes", 175, 2)
        );
    }

    #[test]
    fn jump_relationships_preserve_order_and_require_existing_targets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.redb");
        let provider = HostProvider([8; 32]);
        let store = ClientStore::create(&path, &provider).unwrap();
        let profile = |id: &str| {
            let mut profile = host(id);
            profile.ssh.password_id = None;
            profile
        };
        let jump = |ordinal, target: &str| HostJump {
            ordinal,
            target_id: target.to_owned(),
        };
        let jumps = [jump(-2, "b"), jump(5, "a"), jump(9, "b")];
        store.put_host_profile(&profile("a")).unwrap();
        assert!(store.host_jumps("a").unwrap().is_empty());
        assert!(matches!(
            store.import_host_jumps("a", &jumps),
            Err(Error::HostJumpReference)
        ));
        assert!(store.host_jumps("a").unwrap().is_empty());
        store.put_host_profile(&profile("b")).unwrap();
        store.import_host_jumps("a", &jumps).unwrap();
        assert!(matches!(
            store.import_host_jumps("a", &[jump(1, "b"), jump(2, "missing")]),
            Err(Error::HostJumpReference)
        ));
        assert!(matches!(
            store.import_host_jumps("a", &[jump(1, "b"), jump(1, "a")]),
            Err(Error::HostJumpOrder)
        ));
        assert!(matches!(
            store.import_host_jumps("missing", &[]),
            Err(Error::HostJumpReference)
        ));
        store.put_host_profile(&profile("a")).unwrap();
        drop(store);
        let store = ClientStore::open(&path, &provider).unwrap();
        assert_eq!(store.host_jumps("a").unwrap(), jumps);
        assert!(store.host_jumps("b").unwrap().is_empty());
        assert!(store.host_profile("a").unwrap().unwrap() == profile("a"));
        store.import_host_jumps("a", &[]).unwrap();
        assert!(store.host_jumps("a").unwrap().is_empty());
    }

    #[test]
    fn port_forward_import_preserves_host_relationship_and_exact_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.redb");
        let provider = HostProvider([11; 32]);
        let store = ClientStore::create(&path, &provider).unwrap();
        let mut forward = PortForward {
            id: "stable-forward-id".into(),
            host_id: "host-a".into(),
            name: "转发".into(),
            kind: "dynamic".into(),
            local_host: None,
            local_port: 0,
            remote_host: Some("".into()),
            remote_port: None,
            updated_at: 1_700_000_000_123,
            rev: 13,
        };
        assert_eq!(store.port_forward_count().unwrap(), 0);
        assert!(matches!(
            store.import_port_forward(&forward),
            Err(Error::PortForwardHost)
        ));
        let mut owner = host("host-a");
        owner.ssh.password_id = None;
        store.put_host_profile(&owner).unwrap();
        store.import_port_forward(&forward).unwrap();
        store.import_port_forward(&forward).unwrap();
        let kind = std::mem::replace(&mut forward.kind, "unsupported".into());
        assert!(matches!(
            store.import_port_forward(&forward),
            Err(Error::PortForwardKind)
        ));
        forward.kind = kind;
        let host_id = std::mem::replace(&mut forward.host_id, "missing".into());
        assert!(matches!(
            store.import_port_forward(&forward),
            Err(Error::PortForwardHost)
        ));
        forward.host_id = host_id;
        drop(store);

        let store = ClientStore::open(&path, &provider).unwrap();
        assert_eq!(store.port_forward_count().unwrap(), 1);
        assert_eq!(store.port_forward(&forward.id).unwrap(), Some(forward));
        assert!(store.host_profile(&owner.id).unwrap().unwrap() == owner);
    }
}
