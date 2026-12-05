// SPDX-License-Identifier: GPL-3.0-only
// Derived from the backup envelope of the former `crates/sync` (from the
// `fl_lib` Rust components). See THIRD_PARTY_NOTICES.md.

//! Passphrase-sealed, gzip-compressed age envelope for portable backups.
//!
//! The format is `age -p -a` (scrypt recipient, ASCII armor) around a gzip
//! stream. Binary age input is also accepted. It replaces the envelope that
//! lived in the removed `ruserbox-sync` crate and reads every file it wrote
//! (see `test/fixtures/backup`).

use std::io::{Read, Write};

use age::secrecy::SecretString;
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use zeroize::Zeroizing;

use crate::backup::BackupError;

/// scrypt work factor written into new envelopes (log2 of N).
const WORK_FACTOR: u8 = 17;
/// Highest work factor accepted when opening, bounding memory and time.
const MAX_WORK_FACTOR: u8 = 20;
const MAX_PASSWORD_BYTES: usize = 4096;
const AGE_ARMOR: &[u8] = b"-----BEGIN AGE ENCRYPTED FILE-----";
const AGE_BINARY: &[u8] = b"age-encryption.org/v1\n";
const GZIP: &[u8] = &[0x1f, 0x8b];

/// Compress `plain` and seal it to `password`. Blocks: call from the storage worker.
pub(crate) fn seal(plain: &[u8], password: &str) -> Result<Vec<u8>, BackupError> {
    validate_password(password)?;
    if plain.is_empty() {
        return Err(BackupError::Format);
    }
    let mut compressed = Zeroizing::new(Vec::new());
    let mut gzip = GzEncoder::new(&mut *compressed, Compression::default());
    gzip.write_all(plain).map_err(|_| BackupError::Encryption)?;
    gzip.finish().map_err(|_| BackupError::Encryption)?;
    seal_age(&compressed, password)
}

fn seal_age(plain: &[u8], password: &str) -> Result<Vec<u8>, BackupError> {
    let mut recipient = age::scrypt::Recipient::new(SecretString::from(password.to_owned()));
    recipient.set_work_factor(WORK_FACTOR);
    let encryptor =
        age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
            .map_err(|_| BackupError::Encryption)?;
    let mut out = Vec::new();
    let armored = age::armor::ArmoredWriter::wrap_output(&mut out, age::armor::Format::AsciiArmor)
        .map_err(|_| BackupError::Encryption)?;
    let mut writer = encryptor
        .wrap_output(armored)
        .map_err(|_| BackupError::Encryption)?;
    writer
        .write_all(plain)
        .and_then(|()| writer.finish())
        .and_then(|armored| armored.finish())
        .map_err(|_| BackupError::Encryption)?;
    Ok(out)
}

/// Authenticate the envelope, then decompress at most `payload_limit` bytes.
/// Callers validate the payload schema before restoring it.
pub(crate) fn open(
    file: &[u8],
    password: &str,
    envelope_limit: usize,
    payload_limit: usize,
) -> Result<Zeroizing<Vec<u8>>, BackupError> {
    validate_password(password)?;
    if file.is_empty() || file.len() > envelope_limit {
        return Err(BackupError::Limit);
    }
    let file = file.trim_ascii_start();
    if !file.starts_with(AGE_ARMOR) && !file.starts_with(AGE_BINARY) {
        return Err(BackupError::Format);
    }
    let decryptor = age::Decryptor::new(age::armor::ArmoredReader::new(file))
        .map_err(|_| BackupError::Encryption)?;
    let mut identity = age::scrypt::Identity::new(SecretString::from(password.to_owned()));
    identity.set_max_work_factor(MAX_WORK_FACTOR);
    let reader = match decryptor.decrypt(std::iter::once(&identity as &dyn age::Identity)) {
        Ok(reader) => reader,
        Err(age::DecryptError::DecryptionFailed | age::DecryptError::NoMatchingKeys) => {
            return Err(BackupError::WrongPassword);
        }
        Err(_) => return Err(BackupError::Encryption),
    };
    let compressed = read_bounded(reader, envelope_limit, BackupError::Encryption)?;
    if !compressed.starts_with(GZIP) {
        return Err(BackupError::Format);
    }
    let payload = read_bounded(
        MultiGzDecoder::new(compressed.as_slice()),
        payload_limit,
        BackupError::Limit,
    )?;
    if payload.is_empty() {
        return Err(BackupError::Format);
    }
    Ok(payload)
}

fn validate_password(password: &str) -> Result<(), BackupError> {
    if password.is_empty() {
        return Err(BackupError::PasswordMissing);
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(BackupError::Limit);
    }
    Ok(())
}

/// Reads at most `limit` bytes. A failed read (authentication included) is
/// `Encryption`; a longer input is `over`.
fn read_bounded(
    reader: impl Read,
    limit: usize,
    over: BackupError,
) -> Result<Zeroizing<Vec<u8>>, BackupError> {
    let mut output = Zeroizing::new(Vec::new());
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut output)
        .map_err(|_| BackupError::Encryption)?;
    if output.len() > limit {
        return Err(over);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWORD: &str = "native-backup-test-password";
    const PAYLOAD: &[u8] = b"RUSerBox native backup fixture\0\x01\xff\x0a";
    const LIMIT: usize = 1 << 20;

    fn fixture(name: &str) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test/fixtures/backup")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    #[test]
    fn round_trips_and_authenticates_armored_and_binary_age() {
        let sealed = seal(PAYLOAD, PASSWORD).unwrap();
        assert!(sealed.starts_with(AGE_ARMOR));
        assert_eq!(&*open(&sealed, PASSWORD, LIMIT, LIMIT).unwrap(), PAYLOAD);
        assert!(matches!(
            open(&sealed, "wrong", LIMIT, LIMIT),
            Err(BackupError::WrongPassword)
        ));

        let mut binary = Vec::new();
        age::armor::ArmoredReader::new(sealed.as_slice())
            .read_to_end(&mut binary)
            .unwrap();
        assert!(binary.starts_with(AGE_BINARY));
        assert_eq!(&*open(&binary, PASSWORD, LIMIT, LIMIT).unwrap(), PAYLOAD);
        let mut excessive_work = binary.clone();
        let factor = excessive_work
            .windows(4)
            .position(|window| window == b" 17\n")
            .expect("native scrypt work factor");
        excessive_work[factor + 1..factor + 3].copy_from_slice(b"21");
        assert!(matches!(
            open(&excessive_work, PASSWORD, LIMIT, LIMIT),
            Err(BackupError::Encryption)
        ));
        *binary.last_mut().unwrap() ^= 1;
        assert!(matches!(
            open(&binary, PASSWORD, LIMIT, LIMIT),
            Err(BackupError::Encryption)
        ));
    }

    /// Written with `ruserbox_sync::backup::seal(…, "fixture-password")`
    /// (age 0.11.5) from commit `366d025`, the last one with that crate.
    #[test]
    fn opens_an_envelope_written_before_the_age_upgrade() {
        let file = fixture("backup-age011.age");
        assert_eq!(
            &*open(&file, "fixture-password", LIMIT, LIMIT).unwrap(),
            b"RUSerBox backup fixture: age 0.11 envelope, written before the age 0.13 upgrade.\n"
        );
        assert!(matches!(
            open(&file, "wrong", LIMIT, LIMIT),
            Err(BackupError::WrongPassword)
        ));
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
            assert!(matches!(
                open(input, PASSWORD, LIMIT, LIMIT),
                Err(BackupError::Format)
            ));
        }
        let sealed_without_gzip = seal_age(PAYLOAD, PASSWORD).unwrap();
        assert!(matches!(
            open(&sealed_without_gzip, PASSWORD, LIMIT, LIMIT),
            Err(BackupError::Format)
        ));
    }

    #[test]
    fn rejects_empty_or_oversize_passwords_and_excessive_expansion() {
        assert!(matches!(
            open(PAYLOAD, "", LIMIT, LIMIT),
            Err(BackupError::PasswordMissing)
        ));
        assert!(matches!(
            seal(PAYLOAD, ""),
            Err(BackupError::PasswordMissing)
        ));
        let oversized = "a".repeat(MAX_PASSWORD_BYTES + 1);
        assert!(matches!(
            open(PAYLOAD, &oversized, LIMIT, LIMIT),
            Err(BackupError::Limit)
        ));
        assert!(matches!(seal(PAYLOAD, &oversized), Err(BackupError::Limit)));
        let sealed = seal(&[0; 4096], PASSWORD).unwrap();
        assert!(matches!(
            open(&sealed, PASSWORD, LIMIT, 4095),
            Err(BackupError::Limit)
        ));
        assert!(matches!(
            open(&sealed, PASSWORD, sealed.len() - 1, LIMIT),
            Err(BackupError::Limit)
        ));
    }
}
