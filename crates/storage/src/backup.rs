//! Additive backup of portable client records in a versioned age envelope.

use std::{
    collections::HashSet,
    io::{self, Write},
};

use redb::{
    ReadTransaction, ReadableDatabase, ReadableTable, TableDefinition, TableError, WriteTransaction,
};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::{
    ClientStore, Credential, Error, HostJump, HostProfile, MAX_SSH_ROUTE_HOPS, PortForward,
    PrivateKey, SETTINGS, Setting, db_error,
    private_keys::KEYS,
    profiles::{CREDENTIALS, FORWARDS, HOSTS, JUMPS},
    record::validate_name,
};

const HEADER: &[u8] = b"RUSerBox/portable-backup/1\n";
const APPEARANCE: &str = "appearance";
const MAX_PAYLOAD: usize = 8 * 1024 * 1024;
const MAX_RECORDS: usize = 16_384;
pub const MAX_BACKUP_FILE: usize = 12 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("backup exceeds its size or record limit")]
    Limit,
    #[error("backup format or record is invalid")]
    Format,
    #[error("backup references a record missing from the archive")]
    Reference,
    #[error("backup conflicts with an existing record")]
    Conflict,
    #[error("enter a passphrase for the backup")]
    PasswordMissing,
    #[error("the passphrase did not unlock the backup")]
    WrongPassword,
    #[error("backup encryption or authentication failed")]
    Encryption,
    #[error("backup cancelled")]
    Cancelled,
    #[error(transparent)]
    Storage(#[from] Error),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestoreSummary {
    pub hosts: usize,
    pub credentials: usize,
    pub private_keys: usize,
    pub appearance: bool,
}

// These named, versioned wire fields are independent of the stored rkyv layout.
#[derive(Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "record",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Record {
    Credential(Credential),
    PrivateKey(PrivateKey),
    Host(Box<HostProfile>),
    JumpRoute {
        owner: String,
        jumps: Vec<HostJump>,
    },
    Forward(PortForward),
    Appearance {
        toml: Zeroizing<String>,
        updated_at: i64,
    },
}

impl Record {
    fn stage(&self) -> u8 {
        match self {
            Self::Credential(_) => 0,
            Self::PrivateKey(_) => 1,
            Self::Host(_) => 2,
            Self::JumpRoute { .. } => 3,
            Self::Forward(_) => 4,
            Self::Appearance { .. } => 5,
        }
    }
}

struct Payload {
    data: Zeroizing<Vec<u8>>,
    records: usize,
}

impl Payload {
    fn append(&mut self, record: Record) -> Result<(), BackupError> {
        if self.records == MAX_RECORDS {
            return Err(BackupError::Limit);
        }
        serde_json::to_writer(&mut *self, &record).map_err(|error| {
            if error.io_error_kind() == Some(io::ErrorKind::FileTooLarge) {
                BackupError::Limit
            } else {
                BackupError::Format
            }
        })?;
        self.write_all(b"\n").map_err(|_| BackupError::Limit)?;
        self.records += 1;
        Ok(())
    }
}

impl Write for Payload {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_PAYLOAD - self.data.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.data.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ClientStore {
    /// Capture a single database snapshot and seal it off the application thread.
    /// Device keys, trust pins and device-local preferences are outside the portable archive.
    pub fn export_backup(&self, passphrase: &str) -> Result<Vec<u8>, BackupError> {
        let payload = self.backup_payload()?;
        let sealed = ruserbox_sync::backup::seal(&payload.data, passphrase).map_err(age_error)?;
        if sealed.len() > MAX_BACKUP_FILE {
            return Err(BackupError::Limit);
        }
        Ok(sealed)
    }

    fn backup_payload(&self) -> Result<Payload, BackupError> {
        let read = self.db.begin_read().map_err(db_error)?;
        // Reserve against the fixed bound so reallocations do not leave copies
        // of the plaintext records in freed allocations.
        let mut data = Zeroizing::new(Vec::with_capacity(MAX_PAYLOAD));
        data.extend_from_slice(HEADER);
        let mut payload = Payload { data, records: 0 };
        walk(&read, CREDENTIALS, |id, bytes| {
            payload.append(Record::Credential(self.open_credential(id, bytes)?))
        })?;
        walk(&read, KEYS, |id, bytes| {
            payload.append(Record::PrivateKey(self.cipher.open_private_key(id, bytes)?))
        })?;
        walk(&read, HOSTS, |id, bytes| {
            payload.append(Record::Host(Box::new(self.open_host_profile(id, bytes)?)))
        })?;
        walk(&read, JUMPS, |id, bytes| {
            payload.append(Record::JumpRoute {
                owner: id.to_owned(),
                jumps: self.open_host_jumps(id, bytes)?,
            })
        })?;
        walk(&read, FORWARDS, |id, bytes| {
            payload.append(Record::Forward(self.open_port_forward(id, bytes)?))
        })?;
        match read.open_table(SETTINGS) {
            Ok(settings) => {
                if let Some(record) = settings.get(APPEARANCE).map_err(db_error)? {
                    let setting = self.cipher.open(APPEARANCE, record.value())?;
                    payload.append(Record::Appearance {
                        toml: Zeroizing::new(setting.toml),
                        updated_at: setting.updated_at,
                    })?;
                }
            }
            Err(TableError::TableDoesNotExist(_)) => {}
            Err(error) => return Err(db_error(error).into()),
        }
        Ok(payload)
    }

    /// Authenticate the entire archive before applying it. Every record and reference
    /// is checked and the write transaction commits once. Identical records are
    /// reused, while diverging records conflict instead of being replaced.
    pub fn restore_backup(
        &self,
        sealed: &[u8],
        passphrase: &str,
        validate_appearance: impl Fn(&str) -> bool,
        cancelled: impl Fn() -> bool,
    ) -> Result<RestoreSummary, BackupError> {
        if sealed.len() > MAX_BACKUP_FILE {
            return Err(BackupError::Limit);
        }
        if cancelled() {
            return Err(BackupError::Cancelled);
        }
        let payload = ruserbox_sync::backup::open_with_limits(
            sealed,
            passphrase,
            MAX_BACKUP_FILE,
            MAX_PAYLOAD,
        )
        .map_err(age_error)?;
        self.restore_payload(&payload, validate_appearance, cancelled)
    }

    fn restore_payload(
        &self,
        payload: &[u8],
        validate_appearance: impl Fn(&str) -> bool,
        cancelled: impl Fn() -> bool,
    ) -> Result<RestoreSummary, BackupError> {
        let data = payload.strip_prefix(HEADER).ok_or(BackupError::Format)?;
        if cancelled() {
            return Err(BackupError::Cancelled);
        }
        let write = self.db.begin_write().map_err(db_error)?;
        let mut stage = 0;
        let mut imported = Imported::default();
        let mut lines = data.split(|&byte| byte == b'\n').peekable();
        for index in 0.. {
            let line = lines.next().ok_or(BackupError::Format)?;
            if line.is_empty() && lines.peek().is_none() {
                break;
            }
            if index == MAX_RECORDS {
                return Err(BackupError::Limit);
            }
            if cancelled() {
                return Err(BackupError::Cancelled);
            }
            let record: Record = serde_json::from_slice(line).map_err(|_| BackupError::Format)?;
            if record.stage() < stage {
                return Err(BackupError::Format);
            }
            stage = record.stage();
            self.restore_record(&write, &mut imported, record, &validate_appearance)?;
        }
        self.validate_imported_routes(&write, &imported, cancelled)?;
        write.commit().map_err(db_error)?;
        Ok(imported.summary)
    }

    fn restore_record(
        &self,
        write: &WriteTransaction,
        imported: &mut Imported,
        record: Record,
        validate_appearance: impl Fn(&str) -> bool,
    ) -> Result<(), BackupError> {
        match record {
            Record::Credential(credential) => {
                note(&mut imported.credentials, &credential.id)?;
                if !matches_existing(write, CREDENTIALS, &credential.id, |bytes| {
                    Ok(self.open_credential(&credential.id, bytes)? == credential)
                })? {
                    let encrypted = self.seal_credential(&credential)?;
                    insert(write, CREDENTIALS, &credential.id, &encrypted)?;
                    imported.summary.credentials += 1;
                }
            }
            Record::PrivateKey(key) => {
                note(&mut imported.keys, &key.id)?;
                if !matches_existing(write, KEYS, &key.id, |bytes| {
                    Ok(self.cipher.open_private_key(&key.id, bytes)? == key)
                })? {
                    self.put_private_key_at(write, &key)?;
                    imported.summary.private_keys += 1;
                }
            }
            Record::Host(host) => {
                imported.validate_host_references(&host)?;
                note(&mut imported.hosts, &host.id)?;
                if !matches_existing(write, HOSTS, &host.id, |bytes| {
                    Ok(self.open_host_profile(&host.id, bytes)? == *host)
                })? {
                    let encrypted = self.seal_host_profile(&host)?;
                    self.write_host_profile(write, &host, &encrypted)?;
                    imported.summary.hosts += 1;
                }
            }
            Record::JumpRoute { owner, jumps } => {
                if jumps.is_empty() || jumps.len() > MAX_SSH_ROUTE_HOPS {
                    return Err(BackupError::Format);
                }
                if !imported.hosts.contains(&owner)
                    || jumps
                        .iter()
                        .any(|jump| !imported.hosts.contains(&jump.target_id))
                {
                    return Err(BackupError::Reference);
                }
                note(&mut imported.routes, &owner)?;
                if !matches_existing(write, JUMPS, &owner, |bytes| {
                    Ok(self.open_host_jumps(&owner, bytes)? == jumps)
                })? {
                    self.write_host_jumps_at(write, &owner, &jumps)?;
                }
            }
            Record::Forward(forward) => {
                if !imported.hosts.contains(&forward.host_id) {
                    return Err(BackupError::Reference);
                }
                note(&mut imported.forwards, &forward.id)?;
                if !matches_existing(write, FORWARDS, &forward.id, |bytes| {
                    Ok(self.open_port_forward(&forward.id, bytes)? == forward)
                })? {
                    self.write_port_forward_at(write, &forward)?;
                }
            }
            Record::Appearance {
                mut toml,
                updated_at,
            } => {
                if imported.appearance || !validate_appearance(&toml) {
                    return Err(BackupError::Format);
                }
                imported.appearance = true;
                if !matches_existing(write, SETTINGS, APPEARANCE, |bytes| {
                    let current = self.cipher.open(APPEARANCE, bytes)?;
                    Ok(current.toml == *toml && current.updated_at == updated_at)
                })? {
                    let mut setting = Setting {
                        toml: std::mem::take(&mut *toml),
                        updated_at,
                    };
                    let encrypted = self.cipher.seal(APPEARANCE, &setting);
                    setting.toml.zeroize();
                    insert(write, SETTINGS, APPEARANCE, &encrypted?)?;
                    imported.summary.appearance = true;
                }
            }
        }
        Ok(())
    }

    fn validate_imported_routes(
        &self,
        write: &WriteTransaction,
        imported: &Imported,
        cancelled: impl Fn() -> bool,
    ) -> Result<(), BackupError> {
        let routes = write.open_table(JUMPS).map_err(db_error)?;
        for id in &imported.hosts {
            if cancelled() {
                return Err(BackupError::Cancelled);
            }
            let Some(route) = routes.get(id.as_str()).map_err(db_error)? else {
                continue;
            };
            if !imported.routes.contains(id) {
                // A local route for an imported identity cannot be treated as
                // equivalent to the archive's direct connection policy.
                return Err(BackupError::Conflict);
            }
            let hops = self.open_host_jumps(id, route.value())?;
            for (index, hop) in hops.iter().enumerate() {
                if let Some(other) = routes.get(hop.target_id.as_str()).map_err(db_error)? {
                    let prefix = self.open_host_jumps(&hop.target_id, other.value())?;
                    if !prefix.is_empty()
                        && !prefix
                            .iter()
                            .map(|hop| &hop.target_id)
                            .eq(hops[..index].iter().map(|hop| &hop.target_id))
                    {
                        return Err(BackupError::Reference);
                    }
                }
            }
        }
        if cancelled() {
            return Err(BackupError::Cancelled);
        }
        Ok(())
    }
}

#[derive(Default)]
struct Imported {
    credentials: HashSet<String>,
    keys: HashSet<String>,
    hosts: HashSet<String>,
    routes: HashSet<String>,
    forwards: HashSet<String>,
    appearance: bool,
    summary: RestoreSummary,
}

impl Imported {
    fn validate_host_references(&self, host: &HostProfile) -> Result<(), BackupError> {
        if host.ssh.password_id.is_some() && host.ssh.private_key_id.is_some() {
            return Err(BackupError::Format);
        }
        let missing_password = [&host.ssh.password_id, &host.monitor.password_id]
            .into_iter()
            .flatten()
            .any(|id| !self.credentials.contains(id));
        let missing_key = host
            .ssh
            .private_key_id
            .as_ref()
            .is_some_and(|id| !self.keys.contains(id));
        if missing_password || missing_key {
            return Err(BackupError::Reference);
        }
        Ok(())
    }
}

fn walk(
    read: &ReadTransaction,
    definition: TableDefinition<&str, &[u8]>,
    mut visit: impl FnMut(&str, &[u8]) -> Result<(), BackupError>,
) -> Result<(), BackupError> {
    let table = match read.open_table(definition) {
        Ok(table) => table,
        Err(TableError::TableDoesNotExist(_)) => return Ok(()),
        Err(error) => return Err(db_error(error).into()),
    };
    for entry in table.iter().map_err(db_error)? {
        let (id, record) = entry.map_err(db_error)?;
        validate_name(id.value())?;
        visit(id.value(), record.value())?;
    }
    Ok(())
}

fn note(seen: &mut HashSet<String>, id: &str) -> Result<(), BackupError> {
    validate_name(id)?;
    if !seen.insert(id.to_owned()) {
        return Err(BackupError::Format);
    }
    Ok(())
}

fn matches_existing(
    write: &WriteTransaction,
    definition: TableDefinition<&str, &[u8]>,
    id: &str,
    matches: impl FnOnce(&[u8]) -> Result<bool, Error>,
) -> Result<bool, BackupError> {
    let table = write.open_table(definition).map_err(db_error)?;
    match table.get(id).map_err(db_error)? {
        None => Ok(false),
        Some(record) if matches(record.value())? => Ok(true),
        Some(_) => Err(BackupError::Conflict),
    }
}

fn insert(
    write: &WriteTransaction,
    definition: TableDefinition<&str, &[u8]>,
    id: &str,
    record: &[u8],
) -> Result<(), BackupError> {
    write
        .open_table(definition)
        .map_err(db_error)?
        .insert(id, record)
        .map_err(db_error)?;
    Ok(())
}

fn age_error(error: ruserbox_sync::Error) -> BackupError {
    match error {
        ruserbox_sync::Error::PasswordMissing => BackupError::PasswordMissing,
        ruserbox_sync::Error::PasswordMismatch(_) => BackupError::WrongPassword,
        _ => BackupError::Encryption,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CredentialKind, MonitorSettings, SshSettings, tests::HostProvider};

    #[test]
    fn portable_backup_reuses_identical_rows_and_rolls_back_on_conflict() {
        let directory = tempfile::tempdir().unwrap();
        let source =
            ClientStore::create(&directory.path().join("source"), &HostProvider([1; 32])).unwrap();
        let destination = ClientStore::create(
            &directory.path().join("destination"),
            &HostProvider([2; 32]),
        )
        .unwrap();
        let credential = |id: &str, secret: &str| Credential {
            id: id.into(),
            kind: CredentialKind::SshPassword,
            secret: Zeroizing::new(secret.into()),
            updated_at: 1,
            rev: 1,
        };
        let mut host = HostProfile {
            id: "server".into(),
            name: "Server".into(),
            system_type: None,
            auto_connect: false,
            is_local: false,
            preferred_transport: None,
            ssh: SshSettings {
                address: Some("server.example".into()),
                password_id: Some("shared".into()),
                ..SshSettings::default()
            },
            monitor: MonitorSettings::default(),
            tags: Vec::new(),
            updated_at: 1,
            rev: 1,
        };
        source
            .create_host_profile(&host, Some(&credential("shared", "fixture")))
            .unwrap();
        let password = "fixture backup passphrase";
        let sealed = source.export_backup(password).unwrap();
        assert!(matches!(
            destination.restore_backup(&sealed, "other passphrase", |_| true, || false),
            Err(BackupError::WrongPassword)
        ));
        assert!(destination.host_profile(&host.id).unwrap().is_none());
        let first = destination
            .restore_backup(&sealed, password, |_| true, || false)
            .unwrap();
        assert_eq!(
            first,
            RestoreSummary {
                hosts: 1,
                credentials: 1,
                ..RestoreSummary::default()
            }
        );
        assert!(destination.host_profile(&host.id).unwrap() == Some(host));
        assert!(destination.credential("shared").unwrap() == Some(credential("shared", "fixture")));
        assert_eq!(
            destination
                .restore_backup(&sealed, password, |_| true, || false)
                .unwrap(),
            RestoreSummary::default()
        );

        source
            .put_credential(&credential("additional", "new fixture"))
            .unwrap();
        host = source.host_profile("server").unwrap().unwrap();
        host.rev += 1;
        source.put_host_profile(&host).unwrap();
        let changed = source.backup_payload().unwrap();
        assert!(matches!(
            destination.restore_payload(&changed.data, |_| true, || false),
            Err(BackupError::Conflict)
        ));
        assert!(destination.credential("additional").unwrap().is_none());
        assert_eq!(destination.host_profile(&host.id).unwrap().unwrap().rev, 1);
    }
}
