use redb::{ReadableTable, WriteTransaction};

use super::{CREDENTIALS, HOSTS, HostProfile};
use crate::{ClientStore, Error, db_error, record::validate_name};

impl ClientStore {
    /// Forget one host's SSH password and delete the credential if this was
    /// its last reference. The reviewed revision and every remaining reference
    /// are checked in the same writer transaction as the change.
    pub fn forget_ssh_password(
        &self,
        host_id: &str,
        expected_revision: i64,
        updated_at: i64,
    ) -> Result<HostProfile, Error> {
        validate_name(host_id)?;
        let write = self.db.begin_write().map_err(db_error)?;
        let mut host = {
            let hosts = write.open_table(HOSTS).map_err(db_error)?;
            let row = hosts
                .get(host_id)
                .map_err(db_error)?
                .ok_or(Error::HostMissing)?;
            self.open_host_profile(host_id, row.value())?
        };
        if host.rev != expected_revision {
            return Err(Error::HostRevisionChanged);
        }
        let Some(password_id) = host.ssh.password_id.take() else {
            return Ok(host);
        };
        validate_name(&password_id)?;
        host.rev = host
            .rev
            .checked_add(1)
            .ok_or(Error::HostRevisionExhausted)?;
        host.updated_at = updated_at;
        let record = self.seal_host_profile(&host)?;
        let referenced = self.password_still_referenced(&write, host_id, &password_id)?;
        write
            .open_table(HOSTS)
            .map_err(db_error)?
            .insert(host_id, record.as_slice())
            .map_err(db_error)?;
        if !referenced {
            write
                .open_table(CREDENTIALS)
                .map_err(db_error)?
                .remove(password_id.as_str())
                .map_err(db_error)?;
        }
        write.commit().map_err(db_error)?;
        Ok(host)
    }

    fn password_still_referenced(
        &self,
        write: &WriteTransaction,
        host_id: &str,
        credential_id: &str,
    ) -> Result<bool, Error> {
        let hosts = write.open_table(HOSTS).map_err(db_error)?;
        for entry in hosts.iter().map_err(db_error)? {
            let (id, value) = entry.map_err(db_error)?;
            if id.value() == host_id {
                continue;
            }
            let host = self.open_host_profile(id.value(), value.value())?;
            if host.ssh.password_id.as_deref() == Some(credential_id)
                || host.monitor.password_id.as_deref() == Some(credential_id)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
