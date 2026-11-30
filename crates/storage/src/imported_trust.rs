//! The v44 setting indexes fingerprints by stable profile ID and SSH key type.
//! It has neither the accepted endpoint nor the public key wire bytes.
use std::{collections::BTreeMap, fmt};

use crate::{ClientStore, Error};
use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use serde::{Deserializer as _, de};

pub(super) const NAME: &str = "sshKnownHostFingerprints";

pub(super) struct ImportedPins(BTreeMap<String, String>);

struct Profile<'a>(&'a str);

impl<'de> de::Visitor<'de> for Profile<'_> {
    type Value = ImportedPins;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a v44 SSH fingerprint map")
    }

    fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<ImportedPins, M::Error> {
        let mut pins = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            let Some((profile, algorithm)) = key.rsplit_once("::") else {
                map.next_value::<de::IgnoredAny>()?;
                continue;
            };
            if profile != self.0 {
                map.next_value::<de::IgnoredAny>()?;
                continue;
            }
            let value: String = map.next_value()?;
            if algorithm.is_empty()
                || algorithm.len() > 128
                || value.len() > 200
                || pins.len() == 64
                || pins.insert(algorithm.to_owned(), value).is_some()
            {
                return Err(de::Error::custom("invalid or duplicate imported host pin"));
            }
        }
        Ok(ImportedPins(pins))
    }
}

impl ImportedPins {
    pub(super) fn algorithms(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }

    pub(super) fn digest(&self, algorithm: &str) -> Result<Option<[u8; 32]>, Error> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let value = self.0.get(algorithm).ok_or(Error::HostKeyReviewRequired)?;
        normalize(value)
            .map(Some)
            .ok_or(Error::HostKeyReviewRequired)
    }
}

fn sha256(text: &str) -> Option<[u8; 32]> {
    let base64 = text.strip_prefix("SHA256:")?;
    if base64.len() != 43 {
        return None;
    }
    STANDARD_NO_PAD.decode(base64).ok()?.try_into().ok()
}

fn normalize(text: &str) -> Option<[u8; 32]> {
    if text.starts_with("SHA256:") {
        return sha256(text);
    }
    // Older clients hex-encoded either the raw digest or the ASCII OpenSSH fingerprint.
    if !matches!(text.len(), 95 | 149) {
        return None;
    }
    let bytes: Vec<u8> = text
        .split(':')
        .map(|pair| {
            if pair.len() != 2 || !pair.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u8::from_str_radix(pair, 16).ok()
        })
        .collect::<Option<_>>()?;
    match bytes.len() {
        32 => bytes.try_into().ok(),
        50 => sha256(std::str::from_utf8(&bytes).ok()?),
        _ => None,
    }
}

impl ClientStore {
    pub(super) fn imported_pins(
        &self,
        profile_id: &str,
        sealed: Option<&[u8]>,
    ) -> Result<ImportedPins, Error> {
        let Some(sealed) = sealed else {
            return Ok(ImportedPins(BTreeMap::new()));
        };
        let setting = self.cipher.open(NAME, sealed)?;
        let mut decoder = serde_json::Deserializer::from_str(&setting.json);
        let pins = decoder
            .deserialize_map(Profile(profile_id))
            .map_err(|_| Error::HostKeyReviewRequired)?;
        decoder.end().map_err(|_| Error::HostKeyReviewRequired)?;
        Ok(pins)
    }

    pub fn imported_host_fingerprint(
        &self,
        profile_id: &str,
        algorithm: &str,
    ) -> Result<Option<[u8; 32]>, Error> {
        let sealed = self.setting_bytes(NAME)?;
        self.imported_pins(profile_id, sealed.as_deref())?
            .digest(algorithm)
    }
}
