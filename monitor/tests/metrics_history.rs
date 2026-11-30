use std::num::NonZeroU64;

use server_box_monitor::metrics::{Error, HistoryQuery, MetricsStore, Reading, Stretch};

fn budget(rows: u64) -> NonZeroU64 {
    NonZeroU64::new(rows).unwrap()
}

fn stretch(start_ms: i64, end_ms: i64, device: &str, reading: Reading) -> Stretch {
    Stretch {
        start_ms,
        end_ms,
        device: device.into(),
        reading,
    }
}

fn temperature(start_ms: i64, end_ms: i64, device: &str, celsius: f64) -> Stretch {
    stretch(start_ms, end_ms, device, Reading::Temperature { celsius })
}

#[test]
fn historical_stretches_cross_buckets_and_rates_are_duration_weighted() {
    let dir = tempfile::tempdir().unwrap();
    let db = MetricsStore::create(&dir.path().join("monitor.redb"), budget(8)).unwrap();
    let rates = |rx_bytes_per_sec| Reading::Interface {
        rx_bytes_per_sec,
        tx_bytes_per_sec: 0.0,
    };
    db.store_batch(&[
        stretch(0, 10_000, "eth0", rates(10_000.0)),
        stretch(10_000, 45_000, "eth0", rates(20_000.0)),
        temperature(-36_000_000, -14_400_000, "sensor", 40.0),
        temperature(1_000, 20_000, "sensor", 42.0),
    ])
    .unwrap();

    let starts = [-10_000, 0, 10_000, 20_000, 30_000, 40_000, 50_000];
    let result = db
        .history(HistoryQuery::new(-2_000, 58_000, 10_000, &starts).unwrap())
        .unwrap();
    assert!(result[0].readings.is_empty());
    assert_eq!(result[1].readings[0], ("eth0".into(), rates(10_000.0)));
    assert_eq!(result[2].readings[0], ("eth0".into(), rates(20_000.0)));
    assert_eq!(result[3].readings, [("eth0".into(), rates(20_000.0))]);
    assert_eq!(result[4].readings, [("eth0".into(), rates(20_000.0))]);
    assert_eq!(result[5].readings, [("eth0".into(), rates(20_000.0))]);
    assert!(result[6].readings.is_empty());

    let value = db
        .history(HistoryQuery::new(5_000, 30_000, 30_000, &[0]).unwrap())
        .unwrap();
    assert_eq!(value[0].readings[0], ("eth0".into(), rates(18_000.0)));
    let legacy = db
        .history(
            HistoryQuery::new(
                -36_000_000,
                -14_400_000,
                3_600_000,
                &[
                    -36_000_000,
                    -32_400_000,
                    -28_800_000,
                    -25_200_000,
                    -21_600_000,
                    -18_000_000,
                ],
            )
            .unwrap(),
        )
        .unwrap();
    assert!(legacy.iter().all(
        |bucket| bucket.readings == [("sensor".into(), Reading::Temperature { celsius: 40.0 })]
    ));
}

#[test]
fn single_points_optional_gpu_fields_and_large_mount_counters_keep_their_meaning() {
    let dir = tempfile::tempdir().unwrap();
    let db = MetricsStore::create(&dir.path().join("monitor.redb"), budget(8)).unwrap();
    let used = (1 << 54) + 1;
    db.store_batch(&[
        stretch(
            0,
            5,
            "device",
            Reading::Mount {
                used_bytes: used,
                total_bytes: u64::MAX,
            },
        ),
        stretch(
            5,
            10,
            "device",
            Reading::Mount {
                used_bytes: used + 1,
                total_bytes: u64::MAX,
            },
        ),
        stretch(
            0,
            5,
            "device",
            Reading::Gpu {
                name: "old".into(),
                usage_percent: None,
                memory_used_mib: Some(7),
                memory_total_mib: Some(16),
            },
        ),
        stretch(
            5,
            10,
            "device",
            Reading::Gpu {
                name: "new".into(),
                usage_percent: Some(0.0),
                memory_used_mib: None,
                memory_total_mib: None,
            },
        ),
        temperature(1, 1, "single", 4.0),
        temperature(3, 3, "single", 6.0),
        temperature(10, 10, "boundary", 10.0),
    ])
    .unwrap();
    let result = db
        .history(HistoryQuery::new(0, 20, 10, &[0, 10]).unwrap())
        .unwrap();
    assert_eq!(
        result[0].readings,
        [
            (
                "device".into(),
                Reading::Mount {
                    used_bytes: used + 1,
                    total_bytes: u64::MAX
                }
            ),
            (
                "device".into(),
                Reading::Gpu {
                    name: "new".into(),
                    usage_percent: Some(0.0),
                    memory_used_mib: Some(7),
                    memory_total_mib: Some(16),
                }
            ),
            ("single".into(), Reading::Temperature { celsius: 5.0 }),
        ]
    );
    assert_eq!(
        result[1].readings,
        [("boundary".into(), Reading::Temperature { celsius: 10.0 })]
    );
}

#[test]
fn restart_retains_atomic_extensions_and_retention_tracks_the_new_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("monitor.redb");
    {
        let db = MetricsStore::create(&path, budget(3)).unwrap();
        db.store_batch(&[temperature(0, 0, "a", 1.0), temperature(0, 2, "b", 2.0)])
            .unwrap();
        db.store_batch(&[temperature(0, 25, "a", 3.0), temperature(25, 25, "c", 4.0)])
            .unwrap();
        db.store_batch(&[temperature(0, 25, "a", 3.0)]).unwrap();
        assert!(matches!(
            db.store_batch(&[temperature(0, 26, "a", 8.0), temperature(27, 27, "d", 1.0)]),
            Err(Error::Capacity)
        ));
        assert!(matches!(
            db.store_batch(&[temperature(26, 26, "d", 1.0), temperature(26, 27, "", 1.0)]),
            Err(Error::InvalidStretch)
        ));
        assert!(matches!(
            db.store_batch(&[temperature(0, 24, "a", 9.0)]),
            Err(Error::ConflictingStretch)
        ));
    }
    assert!(
        matches!(MetricsStore::create(&path, budget(3)), Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists)
    );
    let db = MetricsStore::open(&path, budget(3)).unwrap();
    assert_eq!(db.prune_before(25, 1).unwrap(), 1);
    assert_eq!(db.prune_before(25, 1).unwrap(), 0);
    let result = db
        .history(HistoryQuery::new(0, 30, 30, &[0]).unwrap())
        .unwrap();
    assert_eq!(
        result[0].readings,
        [
            ("a".into(), Reading::Temperature { celsius: 3.0 }),
            ("c".into(), Reading::Temperature { celsius: 4.0 }),
        ]
    );
    assert_eq!(db.prune_before(26, 1).unwrap(), 1);
    assert_eq!(db.prune_before(26, 1).unwrap(), 1);
    assert_eq!(db.prune_before(26, 1).unwrap(), 0);
    assert!(
        db.history(HistoryQuery::new(0, 30, 30, &[0]).unwrap())
            .unwrap()[0]
            .readings
            .is_empty()
    );
}

#[test]
fn malformed_history_buckets_are_rejected() {
    for (from_ms, to_ms, width_ms, starts) in [
        (0, 0, 10, &[0][..]),
        (0, 10, 0, &[0][..]),
        (0, 20, 10, &[10, 0][..]),
        (0, 20, 10, &[10, 10][..]),
        (0, 20, 10, &[11][..]),
        (10, 20, 10, &[0][..]),
        (10, 20, 10, &[30][..]),
    ] {
        assert!(matches!(
            HistoryQuery::new(from_ms, to_ms, width_ms, starts),
            Err(Error::InvalidRange)
        ));
    }
}
