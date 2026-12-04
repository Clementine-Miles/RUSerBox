use std::sync::{Arc, atomic::Ordering};

use ruserbox_storage::ClientStore;

use super::{Client, Repaint};
use crate::theme::Theme;

pub(crate) struct BackupAccess {
    pub(crate) store: Arc<ClientStore>,
    repaint: Arc<Repaint>,
}

impl BackupAccess {
    pub(crate) fn restored(&self) {
        self.repaint.restore_reload.store(true, Ordering::Release);
        self.repaint.signal();
    }
}

impl Client {
    pub(crate) fn backup_access(&self) -> Option<BackupAccess> {
        Some(BackupAccess {
            store: self.repository.store.clone()?,
            repaint: self.repaint.clone(),
        })
    }

    pub(crate) fn take_restored_theme(&mut self) -> Option<Theme> {
        self.restored_theme.take()
    }
}
