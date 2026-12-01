use std::{num::NonZeroU64, path::Path};

use redb::{
    Database, ReadTransaction, ReadableDatabase, ReadableTable, ReadableTableMetadata,
    TableDefinition, WriteTransaction,
};

use super::samples::SAMPLES;
use super::{HistoryBucket, HistoryQuery, Reading, Stretch, archive, history::HistoryBuilder};

const METADATA: TableDefinition<&str, u64> = TableDefinition::new("metrics_schema");
const STRETCHES: TableDefinition<(i64, u8, &str), &[u8]> = TableDefinition::new("device_stretches");
const BY_END: TableDefinition<(i64, i64, u8, &str), ()> = TableDefinition::new("stretches_by_end");
const SCHEMA: u64 = 2;
const MAX_DEVICE_BYTES: usize = 4096;
pub const MAX_WRITE_BATCH: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("monitor metrics database operation failed")]
    Database(#[source] redb::Error),
    #[error("monitor metrics filesystem operation failed")]
    Io(#[from] std::io::Error),
    #[error("monitor metrics schema or record version is unsupported")]
    Version,
    #[error("monitor metrics record archive is malformed")]
    Archive,
    #[error("monitor metrics indexes or metadata are inconsistent")]
    InconsistentIndex,
    #[error("monitor metrics operation exceeds its configured or per-call limits")]
    Capacity,
    #[error("monitor metric stretch has an invalid identity, range, or reading")]
    InvalidStretch,
    #[error("monitor metric stretch update conflicts with its durable history")]
    ConflictingStretch,
    #[error("monitor aggregate sample has an invalid reading")]
    InvalidSample,
    #[error("monitor aggregate sample conflicts with its durable history")]
    ConflictingSample,
    #[error("monitor metrics history query has an invalid window or bucket layout")]
    InvalidRange,
}

pub(super) fn db(error: impl Into<redb::Error>) -> Error {
    Error::Database(error.into())
}

/// The Monitor's per-device history repository. This database has its own
/// schema, separate from the Android repository. The caller provides a
/// durable row budget and runs retention in bounded synchronous transactions.
pub struct MetricsStore {
    pub(super) db: Database,
    max_stretches: NonZeroU64,
}

impl MetricsStore {
    /// Initialize a new owner-readable database and publish it without replacing
    /// an existing path. Failed initialization leaves the destination untouched.
    pub fn create(path: &Path, max_stretches: NonZeroU64) -> Result<Self, Error> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let staging = tempfile::NamedTempFile::new_in(parent)?;
        let db_file = Database::create(staging.path()).map_err(db)?;
        let tx = db_file.begin_write().map_err(db)?;
        {
            let mut meta = tx.open_table(METADATA).map_err(db)?;
            meta.insert("schema", SCHEMA).map_err(db)?;
            meta.insert("longest_stretch_ms", 0).map_err(db)?;
            tx.open_table(STRETCHES).map_err(db)?;
            tx.open_table(BY_END).map_err(db)?;
            tx.open_table(SAMPLES).map_err(db)?;
        }
        tx.commit().map_err(db)?;
        drop(db_file);
        staging.as_file().sync_all()?;
        staging
            .persist_noclobber(path)
            .map_err(|error| error.error)?;
        #[cfg(unix)]
        std::fs::File::open(parent)?.sync_all()?;
        Self::open(path, max_stretches)
    }

    pub fn open(path: &Path, max_stretches: NonZeroU64) -> Result<Self, Error> {
        let db_file = Database::open(path).map_err(db)?;
        let needs_upgrade = {
            let tx = db_file.begin_read().map_err(db)?;
            let meta = tx.open_table(METADATA).map_err(db)?;
            let schema = meta.get("schema").map_err(db)?.map(|value| value.value());
            match schema {
                Some(1 | SCHEMA) => {}
                _ => return Err(Error::Version),
            }
            longest_stretch(&meta)?;
            let primary = tx.open_table(STRETCHES).map_err(db)?;
            let by_end = tx.open_table(BY_END).map_err(db)?;
            if primary.len().map_err(db)? != by_end.len().map_err(db)? {
                return Err(Error::InconsistentIndex);
            }
            if schema == Some(SCHEMA) {
                tx.open_table(SAMPLES).map_err(db)?;
            }
            schema == Some(1)
        };
        if needs_upgrade {
            let tx = db_file.begin_write().map_err(db)?;
            tx.open_table(SAMPLES).map_err(db)?;
            tx.open_table(METADATA)
                .map_err(db)?
                .insert("schema", SCHEMA)
                .map_err(db)?;
            tx.commit().map_err(db)?;
        }
        Ok(Self {
            db: db_file,
            max_stretches,
        })
    }

    /// Persist new stretches and extensions in one transaction. Identical
    /// records are idempotent. An older update cannot shorten a durable stretch.
    pub fn store_batch(&self, stretches: &[Stretch]) -> Result<(), Error> {
        if stretches.is_empty() {
            return Ok(());
        }
        let tx = self.db.begin_write().map_err(db)?;
        self.write_stretches(&tx, stretches)?;
        tx.commit().map_err(db)
    }

    pub(super) fn write_stretches(
        &self,
        tx: &WriteTransaction,
        stretches: &[Stretch],
    ) -> Result<(), Error> {
        if stretches.len() > MAX_WRITE_BATCH {
            return Err(Error::Capacity);
        }
        if stretches.is_empty() {
            return Ok(());
        }
        stretches
            .iter()
            .try_for_each(|stretch| validate(stretch).map(|_| ()))?;
        {
            let mut meta = tx.open_table(METADATA).map_err(db)?;
            let mut primary = tx.open_table(STRETCHES).map_err(db)?;
            let mut by_end = tx.open_table(BY_END).map_err(db)?;
            let previous_longest = longest_stretch(&meta)?;
            let mut longest = previous_longest;
            for stretch in stretches {
                let key = (
                    stretch.start_ms,
                    stretch.reading.kind(),
                    stretch.device.as_str(),
                );
                let previous = primary
                    .get(key)
                    .map_err(db)?
                    .map(|record| archive::decode(record.value()))
                    .transpose()?;
                if let Some((old_end, old_reading)) = previous {
                    if old_reading.kind() != key.1 || old_end < stretch.start_ms {
                        return Err(Error::InconsistentIndex);
                    }
                    if old_end == stretch.end_ms && old_reading == stretch.reading {
                        continue;
                    }
                    if old_end >= stretch.end_ms {
                        return Err(Error::ConflictingStretch);
                    }
                    if by_end
                        .remove((old_end, key.0, key.1, key.2))
                        .map_err(db)?
                        .is_none()
                    {
                        return Err(Error::InconsistentIndex);
                    }
                } else if primary.len().map_err(db)? >= self.max_stretches.get() {
                    return Err(Error::Capacity);
                }
                let record = archive::encode(stretch.end_ms, &stretch.reading)?;
                primary.insert(key, record.as_slice()).map_err(db)?;
                if by_end
                    .insert((stretch.end_ms, key.0, key.1, key.2), ())
                    .map_err(db)?
                    .is_some()
                {
                    return Err(Error::InconsistentIndex);
                }
                longest = longest.max(stretch.end_ms - stretch.start_ms);
            }
            if longest > previous_longest {
                meta.insert("longest_stretch_ms", longest as u64)
                    .map_err(db)?;
            }
        }
        Ok(())
    }

    /// Attach duration-weighted device readings only to requested buckets.
    /// The ordered start index skips unrelated history. The longest stored
    /// duration broadens the lower bound so crossing stretches are included.
    pub fn history(&self, query: HistoryQuery<'_>) -> Result<Vec<HistoryBucket>, Error> {
        let tx = self.db.begin_read().map_err(db)?;
        Self::detail(&tx, query)
    }

    pub(super) fn detail(
        tx: &ReadTransaction,
        query: HistoryQuery<'_>,
    ) -> Result<Vec<HistoryBucket>, Error> {
        if query.starts_ms.is_empty() {
            return Ok(Vec::new());
        }
        let from_ms = query.from_ms;
        let to_ms = query.to_ms;
        let mut history = HistoryBuilder::new(query);
        let meta = tx.open_table(METADATA).map_err(db)?;
        let earliest = from_ms.saturating_sub(longest_stretch(&meta)?);
        let primary = tx.open_table(STRETCHES).map_err(db)?;
        for row in primary
            .range((earliest, 0, "")..=(to_ms, u8::MAX, ""))
            .map_err(db)?
        {
            let (key, record) = row.map_err(db)?;
            let (start_ms, kind, device) = key.value();
            let (end_ms, reading) = archive::decode(record.value())?;
            if kind != reading.kind() || end_ms < start_ms {
                return Err(Error::InconsistentIndex);
            }
            if end_ms >= from_ms {
                let stretch = Stretch {
                    start_ms,
                    end_ms,
                    device: device.to_owned(),
                    reading,
                };
                validate(&stretch)?;
                history.add(stretch)?;
            }
        }
        Ok(history.finish())
    }

    /// Delete a bounded batch of stretches that ended strictly before cutoff.
    /// Repeat while the returned count equals the requested limit.
    pub fn prune_before(&self, cutoff_ms: i64, limit: usize) -> Result<usize, Error> {
        if !(1..=MAX_WRITE_BATCH).contains(&limit) {
            return Err(Error::Capacity);
        }
        let tx = self.db.begin_write().map_err(db)?;
        let count;
        {
            let mut primary = tx.open_table(STRETCHES).map_err(db)?;
            let mut by_end = tx.open_table(BY_END).map_err(db)?;
            let mut keys = Vec::new();
            for entry in by_end
                .range(..(cutoff_ms, i64::MIN, 0, ""))
                .map_err(db)?
                .take(limit)
            {
                let (key, _) = entry.map_err(db)?;
                let (end, start, kind, device) = key.value();
                keys.push((end, start, kind, device.to_owned()));
            }
            count = keys.len();
            for (end, start, kind, device) in &keys {
                let key = (*start, *kind, device.as_str());
                let record = primary
                    .remove(key)
                    .map_err(db)?
                    .ok_or(Error::InconsistentIndex)?;
                let (stored_end, stored_reading) = archive::decode(record.value())?;
                if stored_end != *end || stored_reading.kind() != *kind {
                    return Err(Error::InconsistentIndex);
                }
                by_end
                    .remove((*end, *start, *kind, device.as_str()))
                    .map_err(db)?;
            }
            if primary.is_empty().map_err(db)? {
                tx.open_table(METADATA)
                    .map_err(db)?
                    .insert("longest_stretch_ms", 0)
                    .map_err(db)?;
            }
        }
        tx.commit().map_err(db)?;
        Ok(count)
    }
}

fn longest_stretch(table: &impl ReadableTable<&'static str, u64>) -> Result<i64, Error> {
    table
        .get("longest_stretch_ms")
        .map_err(db)?
        .and_then(|value| i64::try_from(value.value()).ok())
        .ok_or(Error::InconsistentIndex)
}

pub(super) fn validate(stretch: &Stretch) -> Result<i64, Error> {
    let duration = stretch
        .end_ms
        .checked_sub(stretch.start_ms)
        .ok_or(Error::InvalidStretch)?;
    if duration < 0
        || stretch.device.is_empty()
        || stretch.device.len() > MAX_DEVICE_BYTES
        || stretch.device.contains('\0')
    {
        return Err(Error::InvalidStretch);
    }
    let rate = |value: f64| value.is_finite() && value >= 0.0;
    let valid = match &stretch.reading {
        Reading::Mount { .. } => true,
        Reading::Interface {
            rx_bytes_per_sec,
            tx_bytes_per_sec,
        } => rate(*rx_bytes_per_sec) && rate(*tx_bytes_per_sec),
        Reading::Gpu {
            name,
            usage_percent,
            ..
        } => {
            name.len() <= MAX_DEVICE_BYTES
                && usage_percent.is_none_or(|value| (0.0..=100.0).contains(&value))
        }
        Reading::Temperature { celsius } => celsius.is_finite(),
    };
    if !valid {
        return Err(Error::InvalidStretch);
    }
    Ok(duration)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_schema_one_adds_aggregate_table_and_preserves_detail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.redb");
        let limit = NonZeroU64::new(10).unwrap();
        let store = MetricsStore::create(&path, limit).unwrap();
        let reading = Reading::Temperature { celsius: 19.5 };
        store
            .store_batch(&[Stretch {
                start_ms: 15,
                end_ms: 30,
                device: "sensor".into(),
                reading: reading.clone(),
            }])
            .unwrap();
        let tx = store.db.begin_write().unwrap();
        tx.delete_table(SAMPLES).unwrap();
        tx.open_table(METADATA)
            .unwrap()
            .insert("schema", 1)
            .unwrap();
        tx.commit().unwrap();
        drop(store);
        let store = MetricsStore::open(&path, limit).unwrap();
        assert_eq!(store.oldest_sample().unwrap(), None);
        let query = HistoryQuery::new(0, 100, 100, &[0]).unwrap();
        assert_eq!(
            store.history(query).unwrap()[0].readings,
            [("sensor".into(), reading)],
        );
    }
}
