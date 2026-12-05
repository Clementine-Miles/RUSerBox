use redb::{ReadableDatabase, ReadableTable, TableDefinition, TableError, WriteTransaction};
use zeroize::Zeroizing;

use crate::{ClientStore, Error, db_error, record};

pub(super) const KEYS: TableDefinition<&str, &[u8]> = TableDefinition::new("private_keys");
const NAMES: TableDefinition<&[u8], &str> = TableDefinition::new("private_key_names");

/// A stored SSH private key with a stable ID.
#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PrivateKey {
    pub id: String,
    pub name: String,
    pub key: Zeroizing<String>,
    pub comment: Option<String>,
    pub updated_at: i64,
    pub rev: i64,
}

impl ClientStore {
    pub fn private_key(&self, id: &str) -> Result<Option<PrivateKey>, Error> {
        record::validate_name(id)?;
        let bytes = {
            let read = self.db.begin_read().map_err(db_error)?;
            let keys = match read.open_table(KEYS) {
                Ok(keys) => keys,
                Err(TableError::TableDoesNotExist(_)) => return Ok(None),
                Err(error) => return Err(db_error(error)),
            };
            let Some(row) = keys.get(id).map_err(db_error)? else {
                return Ok(None);
            };
            check_record_size(row.value())?;
            row.value().to_vec()
        };
        self.cipher.open_private_key(id, &bytes).map(Some)
    }

    /// Resolve an exact, case-sensitive name using the same database snapshot as the record.
    pub fn private_key_by_name(&self, name: &str) -> Result<Option<PrivateKey>, Error> {
        if name.len() > record::MAX_PRIVATE_KEY_CONTENT {
            return Err(Error::Bounds);
        }
        let token = self.cipher.private_key_name(name);
        let (id, bytes) = {
            let read = self.db.begin_read().map_err(db_error)?;
            let names = match read.open_table(NAMES) {
                Ok(names) => names,
                Err(TableError::TableDoesNotExist(_)) => return Ok(None),
                Err(error) => return Err(db_error(error)),
            };
            let Some(id) = names.get(token.as_ref()).map_err(db_error)? else {
                return Ok(None);
            };
            record::validate_name(id.value()).map_err(|_| Error::PrivateKeyIndex)?;
            let keys = read.open_table(KEYS).map_err(db_error)?;
            let row = keys
                .get(id.value())
                .map_err(db_error)?
                .ok_or(Error::PrivateKeyIndex)?;
            check_record_size(row.value())?;
            (id.value().to_owned(), row.value().to_vec())
        };
        let key = self.cipher.open_private_key(&id, &bytes)?;
        if key.name != name {
            return Err(Error::PrivateKeyIndex);
        }
        Ok(Some(key))
    }

    /// Store an exact record and its unique name atomically. The caller owns
    /// the timestamp and revision, including when importing historical rows.
    pub fn put_private_key(&self, key: &PrivateKey) -> Result<(), Error> {
        let write = self.db.begin_write().map_err(db_error)?;
        self.put_private_key_at(&write, key)?;
        write.commit().map_err(db_error)
    }

    pub(crate) fn put_private_key_at(
        &self,
        write: &WriteTransaction,
        key: &PrivateKey,
    ) -> Result<(), Error> {
        let id = key.id.as_str();
        record::validate_name(id)?;
        let bytes = self.cipher.seal_private_key(id, key)?;
        let token = self.cipher.private_key_name(&key.name);
        {
            let mut keys = write.open_table(KEYS).map_err(db_error)?;
            let mut names = write.open_table(NAMES).map_err(db_error)?;
            let previous_name = match keys.get(id).map_err(db_error)? {
                Some(row) => {
                    check_record_size(row.value())?;
                    Some(self.cipher.open_private_key(id, row.value())?.name)
                }
                None => None,
            };
            let previous_name = previous_name.as_deref();
            if let Some(old_name) = previous_name {
                let old_token = self.cipher.private_key_name(old_name);
                if names
                    .get(old_token.as_ref())
                    .map_err(db_error)?
                    .is_none_or(|row| row.value() != id)
                {
                    return Err(Error::PrivateKeyIndex);
                }
                if old_name != key.name {
                    names.remove(old_token.as_ref()).map_err(db_error)?;
                }
            }
            if let Some(owner) = names.get(token.as_ref()).map_err(db_error)? {
                if owner.value() != id {
                    return Err(Error::DuplicatePrivateKeyName);
                }
                if previous_name != Some(key.name.as_str()) {
                    return Err(Error::PrivateKeyIndex);
                }
            }
            names.insert(token.as_ref(), id).map_err(db_error)?;
            keys.insert(id, bytes.as_slice()).map_err(db_error)?;
        }
        Ok(())
    }
}

impl ClientStore {
    /// Remove a key record and its name index entry. Returns whether it existed.
    pub(crate) fn remove_private_key_at(
        &self,
        write: &WriteTransaction,
        id: &str,
    ) -> Result<bool, Error> {
        record::validate_name(id)?;
        let mut keys = write.open_table(KEYS).map_err(db_error)?;
        let Some(name) = keys
            .get(id)
            .map_err(db_error)?
            .map(|row| {
                check_record_size(row.value())?;
                self.cipher
                    .open_private_key(id, row.value())
                    .map(|key| key.name)
            })
            .transpose()?
        else {
            return Ok(false);
        };
        let mut names = write.open_table(NAMES).map_err(db_error)?;
        let token = self.cipher.private_key_name(&name);
        if names
            .get(token.as_ref())
            .map_err(db_error)?
            .is_none_or(|owner| owner.value() != id)
        {
            return Err(Error::PrivateKeyIndex);
        }
        names.remove(token.as_ref()).map_err(db_error)?;
        keys.remove(id).map_err(db_error)?;
        Ok(true)
    }
}

fn check_record_size(bytes: &[u8]) -> Result<(), Error> {
    if bytes.len() > record::MAX_PRIVATE_KEY_RECORD {
        return Err(Error::Bounds);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::HostProvider;

    fn key(id: &str, name: &str) -> PrivateKey {
        PrivateKey {
            id: id.to_owned(),
            name: name.to_owned(),
            key: Zeroizing::new("fixture-only private-key text\r\nwith trailing line\n".into()),
            comment: Some("  迁移🔑  ".into()),
            updated_at: 1_760_000_000_123,
            rev: 7,
        }
    }

    #[test]
    fn durable_private_keys_preserve_values_and_atomically_rename() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.redb");
        let provider = HostProvider([12; 32]);
        let store = ClientStore::create(&path, &provider).unwrap();
        let mut first = key("stable-id", "historical fixture display name🔑");
        let second = key("second-id", "different fixture display name");
        assert!(store.private_key(&first.id).unwrap().is_none());
        assert!(store.private_key_by_name(&first.name).unwrap().is_none());
        store.put_private_key(&first).unwrap();
        store.put_private_key(&first).unwrap();
        store.put_private_key(&second).unwrap();
        let old_name = std::mem::replace(&mut first.name, second.name.clone());
        assert!(matches!(
            store.put_private_key(&first),
            Err(Error::DuplicatePrivateKeyName)
        ));
        assert_eq!(
            store.private_key_by_name(&old_name).unwrap().unwrap().id,
            first.id
        );
        first.name = "  renamed fixture display name🔑  ".into();
        store.put_private_key(&first).unwrap();
        drop(store);

        let bytes = std::fs::read(&path).unwrap();
        for secret in [&old_name, &first.name, &*first.key] {
            assert!(
                !bytes
                    .windows(secret.len())
                    .any(|window| window == secret.as_bytes())
            );
        }
        let store = ClientStore::open(&path, &provider).unwrap();
        assert!(store.private_key_by_name(&old_name).unwrap().is_none());
        let copy = store.private_key_by_name(&first.name).unwrap().unwrap();
        assert_eq!(copy.id, first.id);
        assert_eq!(copy.name, first.name);
        assert!(copy.key.as_str() == first.key.as_str());
        assert_eq!(copy.comment, first.comment);
        assert_eq!(copy.updated_at, first.updated_at);
        assert_eq!(copy.rev, first.rev);
        assert_eq!(
            store.private_key(&second.id).unwrap().unwrap().name,
            second.name
        );
    }

    #[test]
    fn name_index_cannot_substitute_an_unrelated_key() {
        let dir = tempfile::tempdir().unwrap();
        let store =
            ClientStore::create(&dir.path().join("client.redb"), &HostProvider([2; 32])).unwrap();
        let first = key("first", "original");
        let second = key("second", "different");
        store.put_private_key(&first).unwrap();
        store.put_private_key(&second).unwrap();
        let token = store.cipher.private_key_name(&first.name);
        let write = store.db.begin_write().unwrap();
        write
            .open_table(NAMES)
            .unwrap()
            .insert(token.as_ref(), second.id.as_str())
            .unwrap();
        write.commit().unwrap();

        assert!(matches!(
            store.private_key_by_name(&first.name),
            Err(Error::PrivateKeyIndex)
        ));
        assert!(matches!(
            store.put_private_key(&first),
            Err(Error::PrivateKeyIndex)
        ));
        assert_eq!(
            store.private_key(&first.id).unwrap().unwrap().name,
            first.name
        );
    }
}
