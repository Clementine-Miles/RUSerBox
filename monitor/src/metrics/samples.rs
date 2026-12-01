use redb::{ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition};
use rkyv::{Archive, Deserialize, Serialize, rancor};

use super::{
    Error, HistoryQuery, MAX_HISTORY_BUCKETS, MAX_WRITE_BATCH, MetricsStore, Reading, Stretch,
    archive, history::FloatMean, store::db,
};

pub(super) const SAMPLES: TableDefinition<i64, &[u8]> = TableDefinition::new("aggregate_samples");
const MAX_SAMPLES: u64 = 1_600_000;
const MAGIC: &[u8; 4] = b"SBMA";
const MEASUREMENTS: usize = 10;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Aggregate {
    pub cpu_percent: f64,
    pub memory_percent: f64,
    pub disk_percent: f64,
    pub swap_percent: Option<f64>,
    pub temperature: Option<f64>,
    pub battery_percent: Option<f64>,
    /// Receive and transmit byte counters, and corresponding rates.
    pub network_bytes: Option<[u64; 2]>,
    pub network_rate: [Option<f64>; 2],
    /// Read and written byte counters, and corresponding rates.
    pub diskio_bytes: Option<[u64; 2]>,
    pub diskio_rate: [Option<f64>; 2],
}

impl Aggregate {
    fn measurements(self) -> [Option<f64>; MEASUREMENTS] {
        [
            Some(self.cpu_percent),
            Some(self.memory_percent),
            Some(self.disk_percent),
            self.swap_percent,
            self.temperature,
            self.battery_percent,
            self.network_rate[0],
            self.network_rate[1],
            self.diskio_rate[0],
            self.diskio_rate[1],
        ]
    }

    fn from_measurements(values: [Option<f64>; MEASUREMENTS]) -> Result<Self, Error> {
        let [
            Some(cpu),
            Some(memory),
            Some(disk),
            swap,
            temperature,
            battery,
            rx,
            tx,
            read,
            write,
        ] = values
        else {
            return Err(Error::InvalidSample);
        };
        if [Some(cpu), Some(memory), Some(disk), swap, battery]
            .into_iter()
            .flatten()
            .any(|value| !(0.0..=100.0).contains(&value))
            || temperature.is_some_and(|value| !value.is_finite())
            || [rx, tx, read, write]
                .into_iter()
                .flatten()
                .any(|value| !value.is_finite() || value < 0.0)
        {
            return Err(Error::InvalidSample);
        }
        Ok(Self {
            cpu_percent: cpu,
            memory_percent: memory,
            disk_percent: disk,
            swap_percent: swap,
            temperature,
            battery_percent: battery,
            network_rate: [rx, tx],
            diskio_rate: [read, write],
            ..Self::default()
        })
    }
}

#[derive(Debug, PartialEq)]
pub struct HistoryPoint {
    pub timestamp_ms: i64,
    pub aggregate: Aggregate,
    pub detail: Vec<(String, Reading)>,
}

#[derive(Archive, Deserialize, Serialize)]
struct AggregateV1 {
    /// CPU, memory, disk, swap, temperature, battery, network RX/TX, disk read/write.
    measurements: [Option<f64>; MEASUREMENTS],
    network_bytes: Option<[u64; 2]>,
    diskio_bytes: Option<[u64; 2]>,
}

fn encode(sample: Aggregate) -> Result<Vec<u8>, Error> {
    let measurements = sample.measurements();
    Aggregate::from_measurements(measurements)?;
    let archived = rkyv::to_bytes::<rancor::Error>(&AggregateV1 {
        measurements,
        network_bytes: sample.network_bytes,
        diskio_bytes: sample.diskio_bytes,
    })
    .map_err(|_| Error::Archive)?;
    archive::wrap(MAGIC, &archived)
}

fn decode(stored: &[u8]) -> Result<Aggregate, Error> {
    let aligned = archive::unwrap(MAGIC, stored)?;
    let stored =
        rkyv::from_bytes::<AggregateV1, rancor::Error>(&aligned).map_err(|_| Error::Archive)?;
    let mut sample = Aggregate::from_measurements(stored.measurements)?;
    sample.network_bytes = stored.network_bytes;
    sample.diskio_bytes = stored.diskio_bytes;
    Ok(sample)
}

impl MetricsStore {
    pub fn store_sample(&self, timestamp_ms: i64, sample: Aggregate) -> Result<(), Error> {
        self.store_frame(timestamp_ms, sample, &[])
    }

    /// Publish the aggregate sample and all device extensions atomically.
    pub fn store_frame(
        &self,
        timestamp_ms: i64,
        sample: Aggregate,
        stretches: &[Stretch],
    ) -> Result<(), Error> {
        let tx = self.db.begin_write().map_err(db)?;
        {
            let mut table = tx.open_table(SAMPLES).map_err(db)?;
            let old = table
                .get(timestamp_ms)
                .map_err(db)?
                .map(|entry| decode(entry.value()))
                .transpose()?;
            match old {
                Some(previous) if previous != sample => return Err(Error::ConflictingSample),
                Some(_) => {}
                None => {
                    if table.len().map_err(db)? >= MAX_SAMPLES {
                        return Err(Error::Capacity);
                    }
                    let archived = encode(sample)?;
                    table
                        .insert(timestamp_ms, archived.as_slice())
                        .map_err(db)?;
                }
            }
        }
        self.write_stretches(&tx, stretches)?;
        tx.commit().map_err(db)
    }

    pub fn oldest_sample(&self) -> Result<Option<i64>, Error> {
        let tx = self.db.begin_read().map_err(db)?;
        let table = tx.open_table(SAMPLES).map_err(db)?;
        let row = table.first().map_err(db)?;
        Ok(row.map(|(key, _value)| key.value()))
    }

    pub fn sample_history(
        &self,
        from_ms: i64,
        to_ms: i64,
        width_ms: i64,
        limit: usize,
    ) -> Result<Vec<HistoryPoint>, Error> {
        if to_ms <= from_ms || width_ms <= 0 || !(2..=MAX_HISTORY_BUCKETS).contains(&limit) {
            return Err(Error::InvalidRange);
        }
        let tx = self.db.begin_read().map_err(db)?;
        let table = tx.open_table(SAMPLES).map_err(db)?;
        let mut buckets = std::collections::VecDeque::<Bucket>::with_capacity(limit);
        for row in table.range(from_ms..=to_ms).map_err(db)? {
            let (time, stored) = row.map_err(db)?;
            let time = time.value();
            let start = time
                .checked_sub(time.rem_euclid(width_ms))
                .ok_or(Error::InvalidRange)?;
            if buckets.back().is_none_or(|item| item.start_ms != start) {
                if buckets.len() == limit {
                    buckets.pop_front();
                }
                buckets.push_back(Bucket::new(start, time));
            }
            buckets
                .back_mut()
                .expect("current history bucket")
                .add(decode(stored.value())?);
        }
        let starts: Vec<_> = buckets.iter().map(|bucket| bucket.start_ms).collect();
        let detail = Self::detail(&tx, HistoryQuery::new(from_ms, to_ms, width_ms, &starts)?)?;
        buckets
            .into_iter()
            .zip(detail)
            .map(|(bucket, detail)| {
                Ok(HistoryPoint {
                    timestamp_ms: bucket.first_ms,
                    aggregate: Aggregate::from_measurements(bucket.mean.map(FloatMean::finish))?,
                    detail: detail.readings,
                })
            })
            .collect()
    }

    pub fn prune_samples_before(&self, cutoff_ms: i64, limit: usize) -> Result<usize, Error> {
        if !(1..=MAX_WRITE_BATCH).contains(&limit) {
            return Err(Error::Capacity);
        }
        let tx = self.db.begin_write().map_err(db)?;
        let removed;
        {
            let mut table = tx.open_table(SAMPLES).map_err(db)?;
            let keys = table
                .range(..cutoff_ms)
                .map_err(db)?
                .take(limit)
                .map(|row| row.map(|(key, _)| key.value()).map_err(db))
                .collect::<Result<Vec<_>, _>>()?;
            for key in &keys {
                table.remove(key).map_err(db)?;
            }
            removed = keys.len();
        }
        if removed > 0 {
            tx.commit().map_err(db)?;
        }
        Ok(removed)
    }
}

struct Bucket {
    start_ms: i64,
    first_ms: i64,
    mean: [FloatMean; MEASUREMENTS],
}

impl Bucket {
    fn new(start_ms: i64, first_ms: i64) -> Self {
        Self {
            start_ms,
            first_ms,
            mean: Default::default(),
        }
    }

    fn add(&mut self, sample: Aggregate) {
        for (mean, value) in self.mean.iter_mut().zip(sample.measurements()) {
            if let Some(value) = value {
                mean.add(value, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_preserves_full_counters_and_unavailable_rates() {
        let sample = Aggregate {
            network_bytes: Some([u64::MAX, (1 << 54) + 1]),
            network_rate: [None, Some(0.0)],
            ..Aggregate::default()
        };
        let record = encode(sample).unwrap();
        assert_eq!(decode(&record).unwrap(), sample);
        assert!(matches!(
            decode(&record[..record.len() - 1]),
            Err(Error::Archive)
        ));
        assert!(matches!(
            encode(Aggregate {
                cpu_percent: f64::NAN,
                ..sample
            }),
            Err(Error::InvalidSample)
        ));
    }
}
