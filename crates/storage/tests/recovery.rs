//! Failure and recovery of the client database file: refused opens leave the
//! file untouched, damaged files are refused without creating anything,
//! interrupted writers lose at most the transaction in flight, and a full
//! disk or a read-only file fails a write without losing committed data.
//!
//! The crash, permission and disk-full tests run real processes, a real
//! unprivileged account and a real full filesystem; see each test.

mod support;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ruserbox_storage::{ClientStore, Error, KeyError, KeyProvider, Setting};
use support::fixture_provider::FixtureProvider;
use zeroize::Zeroizing;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/storage/client-v1.redb")
}

fn copy_of_fixture(dir: &Path) -> PathBuf {
    let path = dir.join("client.redb");
    std::fs::copy(fixture(), &path).unwrap();
    path
}

fn setting(text: &str, at: i64) -> Setting {
    Setting {
        toml: format!("value = {text:?}\n"),
        updated_at: at,
    }
}

/// A provider whose unwrap fails the way the Keystore can.
struct Refusing(KeyError);
impl KeyProvider for Refusing {
    fn wrap(&self, _: &[u8; 16], _: u32, _: &[u8; 32]) -> Result<Vec<u8>, KeyError> {
        Err(KeyError::Unavailable)
    }
    fn unwrap(&self, _: &[u8; 16], _: u32, _: &[u8]) -> Result<Zeroizing<[u8; 32]>, KeyError> {
        Err(self.0)
    }
}

#[test]
fn every_keystore_refusal_is_reported_and_leaves_the_file_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    let path = copy_of_fixture(dir.path());
    let before = std::fs::read(&path).unwrap();
    for refusal in [
        KeyError::Missing,
        KeyError::Unavailable,
        KeyError::AuthenticationRequired,
        KeyError::Cancelled,
        KeyError::Invalidated,
        KeyError::Authentication,
    ] {
        let error = ClientStore::open(&path, &Refusing(refusal))
            .err()
            .expect("refused");
        assert!(
            matches!(&error, Error::Key(found) if *found == refusal),
            "{refusal:?}: {error:?}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "{refusal:?} changed the file"
        );
    }
    // And it still opens with the right key.
    assert_eq!(
        ClientStore::open(&path, &FixtureProvider)
            .unwrap()
            .host_count()
            .unwrap(),
        3
    );
}

#[test]
fn a_missing_file_is_an_error_and_nothing_is_created() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("client.redb");
    let error = ClientStore::open(&path, &FixtureProvider).err().unwrap();
    assert!(
        matches!(&error, Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound)
            || matches!(&error, Error::Database(_)),
        "{error:?}"
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// Damaged files: empty, garbage, every truncation point of interest and
/// bit flips across the file. Each is refused or opens with its records
/// still authenticated; none panics, and none is replaced by a fresh
/// database: the key is never re-wrapped (the provider here cannot wrap).
#[test]
fn damaged_files_are_refused_without_creating_a_new_database() {
    let dir = tempfile::tempdir().unwrap();
    let original = std::fs::read(fixture()).unwrap();
    let path = dir.path().join("client.redb");

    let mut cases: Vec<(String, Vec<u8>)> = vec![
        ("empty".into(), Vec::new()),
        ("garbage".into(), vec![0xa5; original.len()]),
        ("zeros".into(), vec![0; original.len()]),
    ];
    for cut in [1, 8, 64, 512, 4096, original.len() / 2, original.len() - 1] {
        cases.push((format!("truncated to {cut}"), original[..cut].to_vec()));
    }
    for offset in (0..original.len()).step_by(original.len() / 61 + 1) {
        let mut flipped = original.clone();
        flipped[offset] ^= 0x10;
        cases.push((format!("bit flip at {offset}"), flipped));
    }

    let mut refused = 0;
    let mut damaged = 0;
    let mut read_panics = Vec::new();
    for (name, bytes) in &cases {
        std::fs::write(&path, bytes).unwrap();
        // Unwrap is permitted only for the fixture's own wrapped key.
        match std::panic::catch_unwind(|| ClientStore::open(&path, &FixtureProvider)) {
            Err(_) => panic!("{name}: open panicked"),
            Ok(Err(error)) => {
                refused += 1;
                damaged += usize::from(matches!(error, Error::Damaged));
            }
            Ok(Ok(store)) => {
                // A flip in free space or in a page redb does not read: what
                // is readable must still authenticate, or be refused.
                let reads = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    for id in ["host-web", "host-db", "host-bastion"] {
                        let _ = store.host_profile(id);
                    }
                    let _ = store.credential("cred-shared");
                    let _ = store.setting("appearance");
                }));
                if reads.is_err() {
                    read_panics.push(name.clone());
                }
            }
        }
        let after = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        assert!(
            after > 0 || bytes.is_empty(),
            "{name}: the file was emptied"
        );
        // Nothing beside the file: no staging, no replacement.
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["client.redb"], "{name}");
    }
    eprintln!(
        "{} cases: {refused} refused ({damaged} as Damaged), reads panicked for {read_panics:?}",
        cases.len()
    );
    assert!(
        refused >= 10,
        "only {refused} of {} damaged files were refused",
        cases.len()
    );
    assert!(
        read_panics.is_empty(),
        "redb panicked reading an opened damaged file: {read_panics:?}"
    );

    // An empty file in particular must not be initialized as a database.
    std::fs::write(&path, b"").unwrap();
    assert!(ClientStore::open(&path, &FixtureProvider).is_err());
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
}

#[test]
fn a_redb_file_that_is_not_a_client_database_is_refused_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("other.redb");
    {
        let db = redb::Database::create(&path).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(redb::TableDefinition::<&str, &[u8]>::new("something_else"))
            .unwrap()
            .insert("k", b"v".as_slice())
            .unwrap();
        tx.commit().unwrap();
    }
    let before = std::fs::read(&path).unwrap();
    assert!(matches!(
        ClientStore::open(&path, &FixtureProvider),
        Err(Error::Metadata)
    ));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

/// A database written by a later schema is refused with `Version`, before
/// the key is asked for, and is not modified.
#[test]
fn a_future_schema_is_refused_and_not_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = copy_of_fixture(dir.path());
    let meta = redb::TableDefinition::<&str, &[u8]>::new("schema_metadata");
    for (schema, expected_version) in [
        (b"RUSerBox/client/2".as_slice(), true),
        (b"Something/else".as_slice(), false),
    ] {
        {
            let db = redb::Database::open(&path).unwrap();
            let tx = db.begin_write().unwrap();
            tx.open_table(meta)
                .unwrap()
                .insert("schema", schema)
                .unwrap();
            tx.commit().unwrap();
        }
        let before = std::fs::read(&path).unwrap();
        let result = ClientStore::open(&path, &Refusing(KeyError::Missing));
        if expected_version {
            assert!(matches!(result, Err(Error::Version)), "{:?}", result.err());
        } else {
            assert!(matches!(result, Err(Error::Metadata)), "{:?}", result.err());
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn reopen_after_many_commits_and_concurrent_writers_keeps_every_record() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("client.redb");
    {
        let store = std::sync::Arc::new(ClientStore::create(&path, &FixtureProvider).unwrap());
        std::thread::scope(|scope| {
            for writer in 0..8 {
                let store = store.clone();
                scope.spawn(move || {
                    for n in 0..25 {
                        store
                            .put_setting(&format!("w{writer}-{n}"), &setting("x", n))
                            .unwrap();
                    }
                });
            }
        });
    }
    for round in 0..3 {
        let store = ClientStore::open(&path, &FixtureProvider).unwrap();
        for writer in 0..8 {
            for n in 0..25 {
                let read = store
                    .setting(&format!("w{writer}-{n}"))
                    .unwrap()
                    .expect("committed");
                assert_eq!(read.updated_at, n);
            }
        }
        store
            .put_setting(&format!("round-{round}"), &setting("r", round))
            .unwrap();
    }
}

// ---------------------------------------------------------------------------
// A writer killed with SIGKILL
// ---------------------------------------------------------------------------

/// Child half of the crash test: writes one setting per transaction forever
/// and prints each number only after its commit returned.
#[test]
#[ignore = "child process of a_killed_writer_loses_at_most_the_transaction_in_flight"]
fn crash_child() {
    let Some(path) = std::env::var_os("RBX_CRASH_DB") else {
        return;
    };
    let store = ClientStore::open(Path::new(&path), &FixtureProvider).unwrap();
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    // Runs until the parent kills this process.
    #[allow(clippy::for_unbounded_range)]
    for n in 0i64.. {
        store
            .put_setting(
                &format!("s{n}"),
                &setting(&"y".repeat((n % 97) as usize), n),
            )
            .unwrap();
        writeln!(out, "{n}").unwrap();
        out.flush().unwrap();
    }
}

#[test]
fn a_killed_writer_loses_at_most_the_transaction_in_flight() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("client.redb");
    drop(ClientStore::create(&path, &FixtureProvider).unwrap());

    for round in 0..3 {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "crash_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("RBX_CRASH_DB", &path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut last = None;
        let deadline = Instant::now() + Duration::from_secs(60);
        // Kill at a different point each round.
        let target = 20 + round * 37;
        while let Some(Ok(line)) = lines.next() {
            if let Ok(n) = line.trim().parse::<i64>() {
                last = Some(n);
                if n >= target {
                    break;
                }
            }
            assert!(Instant::now() < deadline, "child too slow");
        }
        // SIGKILL: no destructor, no clean close; redb must recover.
        child.kill().unwrap();
        child.wait().unwrap();
        let last = last.expect("the child committed something");

        let store = ClientStore::open(&path, &FixtureProvider).unwrap();
        let mut n = 0;
        while let Some(read) = store.setting(&format!("s{n}")).unwrap() {
            assert_eq!(
                read.updated_at, n,
                "s{n} authenticated with the wrong contents"
            );
            n += 1;
        }
        // Every acknowledged commit survived; at most the one in flight more.
        assert!(
            n > last,
            "round {round}: acknowledged s{last} but only s0..s{} survived",
            n - 1
        );
        assert!(
            n <= last + 2,
            "round {round}: s{n} beyond the in-flight transaction"
        );
        assert!(
            store.setting(&format!("s{}", n + 1)).unwrap().is_none(),
            "a gap in committed records"
        );
        // Start the next round from a clean sequence.
        drop(store);
        std::fs::remove_file(&path).unwrap();
        drop(ClientStore::create(&path, &FixtureProvider).unwrap());
    }
}

// ---------------------------------------------------------------------------
// A file this account may read but not write
// ---------------------------------------------------------------------------

#[test]
#[ignore = "child process of a_read_only_file_is_refused_unchanged"]
fn read_only_child() {
    let Some(path) = std::env::var_os("RBX_READONLY_DB") else {
        return;
    };
    let error = ClientStore::open(Path::new(&path), &FixtureProvider)
        .err()
        .expect("a read-only file must not open for writing");
    let denied = match &error {
        Error::Io(io) => io.kind() == std::io::ErrorKind::PermissionDenied,
        Error::Database(redb::Error::Io(io)) => io.kind() == std::io::ErrorKind::PermissionDenied,
        _ => false,
    };
    assert!(denied, "{error:?}");
}

/// Run as an unprivileged account (root reads and writes anything): as root
/// the test re-runs its child half under `nobody` with `setpriv`.
#[test]
fn a_read_only_file_is_refused_unchanged() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = copy_of_fixture(dir.path());
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    let before = std::fs::read(&path).unwrap();
    let exe = std::env::current_exe().unwrap();
    let args = [
        "--exact",
        "read_only_child",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
    ];
    let status = if unsafe_is_root() {
        Command::new("setpriv")
            .args(["--reuid=65534", "--regid=65534", "--clear-groups", "--"])
            .arg(&exe)
            .args(args)
            .env("RBX_READONLY_DB", &path)
            .status()
            .expect("setpriv")
    } else {
        Command::new(&exe)
            .args(args)
            .env("RBX_READONLY_DB", &path)
            .status()
            .unwrap()
    };
    assert!(status.success(), "the child's assertions failed");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

fn unsafe_is_root() -> bool {
    // The effective UID, without a libc dependency.
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix("Uid:")
                    .map(|ids| ids.split_whitespace().nth(1) == Some("0"))
            })
        })
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// A full filesystem
// ---------------------------------------------------------------------------

/// A real ENOSPC: the database lives on a 1 MiB tmpfs that a filler file
/// then exhausts. The failing commit returns an error; every earlier commit
/// is still there after reopening, and writes work again once space is
/// freed. Needs root to mount.
#[test]
#[ignore = "requires root (mounts a 1 MiB tmpfs)"]
fn a_full_disk_fails_the_write_and_keeps_committed_data() {
    let dir = tempfile::tempdir().unwrap();
    let mount = dir.path().join("small");
    std::fs::create_dir(&mount).unwrap();
    let mounted = Command::new("mount")
        .args(["-t", "tmpfs", "-o", "size=1m", "tmpfs"])
        .arg(&mount)
        .status()
        .unwrap();
    assert!(mounted.success(), "mount tmpfs");
    struct Unmount(PathBuf);
    impl Drop for Unmount {
        fn drop(&mut self) {
            let _ = Command::new("umount").arg(&self.0).status();
        }
    }
    let _unmount = Unmount(mount.clone());

    let path = mount.join("client.redb");
    let store = ClientStore::create(&path, &FixtureProvider).unwrap();
    for n in 0..20 {
        store
            .put_setting(&format!("before-{n}"), &setting("kept", n))
            .unwrap();
    }
    // Fill the rest of the filesystem.
    let filler = mount.join("filler");
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&filler).unwrap();
        let block = vec![0x42u8; 64 * 1024];
        while file.write_all(&block).is_ok() {}
        let _ = file.sync_all();
    }
    let big = "z".repeat(200 * 1024);
    let mut failed = None;
    for n in 0..64 {
        if let Err(error) = store.put_setting(&format!("after-{n}"), &setting(&big, n)) {
            failed = Some((n, error));
            break;
        }
    }
    let (failed_at, error) = failed.expect("a write on a full filesystem failed");
    eprintln!("write {failed_at} failed: {error:?}");
    drop(store);

    // Committed data survives, the failed write is absent.
    let store = ClientStore::open(&path, &FixtureProvider).unwrap();
    for n in 0..20 {
        assert_eq!(
            store
                .setting(&format!("before-{n}"))
                .unwrap()
                .expect("kept")
                .updated_at,
            n
        );
    }
    assert!(
        store
            .setting(&format!("after-{failed_at}"))
            .unwrap()
            .is_none()
    );
    // Space freed: writing works again.
    std::fs::remove_file(&filler).unwrap();
    store.put_setting("after-space", &setting("ok", 1)).unwrap();
    drop(store);
    assert!(
        ClientStore::open(&path, &FixtureProvider)
            .unwrap()
            .setting("after-space")
            .unwrap()
            .is_some()
    );
}

// ---------------------------------------------------------------------------
// Portable backup and restore
// ---------------------------------------------------------------------------

/// A device-independent key for the destination: restore must not depend on
/// the source's wrapping key.
struct OtherDevice;
impl KeyProvider for OtherDevice {
    fn wrap(&self, database: &[u8; 16], id: u32, master: &[u8; 32]) -> Result<Vec<u8>, KeyError> {
        let mut wrapped = master.to_vec();
        for (index, byte) in wrapped.iter_mut().enumerate() {
            *byte ^= database[index % 16] ^ (id as u8) ^ 0x3c;
        }
        Ok(wrapped)
    }
    fn unwrap(
        &self,
        database: &[u8; 16],
        id: u32,
        wrapped: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, KeyError> {
        let mut master = Zeroizing::new([0u8; 32]);
        if wrapped.len() != 32 {
            return Err(KeyError::Authentication);
        }
        for (index, byte) in master.iter_mut().enumerate() {
            *byte = wrapped[index] ^ database[index % 16] ^ (id as u8) ^ 0x3c;
        }
        Ok(master)
    }
}

#[test]
fn a_backup_of_the_baseline_fixture_restores_on_another_device() {
    let dir = tempfile::tempdir().unwrap();
    let source = ClientStore::open(&copy_of_fixture(dir.path()), &FixtureProvider).unwrap();
    let sealed = source.export_backup("stage one backup").unwrap();
    // The passphrase-protected file carries no plaintext secret.
    assert!(
        !sealed
            .windows(23)
            .any(|window| window == b"fixture-shared-password")
    );

    let destination_path = dir.path().join("restored.redb");
    let destination = ClientStore::create(&destination_path, &OtherDevice).unwrap();
    // Tampering anywhere in the sealed file fails closed, writing nothing.
    for offset in [sealed.len() / 3, sealed.len() / 2, sealed.len() - 1] {
        let mut tampered = sealed.clone();
        tampered[offset] ^= 1;
        assert!(
            destination
                .restore_backup(&tampered, "stage one backup", |_| true, || false)
                .is_err()
        );
        assert_eq!(destination.host_count().unwrap(), 0);
    }
    assert!(
        destination
            .restore_backup(&sealed, "stage one backup", |_| true, || true)
            .is_err()
    );
    assert_eq!(destination.host_count().unwrap(), 0);

    let summary = destination
        .restore_backup(&sealed, "stage one backup", |_| true, || false)
        .unwrap();
    assert_eq!(
        (
            summary.hosts,
            summary.credentials,
            summary.private_keys,
            summary.appearance
        ),
        (3, 1, 1, true)
    );
    drop(destination);

    let restored = ClientStore::open(&destination_path, &OtherDevice).unwrap();
    for id in ["host-web", "host-db", "host-bastion"] {
        let (a, b) = (
            source.host_profile(id).unwrap().unwrap(),
            restored.host_profile(id).unwrap().unwrap(),
        );
        assert!(a == b, "{id} differs after restore");
    }
    assert!(
        source.credential("cred-shared").unwrap() == restored.credential("cred-shared").unwrap()
    );
    assert_eq!(
        restored.private_key("key-1").unwrap().unwrap().name,
        "fixture ed25519"
    );
    assert_eq!(
        restored
            .private_key_by_name("fixture ed25519")
            .unwrap()
            .unwrap()
            .id,
        "key-1"
    );
    assert_eq!(restored.host_jumps("host-db").unwrap().len(), 1);
    assert_eq!(restored.port_forwards("host-db").unwrap().len(), 1);
    assert!(restored.setting("appearance").unwrap().is_some());
    // Trust pins and remembered sessions are device-local: not carried.
    let pin = ruserbox_storage::KnownHostEndpoint {
        profile_id: "host-bastion",
        address: "bastion.example",
        port: 22,
    };
    assert!(restored.host_key_algorithms(pin).unwrap().is_empty());
    assert!(restored.zellij_sessions("host-web").unwrap().is_empty());
    // The restored file is useless without the destination's key.
    drop(restored);
    assert!(ClientStore::open(&destination_path, &FixtureProvider).is_err());
}
