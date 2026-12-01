//! Persistent per-device metrics and bounded history aggregation.

mod archive;
mod history;
mod samples;
mod store;
mod stretches;

pub use history::{HistoryBucket, HistoryQuery, MAX_HISTORY_BUCKETS};
pub use samples::{Aggregate, HistoryPoint};
pub use store::{Error, MAX_WRITE_BATCH, MetricsStore};
pub use stretches::{INTERFACE_FLOOR_BPS, StretchTracker};

/// A device reading kept from `start_ms` to `end_ms`, both Unix milliseconds.
/// Equal endpoints represent the initial observation of a new stretch.
#[derive(Debug, Clone, PartialEq)]
pub struct Stretch {
    pub start_ms: i64,
    pub end_ms: i64,
    pub device: String,
    pub reading: Reading,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    Mount {
        used_bytes: u64,
        total_bytes: u64,
    },
    Interface {
        rx_bytes_per_sec: f64,
        tx_bytes_per_sec: f64,
    },
    Gpu {
        name: String,
        usage_percent: Option<f64>,
        memory_used_mib: Option<u64>,
        memory_total_mib: Option<u64>,
    },
    Temperature {
        celsius: f64,
    },
}

impl Reading {
    fn kind(&self) -> u8 {
        match self {
            Self::Mount { .. } => 1,
            Self::Interface { .. } => 2,
            Self::Gpu { .. } => 3,
            Self::Temperature { .. } => 4,
        }
    }
}
