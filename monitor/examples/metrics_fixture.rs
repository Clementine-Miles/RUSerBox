//! Writes the Monitor metrics fixture used by `tests/metrics_fixture.rs`.
//!
//! `test/fixtures/storage/monitor-metrics-v2.redb` was written by this program
//! at the Stage I baseline (`10f29cb`). Do not overwrite it with newer code;
//! add a new fixture under a new name instead.
//!
//! Usage: `cargo run -p server_box_monitor --example metrics_fixture -- <new path>`

use std::num::NonZeroU64;

use server_box_monitor::metrics::{Aggregate, MetricsStore, Reading, Stretch};

pub const BASE_MS: i64 = 1_760_000_000_000;

fn main() {
    let path = std::env::args_os()
        .nth(1)
        .expect("usage: metrics_fixture <new path>");
    let store = MetricsStore::create(
        std::path::Path::new(&path),
        NonZeroU64::new(10_000).unwrap(),
    )
    .unwrap();
    for minute in 0..120i64 {
        let ts = BASE_MS + minute * 60_000;
        store
            .store_sample(
                ts,
                Aggregate {
                    cpu_percent: (minute % 50) as f64,
                    memory_percent: 40.0 + (minute % 7) as f64,
                    disk_percent: 61.5,
                    swap_percent: Some(2.0),
                    temperature: (minute % 2 == 0).then_some(48.5),
                    battery_percent: None,
                    network_bytes: Some([minute as u64 * 1_000_000, minute as u64 * 250_000]),
                    network_rate: [Some(16_666.0), Some(4_166.0)],
                    diskio_bytes: Some([minute as u64 * 4096, minute as u64 * 8192]),
                    diskio_rate: [Some(68.0), Some(136.0)],
                },
            )
            .unwrap();
    }
    store
        .store_batch(&[
            Stretch {
                start_ms: BASE_MS,
                end_ms: BASE_MS + 3_600_000,
                device: "/".into(),
                reading: Reading::Mount {
                    used_bytes: 61 << 30,
                    total_bytes: 100 << 30,
                },
            },
            Stretch {
                start_ms: BASE_MS,
                end_ms: BASE_MS + 1_800_000,
                device: "eth0".into(),
                reading: Reading::Interface {
                    rx_bytes_per_sec: 16_666.0,
                    tx_bytes_per_sec: 4_166.0,
                },
            },
            Stretch {
                start_ms: BASE_MS + 1_800_000,
                end_ms: BASE_MS + 7_140_000,
                device: "eth0".into(),
                reading: Reading::Interface {
                    rx_bytes_per_sec: 900.0,
                    tx_bytes_per_sec: 100.0,
                },
            },
            Stretch {
                start_ms: BASE_MS,
                end_ms: BASE_MS + 7_140_000,
                device: "card0".into(),
                reading: Reading::Gpu {
                    name: "Fixture GPU".into(),
                    usage_percent: Some(12.5),
                    memory_used_mib: Some(512),
                    memory_total_mib: Some(8192),
                },
            },
            Stretch {
                start_ms: BASE_MS,
                end_ms: BASE_MS + 7_140_000,
                device: "cpu_thermal".into(),
                reading: Reading::Temperature { celsius: 48.5 },
            },
        ])
        .unwrap();
}
