//! Version 1 client setting envelope. The v44 setting JSON remains an exchange value.
use std::sync::atomic::{AtomicU64, Ordering};

use ring::{
    aead, hkdf,
    rand::{SecureRandom, SystemRandom},
};
use rkyv::{rancor::Error as ArchiveError, util::AlignedVec};
use zeroize::{Zeroize, Zeroizing};

use crate::{Error, Setting};

const HEADER: usize = 60;
const MAGIC: &[u8; 4] = b"RBXC";
const FORMAT: u8 = 1;
const ARCHIVE: u16 = 1;
const TAG: usize = 16;
const MAX_ARCHIVE: usize = 16 * 1024 * 1024;
pub(super) const MAX_RECORD: usize = HEADER + MAX_ARCHIVE + TAG;
const PURPOSE: &[u8] = b"RUSerBox/client/settings/v1";

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct SettingArchive {
    json: String,
    updated_at: i64,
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
    writer_key: aead::LessSafeKey,
    sequence: AtomicU64,
}

impl Cipher {
    pub(super) fn new(
        database_id: [u8; 16],
        key_id: u32,
        master: Zeroizing<[u8; 32]>,
    ) -> Result<Self, Error> {
        let writer_salt = random()?;
        let writer_key = derive(&database_id, key_id, &master, &writer_salt)?;
        Ok(Self {
            database_id,
            key_id,
            master,
            writer_salt,
            writer_key,
            sequence: AtomicU64::new(0),
        })
    }

    pub(super) fn seal(&self, name: &str, value: &Setting) -> Result<Vec<u8>, Error> {
        validate_name(name)?;
        if value.json.len() > MAX_ARCHIVE - 256 {
            return Err(Error::Bounds);
        }
        validate_json(&value.json)?;
        let mut archived = SettingArchive {
            json: value.json.clone(),
            updated_at: value.updated_at,
        };
        let bytes = rkyv::to_bytes::<ArchiveError>(&archived);
        archived.json.zeroize();
        let mut bytes = bytes.map_err(|_| Error::Archive)?;
        let len = bytes.len();
        if len > MAX_ARCHIVE {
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
        let aad = associated(&self.database_id, name, &record);
        let tag = self
            .writer_key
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
        if len > MAX_ARCHIVE || record.len() != HEADER + len + TAG {
            return Err(Error::Bounds);
        }
        let key = derive(
            &self.database_id,
            key_id,
            &self.master,
            header[12..44].try_into().unwrap(),
        )?;
        let nonce = aead::Nonce::assume_unique_for_key(header[44..56].try_into().unwrap());
        let aad = associated(&self.database_id, name, header);
        let mut ciphertext = Zeroizing::new(record[HEADER..].to_vec());
        let verified = key
            .open_in_place(nonce, aead::Aad::from(aad), &mut ciphertext)
            .map_err(|_| Error::Authentication)?;
        let mut aligned = AlignedVec::<16>::with_capacity(verified.len());
        aligned.extend_from_slice(verified);
        let result = rkyv::from_bytes::<SettingArchive, ArchiveError>(&aligned);
        aligned.as_mut_slice().zeroize();
        let archived = result.map_err(|_| Error::Archive)?;
        validate_json(&archived.json)?;
        Ok(Setting {
            json: archived.json,
            updated_at: archived.updated_at,
        })
    }
}

pub(super) fn validate_name(name: &str) -> Result<(), Error> {
    if name.is_empty() || name.len() > 4096 {
        Err(Error::Bounds)
    } else {
        Ok(())
    }
}

fn validate_json(json: &str) -> Result<(), Error> {
    // Validate without building a second in-memory object containing the value.
    serde_json::from_str::<serde::de::IgnoredAny>(json)
        .map(|_| ())
        .map_err(|_| Error::Json)
}

fn associated(id: &[u8; 16], name: &str, header: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(PURPOSE.len() + 16 + 4 + name.len() + HEADER);
    aad.extend_from_slice(PURPOSE);
    aad.extend_from_slice(id);
    aad.extend_from_slice(&(name.len() as u32).to_be_bytes());
    aad.extend_from_slice(name.as_bytes());
    aad.extend_from_slice(header);
    aad
}

fn derive(
    database_id: &[u8; 16],
    key_id: u32,
    master: &[u8; 32],
    salt: &[u8; 32],
) -> Result<aead::LessSafeKey, Error> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(master);
    let key_id = key_id.to_be_bytes();
    let info = [PURPOSE, database_id, &key_id];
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
    fn authenticated_but_invalid_archive_reaches_bytecheck() {
        let cipher = Cipher::new([1; 16], 1, Zeroizing::new([9; 32])).unwrap();
        let mut record = cipher
            .seal(
                "pref",
                &Setting {
                    json: String::from("null"),
                    updated_at: 0,
                },
            )
            .unwrap();
        record.truncate(HEADER);
        record[44..56].copy_from_slice(&[1; 12]); // unused by the test writer
        record[56..60].copy_from_slice(&1u32.to_be_bytes());
        let aad = associated(&cipher.database_id, "pref", &record);
        let mut invalid = vec![0xff];
        cipher
            .writer_key
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key([1; 12]),
                aead::Aad::from(aad),
                &mut invalid,
            )
            .unwrap();
        record.extend_from_slice(&invalid);
        assert!(matches!(cipher.open("pref", &record), Err(Error::Archive)));
    }
}
