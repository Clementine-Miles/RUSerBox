//! Revision-checked host edits, deletion and filtered listing.
//!
//! Every change reads the reviewed revision, validates references and
//! reclaims credentials that lost their last reference in one redb writer
//! transaction.

use redb::{ReadableDatabase, ReadableTable, TableError, WriteTransaction};
use std::{collections::HashSet, ops::Bound};

use super::{
    CREDENTIALS, CredentialKind, FORWARDS, HOSTS, HostJump, HostProfile, JUMPS, MAX_SSH_ROUTE_HOPS,
};
use crate::{
    ClientStore, Credential, Error, PrivateKey, db_error, private_keys, record::validate_name,
};

/// Upper bound on rows authenticated by one filtered listing call.
pub const MAX_HOST_SCAN: usize = 4096;

/// A reviewed replacement for an existing host profile.
///
/// `host.rev` and `host.updated_at` are ignored: the repository stores the
/// next revision and `updated_at`. New credentials must be referenced by the
/// host. `jumps: None` keeps the stored route.
pub struct HostEdit<'a> {
    pub host: &'a HostProfile,
    pub expected_revision: i64,
    pub updated_at: i64,
    pub new_password: Option<&'a Credential>,
    pub new_private_key: Option<&'a PrivateKey>,
    pub jumps: Option<&'a [HostJump]>,
}

/// Records removed with a host.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HostRemoval {
    pub forwards: usize,
    pub pins: usize,
    pub sessions: usize,
    pub credentials: usize,
}

impl ClientStore {
    /// Replace one host after review and return the stored revision.
    pub fn update_host_profile(&self, edit: HostEdit<'_>) -> Result<HostProfile, Error> {
        let id = edit.host.id.as_str();
        validate_name(id)?;
        if let Some(jumps) = edit.jumps
            && jumps.len() > MAX_SSH_ROUTE_HOPS
        {
            return Err(Error::HostJumpLimit);
        }
        let write = self.db.begin_write().map_err(db_error)?;
        let current = self.host_in(&write, id)?;
        if current.rev != edit.expected_revision {
            return Err(Error::HostRevisionChanged);
        }
        let mut host = edit.host.clone();
        host.rev = current
            .rev
            .checked_add(1)
            .ok_or(Error::HostRevisionExhausted)?;
        host.updated_at = edit.updated_at;
        let record = self.seal_host_profile(&host)?;
        if let Some(credential) = edit.new_password {
            let reference = match credential.kind {
                CredentialKind::SshPassword => &host.ssh.password_id,
                CredentialKind::MonitorPassword => &host.monitor.password_id,
            };
            if reference.as_ref() != Some(&credential.id) {
                return Err(Error::CredentialReference);
            }
            let sealed = self.seal_credential(credential)?;
            let mut credentials = write.open_table(CREDENTIALS).map_err(db_error)?;
            if credentials
                .get(credential.id.as_str())
                .map_err(db_error)?
                .is_some()
            {
                return Err(Error::CredentialAlreadyExists);
            }
            credentials
                .insert(credential.id.as_str(), sealed.as_slice())
                .map_err(db_error)?;
        }
        if let Some(key) = edit.new_private_key {
            if host.ssh.private_key_id.as_ref() != Some(&key.id) {
                return Err(Error::CredentialReference);
            }
            if write
                .open_table(private_keys::KEYS)
                .map_err(db_error)?
                .get(key.id.as_str())
                .map_err(db_error)?
                .is_some()
            {
                return Err(Error::CredentialAlreadyExists);
            }
            self.put_private_key_at(&write, key)?;
        }
        if host.ssh.private_key_id.is_some() && host.ssh.password_id.is_some() {
            return Err(Error::CredentialReference);
        }
        self.write_host_profile(&write, &host, &record)?;
        if let Some(jumps) = edit.jumps {
            self.write_host_jumps_at(&write, id, jumps)?;
        }
        if (current.ssh.address != host.ssh.address) || (current.ssh.port != host.ssh.port) {
            // Pins belong to the reviewed endpoint; a new endpoint is a new identity.
            self.forget_profile_pins_at(&write, id)?;
        }
        self.reclaim_at(&write, &current)?;
        write.commit().map_err(db_error)?;
        Ok(host)
    }

    /// Delete a reviewed host with its route, forwards, pins and Zellij
    /// associations. Hosts used as another machine's jump host are kept.
    pub fn delete_host_profile(
        &self,
        id: &str,
        expected_revision: i64,
    ) -> Result<HostRemoval, Error> {
        validate_name(id)?;
        let write = self.db.begin_write().map_err(db_error)?;
        let current = self.host_in(&write, id)?;
        if current.rev != expected_revision {
            return Err(Error::HostRevisionChanged);
        }
        {
            let jumps = write.open_table(JUMPS).map_err(db_error)?;
            for entry in jumps.iter().map_err(db_error)? {
                let (owner, value) = entry.map_err(db_error)?;
                if owner.value() == id {
                    continue;
                }
                if self
                    .open_host_jumps(owner.value(), value.value())?
                    .iter()
                    .any(|jump| jump.target_id == id)
                {
                    return Err(Error::HostInUse);
                }
            }
        }
        let mut removal = HostRemoval::default();
        write
            .open_table(HOSTS)
            .map_err(db_error)?
            .remove(id)
            .map_err(db_error)?;
        write
            .open_table(JUMPS)
            .map_err(db_error)?
            .remove(id)
            .map_err(db_error)?;
        {
            let mut forwards = write.open_table(FORWARDS).map_err(db_error)?;
            let mut owned = Vec::new();
            for entry in forwards.iter().map_err(db_error)? {
                let (forward_id, value) = entry.map_err(db_error)?;
                if self
                    .open_port_forward(forward_id.value(), value.value())?
                    .host_id
                    == id
                {
                    owned.push(forward_id.value().to_owned());
                }
            }
            for forward in &owned {
                forwards.remove(forward.as_str()).map_err(db_error)?;
            }
            removal.forwards = owned.len();
        }
        removal.pins = self.forget_profile_pins_at(&write, id)?;
        removal.sessions = self.forget_host_sessions_at(&write, id)?;
        removal.credentials = self.reclaim_at(&write, &current)?;
        write.commit().map_err(db_error)?;
        Ok(removal)
    }

    /// Return up to `limit` hosts after `after` (exclusive, stable-ID order)
    /// that satisfy `keep`. At most [`MAX_HOST_SCAN`] rows are authenticated;
    /// the second value is the cursor to continue scanning from, if any.
    pub fn find_host_profiles(
        &self,
        after: Option<&str>,
        limit: usize,
        mut keep: impl FnMut(&HostProfile) -> bool,
    ) -> Result<(Vec<HostProfile>, Option<String>), Error> {
        if !(1..=super::MAX_HOST_PROFILE_PAGE_SIZE).contains(&limit) {
            return Err(Error::Bounds);
        }
        if let Some(id) = after {
            validate_name(id)?;
        }
        let read = self.db.begin_read().map_err(db_error)?;
        let table = match read.open_table(HOSTS) {
            Ok(table) => table,
            Err(TableError::TableDoesNotExist(_)) => return Ok((Vec::new(), None)),
            Err(error) => return Err(db_error(error)),
        };
        let start = after.map_or(Bound::Unbounded, Bound::Excluded);
        let mut found = Vec::new();
        let mut last = None;
        for (scanned, entry) in table
            .range((start, Bound::Unbounded))
            .map_err(db_error)?
            .enumerate()
        {
            let (id, record) = entry.map_err(db_error)?;
            if scanned == MAX_HOST_SCAN || found.len() == limit {
                return Ok((found, last));
            }
            validate_name(id.value())?;
            let profile = self.open_host_profile(id.value(), record.value())?;
            last = Some(profile.id.clone());
            if keep(&profile) {
                found.push(profile);
            }
        }
        Ok((found, None))
    }

    /// Every distinct tag, sorted, from at most [`MAX_HOST_SCAN`] hosts.
    pub fn host_tags(&self) -> Result<Vec<String>, Error> {
        let read = self.db.begin_read().map_err(db_error)?;
        let table = match read.open_table(HOSTS) {
            Ok(table) => table,
            Err(TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(error) => return Err(db_error(error)),
        };
        let mut tags = std::collections::BTreeSet::new();
        for entry in table.iter().map_err(db_error)?.take(MAX_HOST_SCAN) {
            let (id, record) = entry.map_err(db_error)?;
            tags.extend(self.open_host_profile(id.value(), record.value())?.tags);
        }
        Ok(tags.into_iter().collect())
    }

    fn host_in(&self, write: &WriteTransaction, id: &str) -> Result<HostProfile, Error> {
        let hosts = write.open_table(HOSTS).map_err(db_error)?;
        let row = hosts.get(id).map_err(db_error)?.ok_or(Error::HostMissing)?;
        self.open_host_profile(id, row.value())
    }

    /// Remove the old revision's credentials that no remaining host references.
    fn reclaim_at(&self, write: &WriteTransaction, previous: &HostProfile) -> Result<usize, Error> {
        let candidates: Vec<&str> = [
            previous.ssh.password_id.as_deref(),
            previous.monitor.password_id.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect();
        let key = previous.ssh.private_key_id.as_deref();
        if candidates.is_empty() && key.is_none() {
            return Ok(0);
        }
        let mut referenced = HashSet::new();
        {
            let hosts = write.open_table(HOSTS).map_err(db_error)?;
            for entry in hosts.iter().map_err(db_error)? {
                let (id, value) = entry.map_err(db_error)?;
                let host = self.open_host_profile(id.value(), value.value())?;
                referenced.extend(host.ssh.password_id);
                referenced.extend(host.monitor.password_id);
                referenced.extend(host.ssh.private_key_id);
            }
        }
        let mut removed = 0;
        {
            let mut credentials = write.open_table(CREDENTIALS).map_err(db_error)?;
            for id in candidates {
                if !referenced.contains(id) && credentials.remove(id).map_err(db_error)?.is_some() {
                    removed += 1;
                }
            }
        }
        if let Some(id) = key
            && !referenced.contains(id)
            && self.remove_private_key_at(write, id)?
        {
            removed += 1;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests;
