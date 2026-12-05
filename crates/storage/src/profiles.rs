use redb::{
    ReadTransaction, ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition,
    TableError, WriteTransaction,
};
use rkyv::rancor::Error as ArchiveError;
use std::{collections::HashSet, ops::Bound};
use zeroize::{Zeroize, Zeroizing};

use crate::{
    ClientStore, Error, PrivateKey, db_error, private_keys,
    record::{RecordType, validate_name},
};

mod edit;
mod forwards;
mod jumps;
mod passwords;
mod sessions;
pub use edit::{HostEdit, HostRemoval, MAX_HOST_SCAN};
pub(crate) use forwards::FORWARDS;
pub use forwards::{MAX_PORT_FORWARDS_PER_HOST, PortForward};
pub(crate) use jumps::JUMPS;
pub use jumps::{HostJump, MAX_HOST_JUMPS};
pub use sessions::{MAX_ZELLIJ_SESSIONS_PER_HOST, ZellijSession};

pub(crate) const HOSTS: TableDefinition<&str, &[u8]> = TableDefinition::new("host_profiles");
pub(crate) const CREDENTIALS: TableDefinition<&str, &[u8]> = TableDefinition::new("credentials");
pub const MAX_HOST_TAGS: usize = 1024;
pub const MAX_HOST_FIELD_BYTES: usize = 256 * 1024;
pub const MAX_HOST_PROFILE_PAGE_SIZE: usize = 32;
pub const MAX_SSH_ROUTE_HOPS: usize = 8;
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
#[derive(
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    Clone,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(deny_unknown_fields)]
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

#[derive(
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    Clone,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(deny_unknown_fields)]
pub struct MonitorSettings {
    pub address: Option<String>,
    pub fallback_address: Option<String>,
    pub user: Option<String>,
    pub password_id: Option<String>,
    pub cert_sha256: Option<String>,
    pub allow_insecure: Option<bool>,
    pub enabled: bool,
}

/// Client repository record. The caller supplies its stable ID and
/// modification metadata. Disabled transports can retain their settings.
#[derive(
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    Clone,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(deny_unknown_fields)]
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

#[derive(
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    Clone,
    Copy,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum CredentialKind {
    SshPassword,
    MonitorPassword,
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    pub id: String,
    pub kind: CredentialKind,
    pub secret: Zeroizing<String>,
    pub updated_at: i64,
    pub rev: i64,
}

pub enum StoredSshCredential {
    Password(Credential),
    Key(PrivateKey),
}

pub struct SshLoginProfile {
    pub host: HostProfile,
    pub credential: Option<StoredSshCredential>,
}

pub struct SshRouteProfile {
    pub target: SshLoginProfile,
    pub jumps: Vec<SshLoginProfile>,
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
        self.profile_record(HOSTS, id, |bytes| self.open_host_profile(id, bytes))
    }

    /// Read every hop, its policy and its credential from the same redb snapshot.
    pub fn ssh_route_profile(
        &self,
        id: &str,
        revision: i64,
        read_target_password: bool,
    ) -> Result<SshRouteProfile, Error> {
        let read = self.db.begin_read().map_err(db_error)?;
        let host = self.host_at(&read, id)?;
        if host.rev != revision {
            return Err(Error::HostRevisionChanged);
        }
        let route = self.host_jumps_at(&read, id)?;
        if route.len() > MAX_SSH_ROUTE_HOPS {
            return Err(Error::HostJumpLimit);
        }
        let mut seen = HashSet::from([id]);
        let mut jumps = Vec::with_capacity(route.len());
        for (index, jump) in route.iter().enumerate() {
            let jump_id = jump.target_id.as_str();
            if !seen.insert(jump_id) {
                return Err(Error::HostJumpCycle);
            }
            let required = self.host_jumps_at(&read, jump_id)?;
            if !required.is_empty()
                && !required
                    .iter()
                    .map(|next| &next.target_id)
                    .eq(route[..index].iter().map(|next| &next.target_id))
            {
                return Err(Error::HostJumpPrefix);
            }
            let hop = self.host_at(&read, jump_id)?;
            jumps.push(self.ssh_login_at(&read, hop, true)?);
        }
        let target = self.ssh_login_at(&read, host, read_target_password)?;
        Ok(SshRouteProfile { target, jumps })
    }

    fn host_at(&self, read: &ReadTransaction, id: &str) -> Result<HostProfile, Error> {
        profile_record_at(read, HOSTS, id, |bytes| self.open_host_profile(id, bytes))?
            .ok_or(Error::HostMissing)
    }

    fn ssh_login_at(
        &self,
        read: &ReadTransaction,
        host: HostProfile,
        read_password: bool,
    ) -> Result<SshLoginProfile, Error> {
        let credential = match (&host.ssh.private_key_id, &host.ssh.password_id) {
            (Some(_), Some(_)) => return Err(Error::CredentialReference),
            (Some(id), None) => Some(StoredSshCredential::Key(
                profile_record_at(read, private_keys::KEYS, id, |bytes| {
                    self.cipher.open_private_key(id, bytes)
                })?
                .ok_or(Error::CredentialReference)?,
            )),
            (None, Some(id)) if read_password => Some(StoredSshCredential::Password(
                profile_record_at(read, CREDENTIALS, id, |bytes| {
                    self.open_credential(id, bytes)
                })?
                .filter(|credential| credential.kind == CredentialKind::SshPassword)
                .ok_or(Error::CredentialReference)?,
            )),
            _ => None,
        };
        Ok(SshLoginProfile { host, credential })
    }

    pub(crate) fn open_host_profile(&self, id: &str, bytes: &[u8]) -> Result<HostProfile, Error> {
        self.cipher
            .read_archive(HOST, id.as_bytes(), bytes, |archive| {
                let profile = rkyv::from_bytes::<HostProfile, ArchiveError>(archive)
                    .map_err(|_| Error::Archive)?;
                if profile.id != id {
                    return Err(Error::Archive);
                }
                Ok(profile)
            })
    }

    /// Return a bounded page in ascending stable-ID order. Use the last ID
    /// as the exclusive cursor when requesting the next page.
    pub fn list_host_profiles(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<HostProfile>, Error> {
        if !(1..=MAX_HOST_PROFILE_PAGE_SIZE).contains(&limit) {
            return Err(Error::Bounds);
        }
        if let Some(id) = after {
            validate_name(id)?;
        }
        let read = self.db.begin_read().map_err(db_error)?;
        let table = match read.open_table(HOSTS) {
            Ok(table) => table,
            Err(TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(error) => return Err(db_error(error)),
        };
        let start = after.map_or(Bound::Unbounded, Bound::Excluded);
        table
            .range((start, Bound::Unbounded))
            .map_err(db_error)?
            .take(limit)
            .map(|entry| {
                let (id, record) = entry.map_err(db_error)?;
                validate_name(id.value())?;
                self.open_host_profile(id.value(), record.value())
            })
            .collect()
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
        let read = self.db.begin_read().map_err(db_error)?;
        profile_record_at(&read, definition, id, decode)
    }

    pub(crate) fn open_credential(&self, id: &str, bytes: &[u8]) -> Result<Credential, Error> {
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

    pub(crate) fn seal_credential(&self, credential: &Credential) -> Result<Vec<u8>, Error> {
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
        self.cipher.seal_archive(
            CREDENTIAL,
            id.as_bytes(),
            archive.map_err(|_| Error::Archive)?,
        )
    }

    /// A reusable password keeps its kind across updates so all referring
    /// profiles continue to point to the same type of authentication.
    pub fn put_credential(&self, credential: &Credential) -> Result<(), Error> {
        let id = credential.id.as_str();
        let record = self.seal_credential(credential)?;
        let write = self.db.begin_write().map_err(db_error)?;
        {
            let mut table = write.open_table(CREDENTIALS).map_err(db_error)?;
            if let Some(previous) = table.get(id).map_err(db_error)?
                && self.open_credential(id, previous.value())?.kind != credential.kind
            {
                return Err(Error::CredentialKind);
            }
            table.insert(id, record.as_slice()).map_err(db_error)?;
        }
        write.commit().map_err(db_error)
    }

    /// Store the host and its tags together. Referenced keys and passwords are
    /// checked in the same write transaction as the host.
    pub fn put_host_profile(&self, host: &HostProfile) -> Result<(), Error> {
        let record = self.seal_host_profile(host)?;
        let write = self.db.begin_write().map_err(db_error)?;
        self.write_host_profile(&write, host, &record)?;
        write.commit().map_err(db_error)
    }

    /// Create a host and its optional new password credential atomically.
    /// To reference an existing reusable credential, supply its ID in the
    /// host and pass `None` as the credential argument.
    pub fn create_host_profile(
        &self,
        host: &HostProfile,
        credential: Option<&Credential>,
    ) -> Result<(), Error> {
        self.create_host_profile_with_route(host, credential, None, &[])
    }

    /// Create the machine, its new credentials and its route in one transaction.
    pub fn create_host_profile_with_route(
        &self,
        host: &HostProfile,
        credential: Option<&Credential>,
        private_key: Option<&PrivateKey>,
        jumps: &[HostJump],
    ) -> Result<(), Error> {
        if jumps.len() > MAX_SSH_ROUTE_HOPS {
            return Err(Error::HostJumpLimit);
        }
        let record = self.seal_host_profile(host)?;
        let new_credential = credential
            .map(|credential| {
                let reference = match credential.kind {
                    CredentialKind::SshPassword => &host.ssh.password_id,
                    CredentialKind::MonitorPassword => &host.monitor.password_id,
                };
                if reference.as_ref() != Some(&credential.id) {
                    return Err(Error::CredentialReference);
                }
                self.seal_credential(credential)
                    .map(|record| (credential.id.as_str(), record))
            })
            .transpose()?;
        let write = self.db.begin_write().map_err(db_error)?;
        if write
            .open_table(HOSTS)
            .map_err(db_error)?
            .get(host.id.as_str())
            .map_err(db_error)?
            .is_some()
        {
            return Err(Error::HostAlreadyExists);
        }
        if let Some((id, record)) = new_credential {
            let mut credentials = write.open_table(CREDENTIALS).map_err(db_error)?;
            if credentials.get(id).map_err(db_error)?.is_some() {
                return Err(Error::CredentialAlreadyExists);
            }
            credentials
                .insert(id, record.as_slice())
                .map_err(db_error)?;
        }
        if let Some(key) = private_key {
            if host.ssh.private_key_id.as_ref() != Some(&key.id) || host.ssh.password_id.is_some() {
                return Err(Error::CredentialReference);
            }
            if write
                .open_table(private_keys::KEYS)
                .map_err(db_error)?
                .get(key.id.as_str())
                .map_err(db_error)?
                .is_some()
            {
                return Err(Error::CredentialAlreadyExists);
            }
            self.put_private_key_at(&write, key)?;
        }
        self.write_host_profile(&write, host, &record)?;
        if !jumps.is_empty() {
            self.write_host_jumps_at(&write, &host.id, jumps)?;
        }
        write.commit().map_err(db_error)
    }

    pub(crate) fn seal_host_profile(&self, host: &HostProfile) -> Result<Vec<u8>, Error> {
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
        self.cipher.seal_archive(HOST, id.as_bytes(), archive)
    }

    pub(crate) fn write_host_profile(
        &self,
        write: &WriteTransaction,
        host: &HostProfile,
        record: &[u8],
    ) -> Result<(), Error> {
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
        }
        write
            .open_table(HOSTS)
            .map_err(db_error)?
            .insert(host.id.as_str(), record)
            .map_err(db_error)?;
        Ok(())
    }
}

fn profile_record_at<T>(
    read: &ReadTransaction,
    definition: TableDefinition<&str, &[u8]>,
    id: &str,
    decode: impl FnOnce(&[u8]) -> Result<T, Error>,
) -> Result<Option<T>, Error> {
    validate_name(id)?;
    let table = match read.open_table(definition) {
        Ok(table) => table,
        Err(TableError::TableDoesNotExist(_)) => return Ok(None),
        Err(error) => return Err(db_error(error)),
    };
    let value = table.get(id).map_err(db_error)?;
    value.map(|record| decode(record.value())).transpose()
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
    fn forgetting_a_password_reclaims_only_the_last_reference() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.redb");
        let provider = HostProvider([17; 32]);
        let store = ClientStore::create(&path, &provider).unwrap();
        let credential = Credential {
            id: "shared".into(),
            kind: CredentialKind::SshPassword,
            secret: Zeroizing::new("retained fixture credential".into()),
            updated_at: 170,
            rev: 1,
        };
        store
            .create_host_profile(&host("a"), Some(&credential))
            .unwrap();
        store.create_host_profile(&host("b"), None).unwrap();
        let a = store.forget_ssh_password("a", 3, 201).unwrap();
        assert_eq!((a.id.as_str(), a.rev, a.updated_at), ("a", 4, 201));
        assert!(a.ssh.password_id.is_none());
        assert!(matches!(
            store.forget_ssh_password("a", 3, 202),
            Err(Error::HostRevisionChanged)
        ));
        assert!(store.credential("shared").unwrap().is_some());
        assert_eq!(
            store
                .host_profile("b")
                .unwrap()
                .unwrap()
                .ssh
                .password_id
                .as_deref(),
            Some("shared")
        );
        assert_eq!(
            store.forget_ssh_password("a", 4, 300).unwrap().updated_at,
            201
        );

        store.forget_ssh_password("b", 3, 210).unwrap();
        drop(store);
        let reopened = ClientStore::open(&path, &provider).unwrap();
        assert!(reopened.credential("shared").unwrap().is_none());
        for id in ["a", "b"] {
            let host = reopened.host_profile(id).unwrap().unwrap();
            assert!(host.ssh.password_id.is_none());
            assert_eq!(host.rev, 4);
        }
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
        let jumps = [jump(-2, "b"), jump(5, "c")];
        store.put_host_profile(&profile("a")).unwrap();
        assert!(store.host_jumps("a").unwrap().is_empty());
        assert!(matches!(
            store.import_host_jumps("a", &jumps),
            Err(Error::HostJumpReference)
        ));
        assert!(store.host_jumps("a").unwrap().is_empty());
        store.put_host_profile(&profile("b")).unwrap();
        store.put_host_profile(&profile("c")).unwrap();
        store.import_host_jumps("a", &jumps).unwrap();
        assert!(matches!(
            store.import_host_jumps("a", &[jump(1, "b"), jump(2, "a")]),
            Err(Error::HostJumpCycle)
        ));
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

    #[test]
    fn creating_a_host_and_password_commits_both_or_neither() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.redb");
        let provider = HostProvider([12; 32]);
        let store = ClientStore::create(&path, &provider).unwrap();
        let mut credential = Credential {
            id: "shared".into(),
            kind: CredentialKind::SshPassword,
            secret: Zeroizing::new("test password".into()),
            updated_at: 100,
            rev: 1,
        };
        let mut profile = host("first");
        profile.ssh.private_key_id = Some("missing-key".into());
        assert!(matches!(
            store.create_host_profile(&profile, Some(&credential)),
            Err(Error::CredentialReference)
        ));
        assert!(store.credential("shared").unwrap().is_none());
        assert!(store.host_profile("first").unwrap().is_none());

        profile.ssh.private_key_id = None;
        store
            .create_host_profile(&profile, Some(&credential))
            .unwrap();
        assert!(matches!(
            store.create_host_profile(&host("second"), Some(&credential)),
            Err(Error::CredentialAlreadyExists)
        ));
        assert!(store.host_profile("second").unwrap().is_none());
        store.create_host_profile(&host("second"), None).unwrap();

        credential.id = "new-unused-credential".into();
        profile.ssh.password_id = Some(credential.id.clone());
        assert!(matches!(
            store.create_host_profile(&profile, Some(&credential)),
            Err(Error::HostAlreadyExists)
        ));
        assert!(store.credential(&credential.id).unwrap().is_none());
        drop(store);

        let store = ClientStore::open(&path, &provider).unwrap();
        assert_eq!(store.host_count().unwrap(), 2);
        assert_eq!(store.credential_count().unwrap(), 1);
        assert!(store.host_profile("first").unwrap().unwrap() == host("first"));
        assert!(store.host_profile("second").unwrap().unwrap() == host("second"));
        assert!(store.credential("shared").unwrap().unwrap().secret.as_str() == "test password");
    }

    #[test]
    fn list_host_profiles_pages_by_stable_id_and_authenticates_each_row() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.redb");
        let store = ClientStore::create(&path, &HostProvider([13; 32])).unwrap();
        assert!(store.list_host_profiles(None, 2).unwrap().is_empty());
        for (id, name) in [("c", "alpha"), ("a", "charlie"), ("b", "bravo")] {
            let mut profile = host(id);
            profile.ssh.password_id = None;
            profile.name = name.into();
            store.create_host_profile(&profile, None).unwrap();
        }
        let first = store.list_host_profiles(None, 2).unwrap();
        assert_eq!(
            first
                .iter()
                .map(|profile| profile.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        let next = store.list_host_profiles(Some(&first[1].id), 2).unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].id, "c");
        assert!(store.list_host_profiles(Some("c"), 1).unwrap().is_empty());
        for invalid_limit in [0, MAX_HOST_PROFILE_PAGE_SIZE + 1] {
            assert!(matches!(
                store.list_host_profiles(None, invalid_limit),
                Err(Error::Bounds)
            ));
        }

        let write = store.db.begin_write().unwrap();
        {
            let mut table = write.open_table(HOSTS).unwrap();
            let record = table.get("a").unwrap().unwrap().value().to_vec();
            table.insert("f", record.as_slice()).unwrap();
        }
        write.commit().unwrap();
        assert!(matches!(
            store.list_host_profiles(Some("c"), 2),
            Err(Error::Authentication)
        ));
    }
}
