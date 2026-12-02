use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use ring::digest;
use serde::Serialize;
use zeroize::Zeroizing;

use crate::control::{Error, OwnerLease, random};

const TTL: Duration = Duration::from_secs(30);
const CAPACITY: usize = 32;
const TICKET_LEN: usize = 32 + 1 + 64;

struct Entry {
    expires_at: Instant,
    generation: u64,
    owner: OwnerLease,
}

#[derive(Default)]
pub(super) struct Tickets(Mutex<HashMap<[u8; 32], Entry>>);

#[derive(Serialize)]
pub(crate) struct Issued {
    ticket: String,
    expires_in: u64,
}

impl Tickets {
    pub fn issue(&self, owner: OwnerLease, generation: u64) -> Result<Issued, Error> {
        self.issue_at(owner, generation, Instant::now())
    }

    fn issue_at(&self, owner: OwnerLease, generation: u64, now: Instant) -> Result<Issued, Error> {
        let bytes = Zeroizing::new(random::<48>()?);
        let ticket = format!(
            "{}.{}",
            hex::encode(&bytes[..16]),
            hex::encode(&bytes[16..])
        );
        let digest = ticket_hash(&ticket).ok_or(Error::Random)?;
        let mut entries = self.0.lock().map_err(|_| Error::Worker)?;
        entries.retain(|_, entry| entry.generation >= generation && entry.expires_at > now);
        if entries.len() >= CAPACITY {
            return Err(Error::TicketCapacity(TTL.as_secs()));
        }
        if entries.contains_key(&digest) {
            return Err(Error::Random);
        }
        entries.insert(
            digest,
            Entry {
                expires_at: now + TTL,
                generation,
                owner,
            },
        );
        Ok(Issued {
            ticket,
            expires_in: TTL.as_secs(),
        })
    }

    pub fn redeem(&self, ticket: &str, generation: u64) -> Result<OwnerLease, Error> {
        self.redeem_at(ticket, generation, Instant::now())
    }

    fn redeem_at(&self, ticket: &str, generation: u64, now: Instant) -> Result<OwnerLease, Error> {
        let digest = ticket_hash(ticket).ok_or(Error::Unauthorized)?;
        let entry = self
            .0
            .lock()
            .map_err(|_| Error::Worker)?
            .remove(&digest)
            .ok_or(Error::Unauthorized)?;
        if generation != entry.generation || now >= entry.expires_at {
            return Err(Error::Unauthorized);
        }
        Ok(entry.owner)
    }
}

fn ticket_hash(value: &str) -> Option<[u8; 32]> {
    if value.len() != TICKET_LEN {
        return None;
    }
    let (id, secret) = value.split_once('.')?;
    if id.len() != 32
        || !id
            .bytes()
            .chain(secret.bytes())
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    digest::digest(&digest::SHA256, value.as_bytes())
        .as_ref()
        .try_into()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Control;

    #[test]
    fn tickets_expire_are_single_use_and_are_bounded_per_password_generation() {
        let staging = tempfile::tempdir().unwrap();
        let path = staging.path().join("monitor");
        let password = "test-password-for-tickets";
        Control::set_password(&path, password).unwrap();
        let control = Control::open(&path).unwrap();
        let login = control
            .login("127.0.0.1".parse().unwrap(), password, None, "test")
            .unwrap();
        let login = serde_json::to_value(login).unwrap();
        let owner = control
            .owner_lease(login["token"].as_str().unwrap())
            .unwrap();
        let tickets = Tickets::default();
        let now = Instant::now();
        let once = tickets.issue_at(owner, 0, now).unwrap();
        assert!(tickets.redeem_at(&once.ticket, 0, now).is_ok());
        assert!(matches!(
            tickets.redeem_at(&once.ticket, 0, now),
            Err(Error::Unauthorized)
        ));

        let expired = tickets.issue_at(owner, 0, now).unwrap();
        assert!(matches!(
            tickets.redeem_at(&expired.ticket, 0, now + TTL),
            Err(Error::Unauthorized)
        ));

        let previous = tickets.issue_at(owner, 0, now).unwrap();
        assert!(matches!(
            tickets.redeem_at(&previous.ticket, 1, now),
            Err(Error::Unauthorized)
        ));
        for _ in 0..CAPACITY {
            tickets.issue_at(owner, 0, now).unwrap();
        }
        assert!(matches!(
            tickets.issue_at(owner, 0, now),
            Err(Error::TicketCapacity(30))
        ));
        assert!(tickets.issue_at(owner, 1, now).is_ok());
    }
}
