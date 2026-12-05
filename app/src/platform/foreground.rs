//! One Android foreground-service lease for existing process-owned work.

use std::{
    fmt,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};

use android_activity::AndroidApp;
use jni::{JavaVM, jni_sig, jni_str, objects::JClass, refs::Global, sys};
use ruserbox_ssh::CancellationToken;
use tokio::{runtime::Handle, sync::watch, task::JoinHandle, time::timeout};

const START_TIMEOUT: Duration = Duration::from_secs(8);
static NEXT_ID: OnceLock<AtomicI64> = OnceLock::new();
static ACTIVE: Mutex<Option<Arc<Request>>> = Mutex::new(None);

pub(crate) enum Kind {
    Terminal = 1,
    Transfer = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Starting,
    Running,
    PermissionRequired,
    NotificationsDisabled,
    ActivityHidden,
    StartDenied,
    StartTimedOut,
    Stopped,
    AndroidTimeout,
    ServiceLost,
    Finished,
}

impl Status {
    pub(crate) fn finished(self) -> bool {
        !matches!(self, Self::Starting | Self::Running)
    }

    pub(crate) fn message(self) -> Option<&'static str> {
        match self {
            Self::Starting => Some("Starting background operation…"),
            Self::Running | Self::Finished => None,
            Self::PermissionRequired => {
                Some("Allow notifications, then choose background operation again")
            }
            Self::NotificationsDisabled => {
                Some("Enable the Background remote operations notification in Android settings")
            }
            Self::ActivityHidden => Some("Open RUSerBox to start a background operation"),
            Self::StartDenied => Some("Android denied the foreground service"),
            Self::StartTimedOut => Some("The Android foreground service did not start"),
            Self::Stopped => Some("Background operation stopped from the notification"),
            Self::AndroidTimeout => {
                Some("Android ended the background operation at its time limit")
            }
            Self::ServiceLost => Some("The Android foreground service ended"),
        }
    }
}

#[derive(Debug)]
pub(crate) enum Error {
    Busy,
    OperationEnded,
    Unavailable,
}

impl fmt::Display for Error {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(match self {
            Self::Busy => "A background SSH session or transfer is already active",
            Self::OperationEnded => "The remote operation has already ended",
            Self::Unavailable => "Android foreground service is unavailable",
        })
    }
}

struct Request {
    id: i64,
    activity_class: Global<JClass<'static>>,
    cancel: CancellationToken,
    finished: CancellationToken,
    status: watch::Sender<Status>,
    wake: Box<dyn Fn() + Send + Sync>,
}

pub(crate) struct Lease {
    request: Arc<Request>,
    retire: JoinHandle<()>,
    visible: watch::Receiver<Status>,
}

impl Lease {
    pub(crate) fn start(
        app: &AndroidApp,
        runtime: &Handle,
        kind: Kind,
        cancel: CancellationToken,
        finished: CancellationToken,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        if cancel.is_cancelled() || finished.is_cancelled() {
            return Err(Error::OperationEnded);
        }
        let id = next_id()?;
        let activity_class = super::jni_activity::call(app, |env, activity| {
            let class = env.get_object_class(activity)?;
            env.new_global_ref(class)
        })
        .map_err(|_| Error::Unavailable)?;
        let (status, changes) = watch::channel(Status::Starting);
        let request = Arc::new(Request {
            id,
            activity_class,
            cancel,
            finished,
            status,
            wake: Box::new(wake),
        });
        {
            let mut current = ACTIVE.lock().expect("foreground lease");
            if current.is_some() {
                return Err(Error::Busy);
            }
            *current = Some(request.clone());
        }
        if super::jni_activity::call(app, |env, activity| {
            env.call_method(
                activity,
                jni_str!("startNativeForeground"),
                jni_sig!((long, int) -> void),
                &[id.into(), (kind as i32).into()],
            )?;
            Ok(())
        })
        .is_err()
        {
            retire(&request, Status::StartDenied);
            return Err(Error::Unavailable);
        }
        let visible = changes.clone();
        let retire = runtime.spawn(observe(request.clone(), changes));
        Ok(Self {
            request,
            retire,
            visible,
        })
    }

    pub(crate) fn status(&self) -> Status {
        *self.visible.borrow()
    }

    pub(crate) fn changed(&mut self) -> bool {
        if self.visible.has_changed().unwrap_or(false) {
            self.visible.borrow_and_update();
            return true;
        }
        false
    }
}

fn next_id() -> Result<i64, Error> {
    let ids = if let Some(ids) = NEXT_ID.get() {
        ids
    } else {
        // Old immutable notification intents must not address a new process.
        let mut random = [0; 8];
        getrandom::fill(&mut random).map_err(|_| Error::Unavailable)?;
        let initial = (u64::from_ne_bytes(random) >> 2) as i64 + 1;
        NEXT_ID.get_or_init(|| AtomicI64::new(initial))
    };
    ids.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .map_err(|_| Error::Unavailable)
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.retire.abort();
        retire(&self.request, Status::Finished);
    }
}

async fn observe(request: Arc<Request>, mut changes: watch::Receiver<Status>) {
    let life = async {
        let active = match timeout(
            START_TIMEOUT,
            changes.wait_for(|status| *status != Status::Starting),
        )
        .await
        {
            Ok(Ok(status)) => *status == Status::Running,
            Ok(Err(_)) => false,
            Err(_) => return Status::StartTimedOut,
        };
        if active {
            let _ = changes.wait_for(|status| status.finished()).await;
        }
        Status::Finished
    };
    let status = tokio::select! {
        () = request.finished.cancelled() => Status::Finished,
        status = life => status,
    };
    retire(&request, status);
}

fn retire(request: &Request, status: Status) {
    let retired = {
        let mut current = ACTIVE.lock().expect("foreground lease");
        if current
            .as_ref()
            .is_none_or(|active| active.id != request.id)
        {
            return;
        }
        if !request.status.borrow().finished() {
            request.status.send_replace(status);
        }
        current.take()
    };
    let _ = JavaVM::singleton().and_then(|vm| {
        vm.attach_current_thread(|env| {
            env.call_static_method(
                &request.activity_class,
                jni_str!("retireNativeForeground"),
                jni_sig!((long) -> void),
                &[request.id.into()],
            )?;
            Ok(())
        })
    });
    drop(retired);
    (request.wake)();
}

#[unsafe(no_mangle)]
extern "system" fn Java_tech_lolli_toolbox_RemoteOperationsService_nativeLeaseExists(
    _env: *mut sys::JNIEnv,
    _class: sys::jclass,
    id: i64,
) -> sys::jboolean {
    let active = ACTIVE.lock().expect("foreground lease");
    active.as_ref().is_some_and(|request| {
        request.id == id
            && !request.status.borrow().finished()
            && !request.cancel.is_cancelled()
            && !request.finished.is_cancelled()
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_tech_lolli_toolbox_RemoteOperationsService_nativeEvent(
    _env: *mut sys::JNIEnv,
    _class: sys::jclass,
    id: i64,
    event: i32,
) -> sys::jboolean {
    let request = {
        let active = ACTIVE.lock().expect("foreground lease");
        let Some(request) = active.as_ref().filter(|request| request.id == id) else {
            return sys::JNI_FALSE;
        };
        let before = *request.status.borrow();
        let status = match (before, event) {
            (Status::Starting, 1)
                if !request.cancel.is_cancelled() && !request.finished.is_cancelled() =>
            {
                Status::Running
            }
            (Status::Starting, 2) => Status::PermissionRequired,
            (Status::Starting, 3) => Status::NotificationsDisabled,
            (Status::Starting, 4) => Status::ActivityHidden,
            (Status::Starting, 5) => Status::StartDenied,
            (Status::Running, 6) => Status::Stopped,
            (Status::Running, 7) => Status::AndroidTimeout,
            (Status::Running, 8) => Status::ServiceLost,
            _ => return sys::JNI_FALSE,
        };
        request.status.send_replace(status);
        if before == Status::Running {
            request.cancel.cancel();
        }
        request.clone()
    };
    (request.wake)();
    sys::JNI_TRUE
}
