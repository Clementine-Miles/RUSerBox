//! Reproducible client-storage timings. Uses only API present since the
//! Stage I baseline, so the same file builds against `33a7756` and later.
//!
//! `cargo run --release -p ruserbox-storage --example storage_bench -- [rounds]`
//!
//! Prints the median of `rounds` (default 5) runs of each operation, in
//! microseconds per operation. Durable commits dominate writes: run it on
//! the filesystem you want numbers for (the temporary directory is used).

#[path = "../tests/support/fixture_provider.rs"]
mod fixture_provider;

use std::time::Instant;

use fixture_provider::FixtureProvider;
use ruserbox_storage::{ClientStore, Setting};

const SETTINGS: usize = 1_000;
const READS: usize = 20_000;
const OPENS: usize = 50;

/// A field of `/proc/self/<file>` in its own unit (kB for status, bytes for io).
fn proc_field(file: &str, name: &str) -> f64 {
    std::fs::read_to_string(format!("/proc/self/{file}"))
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix(name).and_then(|rest| {
                    rest.trim_start_matches(':')
                        .split_whitespace()
                        .next()?
                        .parse()
                        .ok()
                })
            })
        })
        .unwrap_or(f64::NAN)
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

fn main() {
    let rounds: usize = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(5);
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test/fixtures/storage/client-v1.redb");
    let (mut create, mut write, mut read, mut reopen, mut open_fixture, mut host_reads, mut size) =
        (vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
    let (mut written, mut rewrite_written, mut rewrite_growth) = (vec![], vec![], vec![]);
    let payload = (SETTINGS
        * (format!("value = {:?}\n", "x".repeat(200)).len() + "setting-000".len()))
        as f64;
    for _ in 0..rounds {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.redb");

        let started = Instant::now();
        let store = ClientStore::create(&path, &FixtureProvider).unwrap();
        create.push(started.elapsed().as_secs_f64() * 1e6);

        let value = Setting {
            toml: format!("value = {:?}\n", "x".repeat(200)),
            updated_at: 1,
        };
        let io_before = proc_field("io", "write_bytes");
        let started = Instant::now();
        for n in 0..SETTINGS {
            store.put_setting(&format!("setting-{n}"), &value).unwrap();
        }
        write.push(started.elapsed().as_secs_f64() * 1e6 / SETTINGS as f64);
        written.push((proc_field("io", "write_bytes") - io_before) / payload);

        // Overwrite every setting once: steady-state growth and amplification.
        let grown_from = std::fs::metadata(&path).unwrap().len() as f64;
        let io_before = proc_field("io", "write_bytes");
        for n in 0..SETTINGS {
            store.put_setting(&format!("setting-{n}"), &value).unwrap();
        }
        rewrite_written.push((proc_field("io", "write_bytes") - io_before) / payload);
        rewrite_growth.push(std::fs::metadata(&path).unwrap().len() as f64 - grown_from);

        let started = Instant::now();
        for n in 0..READS {
            assert!(
                store
                    .setting(&format!("setting-{}", n % SETTINGS))
                    .unwrap()
                    .is_some()
            );
        }
        read.push(started.elapsed().as_secs_f64() * 1e6 / READS as f64);
        drop(store);
        size.push(std::fs::metadata(&path).unwrap().len() as f64);

        let started = Instant::now();
        for _ in 0..OPENS {
            drop(ClientStore::open(&path, &FixtureProvider).unwrap());
        }
        reopen.push(started.elapsed().as_secs_f64() * 1e6 / OPENS as f64);

        let copy = dir.path().join("fixture.redb");
        std::fs::copy(&fixture, &copy).unwrap();
        let started = Instant::now();
        let store = ClientStore::open(&copy, &FixtureProvider).unwrap();
        open_fixture.push(started.elapsed().as_secs_f64() * 1e6);
        let started = Instant::now();
        for n in 0..READS {
            let id = ["host-web", "host-db", "host-bastion"][n % 3];
            assert!(store.host_profile(id).unwrap().is_some());
        }
        host_reads.push(started.elapsed().as_secs_f64() * 1e6 / READS as f64);
    }
    println!("rounds\t{rounds}");
    println!("create_store_us\t{:.1}", median(create));
    println!("put_setting_us\t{:.1}", median(write));
    println!("get_setting_us\t{:.2}", median(read));
    println!("reopen_1000_settings_us\t{:.1}", median(reopen));
    println!("open_fixture_us\t{:.1}", median(open_fixture));
    println!("get_host_profile_us\t{:.2}", median(host_reads));
    println!("file_bytes_1000_settings\t{:.0}", median(size));
    println!(
        "disk_bytes_written_per_payload_byte_insert\t{:.1}",
        median(written)
    );
    println!(
        "disk_bytes_written_per_payload_byte_overwrite\t{:.1}",
        median(rewrite_written)
    );
    println!(
        "file_growth_bytes_overwrite_1000\t{:.0}",
        median(rewrite_growth)
    );
    println!("peak_rss_kib\t{:.0}", proc_field("status", "VmHWM"));
}
