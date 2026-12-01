//! Compatibility with existing passphrase-protected exports.
//! The contents and restore policy belong to the client repository.

use std::{
    io::{Read, Write},
    num::NonZeroU32,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use ring::{aead, pbkdf2};
use zeroize::Zeroizing;

use crate::{Error, Result, key};

pub const MAX_BACKUP_BYTES: usize = 256 * 1024 * 1024;
const MAX_ENVELOPE_BYTES: usize = 384 * 1024 * 1024;
const AGE_ARMOR: &[u8] = b"-----BEGIN AGE ENCRYPTED FILE-----";
const AGE_BINARY: &[u8] = b"age-encryption.org/v1\n";
const LEGACY_ENCODED: &[u8] = b"TEtGTF9FTkNfVjA";
const V01: &[u8] = b"LKFL_ENC_V01";
const V02: &[u8] = b"LKFL_ENC_V02";

/// Write the same gzip and passphrase-mode armored age envelope as the legacy client.
/// Call from a storage worker because the password derivation is synchronous.
pub fn seal(plain: &[u8], password: &str) -> Result<Vec<u8>> {
    if password.is_empty() {
        return Err(Error::PasswordMissing);
    }
    if plain.is_empty() || plain.len() > MAX_BACKUP_BYTES {
        return Err(Error::Host("invalid backup size".into()));
    }
    let mut compressed = Zeroizing::new(Vec::new());
    let mut gzip = GzEncoder::new(&mut *compressed, Compression::default());
    gzip.write_all(plain)
        .map_err(|err| Error::Host(err.to_string()))?;
    gzip.finish().map_err(|err| Error::Host(err.to_string()))?;
    key::seal_with_password(&compressed, password)
}

/// Read the authenticated plaintext as JSON bytes, with historical gzip support.
/// Reading a payload does not activate it or interpret its schema.
pub fn open(file: &[u8], password: Option<&str>) -> Result<Zeroizing<Vec<u8>>> {
    if file.is_empty() || file.len() > MAX_ENVELOPE_BYTES {
        return Err(Error::Unreadable("invalid backup envelope size".into()));
    }
    let trimmed = file.trim_ascii_start();
    let plain = if trimmed.starts_with(AGE_ARMOR) || trimmed.starts_with(AGE_BINARY) {
        let password = require_password(password)?;
        key::open_password_bounded(trimmed, password, MAX_ENVELOPE_BYTES)?
            .ok_or_else(wrong_password)?
    } else if trimmed.starts_with(LEGACY_ENCODED) {
        open_legacy(trimmed.trim_ascii_end(), require_password(password)?)?
    } else {
        return unwrap_gzip(file);
    };
    unwrap_gzip(&plain)
}

fn require_password(password: Option<&str>) -> Result<&str> {
    password
        .filter(|p| !p.is_empty())
        .ok_or(Error::PasswordMissing)
}

fn wrong_password() -> Error {
    Error::PasswordMismatch("backup".into())
}

fn unwrap_gzip(bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        read_bounded(MultiGzDecoder::new(bytes), MAX_BACKUP_BYTES)
    } else if bytes.len() <= MAX_BACKUP_BYTES {
        Ok(Zeroizing::new(bytes.to_vec()))
    } else {
        Err(Error::Unreadable(
            "backup exceeds the plaintext limit".into(),
        ))
    }
}

pub(crate) fn read_bounded(reader: impl Read, limit: usize) -> Result<Zeroizing<Vec<u8>>> {
    let mut output = Zeroizing::new(Vec::new());
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut output)
        .map_err(|err| Error::Unreadable(err.to_string()))?;
    if output.len() > limit {
        return Err(Error::Unreadable(
            "input exceeds the plaintext limit".into(),
        ));
    }
    Ok(output)
}

fn open_legacy(input: &[u8], password: &str) -> Result<Zeroizing<Vec<u8>>> {
    let malformed = || Error::Unreadable("invalid LKFL backup envelope".into());
    let mut encrypted = Zeroizing::new(STANDARD.decode(input).map_err(|_| malformed())?);
    let (offset, rounds) = if encrypted.starts_with(V02) {
        let offset = V02.len() + 4;
        let bytes = encrypted.get(V02.len()..offset).ok_or_else(malformed)?;
        let rounds = u32::from_be_bytes(bytes.try_into().unwrap());
        (offset, rounds)
    } else if encrypted.starts_with(V01) {
        (V01.len(), 100_000)
    } else {
        return Err(malformed());
    };
    let rounds = NonZeroU32::new(rounds)
        .filter(|v| v.get() <= 2_000_000)
        .ok_or_else(malformed)?;
    let [salt, nonce, ciphertext] = encrypted
        .get_mut(offset..)
        .and_then(|bytes| {
            if bytes.len() < 32 + 12 + 16 {
                return None;
            }
            let (salt, bytes) = bytes.split_at_mut(32);
            let (nonce, ciphertext) = bytes.split_at_mut(12);
            Some([salt, nonce, ciphertext])
        })
        .ok_or_else(malformed)?;
    let mut derived = Zeroizing::new([0u8; 32]);
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        rounds,
        salt,
        password.as_bytes(),
        &mut *derived,
    );
    let key = aead::UnboundKey::new(&aead::AES_256_GCM, &*derived).map_err(|_| malformed())?;
    let nonce = aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| malformed())?;
    let plaintext = aead::LessSafeKey::new(key)
        .open_in_place(nonce, aead::Aad::empty(), ciphertext)
        .map_err(|_| wrong_password())?;
    Ok(Zeroizing::new(plaintext.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const PASSWORD: &str = "fixture-password";
    const EXPECTED: &[u8] = include_bytes!("../../../test/fixtures/backup/backup_v4.json");

    #[test]
    fn reads_genuine_exports_in_each_historical_envelope() {
        let fixtures: &[&[u8]] = &[
            include_bytes!("../../../test/fixtures/backup/lkfl_enc_v01.txt"),
            include_bytes!("../../../test/fixtures/backup/lkfl_enc_v02.txt"),
            include_bytes!("../../../test/fixtures/backup/age_armored.txt"),
            include_bytes!("../../../test/fixtures/backup/age_binary.age"),
        ];
        let expected: Value = serde_json::from_slice(EXPECTED).unwrap();
        for &file in fixtures {
            let plain = open(file, Some(PASSWORD)).unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&plain).unwrap(), expected);
            assert!(matches!(open(file, None), Err(Error::PasswordMissing)));
            assert!(matches!(
                open(file, Some("wrong")),
                Err(Error::PasswordMismatch(_))
            ));
        }
    }

    #[test]
    fn writes_a_compatible_armored_gzip_export() {
        let sealed = seal(EXPECTED, PASSWORD).unwrap();
        assert!(sealed.starts_with(AGE_ARMOR));
        assert_eq!(&*open(&sealed, Some(PASSWORD)).unwrap(), EXPECTED);
        assert_eq!(&*open(EXPECTED, None).unwrap(), EXPECTED);
    }

    #[test]
    fn rejects_invalid_pbkdf_cost_and_expansion_beyond_a_limit() {
        let mut bytes = V02.to_vec();
        bytes.extend_from_slice(&2_000_001u32.to_be_bytes());
        bytes.resize(64, 0);
        assert!(matches!(
            open(STANDARD.encode(bytes).as_bytes(), Some(PASSWORD)),
            Err(Error::Unreadable(_))
        ));
        assert!(matches!(
            read_bounded(&[1, 2, 3][..], 2),
            Err(Error::Unreadable(_))
        ));
    }
}
