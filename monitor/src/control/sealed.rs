use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

use ring::{
    aead, hkdf,
    rand::{SecureRandom, SystemRandom},
};
use rkyv::util::AlignedVec;
use zeroize::{Zeroize, Zeroizing};

use super::Error;

const MARKER: &[u8; 8] = b"RBMC\x01\x00\x00\x01";
const HEADER: usize = MARKER.len() + 32 + 4;
const TAG: usize = 16;
const MAX_ARCHIVE: usize = 128 * 1024;
const NONCE: [u8; 12] = [0; 12];
const PURPOSE: &[u8] = b"RUSerBox/monitor/control/account/v1";

pub(super) fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::Random)?;
    Ok(bytes)
}

pub(super) fn ensure_private_dir(path: &Path) -> Result<(), Error> {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path)?;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(Error::Permissions);
    }
    Ok(())
}

pub(super) fn key_file(dir: &Path, provision: bool) -> Result<Zeroizing<[u8; 32]>, Error> {
    let path = dir.join("credentials.key");
    match read_key(&path) {
        Err(Error::Io(error)) if provision && error.kind() == std::io::ErrorKind::NotFound => {
            let key = Zeroizing::new(random::<32>()?);
            let mut staged = tempfile::NamedTempFile::new_in(dir)?;
            staged.write_all(key.as_ref())?;
            staged.as_file().sync_all()?;
            match staged.persist_noclobber(&path) {
                Ok(_) => {
                    File::open(dir)?.sync_all()?;
                    Ok(key)
                }
                Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                    read_key(&path)
                }
                Err(error) => Err(error.error.into()),
            }
        }
        found => found,
    }
}

fn read_key(path: &Path) -> Result<Zeroizing<[u8; 32]>, Error> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o777 != 0o600 {
        return Err(Error::Permissions);
    }
    if metadata.len() != 32 {
        return Err(Error::Archive);
    }
    let mut key = Zeroizing::new([0; 32]);
    file.read_exact(key.as_mut())?;
    Ok(key)
}

pub(super) struct Sealer {
    pub database: [u8; 16],
    pub master: Zeroizing<[u8; 32]>,
}

impl Sealer {
    pub fn seal(&self, mut archive: AlignedVec) -> Result<Vec<u8>, Error> {
        let len = archive.len();
        if len > MAX_ARCHIVE {
            archive.as_mut_slice().zeroize();
            return Err(Error::Archive);
        }
        let mut payload = Zeroizing::new(archive.to_vec());
        archive.as_mut_slice().zeroize();
        // A fresh 256-bit derivation salt assigns one encryption to each derived key,
        // including writes made after a restart or from a restored database copy.
        let salt = random::<32>()?;
        let mut record = Vec::with_capacity(HEADER + len + TAG);
        record.extend_from_slice(MARKER);
        record.extend_from_slice(&salt);
        record.extend_from_slice(&(len as u32).to_be_bytes());
        let tag = self
            .key(&salt)?
            .seal_in_place_separate_tag(
                aead::Nonce::assume_unique_for_key(NONCE),
                aead::Aad::from(record.as_slice()),
                &mut payload,
            )
            .map_err(|_| Error::Archive)?;
        record.extend_from_slice(&payload);
        record.extend_from_slice(tag.as_ref());
        Ok(record)
    }

    pub fn open<R>(
        &self,
        record: &[u8],
        read: impl FnOnce(&[u8]) -> Result<R, Error>,
    ) -> Result<R, Error> {
        let (header, tail) = record.split_at_checked(HEADER).ok_or(Error::Archive)?;
        if &header[..MARKER.len()] != MARKER {
            return Err(Error::Archive);
        }
        let len = u32::from_be_bytes(header[HEADER - 4..].try_into().unwrap()) as usize;
        if len > MAX_ARCHIVE || tail.len() != len + TAG {
            return Err(Error::Archive);
        }
        let salt = &header[MARKER.len()..HEADER - 4];
        let mut payload = Zeroizing::new(tail.to_vec());
        let plaintext = self
            .key(salt)?
            .open_in_place(
                aead::Nonce::assume_unique_for_key(NONCE),
                aead::Aad::from(header),
                &mut payload,
            )
            .map_err(|_| Error::Archive)?;
        let mut aligned = AlignedVec::<16>::with_capacity(len);
        aligned.extend_from_slice(plaintext);
        let value = read(&aligned);
        aligned.as_mut_slice().zeroize();
        value
    }

    fn key(&self, salt: &[u8]) -> Result<aead::LessSafeKey, Error> {
        let extract = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(self.master.as_ref());
        let context: [&[u8]; 2] = [PURPOSE, &self.database];
        let key = extract
            .expand(&context, &aead::AES_256_GCM)
            .map_err(|_| Error::Archive)?
            .into();
        Ok(aead::LessSafeKey::new(key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seals_each_write_and_rejects_a_tampered_or_misplaced_record() {
        let sealer = Sealer {
            database: [1; 16],
            master: Zeroizing::new([2; 32]),
        };
        let plaintext = b"control archive fixture";
        let archive = || {
            let mut aligned = AlignedVec::new();
            aligned.extend_from_slice(plaintext);
            aligned
        };
        let bytes = sealer.seal(archive()).unwrap();
        assert_ne!(bytes, sealer.seal(archive()).unwrap());
        assert!(!bytes.windows(plaintext.len()).any(|part| part == plaintext));
        assert_eq!(
            sealer.open(&bytes, |data| Ok(data.to_vec())).unwrap(),
            plaintext
        );
        let foreign = Sealer {
            database: [0; 16],
            master: Zeroizing::new([2; 32]),
        };
        assert!(matches!(
            foreign.open(&bytes, |_| Ok(())),
            Err(Error::Archive)
        ));
        let mut damaged = bytes;
        damaged[HEADER] ^= 1;
        assert!(matches!(
            sealer.open(&damaged, |_| Ok(())),
            Err(Error::Archive)
        ));
    }
}
