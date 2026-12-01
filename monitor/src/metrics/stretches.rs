use std::collections::BTreeMap;

use super::{Aggregate, Error, MAX_WRITE_BATCH, MetricsStore, Reading, Stretch, store::validate};

pub const INTERFACE_FLOOR_BPS: f64 = 10_000.0;
const SHORT_MS: i64 = 30_000;
const MAX_DURATION_MS: i64 = 3_600_000;
const MAX_GAP_MS: i64 = 30_000;
const MAX_DEVICES: usize = MAX_WRITE_BATCH / 2;

/// Owns the device stretches observed in the most recent durable collection round.
/// A service restart starts fresh segments, leaving older history intact.
#[derive(Default)]
pub struct StretchTracker {
    last_ms: Option<i64>,
    active: BTreeMap<(u8, String), Stretch>,
}

impl StretchTracker {
    pub fn record(
        &mut self,
        store: &MetricsStore,
        timestamp_ms: i64,
        aggregate: Aggregate,
        observations: impl IntoIterator<Item = (String, Reading)>,
    ) -> Result<(), Error> {
        let previous = self.last_ms.filter(|&last| {
            let gap = timestamp_ms.saturating_sub(last);
            (1..MAX_GAP_MS).contains(&gap)
        });
        let mut active = BTreeMap::new();
        let mut updates = Vec::new();
        for (device, reading) in observations {
            if active.len() == MAX_DEVICES {
                break;
            }
            let interface = match &reading {
                Reading::Interface {
                    rx_bytes_per_sec,
                    tx_bytes_per_sec,
                } => {
                    if rx_bytes_per_sec.max(*tx_bytes_per_sec) < INTERFACE_FLOOR_BPS {
                        continue;
                    }
                    true
                }
                _ => false,
            };
            let key = (reading.kind(), device.clone());
            if active.contains_key(&key) {
                continue;
            }
            let mut stretch = Stretch {
                start_ms: if interface {
                    previous.unwrap_or(timestamp_ms)
                } else {
                    timestamp_ms
                },
                end_ms: timestamp_ms,
                device,
                reading,
            };
            if validate(&stretch).is_err() {
                continue;
            }
            if let Some(old) = self
                .active
                .get(&key)
                .filter(|old| previous == Some(old.end_ms))
            {
                let age = timestamp_ms.saturating_sub(old.start_ms);
                let weights = (age < SHORT_MS).then(|| Weights::new(old, timestamp_ms));
                let reading = (age < MAX_DURATION_MS)
                    .then(|| continue_reading(&old.reading, &stretch.reading, weights))
                    .flatten();
                if let Some(reading) = reading {
                    stretch.start_ms = old.start_ms;
                    stretch.reading = reading;
                } else if !interface {
                    let end_ms = timestamp_ms.min(old.start_ms.saturating_add(MAX_DURATION_MS));
                    if end_ms > old.end_ms {
                        updates.push(Stretch {
                            end_ms,
                            ..old.clone()
                        });
                    }
                }
            }
            updates.push(stretch.clone());
            active.insert(key, stretch);
        }
        if let Err(error) = store.store_frame(timestamp_ms, aggregate, &updates) {
            self.clear();
            return Err(error);
        }
        self.last_ms = Some(timestamp_ms);
        self.active = active;
        Ok(())
    }

    pub fn clear(&mut self) {
        self.last_ms = None;
        self.active.clear();
    }
}

/// The initial pair has equal weight. Subsequent changes weigh the new interval
/// against time already covered by the stretch.
#[derive(Clone, Copy)]
struct Weights {
    old_ms: u64,
    new_ms: u64,
}

impl Weights {
    fn new(stretch: &Stretch, next_ms: i64) -> Self {
        let old_ms = (stretch.end_ms - stretch.start_ms) as u64;
        let new_ms = (next_ms - stretch.end_ms) as u64;
        if old_ms == 0 {
            Self {
                old_ms: 1,
                new_ms: 1,
            }
        } else {
            Self { old_ms, new_ms }
        }
    }

    fn blend_float(self, old: f64, new: f64) -> f64 {
        let weight = self.new_ms as f64 / (self.old_ms + self.new_ms) as f64;
        if old.is_sign_negative() == new.is_sign_negative() {
            old + (new - old) * weight
        } else {
            old * (1.0 - weight) + new * weight
        }
    }

    fn blend_integer(self, old: u64, new: u64) -> u64 {
        let total = u128::from(self.old_ms + self.new_ms);
        let weighted =
            u128::from(old) * u128::from(self.old_ms) + u128::from(new) * u128::from(self.new_ms);
        ((weighted + total / 2) / total) as u64
    }
}

fn continue_reading(old: &Reading, new: &Reading, blend: Option<Weights>) -> Option<Reading> {
    match (old, new) {
        (
            Reading::Mount {
                used_bytes: old_used,
                total_bytes: old_total,
            },
            Reading::Mount {
                used_bytes: new_used,
                total_bytes: new_total,
            },
        ) => {
            let threshold = old_total / 100;
            if old_used.abs_diff(*new_used) <= threshold
                && old_total.abs_diff(*new_total) <= threshold
            {
                return Some(old.clone());
            }
            if old_total != new_total {
                return None;
            }
            Some(Reading::Mount {
                used_bytes: blend?.blend_integer(*old_used, *new_used),
                total_bytes: *new_total,
            })
        }
        (
            Reading::Interface {
                rx_bytes_per_sec: old_rx,
                tx_bytes_per_sec: old_tx,
            },
            Reading::Interface {
                rx_bytes_per_sec: new_rx,
                tx_bytes_per_sec: new_tx,
            },
        ) => {
            let rx_limit = old_rx.max(*new_rx).max(1.0) * 0.5;
            let tx_limit = old_tx.max(*new_tx).max(1.0) * 0.5;
            let within = (old_rx - new_rx).abs() <= rx_limit && (old_tx - new_tx).abs() <= tx_limit;
            if within {
                return Some(old.clone());
            }
            let blend = blend?;
            Some(Reading::Interface {
                rx_bytes_per_sec: blend.blend_float(*old_rx, *new_rx),
                tx_bytes_per_sec: blend.blend_float(*old_tx, *new_tx),
            })
        }
        (
            Reading::Gpu {
                usage_percent: old_usage,
                memory_used_mib: old_used,
                memory_total_mib: old_total,
                ..
            },
            Reading::Gpu {
                name,
                usage_percent: new_usage,
                memory_used_mib: new_used,
                memory_total_mib: new_total,
            },
        ) => {
            if old_usage.is_some() != new_usage.is_some()
                || old_used.is_some() != new_used.is_some()
                || old_total.is_some() != new_total.is_some()
            {
                return None;
            }
            let memory_limit = old_total.or(*new_total).unwrap_or_default() / 20;
            let within = old_usage
                .zip(*new_usage)
                .is_none_or(|(a, b)| (a - b).abs() <= 5.0)
                && old_used
                    .zip(*new_used)
                    .is_none_or(|(a, b)| a.abs_diff(b) <= memory_limit)
                && old_total
                    .zip(*new_total)
                    .is_none_or(|(a, b)| a.abs_diff(b) <= memory_limit);
            if within {
                return Some(Reading::Gpu {
                    name: name.clone(),
                    usage_percent: *old_usage,
                    memory_used_mib: *old_used,
                    memory_total_mib: *old_total,
                });
            }
            let blend = blend?;
            Some(Reading::Gpu {
                name: name.clone(),
                usage_percent: old_usage
                    .zip(*new_usage)
                    .map(|(a, b)| blend.blend_float(a, b)),
                memory_used_mib: old_used
                    .zip(*new_used)
                    .map(|(a, b)| blend.blend_integer(a, b)),
                memory_total_mib: old_total
                    .zip(*new_total)
                    .map(|(a, b)| blend.blend_integer(a, b)),
            })
        }
        (Reading::Temperature { celsius: a }, Reading::Temperature { celsius: b }) => {
            let celsius = if (a - b).abs() <= 1.0 {
                *a
            } else {
                blend?.blend_float(*a, *b)
            };
            Some(Reading::Temperature { celsius })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use super::*;
    use crate::metrics::HistoryQuery;

    fn fixture(limit: u64) -> (tempfile::TempDir, MetricsStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = MetricsStore::create(
            &dir.path().join("metrics.redb"),
            NonZeroU64::new(limit).unwrap(),
        )
        .unwrap();
        (dir, store)
    }

    fn observed(celsius: f64, rx_bytes_per_sec: f64) -> [(String, Reading); 2] {
        [
            ("sensor".into(), Reading::Temperature { celsius }),
            (
                "eth0".into(),
                Reading::Interface {
                    rx_bytes_per_sec,
                    tx_bytes_per_sec: 0.0,
                },
            ),
        ]
    }

    #[test]
    fn short_stretches_blend_and_absence_leaves_a_gap() {
        let (_dir, store) = fixture(20);
        let mut tracker = StretchTracker::default();
        let sample = Aggregate::default();
        tracker
            .record(&store, 1_000, sample, observed(40.0, 12_000.0))
            .unwrap();
        tracker
            .record(&store, 6_000, sample, observed(40.0, 12_000.0))
            .unwrap();
        tracker
            .record(&store, 16_000, sample, observed(46.0, 12_000.0))
            .unwrap();
        tracker
            .record(&store, 21_000, sample, observed(44.0, 0.0))
            .unwrap();
        tracker.record(&store, 26_000, sample, []).unwrap();
        tracker
            .record(&store, 31_000, sample, observed(44.0, 12_000.0))
            .unwrap();

        let query =
            HistoryQuery::new(0, 40_000, 5_000, &[5_000, 15_000, 20_000, 25_000, 30_000]).unwrap();
        let buckets = store.history(query).unwrap();
        let temperature = ("sensor".into(), Reading::Temperature { celsius: 44.0 });
        let interface = &observed(0.0, 12_000.0)[1];
        assert_eq!(
            buckets[0].readings,
            [interface.clone(), temperature.clone()]
        );
        assert_eq!(buckets[2].readings, std::slice::from_ref(&temperature));
        // The later active rate covers 26..31 seconds. The temperature did
        // not exist between 21 and 31 seconds.
        assert_eq!(buckets[3].readings, std::slice::from_ref(interface));
        assert_eq!(buckets[4].readings, [interface.clone(), temperature]);
    }

    #[test]
    fn duration_cap_and_failed_batch_leave_consistent_history() {
        let (_dir, store) = fixture(3);
        let counter = Reading::Temperature { celsius: 40.0 };
        let old = Stretch {
            start_ms: 0,
            end_ms: 3_598_000,
            device: "sensor".into(),
            reading: counter.clone(),
        };
        store.store_batch(std::slice::from_ref(&old)).unwrap();
        let mut tracker = StretchTracker {
            last_ms: Some(old.end_ms),
            active: BTreeMap::from([((counter.kind(), old.device.clone()), old)]),
        };
        let sample = Aggregate::default();
        tracker
            .record(&store, 3_603_000, sample, [("sensor".into(), counter)])
            .unwrap();
        assert_eq!(tracker.active.values().next().unwrap().start_ms, 3_603_000);
        let gap = HistoryQuery::new(3_601_000, 3_602_000, 1_000, &[3_601_000]).unwrap();
        assert!(store.history(gap).unwrap()[0].readings.is_empty());
        let error = tracker.record(
            &store,
            3_608_000,
            sample,
            [
                ("second".into(), Reading::Temperature { celsius: 24.0 }),
                ("third".into(), Reading::Temperature { celsius: 23.0 }),
            ],
        );
        assert!(matches!(error, Err(Error::Capacity)));
        assert!(tracker.active.is_empty());
        assert!(
            store
                .sample_history(3_605_000, 3_610_000, 1_000, 10)
                .unwrap()
                .is_empty()
        );
        let absent = HistoryQuery::new(3_605_000, 3_610_000, 1_000, &[3_608_000]).unwrap();
        assert!(store.history(absent).unwrap()[0].readings.is_empty());
    }
}
