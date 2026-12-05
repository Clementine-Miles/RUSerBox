//! Native client repositories. redb transactions and archived values stay inside this crate.
pub mod backup;
mod envelope;
mod known_hosts;
mod private_keys;
mod profiles;
mod record;
pub use known_hosts::{KnownHostEndpoint, PinnedHostKey};
pub use private_keys::PrivateKey;
pub use profiles::{
    Credential, CredentialKind, HostEdit, HostJump, HostProfile, HostRemoval, MAX_HOST_FIELD_BYTES,
    MAX_HOST_JUMPS, MAX_HOST_PROFILE_PAGE_SIZE, MAX_HOST_SCAN, MAX_HOST_TAGS,
    MAX_PORT_FORWARDS_PER_HOST, MAX_SSH_ROUTE_HOPS, MAX_ZELLIJ_SESSIONS_PER_HOST, MonitorSettings,
    PortForward, SshLoginProfile, SshRouteProfile, SshSettings, StoredSshCredential, ZellijSession,
};

use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition, TableError};
use ring::rand::{SecureRandom, SystemRandom};
use std::{fs, path::Path};
use zeroize::Zeroizing;

use record::{Cipher, random, validate_name};

const META: TableDefinition<&str, &[u8]> = TableDefinition::new("schema_metadata");
const SETTINGS: TableDefinition<&str, &[u8]> = TableDefinition::new("toml_settings");
const SCHEMA: &[u8] = b"RUSerBox/client/1";
const SCHEMA_FAMILY: &[u8] = b"RUSerBox/client/";
const MAX_WRAPPED_KEY: usize = 4096;

#[derive(Debug, Clone, Copy, thiserror::Error, PartialEq, Eq)]
pub enum KeyError {
    #[error("wrapping key missing")]
    Missing,
    #[error("key provider unavailable")]
    Unavailable,
    #[error("user authentication required")]
    AuthenticationRequired,
    #[error("user cancelled authentication")]
    Cancelled,
    #[error("key invalidated")]
    Invalidated,
    #[error("wrapped key authentication failed")]
    Authentication,
}

/// A wrapping provider binds its ciphertext to this database ID and key ID.
/// Only wrapping a newly generated key may provision a device key. Unwrap
/// must propagate loss, cancellation and denial without creating a key.
pub trait KeyProvider {
    fn wrap(&self, database: &[u8; 16], id: u32, master: &[u8; 32]) -> Result<Vec<u8>, KeyError>;
    fn unwrap(
        &self,
        database: &[u8; 16],
        id: u32,
        wrapped: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, KeyError>;
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("storage I/O failed")]
    Io(#[from] std::io::Error),
    #[error("database operation failed")]
    Database(#[source] redb::Error),
    #[error(transparent)]
    Key(#[from] KeyError),
    #[error("missing or malformed database metadata")]
    Metadata,
    /// redb panicked reading the file's structure: the file is damaged in a
    /// way redb does not report as an error (seen in its repair path).
    #[error("the database file is damaged")]
    Damaged,
    #[error("unsupported storage version or flags")]
    Version,
    #[error("unknown record key ID {0}")]
    KeyId(u32),
    #[error("record exceeds size bounds or is truncated")]
    Bounds,
    #[error("unrecognized record envelope")]
    Envelope,
    #[error("record authentication failed")]
    Authentication,
    #[error("archive validation failed")]
    Archive,
    #[error("invalid setting TOML")]
    Toml,
    #[error("a different SSH host key is already pinned")]
    HostKeyMismatch,
    #[error("a private key already uses this name")]
    DuplicatePrivateKeyName,
    #[error("private-key name index is inconsistent")]
    PrivateKeyIndex,
    #[error("host profile has no configured transport")]
    HostTransport,
    #[error("host profile has an invalid SSH port")]
    HostPort,
    #[error("host profile contains duplicate tags")]
    HostTags,
    #[error("host profile references a missing or incompatible credential")]
    CredentialReference,
    #[error("host profile ID already exists")]
    HostAlreadyExists,
    #[error("host profile does not exist")]
    HostMissing,
    #[error("host profile changed during review")]
    HostRevisionChanged,
    #[error("host profile is another machine's jump host")]
    HostInUse,
    #[error("too many remembered Zellij sessions for this host")]
    SessionLimit,
    #[error("the pinned host keys changed during review")]
    HostKeysChanged,
    #[error("host profile revision is exhausted")]
    HostRevisionExhausted,
    #[error("credential ID already exists")]
    CredentialAlreadyExists,
    #[error("SSH jump owner or target profile does not exist")]
    HostJumpReference,
    #[error("SSH jump route is too long")]
    HostJumpLimit,
    #[error("SSH jump route contains a repeated profile")]
    HostJumpCycle,
    #[error("SSH jump route differs from a hop's required route")]
    HostJumpPrefix,
    #[error("SSH jump ordinals must be strictly increasing")]
    HostJumpOrder,
    #[error("port forward references a missing host")]
    PortForwardHost,
    #[error("unsupported port-forward kind")]
    PortForwardKind,
    #[error("the kind of an existing credential cannot change")]
    CredentialKind,
    #[error("key generation failed")]
    Random,
    #[error("writer nonce space exhausted")]
    NonceExhausted,
}

const STAGING_PREFIX: &str = ".ruserbox-create-";
/// A staging directory this old belongs to a `create` that was killed.
const STALE_STAGING: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Best effort: remove staging directories left by a `create` that did not
/// finish (the process was killed before its `TempDir` was dropped). They
/// hold only an unpublished database and the wrapped key of a master key
/// that was never used. Recent ones may belong to a `create` in progress.
fn remove_stale_staging(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(STAGING_PREFIX))
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
            && entry
                .metadata()
                .and_then(|meta| meta.modified())
                .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age >= STALE_STAGING));
        if stale {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Runs redb code that reads the file's structure. redb 5.0 can panic on a
/// damaged file instead of returning an error (an `unwrap` in the repair
/// path); that becomes [`Error::Damaged`]. The outer `Result` carries this
/// crate's errors, the inner one redb's open error.
fn contain<T>(
    run: impl FnOnce() -> Result<Result<T, redb::DatabaseError>, Error>,
) -> Result<Result<T, redb::DatabaseError>, Error> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or(Err(Error::Damaged))
}

fn db_error(e: impl Into<redb::Error>) -> Error {
    Error::Database(e.into())
}

/// Exact TOML document text and millisecond modification timestamp.
pub struct Setting {
    pub toml: String,
    pub updated_at: i64,
}

pub struct ClientStore {
    db: Database,
    cipher: Cipher,
}

/// What `schema_metadata` holds: the schema marker is checked on read.
#[derive(PartialEq, Eq)]
struct Metadata {
    id: [u8; 16],
    key_id: u32,
    wrapped: Vec<u8>,
}

impl Metadata {
    fn read(db: &impl ReadableDatabase) -> Result<Self, Error> {
        let tx = db.begin_read().map_err(db_error)?;
        let meta = match tx.open_table(META) {
            Ok(meta) => meta,
            // A redb file that is not a client database.
            Err(TableError::TableDoesNotExist(_)) => return Err(Error::Metadata),
            Err(error) => return Err(db_error(error)),
        };
        let get = |k: &str| meta.get(k).map_err(db_error)?.ok_or(Error::Metadata);
        let schema = get("schema")?;
        if schema.value() != SCHEMA {
            // A later schema is refused, never downgraded or rewritten.
            return Err(if schema.value().starts_with(SCHEMA_FAMILY) {
                Error::Version
            } else {
                Error::Metadata
            });
        }
        let id = get("database_id")?
            .value()
            .try_into()
            .map_err(|_| Error::Metadata)?;
        let key_id = u32::from_be_bytes(
            get("active_key")?
                .value()
                .try_into()
                .map_err(|_| Error::Metadata)?,
        );
        let wrapped = get("wrapped_key")?.value().to_vec();
        if key_id == 0 || wrapped.is_empty() || wrapped.len() > MAX_WRAPPED_KEY {
            return Err(Error::Metadata);
        }
        Ok(Self {
            id,
            key_id,
            wrapped,
        })
    }
}

impl ClientStore {
    /// Provision at a new path after explicit user initialization or into
    /// migration staging. Never overwrites an existing or unreadable store.
    pub fn create(path: &Path, provider: &impl KeyProvider) -> Result<Self, Error> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        match fs::symlink_metadata(path) {
            Ok(_) => return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        remove_stale_staging(parent);
        let staging = tempfile::Builder::new()
            .prefix(STAGING_PREFIX)
            .tempdir_in(parent)?;
        let stage = staging.path().join("client.redb");
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        drop(options.open(&stage)?);
        let id = random::<16>()?;
        let key_id = 1u32;
        let mut master = Zeroizing::new([0u8; 32]);
        SystemRandom::new()
            .fill(master.as_mut())
            .map_err(|_| Error::Random)?;
        let wrapped = provider.wrap(&id, key_id, &master)?;
        if wrapped.is_empty() || wrapped.len() > MAX_WRAPPED_KEY {
            return Err(Error::Metadata);
        }
        let db = Database::create(&stage).map_err(db_error)?;
        let tx = db.begin_write().map_err(db_error)?;
        {
            let mut meta = tx.open_table(META).map_err(db_error)?;
            for (name, value) in [
                ("schema", SCHEMA),
                ("database_id", id.as_slice()),
                ("active_key", key_id.to_be_bytes().as_slice()),
                ("wrapped_key", wrapped.as_slice()),
            ] {
                meta.insert(name, value).map_err(db_error)?;
            }
        }
        tx.commit().map_err(db_error)?;
        // Link after initializing a closed, durable DB. hard_link is an
        // atomic no-replace publish on the app-private filesystem.
        drop(db);
        let store = Self::open(&stage, provider)?;
        fs::File::open(&stage)?.sync_all()?;
        fs::hard_link(&stage, path)?;
        fs::File::open(parent)?.sync_all()?;
        Ok(store)
    }

    /// Opens an existing file. A missing key or incompatible file is an error.
    ///
    /// The metadata is read and the key unwrapped through a read-only handle
    /// first, so a refusal (wrong or lost key, future schema, malformed
    /// metadata) leaves the file byte-for-byte as it was. Only then is the file
    /// opened for writing, and its metadata must match what was verified.
    ///
    /// A file that was not closed cleanly (the app was killed) cannot be read
    /// through a read-only handle: redb has to rebuild its allocator state
    /// first. That recovery is redb's own, keeps every committed transaction,
    /// and happens before the key is checked. Nothing here ever creates a
    /// file: a missing path is an I/O error.
    pub fn open(path: &Path, provider: &impl KeyProvider) -> Result<Self, Error> {
        let verified = match contain(|| match redb::Builder::new().open_read_only(path) {
            Ok(read_only) => Metadata::read(&read_only).map(Ok),
            Err(error) => Ok(Err(error)),
        }) {
            Ok(Ok(metadata)) => {
                let master = provider.unwrap(&metadata.id, metadata.key_id, &metadata.wrapped)?;
                Some((metadata, master))
            }
            Ok(Err(redb::DatabaseError::RepairAborted)) => None,
            Ok(Err(error)) => return Err(db_error(error)),
            Err(error) => return Err(error),
        };
        let (db, metadata) = contain(|| match Database::open(path) {
            Ok(db) => Metadata::read(&db).map(|metadata| Ok((db, metadata))),
            Err(error) => Ok(Err(error)),
        })?
        .map_err(db_error)?;
        let master = match verified {
            Some((checked, master)) => {
                if checked != metadata {
                    // Replaced between the two opens.
                    return Err(Error::Metadata);
                }
                master
            }
            None => provider.unwrap(&metadata.id, metadata.key_id, &metadata.wrapped)?,
        };
        Ok(Self {
            db,
            cipher: Cipher::new(metadata.id, metadata.key_id, master)?,
        })
    }

    pub fn setting(&self, name: &str) -> Result<Option<Setting>, Error> {
        validate_name(name)?;
        let bytes = {
            let tx = self.db.begin_read().map_err(db_error)?;
            let table = match tx.open_table(SETTINGS) {
                Ok(table) => table,
                Err(TableError::TableDoesNotExist(_)) => return Ok(None),
                Err(error) => return Err(db_error(error)),
            };
            let Some(value) = table.get(name).map_err(db_error)? else {
                return Ok(None);
            };
            if value.value().len() > record::MAX_SETTING_RECORD {
                return Err(Error::Bounds);
            }
            value.value().to_vec()
        };
        self.cipher.open(name, &bytes).map(Some)
    }

    /// Store an authenticated TOML document with the caller's timestamp.
    pub fn put_setting(&self, name: &str, setting: &Setting) -> Result<(), Error> {
        let bytes = self.cipher.seal(name, setting)?;
        let write = self.db.begin_write().map_err(db_error)?;
        write
            .open_table(SETTINGS)
            .map_err(db_error)?
            .insert(name, bytes.as_slice())
            .map_err(db_error)?;
        write.commit().map_err(db_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::aead;
    use std::sync::Arc;

    // Host fixture wrapping key. The Android provider has a non-exportable key.
    pub(super) struct HostProvider(pub(super) [u8; 32]);
    impl HostProvider {
        fn key(&self) -> aead::LessSafeKey {
            aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, &self.0).unwrap())
        }
        fn identity(db: &[u8; 16], id: u32) -> [u8; 20] {
            let mut v = [0; 20];
            v[..16].copy_from_slice(db);
            v[16..].copy_from_slice(&id.to_be_bytes());
            v
        }
    }
    impl KeyProvider for HostProvider {
        fn wrap(&self, db: &[u8; 16], id: u32, master: &[u8; 32]) -> Result<Vec<u8>, KeyError> {
            let nonce = random::<12>().unwrap();
            let mut result = master.to_vec();
            self.key()
                .seal_in_place_append_tag(
                    aead::Nonce::assume_unique_for_key(nonce),
                    aead::Aad::from(Self::identity(db, id)),
                    &mut result,
                )
                .unwrap();
            Ok([nonce.as_slice(), &result].concat())
        }
        fn unwrap(
            &self,
            db: &[u8; 16],
            id: u32,
            wrapped: &[u8],
        ) -> Result<Zeroizing<[u8; 32]>, KeyError> {
            let (nonce, cipher) = wrapped
                .split_at_checked(12)
                .ok_or(KeyError::Authentication)?;
            let mut data = Zeroizing::new(cipher.to_vec());
            let plain = self
                .key()
                .open_in_place(
                    aead::Nonce::assume_unique_for_key(nonce.try_into().unwrap()),
                    aead::Aad::from(Self::identity(db, id)),
                    &mut data,
                )
                .map_err(|_| KeyError::Authentication)?;
            Ok(Zeroizing::new(
                plain.try_into().map_err(|_| KeyError::Authentication)?,
            ))
        }
    }

    fn pref() -> Setting {
        Setting {
            toml: "# appearance\nfamily = \"material\"\ncontrast = \"soft\"\n".into(),
            updated_at: 1601204000543,
        }
    }

    #[test]
    fn durable_setting_and_fail_closed_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.redb");
        let key = HostProvider([1; 32]);
        assert!(ClientStore::open(&path, &key).is_err());
        assert!(!path.exists());
        let db = ClientStore::create(&path, &key).unwrap();
        db.put_setting("appearance", &pref()).unwrap();
        assert!(db.setting("absent").unwrap().is_none());
        drop(db);
        assert!(ClientStore::create(&path, &key).is_err());
        assert!(matches!(
            ClientStore::open(&path, &HostProvider([2; 32])),
            Err(Error::Key(KeyError::Authentication))
        ));
        let db = ClientStore::open(&path, &key).unwrap();
        let read = db.setting("appearance").unwrap().unwrap();
        assert_eq!(
            (read.toml, read.updated_at),
            (pref().toml, pref().updated_at)
        );
        let bytes = fs::read(path).unwrap();
        let expected = pref().toml;
        assert!(
            !bytes
                .windows(expected.len())
                .any(|w| w == expected.as_bytes())
        );
    }

    struct CannotUnwrap;
    impl KeyProvider for CannotUnwrap {
        fn wrap(&self, db: &[u8; 16], id: u32, master: &[u8; 32]) -> Result<Vec<u8>, KeyError> {
            HostProvider([3; 32]).wrap(db, id, master)
        }
        fn unwrap(&self, _: &[u8; 16], _: u32, _: &[u8]) -> Result<Zeroizing<[u8; 32]>, KeyError> {
            Err(KeyError::Invalidated)
        }
    }

    #[test]
    fn provisioning_verifies_the_wrapped_key_before_publishing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.redb");
        assert!(matches!(
            ClientStore::create(&path, &CannotUnwrap),
            Err(Error::Key(KeyError::Invalidated))
        ));
        assert!(!path.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn create_removes_only_stale_staging_left_by_a_killed_create() {
        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join(".ruserbox-create-stale");
        let recent = dir.path().join(".ruserbox-create-recent");
        let unrelated = dir.path().join("keep-me");
        for path in [&stale, &recent, &unrelated] {
            fs::create_dir(path).unwrap();
            fs::write(path.join("client.redb"), b"partial").unwrap();
        }
        let old = std::time::SystemTime::now() - STALE_STAGING - std::time::Duration::from_secs(60);
        fs::File::open(&stale).unwrap().set_modified(old).unwrap();
        fs::File::open(&unrelated)
            .unwrap()
            .set_modified(old)
            .unwrap();
        drop(ClientStore::create(&dir.path().join("client.redb"), &HostProvider([5; 32])).unwrap());
        assert!(!stale.exists());
        assert!(recent.exists() && unrelated.exists());
    }

    #[test]
    fn writers_share_neither_nonce_slots_nor_lost_updates_across_names() {
        use std::collections::HashSet;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.redb");
        let db = Arc::new(ClientStore::create(&path, &HostProvider([4; 32])).unwrap());
        std::thread::scope(|scope| {
            for i in 0..24 {
                let db = db.clone();
                scope.spawn(move || db.put_setting(&format!("setting-{i}"), &pref()).unwrap());
            }
        });
        let read = db.db.begin_read().unwrap();
        let table = read.open_table(SETTINGS).unwrap();
        let mut nonces = HashSet::new();
        for row in table.iter().unwrap() {
            let (_, value) = row.unwrap();
            assert!(nonces.insert(value.value()[12..56].to_vec()));
        }
        assert_eq!(nonces.len(), 24);
        drop(table);
        drop(read);
        drop(db);
        let clone = dir.path().join("restored.redb");
        fs::copy(&path, &clone).unwrap();
        for path in [path, clone] {
            let reopened = ClientStore::open(&path, &HostProvider([4; 32])).unwrap();
            reopened.put_setting("setting-0", &pref()).unwrap();
            let read = reopened.db.begin_read().unwrap();
            let table = read.open_table(SETTINGS).unwrap();
            let bytes = table.get("setting-0").unwrap().unwrap();
            assert!(nonces.insert(bytes.value()[12..56].to_vec()));
        }
    }

    #[test]
    fn native_pins_survive_retirement_of_the_json_settings_table() {
        const OLD_SETTINGS: TableDefinition<&str, &[u8]> = TableDefinition::new("settings");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.redb");
        let provider = HostProvider([17; 32]);
        let db = ClientStore::create(&path, &provider).unwrap();
        let endpoint = KnownHostEndpoint {
            profile_id: "existing",
            address: "example.org",
            port: 2222,
        };
        let wire = b"existing SSH public key";
        db.remember_host_key(endpoint, "ssh-ed25519", wire).unwrap();
        let old_bytes = b"prior sealed record";
        let write = db.db.begin_write().unwrap();
        write
            .open_table(OLD_SETTINGS)
            .unwrap()
            .insert("appearance", old_bytes.as_slice())
            .unwrap();
        write.commit().unwrap();
        drop(db);

        let db = ClientStore::open(&path, &provider).unwrap();
        assert!(db.setting("appearance").unwrap().is_none());
        db.put_setting("appearance", &pref()).unwrap();
        assert_eq!(
            db.host_key(endpoint, "ssh-ed25519").unwrap().as_deref(),
            Some(wire.as_slice())
        );
        let read = db.db.begin_read().unwrap();
        let table = read.open_table(OLD_SETTINGS).unwrap();
        assert_eq!(table.get("appearance").unwrap().unwrap().value(), old_bytes);
    }

    #[test]
    fn concurrent_first_use_confirmations_cannot_replace_a_pinned_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.redb");
        let key = HostProvider([8; 32]);
        let db = ClientStore::create(&path, &key).unwrap();
        let endpoint = KnownHostEndpoint {
            profile_id: "id",
            address: "host.test",
            port: 22,
        };
        assert!(db.host_key_algorithms(endpoint).unwrap().is_empty());
        let barrier = std::sync::Barrier::new(2);
        let results = std::thread::scope(|scope| {
            let writers = [b"wire-a", b"wire-b"].map(|wire| {
                scope.spawn(|| {
                    barrier.wait();
                    db.remember_host_key(endpoint, "ssh-ed25519", wire)
                })
            });
            writers.map(|j| j.join().unwrap())
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|r| matches!(r, Err(Error::HostKeyMismatch)))
                .count(),
            1
        );
        drop(db);
        let db = ClientStore::open(&path, &key).unwrap();
        let wire = db.host_key(endpoint, "ssh-ed25519").unwrap().unwrap();
        assert_eq!(
            wire,
            if results[0].is_ok() {
                b"wire-a"
            } else {
                b"wire-b"
            }
        );
        db.remember_host_key(endpoint, "ssh-ed25519", &wire)
            .unwrap();
        assert_eq!(db.host_key_algorithms(endpoint).unwrap(), ["ssh-ed25519"]);
        for other in [
            KnownHostEndpoint {
                profile_id: "another",
                ..endpoint
            },
            KnownHostEndpoint {
                address: "alias.test",
                ..endpoint
            },
            KnownHostEndpoint {
                port: 2222,
                ..endpoint
            },
        ] {
            assert!(db.host_key(other, "ssh-ed25519").unwrap().is_none());
            assert!(db.host_key_algorithms(other).unwrap().is_empty());
        }
        assert!(db.host_key(endpoint, "ssh-rsa").unwrap().is_none());
    }

    #[test]
    fn authenticated_header_identity_ciphertext_and_archive_bounds() {
        let cipher = Cipher::new([1; 16], 1, Zeroizing::new([7; 32])).unwrap();
        let value = cipher.seal("primary", &pref()).unwrap();
        assert!(matches!(
            cipher.open("other", &value),
            Err(Error::Authentication)
        ));
        for i in 0..value.len() {
            let mut changed = value.clone();
            changed[i] ^= 1;
            assert!(
                cipher.open("primary", &changed).is_err(),
                "byte {i} accepted"
            );
        }
        for n in 0..value.len() {
            assert!(cipher.open("primary", &value[..n]).is_err());
        }
        let mut extended = value.clone();
        extended.push(0);
        assert!(matches!(
            cipher.open("primary", &extended),
            Err(Error::Bounds)
        ));
        let other = Cipher::new([2; 16], 1, Zeroizing::new([7; 32])).unwrap();
        assert!(matches!(
            other.open("primary", &value),
            Err(Error::Authentication)
        ));
        assert!(matches!(
            cipher.seal(
                "pref",
                &Setting {
                    toml: "option = [}".into(),
                    updated_at: 0
                }
            ),
            Err(Error::Toml)
        ));
    }
}
