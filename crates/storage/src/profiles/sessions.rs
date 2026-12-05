//! Remembered remote Zellij sessions per saved host.
//!
//! An association records that the user created or attached a named remote
//! session from a saved machine. It survives process death so the client can
//! offer reattachment through a new authenticated SSH connection. It never
//! records commands or terminal output.

use redb::{ReadableDatabase, ReadableTable, TableDefinition, TableError, WriteTransaction};
use rkyv::rancor::Error as ArchiveError;

use super::HOSTS;
use crate::{
    ClientStore, Error, db_error,
    record::{RecordType, validate_name},
};

const SESSIONS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("zellij_sessions");
const SESSION: RecordType = RecordType {
    purpose: b"RUSerBox/client/zellij_sessions/v1",
    max_archive: 8 * 1024,
};
pub const MAX_ZELLIJ_SESSIONS_PER_HOST: usize = 64;
const MAX_SESSION_NAME: usize = 255;

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ZellijSession {
    pub host_id: String,
    pub session: String,
    pub working_directory: Option<String>,
    pub created_at: i64,
    pub last_attached_at: i64,
}

fn host_prefix(host_id: &str) -> Result<Vec<u8>, Error> {
    validate_name(host_id)?;
    let mut key = Vec::with_capacity(2 + host_id.len());
    key.extend_from_slice(&(host_id.len() as u16).to_be_bytes());
    key.extend_from_slice(host_id.as_bytes());
    Ok(key)
}

fn session_key(host_id: &str, session: &str) -> Result<Vec<u8>, Error> {
    if session.is_empty()
        || session.len() > MAX_SESSION_NAME
        || session.chars().any(char::is_control)
    {
        return Err(Error::Bounds);
    }
    let mut key = host_prefix(host_id)?;
    key.extend_from_slice(session.as_bytes());
    Ok(key)
}

impl ClientStore {
    /// Insert or refresh an association. The first creation time is kept.
    pub fn remember_zellij_session(&self, session: &ZellijSession) -> Result<(), Error> {
        let key = session_key(&session.host_id, &session.session)?;
        if session
            .working_directory
            .as_ref()
            .is_some_and(|dir| dir.len() > 4096)
        {
            return Err(Error::Bounds);
        }
        let write = self.db.begin_write().map_err(db_error)?;
        if write
            .open_table(HOSTS)
            .map_err(db_error)?
            .get(session.host_id.as_str())
            .map_err(db_error)?
            .is_none()
        {
            return Err(Error::HostMissing);
        }
        let mut stored = session.clone();
        {
            let table = write.open_table(SESSIONS).map_err(db_error)?;
            if let Some(previous) = table.get(key.as_slice()).map_err(db_error)? {
                let previous = self.open_session(&key, previous.value())?;
                stored.created_at = previous.created_at;
                if stored.working_directory.is_none() {
                    stored.working_directory = previous.working_directory;
                }
            } else {
                let prefix = host_prefix(&session.host_id)?;
                let count = table
                    .range(prefix.as_slice()..)
                    .map_err(db_error)?
                    .take_while(|entry| {
                        entry
                            .as_ref()
                            .is_ok_and(|(key, _)| key.value().starts_with(&prefix))
                    })
                    .count();
                if count >= MAX_ZELLIJ_SESSIONS_PER_HOST {
                    return Err(Error::SessionLimit);
                }
            }
        }
        let archive = rkyv::to_bytes::<ArchiveError>(&stored).map_err(|_| Error::Archive)?;
        let record = self.cipher.seal_archive(SESSION, &key, archive)?;
        write
            .open_table(SESSIONS)
            .map_err(db_error)?
            .insert(key.as_slice(), record.as_slice())
            .map_err(db_error)?;
        write.commit().map_err(db_error)
    }

    /// Associations for one host, most recently attached first.
    pub fn zellij_sessions(&self, host_id: &str) -> Result<Vec<ZellijSession>, Error> {
        let prefix = host_prefix(host_id)?;
        let read = self.db.begin_read().map_err(db_error)?;
        let table = match read.open_table(SESSIONS) {
            Ok(table) => table,
            Err(TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(error) => return Err(db_error(error)),
        };
        let mut sessions = Vec::new();
        for entry in table.range(prefix.as_slice()..).map_err(db_error)? {
            let (key, value) = entry.map_err(db_error)?;
            if !key.value().starts_with(&prefix) {
                break;
            }
            if sessions.len() == MAX_ZELLIJ_SESSIONS_PER_HOST {
                return Err(Error::Bounds);
            }
            sessions.push(self.open_session(key.value(), value.value())?);
        }
        sessions.sort_by_key(|session| std::cmp::Reverse(session.last_attached_at));
        Ok(sessions)
    }

    /// Forget one association, for example after explicit remote termination.
    pub fn forget_zellij_session(&self, host_id: &str, session: &str) -> Result<bool, Error> {
        let key = session_key(host_id, session)?;
        let write = self.db.begin_write().map_err(db_error)?;
        let removed = write
            .open_table(SESSIONS)
            .map_err(db_error)?
            .remove(key.as_slice())
            .map_err(db_error)?
            .is_some();
        write.commit().map_err(db_error)?;
        Ok(removed)
    }

    pub(crate) fn forget_host_sessions_at(
        &self,
        write: &WriteTransaction,
        host_id: &str,
    ) -> Result<usize, Error> {
        let prefix = host_prefix(host_id)?;
        let mut table = write.open_table(SESSIONS).map_err(db_error)?;
        let keys = table
            .range(prefix.as_slice()..)
            .map_err(db_error)?
            .map(|entry| entry.map(|(key, _)| key.value().to_vec()).map_err(db_error))
            .take_while(|key| key.as_ref().map_or(true, |key| key.starts_with(&prefix)))
            .collect::<Result<Vec<_>, _>>()?;
        for key in &keys {
            table.remove(key.as_slice()).map_err(db_error)?;
        }
        Ok(keys.len())
    }

    fn open_session(&self, key: &[u8], record: &[u8]) -> Result<ZellijSession, Error> {
        self.cipher.read_archive(SESSION, key, record, |archive| {
            let session = rkyv::from_bytes::<ZellijSession, ArchiveError>(archive)
                .map_err(|_| Error::Archive)?;
            if session_key(&session.host_id, &session.session)? != key {
                return Err(Error::Archive);
            }
            Ok(session)
        })
    }
}
