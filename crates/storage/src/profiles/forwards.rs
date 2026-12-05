use redb::{ReadableDatabase, ReadableTable, TableDefinition, TableError, WriteTransaction};
use rkyv::rancor::Error as ArchiveError;

use super::HOSTS;
use crate::{
    ClientStore, Error, db_error,
    record::{RecordType, validate_name},
};

pub(crate) const FORWARDS: TableDefinition<&str, &[u8]> = TableDefinition::new("port_forwards");
const FORWARD: RecordType = RecordType {
    purpose: b"RUSerBox/client/port_forwards/v1",
    max_archive: 64 * 1024,
};

/// Stored forwarding configuration. Ports retain the source signed integers
/// so the connection service can validate bind and destination policies before use.
#[derive(
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    Clone,
    Debug,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(deny_unknown_fields)]
pub struct PortForward {
    pub id: String,
    pub host_id: String,
    pub name: String,
    pub kind: String,
    pub local_host: Option<String>,
    pub local_port: i64,
    pub remote_host: Option<String>,
    pub remote_port: Option<i64>,
    pub updated_at: i64,
    pub rev: i64,
}

impl ClientStore {
    pub fn port_forward(&self, id: &str) -> Result<Option<PortForward>, Error> {
        self.profile_record(FORWARDS, id, |record| self.open_port_forward(id, record))
    }

    pub(crate) fn open_port_forward(&self, id: &str, record: &[u8]) -> Result<PortForward, Error> {
        self.cipher
            .read_archive(FORWARD, id.as_bytes(), record, |archive| {
                let value = rkyv::from_bytes::<PortForward, ArchiveError>(archive)
                    .map_err(|_| Error::Archive)?;
                if value.id != id {
                    return Err(Error::Archive);
                }
                validate(&value)?;
                Ok(value)
            })
    }

    pub fn port_forward_count(&self) -> Result<u64, Error> {
        self.profile_record_count(FORWARDS)
    }

    /// Import a forwarding configuration with its original update metadata.
    pub fn import_port_forward(&self, forward: &PortForward) -> Result<(), Error> {
        let write = self.db.begin_write().map_err(db_error)?;
        self.write_port_forward_at(&write, forward)?;
        write.commit().map_err(db_error)
    }

    pub(crate) fn write_port_forward_at(
        &self,
        write: &WriteTransaction,
        forward: &PortForward,
    ) -> Result<(), Error> {
        validate(forward)?;
        let archive = rkyv::to_bytes::<ArchiveError>(forward).map_err(|_| Error::Archive)?;
        let record = self
            .cipher
            .seal_archive(FORWARD, forward.id.as_bytes(), archive)?;
        {
            let hosts = write.open_table(HOSTS).map_err(db_error)?;
            if hosts
                .get(forward.host_id.as_str())
                .map_err(db_error)?
                .is_none()
            {
                return Err(Error::PortForwardHost);
            }
            write
                .open_table(FORWARDS)
                .map_err(db_error)?
                .insert(forward.id.as_str(), record.as_slice())
                .map_err(db_error)?;
        }
        Ok(())
    }
}

/// Forwarding rules one host may keep.
pub const MAX_PORT_FORWARDS_PER_HOST: usize = 64;

impl ClientStore {
    /// The host's rules in stable-ID order.
    pub fn port_forwards(&self, host_id: &str) -> Result<Vec<PortForward>, Error> {
        validate_name(host_id)?;
        let read = self.db.begin_read().map_err(db_error)?;
        let table = match read.open_table(FORWARDS) {
            Ok(table) => table,
            Err(TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(error) => return Err(db_error(error)),
        };
        let mut rules = Vec::new();
        for entry in table.iter().map_err(db_error)? {
            let (id, record) = entry.map_err(db_error)?;
            let forward = self.open_port_forward(id.value(), record.value())?;
            if forward.host_id == host_id {
                rules.push(forward);
            }
        }
        Ok(rules)
    }

    /// Create a rule (`expected_revision: None`) or replace the reviewed
    /// revision of an existing one. Returns the stored rule.
    pub fn save_port_forward(
        &self,
        forward: &PortForward,
        expected_revision: Option<i64>,
        updated_at: i64,
    ) -> Result<PortForward, Error> {
        let write = self.db.begin_write().map_err(db_error)?;
        let (current, owned) = {
            let table = write.open_table(FORWARDS).map_err(db_error)?;
            let current = table
                .get(forward.id.as_str())
                .map_err(db_error)?
                .map(|row| self.open_port_forward(&forward.id, row.value()))
                .transpose()?;
            let mut owned = 0;
            for entry in table.iter().map_err(db_error)? {
                let (id, record) = entry.map_err(db_error)?;
                if self.open_port_forward(id.value(), record.value())?.host_id == forward.host_id {
                    owned += 1;
                }
            }
            (current, owned)
        };
        let mut stored = PortForward {
            updated_at,
            ..forward.clone()
        };
        match (current, expected_revision) {
            (None, None) => {
                if owned >= MAX_PORT_FORWARDS_PER_HOST {
                    return Err(Error::Bounds);
                }
                stored.rev = 1;
            }
            (Some(current), Some(revision)) if current.rev == revision => {
                if current.host_id != forward.host_id {
                    return Err(Error::PortForwardHost);
                }
                stored.rev = current
                    .rev
                    .checked_add(1)
                    .ok_or(Error::HostRevisionExhausted)?;
            }
            (Some(_), None) => return Err(Error::CredentialAlreadyExists),
            _ => return Err(Error::HostRevisionChanged),
        }
        self.write_port_forward_at(&write, &stored)?;
        write.commit().map_err(db_error)?;
        Ok(stored)
    }

    /// Delete a rule. Returns whether it existed.
    pub fn delete_port_forward(&self, id: &str) -> Result<bool, Error> {
        validate_name(id)?;
        let write = self.db.begin_write().map_err(db_error)?;
        let removed = write
            .open_table(FORWARDS)
            .map_err(db_error)?
            .remove(id)
            .map_err(db_error)?
            .is_some();
        write.commit().map_err(db_error)?;
        Ok(removed)
    }
}

fn validate(forward: &PortForward) -> Result<(), Error> {
    validate_name(&forward.id)?;
    validate_name(&forward.host_id)?;
    if !matches!(forward.kind.as_str(), "local" | "remote" | "dynamic") {
        return Err(Error::PortForwardKind);
    }
    let fields = [
        Some(forward.id.as_str()),
        Some(forward.host_id.as_str()),
        Some(forward.name.as_str()),
        Some(forward.kind.as_str()),
        forward.local_host.as_deref(),
        forward.remote_host.as_deref(),
    ];
    let size = fields
        .into_iter()
        .flatten()
        .fold(0usize, |size, field| size.saturating_add(field.len()));
    if size > FORWARD.max_archive {
        return Err(Error::Bounds);
    }
    Ok(())
}
