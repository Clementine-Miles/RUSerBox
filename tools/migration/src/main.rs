//! Run on a private v44 encrypted export. Only this host executable links SQLite3MC.
mod forwards;
mod jumps;
mod profiles;

use std::{
    ffi::c_void,
    fs,
    io::{self, IsTerminal, Read},
    path::Path,
    process::ExitCode,
};

use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use ruserbox_storage::{ClientStore, KeyError, KeyProvider, PrivateKey, Setting};
use rusqlite::{Connection, OpenFlags, ffi, limits::Limit};
use zeroize::Zeroizing;

// This symbol in the isolated upstream amalgamation also prevents a build
// accidentally using a distribution's plaintext SQLite from linking.
unsafe extern "C" {
    fn sqlite3_key(db: *mut ffi::sqlite3, key: *const c_void, key_len: i32) -> i32;
}

// No persistent wrapping key or deployable client database is produced by this check.
struct TrialKey(aead::LessSafeKey);

impl TrialKey {
    fn new() -> Result<Self, &'static str> {
        let mut key = Zeroizing::new([0u8; 32]);
        SystemRandom::new()
            .fill(key.as_mut())
            .map_err(|_| "random key unavailable")?;
        Ok(Self(aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, key.as_ref())
                .map_err(|_| "invalid wrapping key")?,
        )))
    }
    fn aad(db: &[u8; 16], id: u32) -> [u8; 20] {
        let mut aad = [0; 20];
        aad[..16].copy_from_slice(db);
        aad[16..].copy_from_slice(&id.to_be_bytes());
        aad
    }
}
impl KeyProvider for TrialKey {
    fn wrap(&self, db: &[u8; 16], id: u32, key: &[u8; 32]) -> Result<Vec<u8>, KeyError> {
        let mut nonce = [0u8; 12];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| KeyError::Unavailable)?;
        let mut sealed = Zeroizing::new(key.to_vec());
        self.0
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(Self::aad(db, id)),
                &mut *sealed,
            )
            .map_err(|_| KeyError::Unavailable)?;
        Ok([nonce.as_slice(), sealed.as_slice()].concat())
    }
    fn unwrap(
        &self,
        db: &[u8; 16],
        id: u32,
        sealed: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, KeyError> {
        let (nonce, bytes) = sealed
            .split_at_checked(12)
            .ok_or(KeyError::Authentication)?;
        let mut buf = Zeroizing::new(bytes.to_vec());
        let plain = self
            .0
            .open_in_place(
                aead::Nonce::assume_unique_for_key(nonce.try_into().unwrap()),
                aead::Aad::from(Self::aad(db, id)),
                &mut buf,
            )
            .map_err(|_| KeyError::Authentication)?;
        Ok(Zeroizing::new(
            plain.try_into().map_err(|_| KeyError::Authentication)?,
        ))
    }
}

fn open_snapshot(path: &Path, password: &[u8]) -> Result<Connection, &'static str> {
    if password.is_empty() || password.len() > 65536 {
        return Err("expected a nonempty export password of at most 64 KiB on stdin");
    }
    // The Flutter snapshot is a standalone file. A journal indicates that
    // some other connection may still be using or recovering this input.
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        if Path::new(&sidecar)
            .try_exists()
            .map_err(|_| "could not inspect snapshot")?
        {
            return Err("expected a detached snapshot without SQLite sidecars");
        }
    }
    let mut header = [0u8; 16];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut header))
        .map_err(|_| "cannot read snapshot header")?;
    if header == *b"SQLite format 3\0" {
        return Err("expected an encrypted migration snapshot");
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| "cannot open snapshot read-only")?;
    let cipher: String = db
        .query_row("PRAGMA cipher='chacha20'", [], |r| r.get(0))
        .map_err(|_| "ChaCha20 cipher unavailable")?;
    if cipher != "chacha20" {
        return Err("ChaCha20 cipher unavailable");
    }
    // The linked library consumes the password before returning. No SQL query
    // or process argument contains its bytes.
    if unsafe { sqlite3_key(db.handle(), password.as_ptr().cast(), password.len() as i32) }
        != ffi::SQLITE_OK
    {
        return Err("cannot key snapshot");
    }
    let version: String = db
        .query_row("SELECT sqlite3mc_version()", [], |r| r.get(0))
        .map_err(|_| "wrong password or unreadable snapshot")?;
    if version != "SQLite3 Multiple Ciphers 2.6.1" {
        return Err("unsupported SQLite3MultipleCiphers build");
    }
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN;")
        .map_err(|_| "cannot begin snapshot read")?;
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, 32 * 1024 * 1024)
        .map_err(|_| "cannot set input bounds")?;
    let valid: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='kv' AND type='table')",
            [],
            |r| r.get(0),
        )
        .map_err(|_| "wrong password or unreadable snapshot")?;
    if !valid {
        return Err("snapshot has no kv table");
    }
    let schema: String = db
        .query_row(
            "SELECT value FROM kv WHERE store='setting' AND key='__lkpt_schemaVersion'",
            [],
            |r| r.get(0),
        )
        .map_err(|_| "missing schema version")?;
    if schema != "44" {
        return Err("expected migration schema 44");
    }
    let min: Option<String> = db
        .query_row(
            "SELECT (SELECT value FROM kv WHERE store='setting' AND key='__lkpt_schemaMinReader')",
            [],
            |r| r.get(0),
        )
        .map_err(|_| "cannot read minimum reader")?;
    if let Some(value) = min
        && value.parse::<u32>().map_err(|_| "invalid minimum reader")? > 44
    {
        return Err("snapshot requires a newer reader");
    }
    Ok(db)
}

fn retired(key: &str) -> bool {
    matches!(
        key,
        "agentLocalExec"
            | "agentRedact"
            | "agentRedactOff"
            | "agentRedactRules"
            | "agentRedactAllow"
            | "agentShell"
            | "askAi"
            | "autoUpdateHomeWidget"
            | "remoteDesktopSortBy"
            | "remoteDesktopSortAsc"
            | "remoteDesktopGuided"
    )
}

fn settings(
    db: &Connection,
    mut visit: impl FnMut(&str, Setting) -> Result<(), &'static str>,
) -> Result<(usize, usize), &'static str> {
    let mut query = db
        .prepare("SELECT key,value,updated_at FROM kv WHERE store='setting' ORDER BY key")
        .map_err(|_| "unexpected settings schema")?;
    let mut rows = query.query([]).map_err(|_| "settings read failed")?;
    let mut count = 0;
    let mut skipped = 0;
    while let Some(row) = rows.next().map_err(|_| "invalid setting row")? {
        let key = row
            .get_ref(0)
            .and_then(|v| v.as_str().map_err(Into::into))
            .map_err(|_| "invalid setting key")?;
        if retired(key) {
            skipped += 1;
            continue;
        }
        let value = Setting {
            json: row.get(1).map_err(|_| "invalid setting JSON type")?,
            updated_at: row.get(2).map_err(|_| "invalid setting timestamp")?,
        };
        visit(key, value)?;
        count += 1;
    }
    Ok((count, skipped))
}

fn private_keys(
    db: &Connection,
    mut visit: impl FnMut(PrivateKey) -> Result<(), &'static str>,
) -> Result<usize, &'static str> {
    let mut query = db
        .prepare(
            "SELECT id,name,key,comment,updated_at,rev FROM private_key ORDER BY id COLLATE BINARY",
        )
        .map_err(|_| "unexpected private-key schema")?;
    let mut rows = query.query([]).map_err(|_| "private-key read failed")?;
    let mut count = 0;
    let mut last_id = None;
    while let Some(row) = rows.next().map_err(|_| "invalid private-key row")? {
        let read_key = || -> rusqlite::Result<PrivateKey> {
            Ok(PrivateKey {
                id: row.get(0)?,
                name: row.get(1)?,
                key: Zeroizing::new(row.get(2)?),
                comment: row.get(3)?,
                updated_at: row.get(4)?,
                rev: row.get(5)?,
            })
        };
        let key = read_key().map_err(|_| "invalid private-key field type")?;
        if last_id.as_deref() == Some(key.id.as_str()) {
            return Err("duplicate private-key ID");
        }
        last_id = Some(key.id.clone());
        visit(key)?;
        count += 1;
    }
    Ok(count)
}

fn check(path: &Path, password: &[u8]) -> Result<(), &'static str> {
    let source = open_snapshot(path, password)?;
    let scratch = tempfile::tempdir().map_err(|_| "cannot create private staging directory")?;
    let client = scratch.path().join("trial.redb");
    let provider = TrialKey::new()?;
    let store =
        ClientStore::create(&client, &provider).map_err(|_| "cannot provision trial store")?;
    let (count, skipped) = settings(&source, |key, value| {
        store
            .put_setting(key, &value)
            .map_err(|_| "could not archive setting")
    })?;
    let key_count = private_keys(&source, |key| {
        store
            .put_private_key(&key)
            .map_err(|_| "could not archive private key")
    })?;
    let hosts = profiles::copy(&source, &store)?;
    let jump_count = jumps::copy(&source, &store)?;
    let forward_count = forwards::copy(&source, &store)?;
    drop(store);
    let store = ClientStore::open(&client, &provider).map_err(|_| "cannot reopen trial store")?;
    settings(&source, |key, value| {
        let copy = store
            .setting(key)
            .map_err(|_| "could not authenticate or validate setting")?
            .ok_or("missing setting after reopen")?;
        if copy.json != value.json || copy.updated_at != value.updated_at {
            return Err("setting changed during import");
        }
        Ok(())
    })?;
    private_keys(&source, |key| {
        let copy = store
            .private_key(&key.id)
            .map_err(|_| "could not authenticate or validate private key")?
            .ok_or("missing private key after reopen")?;
        if copy.name != key.name
            || copy.key.as_str() != key.key.as_str()
            || copy.comment != key.comment
            || copy.updated_at != key.updated_at
            || copy.rev != key.rev
        {
            return Err("private key changed during import");
        }
        let named = store
            .private_key_by_name(&key.name)
            .map_err(|_| "could not resolve private-key name")?
            .ok_or("missing private-key name after reopen")?;
        if named.id != key.id {
            return Err("private-key name resolved to the wrong ID after reopen");
        }
        Ok(())
    })?;
    profiles::verify(&source, &store, hosts)?;
    jumps::verify(&source, &store, jump_count)?;
    forwards::verify(&source, &store, forward_count)?;
    println!(
        "Verified {count} v44 settings and timestamps in a reopened redb staging database ({skipped} excluded as retired)."
    );
    println!("Verified {key_count} v44 private keys, including stable IDs and sync metadata.");
    println!(
        "Verified {} v44 host profiles, {} tags and {} password records, including SSH key references and sync metadata.",
        hosts.hosts, hosts.tags, hosts.passwords
    );
    println!("Verified {jump_count} v44 SSH jump links in their original order.");
    Ok(())
}

fn run() -> Result<(), &'static str> {
    let mut args = std::env::args_os().skip(1);
    let source = args
        .next()
        .ok_or("usage: ruserbox-check-v44 SNAPSHOT.db (password bytes on stdin)")?;
    if args.next().is_some() || io::stdin().is_terminal() {
        return Err("pass only the snapshot path and supply the password on a private pipe");
    }
    let mut password = Zeroizing::new(Vec::new());
    io::stdin()
        .take(65537)
        .read_to_end(&mut password)
        .map_err(|_| "password read failed")?;
    check(Path::new(&source), &password)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}
