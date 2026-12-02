//! Native client repositories. redb transactions and archived values stay inside this crate.
mod imported_trust;
mod known_hosts;
mod private_keys;
mod profiles;
mod record;
pub use known_hosts::KnownHostEndpoint;
pub use private_keys::PrivateKey;
pub use profiles::{
    Credential, CredentialKind, HostJump, HostProfile, MAX_HOST_FIELD_BYTES, MAX_HOST_JUMPS,
    MAX_HOST_PROFILE_PAGE_SIZE, MAX_HOST_TAGS, MonitorSettings, PortForward, SshSettings,
};

use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use ring::rand::{SecureRandom, SystemRandom};
use std::{fs, path::Path};
use zeroize::Zeroizing;

use record::{Cipher, random, validate_name};

const META: TableDefinition<&str, &[u8]> = TableDefinition::new("schema_metadata");
const SETTINGS: TableDefinition<&str, &[u8]> = TableDefinition::new("settings");
const SCHEMA: &[u8] = b"RUSerBox/client/1";
const MAX_WRAPPED_KEY: usize = 4096;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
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
    #[error("invalid setting JSON")]
    Json,
    #[error("a different SSH host key is already pinned")]
    HostKeyMismatch,
    #[error("imported SSH host trust needs explicit review")]
    HostKeyReviewRequired,
    #[error("stored SSH trust changed during confirmation")]
    HostTrustChanged,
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
    #[error("credential ID already exists")]
    CredentialAlreadyExists,
    #[error("SSH jump owner or target profile does not exist")]
    HostJumpReference,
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

fn db_error(e: impl Into<redb::Error>) -> Error {
    Error::Database(e.into())
}

/// Retains the exact v44 JSON and its original millisecond modification stamp.
pub struct Setting {
    pub json: String,
    pub updated_at: i64,
}

pub struct ClientStore {
    db: Database,
    cipher: Cipher,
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
        let staging = tempfile::Builder::new()
            .prefix(".ruserbox-create-")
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
            tx.open_table(SETTINGS).map_err(db_error)?;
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
    pub fn open(path: &Path, provider: &impl KeyProvider) -> Result<Self, Error> {
        let db = Database::open(path).map_err(db_error)?;
        let (id, key_id, wrapped) = {
            let tx = db.begin_read().map_err(db_error)?;
            let meta = tx.open_table(META).map_err(db_error)?;
            let get = |k: &str| meta.get(k).map_err(db_error)?.ok_or(Error::Metadata);
            if get("schema")?.value() != SCHEMA {
                return Err(Error::Version);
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
            let wrapped = get("wrapped_key")?;
            if key_id == 0 || wrapped.value().is_empty() || wrapped.value().len() > MAX_WRAPPED_KEY
            {
                return Err(Error::Metadata);
            }
            tx.open_table(SETTINGS).map_err(db_error)?;
            (id, key_id, wrapped.value().to_vec())
        };
        let master = provider.unwrap(&id, key_id, &wrapped)?;
        Ok(Self {
            db,
            cipher: Cipher::new(id, key_id, master)?,
        })
    }

    pub fn setting(&self, name: &str) -> Result<Option<Setting>, Error> {
        self.setting_bytes(name)?
            .map(|bytes| self.cipher.open(name, &bytes))
            .transpose()
    }

    fn setting_bytes(&self, name: &str) -> Result<Option<Vec<u8>>, Error> {
        validate_name(name)?;
        let tx = self.db.begin_read().map_err(db_error)?;
        let table = tx.open_table(SETTINGS).map_err(db_error)?;
        let Some(value) = table.get(name).map_err(db_error)? else {
            return Ok(None);
        };
        if value.value().len() > record::MAX_RECORD {
            return Err(Error::Bounds);
        }
        Ok(Some(value.value().to_vec()))
    }

    /// Caller supplies the timestamp so import and device-local operations do
    /// not stamp a user edit. Encryption is outside the redb writer section.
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
            json: r#"{"family":"material","contrast":"soft"}"#.into(),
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
            (read.json, read.updated_at),
            (pref().json, pref().updated_at)
        );
        let bytes = fs::read(path).unwrap();
        let expected = pref().json;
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
    fn imported_fingerprints_bind_only_after_review_and_preserve_the_source() {
        use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
        use ring::digest::{SHA256, digest};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.redb");
        let device = HostProvider([17; 32]);
        let db = ClientStore::create(&path, &device).unwrap();
        let endpoint = KnownHostEndpoint {
            profile_id: "id::x",
            address: "example.org",
            port: 2222,
        };
        let wire = b"test public key wire bytes";
        let expected: [u8; 32] = digest(&SHA256, wire).as_ref().try_into().unwrap();
        let fingerprint = format!("SHA256:{}", STANDARD_NO_PAD.encode(expected));
        let colon_hex = |bytes: &[u8]| {
            bytes
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(":")
        };
        let write_map = |text: String| {
            db.put_setting(
                imported_trust::NAME,
                &Setting {
                    json: text,
                    updated_at: 123,
                },
            )
            .unwrap();
        };
        for value in [
            &fingerprint,
            &colon_hex(&expected),
            &colon_hex(fingerprint.as_bytes()),
        ] {
            write_map(
                serde_json::json!({"id::x::ssh-ed25519":value, "id::ssh-rsa":"invalid"})
                    .to_string(),
            );
            assert_eq!(db.host_key_algorithms(endpoint).unwrap(), ["ssh-ed25519"]);
            assert_eq!(
                db.imported_host_fingerprint("id::x", "ssh-ed25519")
                    .unwrap(),
                Some(expected)
            );
            assert_eq!(
                db.imported_host_fingerprint("unrelated", "ssh-ed25519")
                    .unwrap(),
                None
            );
            assert!(matches!(
                db.imported_host_fingerprint("id::x", "ssh-rsa"),
                Err(Error::HostKeyReviewRequired)
            ));
        }
        for invalid in ["MD5:00:11", "SHA256:AAAA", "00:11", ""] {
            write_map(serde_json::json!({"id::x::ssh-ed25519":invalid}).to_string());
            assert!(matches!(
                db.imported_host_fingerprint("id::x", "ssh-ed25519"),
                Err(Error::HostKeyReviewRequired)
            ));
        }
        write_map(r#"{"id::x::ssh-ed25519":"first","id::x::ssh-ed25519":"second"}"#.to_owned());
        assert!(matches!(
            db.imported_host_fingerprint("id::x", "ssh-ed25519"),
            Err(Error::HostKeyReviewRequired)
        ));
        write_map("{}".to_owned());
        assert!(matches!(
            db.confirm_host_key(endpoint, "ssh-ed25519", wire, Some(expected)),
            Err(Error::HostTrustChanged)
        ));
        let original = serde_json::json!({"id::x::ssh-ed25519":fingerprint}).to_string();
        write_map(original.clone());
        assert!(matches!(
            db.remember_host_key(endpoint, "ssh-ed25519", wire),
            Err(Error::HostTrustChanged)
        ));
        assert!(matches!(
            db.confirm_host_key(endpoint, "ssh-ed25519", b"different", Some(expected)),
            Err(Error::HostKeyMismatch)
        ));
        assert!(db.host_key(endpoint, "ssh-ed25519").unwrap().is_none());
        db.confirm_host_key(endpoint, "ssh-ed25519", wire, Some(expected))
            .unwrap();
        drop(db);
        let db = ClientStore::open(&path, &device).unwrap();
        assert_eq!(
            db.host_key(endpoint, "ssh-ed25519").unwrap().as_deref(),
            Some(wire.as_slice())
        );
        let original_setting = db.setting(imported_trust::NAME).unwrap().unwrap();
        assert_eq!(
            (original_setting.json, original_setting.updated_at),
            (original, 123)
        );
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
                    json: "{]".into(),
                    updated_at: 0
                }
            ),
            Err(Error::Json)
        ));
    }
}
