//! The single Monitor account, its device identities, and revocable credentials.

mod sealed;
mod throttle;

use std::{
    fs::{self, File},
    net::IpAddr,
    num::NonZeroU32,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::Mutex,
    time::Instant,
};

use chrono::Utc;
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use ring::{digest, pbkdf2};
use rkyv::rancor::Error as ArchiveError;
use serde::Serialize;
use tokio::sync::watch;

pub(crate) use sealed::random;
use sealed::{Sealer, ensure_private_dir, key_file};
use throttle::{Key, Throttle};

const CONTROL: TableDefinition<&str, &[u8]> = TableDefinition::new("monitor_control");
const DATABASE: &str = "control.redb";
const HASH_ROUNDS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();
const SESSION_LIFETIME: i64 = 3_600;
const WATCH_LIFETIME: i64 = 90 * 86_400;
const DEVICE_LIFETIME: i64 = 180 * 86_400;
const MAX_SESSIONS: usize = 128;
const MAX_WATCH_TOKENS: usize = 64;
const MAX_DEVICES: usize = 64;
const MAX_AUDIT: usize = 256;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("Monitor control database operation failed")]
    Database(#[source] redb::Error),
    #[error("Monitor control file operation failed")]
    Io(#[from] std::io::Error),
    #[error("Monitor control data is malformed or could not be authenticated")]
    Archive,
    #[error("Monitor data requires a private directory and owner-only files")]
    Permissions,
    #[error("Monitor random generation failed")]
    Random,
    #[error("invalid Monitor request")]
    Invalid,
    #[error("no valid Monitor credential for this operation")]
    Unauthorized,
    #[error("the current password did not match")]
    Reauth,
    #[error("Monitor login is throttled")]
    Throttled(u64),
    #[error("Monitor control worker unavailable")]
    Worker,
    #[error("Monitor metrics history is unavailable")]
    MetricsHistory,
    #[error("Monitor ticket limit reached")]
    TicketCapacity(u64),
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct AccountV1 {
    password: PasswordV1,
    sessions: Vec<LeaseV1>,
    watch: Vec<WatchV1>,
    devices: Vec<DeviceV1>,
    audit: Vec<LoginAuditV1>,
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct PasswordV1 {
    salt: [u8; 32],
    digest: [u8; 32],
}

impl PasswordV1 {
    fn new(password: &str) -> Result<Self, Error> {
        if password.len() > 1024 || password.chars().count() < 8 {
            return Err(Error::Invalid);
        }
        let salt = random()?;
        let mut digest = [0; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            HASH_ROUNDS,
            &salt,
            password.as_bytes(),
            &mut digest,
        );
        Ok(Self { salt, digest })
    }

    fn accepts(&self, password: &str) -> bool {
        pbkdf2::verify(
            pbkdf2::PBKDF2_HMAC_SHA256,
            HASH_ROUNDS,
            &self.salt,
            password.as_bytes(),
            &self.digest,
        )
        .is_ok()
    }
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct LeaseV1 {
    hash: [u8; 32],
    expires_at: i64,
}

/// Owner authorization carried by a short-lived ticket and its socket. It
/// contains the stored credential hash instead of the original bearer token.
#[derive(Clone, Copy)]
pub(crate) struct OwnerLease {
    hash: [u8; 32],
    pub expires_at: i64,
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct WatchV1 {
    client_id: String,
    lease: LeaseV1,
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct DeviceV1 {
    hash: [u8; 32],
    seen_at: i64,
    label: String,
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct LoginAuditV1 {
    at: i64,
    source: String,
    outcome: LoginOutcome,
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
enum LoginOutcome {
    AcceptedDevice,
    AcceptedNewDevice,
    WrongPassword,
    PasswordChanged,
}

#[derive(PartialEq, Eq)]
pub(crate) enum Access {
    Owner,
    Watch,
}

#[derive(Serialize)]
pub(crate) struct Login {
    token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    device: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct Watch {
    token: String,
    expires_at: i64,
}

pub(crate) struct Control {
    db: Database,
    sealer: Sealer,
    throttle: Mutex<Throttle>,
    authorization_changes: watch::Sender<u64>,
}

impl Control {
    /// Provision by explicit CLI action or change the existing account password offline.
    pub fn set_password(dir: &Path, password: &str) -> Result<(), Error> {
        let password = PasswordV1::new(password)?;
        ensure_private_dir(dir)?;
        let path = dir.join(DATABASE);
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                let control = Self::open(dir)?;
                return control.update(|state| {
                    state.reset_password(password);
                    Ok(())
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let state = AccountV1 {
            password,
            sessions: Vec::new(),
            watch: Vec::new(),
            devices: Vec::new(),
            audit: Vec::new(),
        };
        let sealer = Sealer {
            database: random()?,
            master: key_file(dir, true)?,
        };
        let staging = tempfile::NamedTempFile::new_in(dir)?;
        let db = Database::create(staging.path()).map_err(database_error)?;
        let tx = db.begin_write().map_err(database_error)?;
        {
            let mut table = tx.open_table(CONTROL).map_err(database_error)?;
            let bytes = encode(&sealer, &state)?;
            table
                .insert("database_id", sealer.database.as_slice())
                .map_err(database_error)?;
            table
                .insert("account", bytes.as_slice())
                .map_err(database_error)?;
        }
        tx.commit().map_err(database_error)?;
        drop(db);
        staging.as_file().sync_all()?;
        staging
            .persist_noclobber(path)
            .map_err(|error| error.error)?;
        File::open(dir)?.sync_all()?;
        Ok(())
    }

    pub fn open(dir: &Path) -> Result<Self, Error> {
        let directory = fs::symlink_metadata(dir)?;
        let path = dir.join(DATABASE);
        let metadata = fs::symlink_metadata(&path)?;
        if !directory.is_dir()
            || directory.permissions().mode() & 0o077 != 0
            || !metadata.is_file()
            || metadata.permissions().mode() & 0o777 != 0o600
        {
            return Err(Error::Permissions);
        }
        let master = key_file(dir, false)?;
        let db = Database::open(path).map_err(database_error)?;
        let database = {
            let tx = db.begin_read().map_err(database_error)?;
            let table = tx.open_table(CONTROL).map_err(database_error)?;
            table
                .get("database_id")
                .map_err(database_error)?
                .ok_or(Error::Archive)?
                .value()
                .try_into()
                .map_err(|_| Error::Archive)?
        };
        let control = Self {
            db,
            sealer: Sealer { database, master },
            throttle: Mutex::default(),
            authorization_changes: watch::channel(0).0,
        };
        control.read()?;
        Ok(control)
    }

    pub fn login(
        &self,
        ip: IpAddr,
        password: &str,
        device: Option<&str>,
        label: &str,
    ) -> Result<Login, Error> {
        let mut throttle = self.throttle.lock().map_err(|_| Error::Worker)?;
        let state = self.read()?;
        let now = Utc::now().timestamp();
        let known = device
            .filter(|token| token.len() <= 128)
            .map(hash)
            .filter(|hash| {
                state.devices.iter().any(|device| {
                    device.hash == *hash && now.saturating_sub(device.seen_at) < DEVICE_LIFETIME
                })
            });
        let keys = [Key::Address(ip), known.map_or(Key::Unknown, Key::Device)];
        throttle.begin(&keys, Instant::now())?;
        if !state.password.accepts(password) {
            throttle.failed(&keys, Instant::now());
            self.update(|state| {
                state.record_login(ip, now, LoginOutcome::WrongPassword);
                Ok(())
            })?;
            return Err(Error::Unauthorized);
        }
        let token = token("sbs_")?;
        let device = if known.is_none() {
            Some(self::token("sbd_")?)
        } else {
            None
        };
        let device_hash =
            known.unwrap_or_else(|| hash(device.as_deref().expect("new device token")));
        let revoked = self.update(|state| {
            let before = state.sessions.len();
            state.sessions.retain(|lease| lease.expires_at > now);
            let revoked = state.sessions.len() < before || state.sessions.len() >= MAX_SESSIONS;
            push_bounded(
                &mut state.sessions,
                MAX_SESSIONS,
                LeaseV1 {
                    hash: hash(&token),
                    expires_at: now + SESSION_LIFETIME,
                },
            );
            state.devices.retain(|device| {
                device.hash != device_hash && now.saturating_sub(device.seen_at) < DEVICE_LIFETIME
            });
            push_bounded(
                &mut state.devices,
                MAX_DEVICES,
                DeviceV1 {
                    hash: device_hash,
                    seen_at: now,
                    label: label.to_owned(),
                },
            );
            let outcome = if device.is_some() {
                LoginOutcome::AcceptedNewDevice
            } else {
                LoginOutcome::AcceptedDevice
            };
            state.record_login(ip, now, outcome);
            Ok(revoked)
        })?;
        if revoked {
            // The value is the password generation. Recheck leases on an
            // eviction even though the password generation has not changed.
            self.authorization_changes.send_modify(|_| {});
        }
        throttle.clear(&keys);
        Ok(Login { token, device })
    }

    pub fn access(&self, token: &str) -> Result<Access, Error> {
        self.read()?.access(token, Utc::now().timestamp())
    }

    pub fn owner_lease(&self, token: &str) -> Result<OwnerLease, Error> {
        let hash = hash(token);
        let state = self.read()?;
        let lease = state
            .owner_session(hash, Utc::now().timestamp())
            .ok_or(Error::Unauthorized)?;
        Ok(OwnerLease {
            hash,
            expires_at: lease.expires_at,
        })
    }

    pub fn check_owner_lease(&self, lease: OwnerLease) -> Result<(), Error> {
        self.read()?
            .owner_session(lease.hash, Utc::now().timestamp())
            .ok_or(Error::Unauthorized)?;
        Ok(())
    }

    pub fn authorization_changes(&self) -> watch::Receiver<u64> {
        self.authorization_changes.subscribe()
    }

    pub fn change_password(
        &self,
        ip: IpAddr,
        token: &str,
        current: &str,
        password: &str,
    ) -> Result<(), Error> {
        let mut throttle = self.throttle.lock().map_err(|_| Error::Worker)?;
        let state = self.read()?;
        let now = Utc::now().timestamp();
        state.owner(token, now)?;
        let keys = [Key::Address(ip), Key::Reauth];
        throttle.begin(&keys, Instant::now())?;
        if !state.password.accepts(current) {
            throttle.failed(&keys, Instant::now());
            self.update(|state| {
                state.record_login(ip, now, LoginOutcome::WrongPassword);
                Ok(())
            })?;
            return Err(Error::Reauth);
        }
        let password = PasswordV1::new(password)?;
        self.update(|state| {
            state.owner(token, Utc::now().timestamp())?;
            state.reset_password(password);
            state.record_login(ip, now, LoginOutcome::PasswordChanged);
            Ok(())
        })?;
        self.authorization_changes
            .send_modify(|generation| *generation = generation.wrapping_add(1));
        throttle.clear(&keys);
        Ok(())
    }

    pub fn issue_watch(&self, owner: &str, client_id: &str) -> Result<Watch, Error> {
        let client_id = watch_id(client_id)?;
        self.update(|state| {
            let now = Utc::now().timestamp();
            state.owner(owner, now)?;
            state
                .watch
                .retain(|watch| watch.client_id != client_id && watch.lease.expires_at > now);
            let token = token("sbw_")?;
            let expires_at = now + WATCH_LIFETIME;
            push_bounded(
                &mut state.watch,
                MAX_WATCH_TOKENS,
                WatchV1 {
                    client_id: client_id.to_owned(),
                    lease: LeaseV1 {
                        hash: hash(&token),
                        expires_at,
                    },
                },
            );
            Ok(Watch { token, expires_at })
        })
    }

    pub fn revoke_watch(&self, owner: &str, client_id: &str) -> Result<(), Error> {
        let client_id = watch_id(client_id)?;
        self.update(|state| {
            state.owner(owner, Utc::now().timestamp())?;
            state.watch.retain(|watch| watch.client_id != client_id);
            Ok(())
        })
    }

    fn read(&self) -> Result<AccountV1, Error> {
        let tx = self.db.begin_read().map_err(database_error)?;
        let table = tx.open_table(CONTROL).map_err(database_error)?;
        self.decode(&table)
    }

    fn update<T>(
        &self,
        write: impl FnOnce(&mut AccountV1) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let tx = self.db.begin_write().map_err(database_error)?;
        let value = {
            let mut table = tx.open_table(CONTROL).map_err(database_error)?;
            let mut state = self.decode(&table)?;
            let value = write(&mut state)?;
            let record = encode(&self.sealer, &state)?;
            table
                .insert("account", record.as_slice())
                .map_err(database_error)?;
            value
        };
        tx.commit().map_err(database_error)?;
        Ok(value)
    }

    fn decode(
        &self,
        table: &impl ReadableTable<&'static str, &'static [u8]>,
    ) -> Result<AccountV1, Error> {
        let record = table
            .get("account")
            .map_err(database_error)?
            .ok_or(Error::Archive)?;
        self.sealer.open(record.value(), |archive| {
            rkyv::from_bytes::<AccountV1, ArchiveError>(archive).map_err(|_| Error::Archive)
        })
    }
}

impl AccountV1 {
    fn owner_session(&self, hash: [u8; 32], now: i64) -> Option<&LeaseV1> {
        self.sessions
            .iter()
            .find(|lease| lease.hash == hash && lease.expires_at > now)
    }

    fn access(&self, token: &str, now: i64) -> Result<Access, Error> {
        let digest = hash(token);
        let valid = |lease: &LeaseV1| lease.hash == digest && lease.expires_at > now;
        if self.owner_session(digest, now).is_some() {
            Ok(Access::Owner)
        } else if self.watch.iter().any(|record| valid(&record.lease)) {
            Ok(Access::Watch)
        } else {
            Err(Error::Unauthorized)
        }
    }

    fn owner(&self, token: &str, now: i64) -> Result<(), Error> {
        match self.access(token, now)? {
            Access::Owner => Ok(()),
            Access::Watch => Err(Error::Unauthorized),
        }
    }

    fn reset_password(&mut self, password: PasswordV1) {
        self.password = password;
        self.sessions.clear();
        self.watch.clear();
        self.devices.clear();
    }

    fn record_login(&mut self, ip: IpAddr, at: i64, outcome: LoginOutcome) {
        push_bounded(
            &mut self.audit,
            MAX_AUDIT,
            LoginAuditV1 {
                at,
                source: ip.to_string(),
                outcome,
            },
        );
    }
}

fn push_bounded<T>(records: &mut Vec<T>, limit: usize, record: T) {
    if records.len() >= limit {
        records.drain(..=records.len() - limit);
    }
    records.push(record);
}

fn watch_id(client_id: &str) -> Result<&str, Error> {
    let id = client_id.trim();
    if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    Ok(id)
}

fn token(prefix: &str) -> Result<String, Error> {
    Ok(format!("{prefix}{}", hex::encode(random::<32>()?)))
}

fn hash(input: &str) -> [u8; 32] {
    digest::digest(&digest::SHA256, input.as_bytes())
        .as_ref()
        .try_into()
        .unwrap()
}

fn encode(sealer: &Sealer, state: &AccountV1) -> Result<Vec<u8>, Error> {
    sealer.seal(rkyv::to_bytes::<ArchiveError>(state).map_err(|_| Error::Archive)?)
}

fn database_error(error: impl Into<redb::Error>) -> Error {
    Error::Database(error.into())
}
