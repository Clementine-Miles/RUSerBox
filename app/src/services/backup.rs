//! Runs one authenticated client backup operation at a time.

use std::{sync::Arc, time::Duration};

use android_activity::{AndroidApp, AndroidAppWaker};
use ruserbox_storage::{
    ClientStore,
    backup::{MAX_BACKUP_FILE, RestoreSummary},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    runtime::Handle,
    sync::{Semaphore, oneshot, watch},
    task::spawn_blocking,
    time::timeout,
};
use zeroize::Zeroizing;

use crate::{DocumentPicker, SafError, platform::saf::DocumentIo};

use super::{client::BackupAccess, preferences};

const DOCUMENT_TIMEOUT: Duration = Duration::from_secs(90);
const MIME_TYPE: &str = "application/octet-stream";
static ACTIVE: Semaphore = Semaphore::const_new(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Operation {
    #[default]
    Export,
    Restore,
}

pub(crate) enum Outcome {
    Exported,
    Restored(RestoreSummary),
}

pub(crate) struct BackupTask {
    cancel: watch::Sender<bool>,
    result: oneshot::Receiver<Result<Outcome, String>>,
}

impl BackupTask {
    pub fn start(
        app: &AndroidApp,
        runtime: &Handle,
        access: BackupAccess,
        operation: Operation,
        passphrase: Zeroizing<String>,
    ) -> Result<Self, String> {
        let permit = ACTIVE
            .try_acquire()
            .map_err(|_| "Another backup is still running")?;
        let picker = DocumentPicker::new(app);
        let waker = app.create_waker();
        let (cancel, flag) = watch::channel(false);
        let (publish, result) = oneshot::channel();
        runtime.spawn(async move {
            let store = access.store.clone();
            let value = match operation {
                Operation::Export => export(picker, store, passphrase, flag).await,
                Operation::Restore => restore(picker, store, passphrase, flag).await,
            };
            if matches!(value, Ok(Outcome::Restored(_))) {
                access.restored();
            }
            drop(permit);
            complete(publish, value, waker);
        });
        Ok(Self { cancel, result })
    }

    pub fn cancel(&self) {
        self.cancel.send_replace(true);
    }

    pub fn take_result(&mut self) -> Option<Result<Outcome, String>> {
        use oneshot::error::TryRecvError;
        match self.result.try_recv() {
            Ok(value) => Some(value),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Closed) => Some(Err("Backup worker stopped".into())),
        }
    }
}

impl Drop for BackupTask {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn complete(
    publish: oneshot::Sender<Result<Outcome, String>>,
    result: Result<Outcome, String>,
    waker: AndroidAppWaker,
) {
    if publish.send(result).is_ok() {
        waker.wake();
    }
}

async fn cancelled(flag: &mut watch::Receiver<bool>) {
    let _ = flag.wait_for(|requested| *requested).await;
}

async fn export(
    picker: DocumentPicker,
    store: Arc<ClientStore>,
    passphrase: Zeroizing<String>,
    mut flag: watch::Receiver<bool>,
) -> Result<Outcome, String> {
    let value = spawn_blocking(move || store.export_backup(&passphrase))
        .await
        .map_err(|_| "Backup worker stopped")?
        .map_err(|error| error.to_string())?;
    let descriptor = tokio::select! {
        biased;
        () = cancelled(&mut flag) => return Err("Backup cancelled".into()),
        document = picker.create(MIME_TYPE, "RUSerBox.backup.age") => document.map_err(document_error)?,
    };
    drop(picker);
    let mut document = DocumentIo::new(descriptor).map_err(
        |_| "Unable to write the document. The provider may have created an empty file.",
    )?;
    let write = async {
        document.write_all(&value).await?;
        document.shutdown().await
    };
    tokio::select! {
        biased;
        () = cancelled(&mut flag) => Err("Export cancelled. The selected file may be incomplete.".into()),
        result = timeout(DOCUMENT_TIMEOUT, write) => match result {
            Ok(Ok(())) => Ok(Outcome::Exported),
            _ => Err("Export could not finish writing. The selected file may be incomplete.".into()),
        },
    }
}

async fn restore(
    picker: DocumentPicker,
    store: Arc<ClientStore>,
    passphrase: Zeroizing<String>,
    mut flag: watch::Receiver<bool>,
) -> Result<Outcome, String> {
    let descriptor = tokio::select! {
        biased;
        () = cancelled(&mut flag) => return Err("Restore cancelled".into()),
        document = picker.open_read("*/*") => document.map_err(document_error)?,
    };
    drop(picker);
    let mut document = DocumentIo::new(descriptor)
        .map_err(|_| "Unable to open the selected backup for reading")?
        .take(MAX_BACKUP_FILE as u64 + 1);
    let mut buffer = Vec::new();
    tokio::select! {
        biased;
        () = cancelled(&mut flag) => return Err("Restore cancelled".into()),
        result = timeout(DOCUMENT_TIMEOUT, document.read_to_end(&mut buffer)) => {
            result.map_err(|_| "Reading the backup timed out")?
                .map_err(|_| "Unable to read the selected backup")?;
        }
    }
    drop(document);
    if buffer.len() > MAX_BACKUP_FILE {
        return Err("The selected backup exceeds the size limit".into());
    }
    // Once the transaction starts, await its definitive result. Cancellation
    // is cooperative and must not misreport a commit that already succeeded.
    spawn_blocking(move || {
        store.restore_backup(
            &buffer,
            &passphrase,
            |toml| preferences::decode(toml).is_ok(),
            || *flag.borrow(),
        )
    })
    .await
    .map_err(|_| "Backup worker stopped")?
    .map(Outcome::Restored)
    .map_err(|error| error.to_string())
}

fn document_error(error: SafError) -> String {
    match error {
        SafError::Busy => "Another document picker is already open",
        SafError::Cancelled => "Document selection cancelled",
        SafError::ActivityClosed => "The Android activity closed while selecting the document",
        SafError::Denied => "The document provider denied access",
        _ => "The document provider could not open the selected file",
    }
    .into()
}
