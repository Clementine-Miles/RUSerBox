use std::{
    collections::HashMap,
    net::IpAddr,
    time::{Duration, Instant},
};

use super::Error;

const EXPIRE: Duration = Duration::from_secs(900);
const CAPACITY: usize = 4096;

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(super) enum Key {
    Address(IpAddr),
    Device([u8; 32]),
    Unknown,
    Reauth,
}

struct Failure {
    count: u32,
    at: Instant,
}

#[derive(Default)]
pub(super) struct Throttle {
    failures: HashMap<Key, Failure>,
}

impl Throttle {
    pub fn begin(&mut self, keys: &[Key], now: Instant) -> Result<(), Error> {
        self.failures
            .retain(|_, entry| now.saturating_duration_since(entry.at) < EXPIRE);
        let delay = keys
            .iter()
            .filter_map(|key| {
                let failure = self.failures.get(key)?;
                let free = if *key == Key::Unknown { 20 } else { 3 };
                let power = failure.count.checked_sub(free)?.min(9);
                Duration::from_secs((1 << power).min(300))
                    .checked_sub(now.saturating_duration_since(failure.at))
            })
            .max();
        if let Some(delay) = delay.filter(|delay| !delay.is_zero()) {
            return Err(Error::Throttled(delay.as_secs().max(1)));
        }
        let new = keys
            .iter()
            .filter(|key| !self.failures.contains_key(key))
            .count();
        if new > CAPACITY - self.failures.len() {
            return Err(Error::Throttled(1));
        }
        Ok(())
    }

    pub fn failed(&mut self, keys: &[Key], now: Instant) {
        for key in keys {
            let entry = self
                .failures
                .entry(*key)
                .or_insert(Failure { count: 0, at: now });
            entry.count = entry.count.saturating_add(1);
            entry.at = now;
        }
    }

    pub fn clear(&mut self, keys: &[Key]) {
        for key in keys {
            self.failures.remove(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_devices_keep_an_independent_counter_and_delay_doubles() {
        let at = Instant::now();
        let mut limit = Throttle::default();
        for octet in 1..=20 {
            let address = Key::Address(IpAddr::from([192, 0, 2, octet]));
            let keys = [address, Key::Unknown];
            assert!(limit.begin(&keys, at).is_ok());
            limit.failed(&keys, at);
        }
        let source = Key::Address(IpAddr::from([192, 0, 2, 21]));
        assert!(matches!(
            limit.begin(&[source, Key::Unknown], at),
            Err(Error::Throttled(1))
        ));
        let keys = [source, Key::Device([0; 32])];
        for _ in 0..3 {
            assert!(limit.begin(&keys, at).is_ok());
            limit.failed(&keys, at);
        }
        assert!(matches!(limit.begin(&keys, at), Err(Error::Throttled(1))));
        let at = at + Duration::from_secs(1);
        assert!(limit.begin(&keys, at).is_ok());
        limit.failed(&keys, at);
        assert!(matches!(limit.begin(&keys, at), Err(Error::Throttled(2))));
    }
}
