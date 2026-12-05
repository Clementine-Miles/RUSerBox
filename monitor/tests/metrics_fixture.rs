//! Opens the Monitor metrics database written at the Stage I baseline
//! (`10f29cb`) by `examples/metrics_fixture.rs` and checks its history.
//! Tests work on a copy; the committed file is never written.

use std::{num::NonZeroU64, path::Path};

use server_box_monitor::metrics::{MetricsStore, Reading};

const BASE_MS: i64 = 1_760_000_000_000;

fn copy() -> (tempfile::TempDir, std::path::PathBuf) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../test/fixtures/storage/monitor-metrics-v2.redb");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metrics.redb");
    std::fs::copy(source, &path).unwrap();
    (dir, path)
}

#[test]
fn baseline_metrics_database_answers_history_queries() {
    let (_dir, path) = copy();
    let store = MetricsStore::open(&path, NonZeroU64::new(10_000).unwrap()).unwrap();
    assert_eq!(store.oldest_sample().unwrap(), Some(BASE_MS));

    // 120 one-minute samples in 10-minute buckets aligned to the epoch: BASE_MS
    // is 200 s past a bucket boundary, so the first bucket holds minutes 0..=6
    // and the 13th minutes 117..=119.
    let history = store
        .sample_history(BASE_MS, BASE_MS + 7_200_000, 600_000, 300)
        .unwrap();
    assert_eq!(history.len(), 13);
    assert_eq!(history[0].timestamp_ms, BASE_MS);
    assert!((history[0].aggregate.disk_percent - 61.5).abs() < 1e-9);
    // cpu = minute % 50, mean of 0..=6 is 3.
    assert!((history[0].aggregate.cpu_percent - 3.0).abs() < 1e-9);

    let first = &history[0].detail;
    assert!(
        first
            .iter()
            .any(|(device, reading)| device == "/" && matches!(reading, Reading::Mount { .. }))
    );
    assert!(
        first
            .iter()
            .any(|(device, reading)| device == "card0" && matches!(reading, Reading::Gpu { .. }))
    );
    // eth0 changed rate at 30 minutes: the last bucket only sees the second stretch.
    let last = &history[12].detail;
    let eth0 = last
        .iter()
        .find(|(device, _)| device == "eth0")
        .map(|(_, reading)| reading);
    assert!(
        matches!(eth0, Some(Reading::Interface { rx_bytes_per_sec, .. }) if (*rx_bytes_per_sec - 900.0).abs() < 1e-9)
    );
}

#[test]
fn baseline_metrics_database_prunes_and_reopens() {
    let (_dir, path) = copy();
    {
        let store = MetricsStore::open(&path, NonZeroU64::new(10_000).unwrap()).unwrap();
        assert_eq!(
            store
                .prune_samples_before(BASE_MS + 30 * 60_000, 1024)
                .unwrap(),
            30
        );
    }
    let store = MetricsStore::open(&path, NonZeroU64::new(10_000).unwrap()).unwrap();
    assert_eq!(store.oldest_sample().unwrap(), Some(BASE_MS + 30 * 60_000));
}
