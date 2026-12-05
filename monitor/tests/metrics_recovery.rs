//! The Monitor metrics database under failure: a later schema is refused,
//! damaged files are refused without panicking or being replaced, and a
//! writer killed with SIGKILL loses at most the sample in flight.

use std::io::{BufRead, BufReader};
use std::num::NonZeroU64;
use std::path::Path;
use std::process::{Command, Stdio};

use server_box_monitor::metrics::{Aggregate, Error, MetricsStore};

fn budget() -> NonZeroU64 {
    NonZeroU64::new(10_000).unwrap()
}

fn fixture() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../test/fixtures/storage/monitor-metrics-v2.redb")
}

fn aggregate(n: i64) -> Aggregate {
    Aggregate {
        cpu_percent: (n % 100) as f64,
        memory_percent: 1.0,
        disk_percent: 2.0,
        swap_percent: None,
        temperature: None,
        battery_percent: None,
        network_bytes: None,
        network_rate: [None, None],
        diskio_bytes: None,
        diskio_rate: [None, None],
    }
}

#[test]
fn a_later_schema_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metrics.redb");
    std::fs::copy(fixture(), &path).unwrap();
    {
        let db = redb::Database::open(&path).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(redb::TableDefinition::<&str, u64>::new("metrics_schema"))
            .unwrap()
            .insert("schema", 3)
            .unwrap();
        tx.commit().unwrap();
    }
    assert!(matches!(
        MetricsStore::open(&path, budget()),
        Err(Error::Version)
    ));
}

#[test]
fn damaged_files_are_refused_without_panicking_or_being_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metrics.redb");
    let original = std::fs::read(fixture()).unwrap();
    let mut cases: Vec<Vec<u8>> = vec![Vec::new(), vec![0xa5; 8192]];
    for cut in [1, 64, 4096, original.len() / 2, original.len() - 1] {
        cases.push(original[..cut].to_vec());
    }
    let mut panics = 0;
    for bytes in &cases {
        std::fs::write(&path, bytes).unwrap();
        match std::panic::catch_unwind(|| MetricsStore::open(&path, budget()).map(|_| ())) {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {}
            Err(_) => panics += 1,
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    assert_eq!(panics, 0);
    // An empty file is not initialized as a database.
    std::fs::write(&path, b"").unwrap();
    assert!(MetricsStore::open(&path, budget()).is_err());
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
}

#[test]
#[ignore = "child process of a_killed_sampler_loses_at_most_the_sample_in_flight"]
fn sampler_child() {
    let Some(path) = std::env::var_os("RBX_METRICS_DB") else {
        return;
    };
    let store = MetricsStore::open(Path::new(&path), budget()).unwrap();
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    // Runs until the parent kills this process.
    #[allow(clippy::for_unbounded_range)]
    for n in 0i64.. {
        store
            .store_sample(1_000_000 + n * 1000, aggregate(n))
            .unwrap();
        writeln!(out, "{n}").unwrap();
        out.flush().unwrap();
    }
}

#[test]
fn a_killed_sampler_loses_at_most_the_sample_in_flight() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metrics.redb");
    drop(MetricsStore::create(&path, budget()).unwrap());
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "sampler_child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("RBX_METRICS_DB", &path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut last = None;
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        if let Ok(n) = line.unwrap().trim().parse::<i64>() {
            last = Some(n);
            if n >= 60 {
                break;
            }
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let last = last.unwrap();
    let store = MetricsStore::open(&path, budget()).unwrap();
    let history = store
        .sample_history(1_000_000, 1_000_000 + 1_000_000, 1000, 300)
        .unwrap();
    let count = history.len() as i64;
    assert!(
        count > last && count <= last + 2,
        "acknowledged {} samples, found {count}",
        last + 1
    );
    for (n, bucket) in history.iter().enumerate() {
        assert_eq!(
            bucket.timestamp_ms,
            1_000_000 + n as i64 * 1000,
            "a gap in committed samples"
        );
    }
}
