//! Passphrase-authenticated, gzip-compressed native backup envelopes.
//! The client repository owns the payload schema and restore policy.

use std::io::{Read, Write};

use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use zeroize::Zeroizing;

use crate::{Error, Result, key};

pub const MAX_BACKUP_BYTES: usize = 256 * 1024 * 1024;
const MAX_ENVELOPE_BYTES: usize = 384 * 1024 * 1024;
const MAX_PASSWORD_BYTES: usize = 4096;
const AGE_ARMOR: &[u8] = b"-----BEGIN AGE ENCRYPTED FILE-----";
const AGE_BINARY: &[u8] = b"age-encryption.org/v1\n";
const GZIP: &[u8] = &[0x1f, 0x8b];

/// Compress a native payload and seal it in passphrase-mode armored age.
/// Call from a storage worker because compression and key derivation block.
pub fn seal(plain: &[u8], password: &str) -> Result<Vec<u8>> {
    validate_password(password)?;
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

/// Authenticate an armored or binary age envelope before decompressing its
/// gzip payload. Callers must validate the payload schema before restoring it.
pub fn open(file: &[u8], password: &str) -> Result<Zeroizing<Vec<u8>>> {
    open_with_limits(file, password, MAX_ENVELOPE_BYTES, MAX_BACKUP_BYTES)
}

/// Enforce smaller limits for callers with a tighter memory budget.
pub fn open_with_limits(
    file: &[u8],
    password: &str,
    envelope_limit: usize,
    payload_limit: usize,
) -> Result<Zeroizing<Vec<u8>>> {
    validate_password(password)?;
    let envelope_limit = envelope_limit.min(MAX_ENVELOPE_BYTES);
    if file.is_empty() || file.len() > envelope_limit {
        return Err(Error::Unreadable("invalid backup envelope size".into()));
    }
    let file = file.trim_ascii_start();
    if !file.starts_with(AGE_ARMOR) && !file.starts_with(AGE_BINARY) {
        return Err(Error::Unreadable("expected an age backup envelope".into()));
    }
    let compressed = key::open_password_bounded(file, password, envelope_limit)?
        .ok_or_else(|| Error::PasswordMismatch("backup".into()))?;
    if !compressed.starts_with(GZIP) {
        return Err(Error::Unreadable("expected a gzip backup payload".into()));
    }
    let payload = read_bounded(
        MultiGzDecoder::new(compressed.as_slice()),
        payload_limit.min(MAX_BACKUP_BYTES),
    )?;
    if payload.is_empty() {
        return Err(Error::Unreadable("empty backup payload".into()));
    }
    Ok(payload)
}

fn validate_password(password: &str) -> Result<()> {
    if password.is_empty() {
        return Err(Error::PasswordMissing);
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(Error::Host("backup password exceeds the size limit".into()));
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWORD: &str = "native-backup-test-password";
    // Synthetic native payload. The backup envelope can carry arbitrary bytes
    // and this fixture makes no assumptions about the repository's schema.
    const PAYLOAD: &[u8] = b"RUSerBox native backup fixture\0\x01\xff\x0a";

    #[test]
    fn native_envelope_round_trips_and_authenticates_armored_and_binary_age() {
        let sealed = seal(PAYLOAD, PASSWORD).unwrap();
        assert!(sealed.starts_with(AGE_ARMOR));
        assert_eq!(&*open(&sealed, PASSWORD).unwrap(), PAYLOAD);
        assert!(matches!(
            open(&sealed, "wrong"),
            Err(Error::PasswordMismatch(_))
        ));

        let mut binary = Vec::new();
        age::armor::ArmoredReader::new(sealed.as_slice())
            .read_to_end(&mut binary)
            .unwrap();
        assert!(binary.starts_with(AGE_BINARY));
        assert_eq!(&*open(&binary, PASSWORD).unwrap(), PAYLOAD);
        let mut excessive_work = binary.clone();
        let factor = excessive_work
            .windows(4)
            .position(|window| window == b" 17\n")
            .expect("native scrypt work factor");
        excessive_work[factor + 1..factor + 3].copy_from_slice(b"21");
        assert!(matches!(
            open(&excessive_work, PASSWORD),
            Err(Error::Unreadable(_))
        ));
        *binary.last_mut().unwrap() ^= 1;
        assert!(matches!(open(&binary, PASSWORD), Err(Error::Unreadable(_))));
    }

    #[test]
    fn requires_an_age_envelope_with_a_gzip_payload() {
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(PAYLOAD).unwrap();
        let gzip = gzip.finish().unwrap();
        for input in [
            br#"{"hosts":[]}"#.as_slice(),
            gzip.as_slice(),
            b"TEtGTF9FTkNfVjA=",
        ] {
            assert!(matches!(open(input, PASSWORD), Err(Error::Unreadable(_))));
        }
        let sealed_without_gzip = key::seal_with_password(PAYLOAD, PASSWORD).unwrap();
        assert!(matches!(
            open(&sealed_without_gzip, PASSWORD),
            Err(Error::Unreadable(_))
        ));
    }

    #[test]
    fn rejects_empty_or_oversize_passwords_and_excessive_expansion() {
        assert!(matches!(open(PAYLOAD, ""), Err(Error::PasswordMissing)));
        assert!(matches!(seal(PAYLOAD, ""), Err(Error::PasswordMissing)));
        let oversized = "a".repeat(MAX_PASSWORD_BYTES + 1);
        assert!(matches!(open(PAYLOAD, &oversized), Err(Error::Host(_))));
        assert!(matches!(seal(PAYLOAD, &oversized), Err(Error::Host(_))));
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(PAYLOAD).unwrap();
        let gzip = gzip.finish().unwrap();
        assert!(matches!(
            read_bounded(MultiGzDecoder::new(gzip.as_slice()), PAYLOAD.len() - 1),
            Err(Error::Unreadable(_))
        ));
    }
}
