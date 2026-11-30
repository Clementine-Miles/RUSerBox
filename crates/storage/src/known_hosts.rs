use redb::{ReadableDatabase, ReadableTable, TableDefinition, TableError};

use crate::{ClientStore, Error, SETTINGS, db_error, imported_trust, record};
use ring::digest::{SHA256, digest};

const PINS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("known_hosts");

#[derive(Clone, Copy)]
pub struct KnownHostEndpoint<'a> {
    pub profile_id: &'a str,
    pub address: &'a str,
    pub port: u16,
}

impl KnownHostEndpoint<'_> {
    fn prefix(self) -> Result<Vec<u8>, Error> {
        if self.profile_id.is_empty()
            || self.profile_id.len() > 4096
            || self.address.is_empty()
            || self.address.len() > 255
            || self.port == 0
        {
            return Err(Error::Bounds);
        }
        let mut key = Vec::with_capacity(6 + self.profile_id.len() + self.address.len());
        for component in [self.profile_id, self.address] {
            key.extend_from_slice(&(component.len() as u16).to_be_bytes());
            key.extend_from_slice(component.as_bytes());
        }
        key.extend_from_slice(&self.port.to_be_bytes());
        Ok(key)
    }

    fn record_id(self, algorithm: &str) -> Result<Vec<u8>, Error> {
        if algorithm.is_empty() || algorithm.len() > 128 {
            return Err(Error::Bounds);
        }
        let mut id = self.prefix()?;
        id.extend_from_slice(algorithm.as_bytes());
        Ok(id)
    }
}

fn bounded_record(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    if bytes.len() > record::MAX_PIN_RECORD {
        return Err(Error::Bounds);
    }
    Ok(bytes.to_vec())
}

impl ClientStore {
    pub fn host_key(
        &self,
        endpoint: KnownHostEndpoint<'_>,
        algorithm: &str,
    ) -> Result<Option<Vec<u8>>, Error> {
        let id = endpoint.record_id(algorithm)?;
        let bytes = {
            let read = self.db.begin_read().map_err(db_error)?;
            let table = match read.open_table(PINS) {
                Ok(table) => table,
                Err(TableError::TableDoesNotExist(_)) => return Ok(None),
                Err(e) => return Err(db_error(e)),
            };
            let Some(value) = table.get(id.as_slice()).map_err(db_error)? else {
                return Ok(None);
            };
            bounded_record(value.value())?
        };
        self.cipher.open_pin(&id, &bytes).map(Some)
    }

    pub fn host_key_algorithms(
        &self,
        endpoint: KnownHostEndpoint<'_>,
    ) -> Result<Vec<String>, Error> {
        let prefix = endpoint.prefix()?;
        let legacy = self.setting_bytes(imported_trust::NAME)?;
        let imported = self.imported_pins(endpoint.profile_id, legacy.as_deref())?;
        let mut names: Vec<String> = imported.algorithms().cloned().collect();
        let read = self.db.begin_read().map_err(db_error)?;
        let table = match read.open_table(PINS) {
            Ok(table) => table,
            Err(TableError::TableDoesNotExist(_)) => return Ok(names),
            Err(e) => return Err(db_error(e)),
        };
        // These identifiers only reorder already-enabled protocol algorithms.
        // Accepted trust always comes from reading an authenticated record.
        for entry in table.range(prefix.as_slice()..).map_err(db_error)? {
            let (key, _) = entry.map_err(db_error)?;
            let Some(suffix) = key.value().strip_prefix(prefix.as_slice()) else {
                break;
            };
            if suffix.is_empty() || suffix.len() > 128 {
                return Err(Error::Bounds);
            }
            let name = std::str::from_utf8(suffix).map_err(|_| Error::Envelope)?;
            if !names.iter().any(|alg| alg == name) {
                if names.len() == 64 {
                    return Err(Error::Bounds);
                }
                names.push(name.to_owned());
            }
        }
        Ok(names)
    }

    /// A concurrent confirmation can win but cannot overwrite another key.
    /// Existing pins are authenticated outside the write transaction.
    pub fn remember_host_key(
        &self,
        endpoint: KnownHostEndpoint<'_>,
        algorithm: &str,
        wire_key: &[u8],
    ) -> Result<(), Error> {
        self.confirm_host_key(endpoint, algorithm, wire_key, None)
    }

    /// Bind the key to an endpoint after an explicit prompt. Check the same
    /// imported fingerprint again, including whether it was removed during the prompt.
    pub fn confirm_host_key(
        &self,
        endpoint: KnownHostEndpoint<'_>,
        algorithm: &str,
        wire_key: &[u8],
        reviewed_import: Option<[u8; 32]>,
    ) -> Result<(), Error> {
        let id = endpoint.record_id(algorithm)?;
        let sealed = self.cipher.seal_pin(&id, wire_key)?;
        let legacy = self.setting_bytes(imported_trust::NAME)?;
        let expected = self
            .imported_pins(endpoint.profile_id, legacy.as_deref())?
            .digest(algorithm)?;
        if expected != reviewed_import {
            return Err(Error::HostTrustChanged);
        }
        if expected.is_some_and(|pin| digest(&SHA256, wire_key).as_ref() != pin) {
            return Err(Error::HostKeyMismatch);
        }
        let write = self.db.begin_write().map_err(db_error)?;
        {
            let settings = write.open_table(SETTINGS).map_err(db_error)?;
            let latest = settings.get(imported_trust::NAME).map_err(db_error)?;
            if latest.as_ref().map(|row| row.value()) != legacy.as_deref() {
                return Err(Error::HostTrustChanged);
            }
        }
        let mut table = write.open_table(PINS).map_err(db_error)?;
        let current = table
            .get(id.as_slice())
            .map_err(db_error)?
            .map(|value| bounded_record(value.value()))
            .transpose()?;
        if let Some(current) = current {
            drop(table);
            write.abort().map_err(db_error)?;
            if self.cipher.open_pin(&id, &current)? != wire_key {
                return Err(Error::HostKeyMismatch);
            }
            return Ok(());
        }
        table
            .insert(id.as_slice(), sealed.as_slice())
            .map_err(db_error)?;
        drop(table);
        write.commit().map_err(db_error)
    }
}
