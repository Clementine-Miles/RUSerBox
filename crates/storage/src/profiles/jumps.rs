use redb::{ReadTransaction, ReadableDatabase, ReadableTable, TableDefinition, WriteTransaction};
use rkyv::{
    rancor::Error as ArchiveError,
    with::{AsVec, With},
};
use std::collections::HashSet;

use super::{HOSTS, MAX_HOST_FIELD_BYTES, profile_record_at};
use crate::{
    ClientStore, Error, db_error,
    record::{RecordType, validate_name},
};

pub(crate) const JUMPS: TableDefinition<&str, &[u8]> = TableDefinition::new("host_jumps");
const JUMP: RecordType = RecordType {
    purpose: b"RUSerBox/client/host_jumps/v1",
    max_archive: MAX_HOST_FIELD_BYTES,
};
pub const MAX_HOST_JUMPS: usize = 1024;

/// Ordered relationship from an SSH profile to a target profile.
#[derive(
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    Debug,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(deny_unknown_fields)]
pub struct HostJump {
    pub ordinal: i64,
    pub target_id: String,
}

impl ClientStore {
    /// Profiles without archived jump links return an empty list.
    pub fn host_jumps(&self, owner_id: &str) -> Result<Vec<HostJump>, Error> {
        let read = self.db.begin_read().map_err(db_error)?;
        self.host_jumps_at(&read, owner_id)
    }

    pub(super) fn host_jumps_at(
        &self,
        read: &ReadTransaction,
        owner_id: &str,
    ) -> Result<Vec<HostJump>, Error> {
        profile_record_at(read, JUMPS, owner_id, |bytes| {
            self.open_host_jumps(owner_id, bytes)
        })
        .map(Option::unwrap_or_default)
    }

    pub(crate) fn open_host_jumps(
        &self,
        owner_id: &str,
        bytes: &[u8],
    ) -> Result<Vec<HostJump>, Error> {
        self.cipher
            .read_archive(JUMP, owner_id.as_bytes(), bytes, |archive| {
                let jumps = rkyv::from_bytes::<Vec<HostJump>, ArchiveError>(archive)
                    .map_err(|_| Error::Archive)?;
                validate_jumps(&jumps)?;
                Ok(jumps)
            })
    }

    /// Import one profile's ordered jump relationships in one transaction.
    /// As with the source export, the links retain the parent's existing revision and timestamp.
    pub fn import_host_jumps(&self, owner_id: &str, jumps: &[HostJump]) -> Result<(), Error> {
        let write = self.db.begin_write().map_err(db_error)?;
        self.write_host_jumps_at(&write, owner_id, jumps)?;
        write.commit().map_err(db_error)
    }

    pub(crate) fn write_host_jumps_at(
        &self,
        write: &WriteTransaction,
        owner_id: &str,
        jumps: &[HostJump],
    ) -> Result<(), Error> {
        validate_name(owner_id)?;
        validate_jumps(jumps)?;
        let mut seen = HashSet::from([owner_id]);
        if jumps
            .iter()
            .any(|jump| !seen.insert(jump.target_id.as_str()))
        {
            return Err(Error::HostJumpCycle);
        }
        let record = if jumps.is_empty() {
            None
        } else {
            let archived = rkyv::to_bytes::<ArchiveError>(With::<_, AsVec>::cast(&jumps))
                .map_err(|_| Error::Archive)?;
            Some(
                self.cipher
                    .seal_archive(JUMP, owner_id.as_bytes(), archived)?,
            )
        };
        {
            let hosts = write.open_table(HOSTS).map_err(db_error)?;
            if hosts.get(owner_id).map_err(db_error)?.is_none() {
                return Err(Error::HostJumpReference);
            }
            for jump in jumps {
                if hosts
                    .get(jump.target_id.as_str())
                    .map_err(db_error)?
                    .is_none()
                {
                    return Err(Error::HostJumpReference);
                }
            }
        }
        {
            let mut table = write.open_table(JUMPS).map_err(db_error)?;
            if let Some(record) = record {
                table
                    .insert(owner_id, record.as_slice())
                    .map_err(db_error)?;
            } else {
                table.remove(owner_id).map_err(db_error)?;
            }
        }
        Ok(())
    }
}

fn validate_jumps(jumps: &[HostJump]) -> Result<(), Error> {
    if jumps.len() > MAX_HOST_JUMPS {
        return Err(Error::Bounds);
    }
    let mut bytes = 0usize;
    for jump in jumps {
        validate_name(&jump.target_id)?;
        bytes += jump.target_id.len();
        if bytes > JUMP.max_archive {
            return Err(Error::Bounds);
        }
    }
    if jumps
        .windows(2)
        .any(|pair| pair[0].ordinal >= pair[1].ordinal)
    {
        return Err(Error::HostJumpOrder);
    }
    Ok(())
}
