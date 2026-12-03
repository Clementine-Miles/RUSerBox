use std::{fs, io, num::NonZeroU64, os::unix::fs::PermissionsExt, path::Path};

use chrono::{DateTime, TimeDelta, Utc};
use ruserbox_protocol::{
    MetricsHistoryGpu, MetricsHistoryIface, MetricsHistoryMount, MetricsHistoryPoint,
    MetricsHistoryTemp,
};
use server_box_monitor::metrics::{
    Aggregate, Error, HistoryPoint, MAX_HISTORY_BUCKETS, MAX_WRITE_BATCH, MetricsStore, Reading,
    StretchTracker,
};

pub(crate) const DEFAULT_RETENTION_DAYS: u32 = 30;
pub(crate) const MAX_RETENTION_DAYS: u32 = 90;
const DAY_MS: i64 = 86_400_000;
const MAX_STRETCHES: NonZeroU64 = NonZeroU64::new(2_000_000).unwrap();

pub(crate) struct History {
    store: MetricsStore,
    pub retention_days: u32,
}

impl History {
    pub fn open(dir: &Path, retention_days: u32) -> Result<Self, Error> {
        let path = dir.join("metrics.redb");
        let store = match fs::symlink_metadata(&path) {
            Ok(metadata)
                if metadata.is_file() && metadata.permissions().mode() & 0o777 == 0o600 =>
            {
                MetricsStore::open(&path, MAX_STRETCHES)?
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Monitor metrics database requires an owner-only regular file",
                )
                .into());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                MetricsStore::create(&path, MAX_STRETCHES)?
            }
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            store,
            retention_days,
        })
    }

    pub fn store(
        &self,
        tracker: &mut StretchTracker,
        now_ms: i64,
        values: Aggregate,
        readings: Vec<(String, Reading)>,
    ) -> Result<(), Error> {
        tracker.record(&self.store, now_ms, values, readings)
    }

    pub fn prune(&self, now_ms: i64) -> Result<(), Error> {
        let cutoff = self.cutoff(now_ms);
        self.store.prune_samples_before(cutoff, MAX_WRITE_BATCH)?;
        self.store.prune_before(cutoff, MAX_WRITE_BATCH)?;
        Ok(())
    }

    pub fn oldest(&self) -> Result<Option<String>, Error> {
        let time = self.store.oldest_sample()?;
        Ok(time
            .and_then(DateTime::from_timestamp_millis)
            .map(|t| t.to_rfc3339()))
    }

    pub(super) fn read(&self, window: Window) -> Result<Vec<MetricsHistoryPoint>, Error> {
        let from = window.from_ms.max(self.cutoff(window.now_ms));
        if from >= window.to_ms {
            return Ok(Vec::new());
        }
        // An inclusive, epoch-aligned range can touch one more bucket than
        // its span covers. Budget for that partial bucket at the boundary.
        let span_ms = window.to_ms - from;
        let seconds = 1 + (span_ms - 1) / (1_000 * (window.limit as i64 - 1));
        self.store
            .sample_history(from, window.to_ms, seconds * 1_000, window.limit)?
            .into_iter()
            .map(wire_point)
            .collect()
    }

    fn cutoff(&self, now_ms: i64) -> i64 {
        now_ms - i64::from(self.retention_days) * DAY_MS
    }
}

pub(super) struct Window {
    from_ms: i64,
    to_ms: i64,
    now_ms: i64,
    limit: usize,
}

impl Window {
    pub fn parse(query: &str, now: DateTime<Utc>) -> Result<Self, &'static str> {
        let param = |name: &str| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
        };
        let integer = |name| param(name).and_then(|raw| raw.parse::<i64>().ok());
        let bound = |name| param(name).map(|raw| raw.parse::<i64>()).transpose();
        let (Ok(from), Ok(to)) = (bound("from"), bound("to")) else {
            return Err("from/to must be epoch seconds");
        };
        let (from, to) = if let Some(from) = from {
            let from = DateTime::from_timestamp(from, 0);
            let to = DateTime::from_timestamp(to.unwrap_or(now.timestamp()), 0);
            match (from, to) {
                (Some(from), Some(to)) if to > from => (from, to),
                _ => return Err("from/to must be epoch seconds with to > from"),
            }
        } else {
            let to = if let Some(to) = to {
                DateTime::from_timestamp(to, 0).ok_or("to must be epoch seconds")?
            } else {
                now
            };
            let minutes = integer("minutes").unwrap_or(60).clamp(5, 7 * 24 * 60);
            let from = to
                .checked_sub_signed(TimeDelta::minutes(minutes))
                .ok_or("to must be epoch seconds")?;
            (from, to)
        };
        let limit = integer("max_points")
            .unwrap_or(MAX_HISTORY_BUCKETS as i64)
            .clamp(2, MAX_HISTORY_BUCKETS as i64);
        Ok(Self {
            from_ms: from.timestamp_millis(),
            to_ms: to.timestamp_millis(),
            now_ms: now.timestamp_millis(),
            limit: limit as usize,
        })
    }
}

fn wire_point(point: HistoryPoint) -> Result<MetricsHistoryPoint, Error> {
    let timestamp =
        DateTime::from_timestamp_millis(point.timestamp_ms).ok_or(Error::InvalidSample)?;
    let values = point.aggregate;
    let mut wire = MetricsHistoryPoint {
        timestamp: timestamp.to_rfc3339(),
        cpu: values.cpu_percent,
        memory: values.memory_percent,
        swap: values.swap_percent,
        disk: values.disk_percent,
        net_rx_speed: values.network_rate[0],
        net_tx_speed: values.network_rate[1],
        temperature: values.temperature,
        diskio_read_speed: values.diskio_rate[0],
        diskio_write_speed: values.diskio_rate[1],
        battery_percent: values.battery_percent,
        ..Default::default()
    };
    for (device, reading) in point.detail {
        match reading {
            Reading::Mount {
                used_bytes,
                total_bytes,
            } => wire.mounts.push(MetricsHistoryMount {
                mount: device,
                used: used_bytes,
                total: total_bytes,
            }),
            Reading::Interface {
                rx_bytes_per_sec,
                tx_bytes_per_sec,
            } => {
                wire.ifaces.push(MetricsHistoryIface {
                    name: device,
                    rx_bytes_per_sec,
                    tx_bytes_per_sec,
                });
            }
            Reading::Gpu {
                name,
                usage_percent,
                memory_used_mib,
                memory_total_mib,
            } => {
                wire.gpus.push(MetricsHistoryGpu {
                    id: device,
                    name,
                    usage_percent,
                    memory_used: memory_used_mib,
                    memory_total: memory_total_mib,
                });
            }
            Reading::Temperature { celsius } => {
                wire.temps.push(MetricsHistoryTemp { device, celsius })
            }
        }
    }
    Ok(wire)
}
