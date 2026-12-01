use std::collections::BTreeMap;

use super::{Error, Reading, Stretch};

pub const MAX_HISTORY_BUCKETS: usize = 300;
const HISTORY_BYTE_BUDGET: usize = 32 * 1024 * 1024;

/// An exact inclusive query window and the starts of existing aggregate
/// buckets. Only those buckets receive detail. The caller chooses the bucket
/// width and may leave gaps where there were no aggregate samples.
pub struct HistoryQuery<'a> {
    pub(super) from_ms: i64,
    pub(super) to_ms: i64,
    width_ms: i64,
    pub(super) starts_ms: &'a [i64],
}

impl<'a> HistoryQuery<'a> {
    pub fn new(
        from_ms: i64,
        to_ms: i64,
        width_ms: i64,
        starts_ms: &'a [i64],
    ) -> Result<Self, Error> {
        if to_ms <= from_ms
            || width_ms <= 0
            || starts_ms.len() > MAX_HISTORY_BUCKETS
            || !starts_ms.is_sorted_by(|a, b| a < b)
            || starts_ms.iter().any(|&start| {
                start % width_ms != 0
                    || start > to_ms
                    || i128::from(start) + i128::from(width_ms) <= i128::from(from_ms)
            })
        {
            return Err(Error::InvalidRange);
        }
        Ok(Self {
            from_ms,
            to_ms,
            width_ms,
            starts_ms,
        })
    }
}

/// Each device appears at most once per kind. A missing kind represents
/// missing detail, including history that predates collection of stretches.
#[derive(Debug, PartialEq)]
pub struct HistoryBucket {
    pub start_ms: i64,
    pub readings: Vec<(String, Reading)>,
}

type Devices = BTreeMap<(u8, String), ReadingMean>;

pub(super) struct HistoryBuilder<'a> {
    query: HistoryQuery<'a>,
    buckets: Vec<Devices>,
    remaining_bytes: usize,
}

impl<'a> HistoryBuilder<'a> {
    pub(super) fn new(query: HistoryQuery<'a>) -> Self {
        let buckets = (0..query.starts_ms.len())
            .map(|_| BTreeMap::new())
            .collect();
        Self {
            query,
            buckets,
            remaining_bytes: HISTORY_BYTE_BUDGET,
        }
    }

    pub(super) fn add(&mut self, stretch: Stretch) -> Result<(), Error> {
        let start_ms = stretch.start_ms.max(self.query.from_ms);
        let end_ms = stretch.end_ms.min(self.query.to_ms);
        let first = self.query.starts_ms.partition_point(|&start| {
            i128::from(start) + i128::from(self.query.width_ms) <= i128::from(start_ms)
        });
        for (index, &start) in self.query.starts_ms.iter().enumerate().skip(first) {
            if start > end_ms {
                break;
            }
            let end = start.saturating_add(self.query.width_ms).min(end_ms);
            let weight = end.saturating_sub(start.max(start_ms)).max(0) as u64;
            if weight == 0 && stretch.start_ms != stretch.end_ms {
                continue;
            }
            let bucket = &mut self.buckets[index];
            let key = (stretch.reading.kind(), stretch.device.clone());
            use std::collections::btree_map::Entry;
            let mean = match bucket.entry(key) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let size = std::mem::size_of::<(u8, String, ReadingMean)>()
                        + entry.key().1.len()
                        + std::mem::size_of::<(String, Reading)>();
                    self.remaining_bytes = self
                        .remaining_bytes
                        .checked_sub(size)
                        .ok_or(Error::Capacity)?;
                    entry.insert(ReadingMean::new(&stretch.reading))
                }
            };
            mean.add(&stretch.reading, weight, &mut self.remaining_bytes)?;
        }
        Ok(())
    }

    pub(super) fn finish(self) -> Vec<HistoryBucket> {
        self.query
            .starts_ms
            .iter()
            .zip(self.buckets)
            .map(|(&start_ms, devices)| HistoryBucket {
                start_ms,
                readings: devices
                    .into_iter()
                    .map(|((_, device), mean)| (device, mean.finish()))
                    .collect(),
            })
            .collect()
    }
}

#[derive(Default)]
pub(super) struct FloatMean {
    weighted: f64,
    weight: u128,
    point_mean: f64,
    points: u64,
}

impl FloatMean {
    pub(super) fn add(&mut self, value: f64, weight: u64) {
        fn update(avg: f64, value: f64, existing: u128, new: u128) -> f64 {
            if existing == 0 {
                return value;
            }
            let part = new as f64 / (existing + new) as f64;
            if avg.is_sign_negative() == value.is_sign_negative() {
                avg + (value - avg) * part
            } else {
                avg * (1.0 - part) + value * part
            }
        }
        if weight == 0 {
            self.point_mean = update(self.point_mean, value, u128::from(self.points), 1);
            self.points += 1;
        } else {
            self.weighted = update(self.weighted, value, self.weight, u128::from(weight));
            self.weight += u128::from(weight);
        }
    }

    pub(super) fn finish(self) -> Option<f64> {
        if self.weight > 0 {
            Some(self.weighted)
        } else {
            (self.points > 0).then_some(self.point_mean)
        }
    }
}

#[derive(Default)]
struct IntegerMean {
    weighted: u128,
    weight: u128,
    point_sum: u128,
    points: u64,
}

impl IntegerMean {
    fn add(&mut self, value: u64, weight: u64) -> Result<(), Error> {
        if weight == 0 {
            self.point_sum += u128::from(value);
            self.points += 1;
        } else {
            let weighted = u128::from(value) * u128::from(weight);
            self.weighted = self.weighted.checked_add(weighted).ok_or(Error::Capacity)?;
            self.weight += u128::from(weight);
        }
        Ok(())
    }

    fn finish(self) -> Option<u64> {
        let (sum, weight) = if self.weight > 0 {
            (self.weighted, self.weight)
        } else if self.points > 0 {
            (self.point_sum, u128::from(self.points))
        } else {
            return None;
        };
        let rounded = sum / weight + u128::from(sum % weight >= weight.div_ceil(2));
        Some(rounded as u64)
    }
}

enum ReadingMean {
    Mount(IntegerMean, IntegerMean),
    Interface(FloatMean, FloatMean),
    Gpu(String, FloatMean, IntegerMean, Option<u64>),
    Temperature(FloatMean),
}

impl ReadingMean {
    fn new(reading: &Reading) -> Self {
        match reading {
            Reading::Mount { .. } => Self::Mount(IntegerMean::default(), IntegerMean::default()),
            Reading::Interface { .. } => {
                Self::Interface(FloatMean::default(), FloatMean::default())
            }
            Reading::Gpu { .. } => Self::Gpu(
                String::new(),
                FloatMean::default(),
                IntegerMean::default(),
                None,
            ),
            Reading::Temperature { .. } => Self::Temperature(FloatMean::default()),
        }
    }

    fn add(&mut self, reading: &Reading, weight: u64, budget: &mut usize) -> Result<(), Error> {
        match (self, reading) {
            (
                Self::Mount(used, total),
                Reading::Mount {
                    used_bytes,
                    total_bytes,
                },
            ) => {
                used.add(*used_bytes, weight)?;
                total.add(*total_bytes, weight)?;
            }
            (
                Self::Interface(rx, tx),
                Reading::Interface {
                    rx_bytes_per_sec,
                    tx_bytes_per_sec,
                },
            ) => {
                rx.add(*rx_bytes_per_sec, weight);
                tx.add(*tx_bytes_per_sec, weight);
            }
            (
                Self::Gpu(latest_name, usage, used, total),
                Reading::Gpu {
                    name,
                    usage_percent,
                    memory_used_mib,
                    memory_total_mib,
                },
            ) => {
                let growth = name.len().saturating_sub(latest_name.capacity());
                *budget = budget.checked_sub(growth).ok_or(Error::Capacity)?;
                latest_name.clear();
                latest_name.reserve_exact(name.len());
                latest_name.push_str(name);
                if let Some(value) = usage_percent {
                    usage.add(*value, weight);
                }
                if let Some(value) = memory_used_mib {
                    used.add(*value, weight)?;
                }
                if memory_total_mib.is_some() {
                    *total = *memory_total_mib;
                }
            }
            (Self::Temperature(mean), Reading::Temperature { celsius }) => {
                mean.add(*celsius, weight)
            }
            _ => unreachable!("the lookup key includes the reading kind"),
        }
        Ok(())
    }

    fn finish(self) -> Reading {
        match self {
            Self::Mount(used, total) => Reading::Mount {
                used_bytes: used.finish().unwrap(),
                total_bytes: total.finish().unwrap(),
            },
            Self::Interface(rx, tx) => Reading::Interface {
                rx_bytes_per_sec: rx.finish().unwrap(),
                tx_bytes_per_sec: tx.finish().unwrap(),
            },
            Self::Gpu(name, usage, used, total) => Reading::Gpu {
                name,
                usage_percent: usage.finish(),
                memory_used_mib: used.finish(),
                memory_total_mib: total,
            },
            Self::Temperature(mean) => Reading::Temperature {
                celsius: mean.finish().unwrap(),
            },
        }
    }
}
