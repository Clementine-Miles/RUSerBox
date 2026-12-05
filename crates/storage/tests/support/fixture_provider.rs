//! Software stand-in for the Android Keystore wrapping key, shared by the
//! fixture writer (`examples/client_fixture.rs`) and the fixture tests.

use ring::aead;
use ruserbox_storage::{KeyError, KeyProvider};
use zeroize::Zeroizing;

/// The fixture's software wrapping key. Android uses a non-exportable Keystore
/// key; this only stands in for it so the fixture can be reopened in tests.
pub const FIXTURE_WRAP_KEY: [u8; 32] = [0x5a; 32];

pub struct FixtureProvider;

impl FixtureProvider {
    fn key() -> aead::LessSafeKey {
        aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, &FIXTURE_WRAP_KEY).unwrap(),
        )
    }
    fn aad(database: &[u8; 16], id: u32) -> Vec<u8> {
        [b"fixture/wrap/v1".as_slice(), database, &id.to_be_bytes()].concat()
    }
}

impl KeyProvider for FixtureProvider {
    fn wrap(&self, database: &[u8; 16], id: u32, master: &[u8; 32]) -> Result<Vec<u8>, KeyError> {
        let mut nonce = [0u8; 12];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut nonce)
            .map_err(|_| KeyError::Unavailable)?;
        let mut sealed = master.to_vec();
        Self::key()
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(Self::aad(database, id)),
                &mut sealed,
            )
            .map_err(|_| KeyError::Unavailable)?;
        Ok([nonce.as_slice(), &sealed].concat())
    }

    fn unwrap(
        &self,
        database: &[u8; 16],
        id: u32,
        wrapped: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, KeyError> {
        let (nonce, sealed) = wrapped
            .split_at_checked(12)
            .ok_or(KeyError::Authentication)?;
        let mut data = sealed.to_vec();
        let plain = Self::key()
            .open_in_place(
                aead::Nonce::assume_unique_for_key(nonce.try_into().unwrap()),
                aead::Aad::from(Self::aad(database, id)),
                &mut data,
            )
            .map_err(|_| KeyError::Authentication)?;
        Ok(Zeroizing::new(
            plain.try_into().map_err(|_| KeyError::Authentication)?,
        ))
    }
}
