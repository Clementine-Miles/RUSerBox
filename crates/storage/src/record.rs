//! Version 1 client record envelopes. Each table has a distinct AEAD purpose.
use std::sync::atomic::{AtomicU64, Ordering};

use ring::{
    aead, hkdf, hmac,
    rand::{SecureRandom, SystemRandom},
};
use rkyv::{rancor::Error as ArchiveError, util::AlignedVec};
use zeroize::{Zeroize, Zeroizing};

use crate::{Error, PrivateKey, Setting};

const HEADER: usize = 60;
const MAGIC: &[u8; 4] = b"RBXC";
const FORMAT: u8 = 1;
const ARCHIVE: u16 = 1;
const TAG: usize = 16;
const MAX_ARCHIVE: usize = 16 * 1024 * 1024;
#[derive(Clone, Copy)]
pub(super) struct RecordType {
    pub(super) purpose: &'static [u8],
    pub(super) max_archive: usize,
}
const SETTING: RecordType = RecordType {
    purpose: b"RUSerBox/client/toml_settings/v1",
    max_archive: MAX_ARCHIVE,
};
pub(super) const MAX_SETTING_RECORD: usize = HEADER + SETTING.max_archive + TAG;
const HOST_KEY: RecordType = RecordType {
    purpose: b"RUSerBox/client/known_hosts/v1",
    max_archive: 64 * 1024,
};
pub(super) const MAX_PIN_RECORD: usize = HEADER + HOST_KEY.max_archive + TAG;
const PRIVATE_KEY: RecordType = RecordType {
    purpose: b"RUSerBox/client/private_keys/v1",
    max_archive: 1024 * 1024,
};
pub(super) const MAX_PRIVATE_KEY_RECORD: usize = HEADER + PRIVATE_KEY.max_archive + TAG;
pub(super) const MAX_PRIVATE_KEY_CONTENT: usize = PRIVATE_KEY.max_archive - 256;

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct SettingArchive {
    toml: String,
    updated_at: i64,
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct PrivateKeyArchive {
    name: String,
    key: String,
    comment: Option<String>,
    updated_at: i64,
    rev: i64,
}

pub(super) fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::Random)?;
    Ok(bytes)
}

pub(super) struct Cipher {
    database_id: [u8; 16],
    pub(super) key_id: u32,
    master: Zeroizing<[u8; 32]>,
    writer_salt: [u8; 32],
    sequence: AtomicU64,
    private_key_names: hmac::Key,
}

impl Cipher {
    pub(super) fn new(
        database_id: [u8; 16],
        key_id: u32,
        master: Zeroizing<[u8; 32]>,
    ) -> Result<Self, Error> {
        let writer_salt = random()?;
        let extract = hkdf::Salt::new(hkdf::HKDF_SHA256, &database_id).extract(master.as_ref());
        let key_id_bytes = key_id.to_be_bytes();
        let info: [&[u8]; 2] = [b"RUSerBox/client/private_key_names/v1", &key_id_bytes];
        let private_key_names = extract
            .expand(&info, hmac::HMAC_SHA256)
            .map_err(|_| Error::Random)?
            .into();
        Ok(Self {
            database_id,
            key_id,
            master,
            writer_salt,
            sequence: AtomicU64::new(0),
            private_key_names,
        })
    }

    pub(super) fn seal(&self, name: &str, value: &Setting) -> Result<Vec<u8>, Error> {
        validate_name(name)?;
        if value.toml.len() > MAX_ARCHIVE - 256 {
            return Err(Error::Bounds);
        }
        validate_toml(&value.toml)?;
        let mut archived = SettingArchive {
            toml: value.toml.clone(),
            updated_at: value.updated_at,
        };
        let bytes = rkyv::to_bytes::<ArchiveError>(&archived);
        archived.toml.zeroize();
        self.seal_archive(SETTING, name.as_bytes(), bytes.map_err(|_| Error::Archive)?)
    }

    pub(super) fn seal_pin(&self, identity: &[u8], wire: &[u8]) -> Result<Vec<u8>, Error> {
        if wire.is_empty() || wire.len() > HOST_KEY.max_archive - 32 {
            return Err(Error::Bounds);
        }
        let bytes = rkyv::to_bytes::<ArchiveError>(&wire.to_vec()).map_err(|_| Error::Archive)?;
        self.seal_archive(HOST_KEY, identity, bytes)
    }

    pub(super) fn private_key_name(&self, name: &str) -> hmac::Tag {
        hmac::sign(&self.private_key_names, name.as_bytes())
    }

    pub(super) fn seal_private_key(&self, id: &str, value: &PrivateKey) -> Result<Vec<u8>, Error> {
        if value
            .key
            .len()
            .saturating_add(value.name.len())
            .saturating_add(value.comment.as_ref().map_or(0, String::len))
            > MAX_PRIVATE_KEY_CONTENT
        {
            return Err(Error::Bounds);
        }
        let mut archive = PrivateKeyArchive {
            name: value.name.clone(),
            key: value.key.to_string(),
            comment: value.comment.clone(),
            updated_at: value.updated_at,
            rev: value.rev,
        };
        let bytes = rkyv::to_bytes::<ArchiveError>(&archive);
        archive.key.zeroize();
        self.seal_archive(
            PRIVATE_KEY,
            id.as_bytes(),
            bytes.map_err(|_| Error::Archive)?,
        )
    }

    pub(super) fn open_private_key(&self, id: &str, record: &[u8]) -> Result<PrivateKey, Error> {
        self.read_archive(PRIVATE_KEY, id.as_bytes(), record, |aligned| {
            let archive = rkyv::from_bytes::<PrivateKeyArchive, ArchiveError>(aligned)
                .map_err(|_| Error::Archive)?;
            Ok(PrivateKey {
                id: id.to_owned(),
                name: archive.name,
                key: Zeroizing::new(archive.key),
                comment: archive.comment,
                updated_at: archive.updated_at,
                rev: archive.rev,
            })
        })
    }

    pub(super) fn seal_archive(
        &self,
        kind: RecordType,
        identity: &[u8],
        mut bytes: AlignedVec,
    ) -> Result<Vec<u8>, Error> {
        let len = bytes.len();
        if len > kind.max_archive {
            bytes.as_mut_slice().zeroize();
            return Err(Error::Bounds);
        }
        let mut payload = Zeroizing::new(bytes.to_vec());
        bytes.as_mut_slice().zeroize();
        let sequence = self
            .sequence
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| Error::NonceExhausted)?;
        let mut nonce = [0; 12];
        nonce[4..].copy_from_slice(&sequence.to_be_bytes());
        let mut record = Vec::with_capacity(HEADER + len + TAG);
        record.extend_from_slice(MAGIC);
        record.extend_from_slice(&[FORMAT, 0]);
        record.extend_from_slice(&ARCHIVE.to_be_bytes());
        record.extend_from_slice(&self.key_id.to_be_bytes());
        record.extend_from_slice(&self.writer_salt);
        record.extend_from_slice(&nonce);
        record.extend_from_slice(&(len as u32).to_be_bytes());
        let aad = associated(kind, &self.database_id, identity, &record);
        let key = derive(
            kind,
            &self.database_id,
            self.key_id,
            &self.master,
            &self.writer_salt,
        )?;
        let tag = key
            .seal_in_place_separate_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(aad),
                &mut payload,
            )
            .map_err(|_| Error::Authentication)?;
        record.extend_from_slice(&payload);
        record.extend_from_slice(tag.as_ref());
        Ok(record)
    }

    pub(super) fn open(&self, name: &str, record: &[u8]) -> Result<Setting, Error> {
        validate_name(name)?;
        self.read_archive(SETTING, name.as_bytes(), record, |aligned| {
            let archived = rkyv::from_bytes::<SettingArchive, ArchiveError>(aligned)
                .map_err(|_| Error::Archive)?;
            validate_toml(&archived.toml)?;
            Ok(Setting {
                toml: archived.toml,
                updated_at: archived.updated_at,
            })
        })
    }

    pub(super) fn open_pin(&self, identity: &[u8], record: &[u8]) -> Result<Vec<u8>, Error> {
        self.read_archive(HOST_KEY, identity, record, |aligned| {
            let wire =
                rkyv::from_bytes::<Vec<u8>, ArchiveError>(aligned).map_err(|_| Error::Archive)?;
            if wire.is_empty() {
                return Err(Error::Archive);
            }
            Ok(wire)
        })
    }

    pub(super) fn read_archive<T>(
        &self,
        kind: RecordType,
        identity: &[u8],
        record: &[u8],
        decode: impl FnOnce(&[u8]) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let header = record.get(..HEADER).ok_or(Error::Bounds)?;
        if &header[..4] != MAGIC {
            return Err(Error::Envelope);
        }
        if header[4] != FORMAT || header[5] != 0 || header[6..8] != ARCHIVE.to_be_bytes() {
            return Err(Error::Version);
        }
        let key_id = u32::from_be_bytes(header[8..12].try_into().unwrap());
        if key_id != self.key_id {
            return Err(Error::KeyId(key_id));
        }
        let len = u32::from_be_bytes(header[56..60].try_into().unwrap()) as usize;
        if len > kind.max_archive || record.len() != HEADER + len + TAG {
            return Err(Error::Bounds);
        }
        let key = derive(
            kind,
            &self.database_id,
            key_id,
            &self.master,
            header[12..44].try_into().unwrap(),
        )?;
        let nonce = aead::Nonce::assume_unique_for_key(header[44..56].try_into().unwrap());
        let aad = associated(kind, &self.database_id, identity, header);
        let mut ciphertext = Zeroizing::new(record[HEADER..].to_vec());
        let verified = key
            .open_in_place(nonce, aead::Aad::from(aad), &mut ciphertext)
            .map_err(|_| Error::Authentication)?;
        let mut aligned = AlignedVec::<16>::with_capacity(verified.len());
        aligned.extend_from_slice(verified);
        let result = decode(&aligned);
        aligned.as_mut_slice().zeroize();
        result
    }
}

pub(super) fn validate_name(name: &str) -> Result<(), Error> {
    if name.is_empty() || name.len() > 4096 {
        Err(Error::Bounds)
    } else {
        Ok(())
    }
}

fn validate_toml(toml: &str) -> Result<(), Error> {
    toml_edit::Document::parse(toml)
        .map(|_| ())
        .map_err(|_| Error::Toml)
}

fn associated(kind: RecordType, id: &[u8; 16], identity: &[u8], header: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(kind.purpose.len() + 16 + 4 + identity.len() + HEADER);
    aad.extend_from_slice(kind.purpose);
    aad.extend_from_slice(id);
    aad.extend_from_slice(&(identity.len() as u32).to_be_bytes());
    aad.extend_from_slice(identity);
    aad.extend_from_slice(header);
    aad
}

fn derive(
    kind: RecordType,
    database_id: &[u8; 16],
    key_id: u32,
    master: &[u8; 32],
    salt: &[u8; 32],
) -> Result<aead::LessSafeKey, Error> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(master);
    let key_id = key_id.to_be_bytes();
    let info = [kind.purpose, database_id, &key_id];
    let material = prk
        .expand(&info, &aead::AES_256_GCM)
        .map_err(|_| Error::Random)?;
    let mut bytes = Zeroizing::new([0_u8; 32]);
    material.fill(bytes.as_mut()).map_err(|_| Error::Random)?;
    let key =
        aead::UnboundKey::new(&aead::AES_256_GCM, bytes.as_ref()).map_err(|_| Error::Random)?;
    Ok(aead::LessSafeKey::new(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_versions_key_ids_and_cross_table_substitution_are_refused() {
        let cipher = Cipher::new([9; 16], 3, Zeroizing::new([6; 32])).unwrap();
        let setting = Setting {
            toml: "a = 1\n".into(),
            updated_at: 1,
        };
        let record = cipher.seal("name", &setting).unwrap();
        let with = |offset: usize, bytes: &[u8]| {
            let mut changed = record.clone();
            changed[offset..offset + bytes.len()].copy_from_slice(bytes);
            changed
        };
        // Header fields are checked before authentication, so a newer
        // format reads as unsupported rather than as tampering.
        assert!(matches!(
            cipher.open("name", &with(0, b"RBXD")),
            Err(Error::Envelope)
        ));
        assert!(matches!(
            cipher.open("name", &with(4, &[2])),
            Err(Error::Version)
        ));
        assert!(matches!(
            cipher.open("name", &with(5, &[1])),
            Err(Error::Version)
        ));
        assert!(matches!(
            cipher.open("name", &with(6, &2u16.to_be_bytes())),
            Err(Error::Version)
        ));
        assert!(matches!(
            cipher.open("name", &with(8, &4u32.to_be_bytes())),
            Err(Error::KeyId(4))
        ));
        assert!(matches!(
            cipher.open("name", &with(56, &u32::MAX.to_be_bytes())),
            Err(Error::Bounds)
        ));
        // A rotated-key reader refuses old records by ID rather than guessing.
        let rotated = Cipher::new([9; 16], 4, Zeroizing::new([6; 32])).unwrap();
        assert!(matches!(
            rotated.open("name", &record),
            Err(Error::KeyId(3))
        ));

        // A record moved to another table or row does not authenticate there.
        let pin = cipher.seal_pin(b"name", b"wire").unwrap();
        assert!(matches!(
            cipher.open("name", &pin),
            Err(Error::Authentication)
        ));
        assert!(matches!(
            cipher.open_pin(b"name", &record),
            Err(Error::Authentication)
        ));
        assert!(matches!(
            cipher.open("other-name", &record),
            Err(Error::Authentication)
        ));
        // Two writers (different salts) never produce interchangeable records.
        let second = Cipher::new([9; 16], 3, Zeroizing::new([6; 32])).unwrap();
        assert_eq!(second.open("name", &record).unwrap().toml, setting.toml);
        assert_ne!(
            second.seal("name", &setting).unwrap()[12..44],
            record[12..44]
        );
        // Wrong master key.
        let wrong = Cipher::new([9; 16], 3, Zeroizing::new([7; 32])).unwrap();
        assert!(matches!(
            wrong.open("name", &record),
            Err(Error::Authentication)
        ));
    }

    #[test]
    fn pinned_keys_require_their_original_table_and_record_identity() {
        let cipher = Cipher::new([4; 16], 1, Zeroizing::new([5; 32])).unwrap();
        let sealed = cipher.seal_pin(b"first", b"fixture public key").unwrap();
        assert!(matches!(
            cipher.open("first", &sealed),
            Err(Error::Authentication)
        ));
        assert!(matches!(
            cipher.open_pin(b"other", &sealed),
            Err(Error::Authentication)
        ));
        assert_eq!(
            cipher.open_pin(b"first", &sealed).unwrap(),
            b"fixture public key"
        );
    }

    #[test]
    fn authenticated_but_invalid_archive_reaches_bytecheck() {
        let cipher = Cipher::new([1; 16], 1, Zeroizing::new([9; 32])).unwrap();
        let mut record = cipher
            .seal(
                "pref",
                &Setting {
                    toml: String::new(),
                    updated_at: 0,
                },
            )
            .unwrap();
        record.truncate(HEADER);
        record[44..56].copy_from_slice(&[1; 12]); // unused by the test writer
        record[56..60].copy_from_slice(&1u32.to_be_bytes());
        let aad = associated(SETTING, &cipher.database_id, b"pref", &record);
        let mut invalid = vec![0xff];
        derive(
            SETTING,
            &cipher.database_id,
            cipher.key_id,
            &cipher.master,
            &cipher.writer_salt,
        )
        .unwrap()
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key([1; 12]),
            aead::Aad::from(aad),
            &mut invalid,
        )
        .unwrap();
        record.extend_from_slice(&invalid);
        assert!(matches!(cipher.open("pref", &record), Err(Error::Archive)));
    }

    #[test]
    fn toml_settings_refuse_legacy_records_and_excessive_nesting() {
        let cipher = Cipher::new([2; 16], 1, Zeroizing::new([10; 32])).unwrap();
        let archive = rkyv::to_bytes::<ArchiveError>(&SettingArchive {
            toml: r#"{"appearance":"dark"}"#.into(),
            updated_at: 7,
        })
        .unwrap();
        let retired = RecordType {
            purpose: b"RUSerBox/client/settings/v1",
            max_archive: MAX_ARCHIVE,
        };
        let record = cipher.seal_archive(retired, b"pref", archive).unwrap();
        assert!(matches!(
            cipher.open("pref", &record),
            Err(Error::Authentication)
        ));

        let deep = format!("nested = {}0{}", "[".repeat(4096), "]".repeat(4096));
        assert!(matches!(
            cipher.seal(
                "pref",
                &Setting {
                    toml: deep,
                    updated_at: 8
                }
            ),
            Err(Error::Toml)
        ));
    }
}
