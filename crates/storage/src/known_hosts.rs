use redb::{ReadableDatabase, ReadableTable, TableDefinition, TableError, WriteTransaction};

use crate::{ClientStore, Error, db_error, record};

const PINS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("known_hosts");

#[derive(Clone, Copy)]
pub struct KnownHostEndpoint<'a> {
    pub profile_id: &'a str,
    pub address: &'a str,
    pub port: u16,
}

/// One authenticated pin for review before trust replacement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedHostKey {
    pub algorithm: String,
    pub wire_key: Vec<u8>,
}

fn profile_prefix(profile_id: &str) -> Result<Vec<u8>, Error> {
    if profile_id.is_empty() || profile_id.len() > 4096 {
        return Err(Error::Bounds);
    }
    let mut key = Vec::with_capacity(2 + profile_id.len());
    key.extend_from_slice(&(profile_id.len() as u16).to_be_bytes());
    key.extend_from_slice(profile_id.as_bytes());
    Ok(key)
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
        let mut names = Vec::new();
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
            if names.len() == 64 {
                return Err(Error::Bounds);
            }
            names.push(name.to_owned());
        }
        Ok(names)
    }

    /// Save the key after an explicit first-use confirmation. A concurrent
    /// confirmation can win but cannot overwrite another key.
    /// Existing pins are authenticated outside the write transaction.
    pub fn remember_host_key(
        &self,
        endpoint: KnownHostEndpoint<'_>,
        algorithm: &str,
        wire_key: &[u8],
    ) -> Result<(), Error> {
        let id = endpoint.record_id(algorithm)?;
        let sealed = self.cipher.seal_pin(&id, wire_key)?;
        let write = self.db.begin_write().map_err(db_error)?;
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

    /// Authenticated pins for one endpoint, for display before replacement.
    pub fn pinned_host_keys(
        &self,
        endpoint: KnownHostEndpoint<'_>,
    ) -> Result<Vec<PinnedHostKey>, Error> {
        endpoint
            .prefix()?;
        self.host_key_algorithms(endpoint)?
            .into_iter()
            .filter_map(|algorithm| match self.host_key(endpoint, &algorithm) {
                Ok(Some(wire_key)) => Some(Ok(PinnedHostKey {
                    algorithm,
                    wire_key,
                })),
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            })
            .collect()
    }

    /// Forget an endpoint's pins after the user reviewed exactly `reviewed`.
    /// A pin added or changed since the review aborts without changes, so the
    /// next connection asks for first-use confirmation of the presented key.
    pub fn forget_host_keys(
        &self,
        endpoint: KnownHostEndpoint<'_>,
        reviewed: &[PinnedHostKey],
    ) -> Result<usize, Error> {
        let prefix = endpoint.prefix()?;
        let write = self.db.begin_write().map_err(db_error)?;
        let mut current = Vec::new();
        {
            let table = write.open_table(PINS).map_err(db_error)?;
            for entry in table.range(prefix.as_slice()..).map_err(db_error)? {
                let (key, value) = entry.map_err(db_error)?;
                let Some(suffix) = key.value().strip_prefix(prefix.as_slice()) else {
                    break;
                };
                let algorithm = std::str::from_utf8(suffix).map_err(|_| Error::Envelope)?;
                let wire_key = self
                    .cipher
                    .open_pin(key.value(), &bounded_record(value.value())?)?;
                current.push((
                    key.value().to_vec(),
                    PinnedHostKey {
                        algorithm: algorithm.to_owned(),
                        wire_key,
                    },
                ));
            }
        }
        if current.len() != reviewed.len()
            || !current.iter().all(|(_, pin)| reviewed.contains(pin))
        {
            return Err(Error::HostKeysChanged);
        }
        {
            let mut table = write.open_table(PINS).map_err(db_error)?;
            for (key, _) in &current {
                table.remove(key.as_slice()).map_err(db_error)?;
            }
        }
        write.commit().map_err(db_error)?;
        Ok(current.len())
    }

    /// Remove every pin of a profile, for any endpoint.
    pub(crate) fn forget_profile_pins_at(
        &self,
        write: &WriteTransaction,
        profile_id: &str,
    ) -> Result<usize, Error> {
        let prefix = profile_prefix(profile_id)?;
        let mut table = write.open_table(PINS).map_err(db_error)?;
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
}
