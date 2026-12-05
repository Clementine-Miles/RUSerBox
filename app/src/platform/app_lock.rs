//! One Android biometric prompt, scoped to the Activity and its request generation.

use std::{
    fmt,
    sync::Mutex,
    time::{Duration, Instant},
};

use android_activity::{AndroidApp, AndroidAppWaker};
use jni::{jni_sig, jni_str, strings::JNIStr, sys};
use tokio::sync::oneshot;

use super::jni_activity;

const RESULT_FRESHNESS: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Cancelled,
    Unavailable,
    NotEnrolled,
    Lockout,
    Closed,
    Busy,
    TimedOut,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Cancelled => "Device authentication was cancelled",
            Self::Unavailable => "Android device authentication is unavailable",
            Self::NotEnrolled => {
                "Set a device screen lock or enroll a strong biometric in Android settings"
            }
            Self::Lockout => {
                "Android has temporarily blocked authentication. Unlock the device and try again"
            }
            Self::Closed => "The Android activity closed during authentication",
            Self::Busy => "Device authentication is already in progress",
            Self::TimedOut => "Device authentication timed out",
        })
    }
}

struct Active {
    id: i64,
    result: oneshot::Sender<(Instant, Result<(), Error>)>,
    waker: AndroidAppWaker,
}

struct Slot {
    next: i64,
    active: Option<Active>,
}

static SLOT: Mutex<Slot> = Mutex::new(Slot {
    next: 1,
    active: None,
});

struct Pending {
    id: i64,
    receiver: oneshot::Receiver<(Instant, Result<(), Error>)>,
}

#[derive(Default)]
pub(crate) struct Prompt {
    pending: Option<Pending>,
}

impl Prompt {
    pub(crate) fn begin(&mut self, app: &AndroidApp) -> Result<(), Error> {
        if self.is_pending() {
            return Err(Error::Busy);
        }
        let (result, receiver) = oneshot::channel();
        let id = {
            let mut slot = SLOT.lock().map_err(|_| Error::Unavailable)?;
            if slot.active.is_some() {
                return Err(Error::Busy);
            }
            let id = slot.next;
            slot.next = id.checked_add(1).ok_or(Error::Unavailable)?;
            slot.active = Some(Active {
                id,
                result,
                waker: app.create_waker(),
            });
            id
        };
        self.pending = Some(Pending { id, receiver });
        if call(app, jni_str!("requestAppUnlock"), id).is_err() {
            self.cancel(app);
            return Err(Error::Unavailable);
        }
        Ok(())
    }

    pub(crate) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn take_result(&mut self) -> Option<Result<(), Error>> {
        use oneshot::error::TryRecvError;

        let pending = self.pending.as_mut()?;
        let result = match pending.receiver.try_recv() {
            Ok((time, Ok(()))) if time.elapsed() > RESULT_FRESHNESS => Err(Error::TimedOut),
            Ok((_, result)) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Closed) => Err(Error::Closed),
        };
        self.pending = None;
        Some(result)
    }

    pub(crate) fn cancel(&mut self, app: &AndroidApp) {
        if let Some(pending) = self.pending.take() {
            take(pending.id);
            let _ = call(app, jni_str!("cancelAppUnlock"), pending.id);
        }
    }
}

impl Drop for Prompt {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take() {
            take(pending.id);
        }
    }
}

fn call(app: &AndroidApp, method: &JNIStr, id: i64) -> jni::errors::Result<()> {
    jni_activity::call(app, |env, activity| {
        env.call_method(activity, method, jni_sig!((long) -> void), &[id.into()])?;
        Ok(())
    })
}

fn take(id: i64) -> Option<Active> {
    let mut slot = SLOT.lock().ok()?;
    if slot.active.as_ref()?.id == id {
        slot.active.take()
    } else {
        None
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_tech_lolli_toolbox_AppLockPrompt_deliver(
    _env: *mut sys::JNIEnv,
    _class: sys::jclass,
    id: sys::jlong,
    status: sys::jint,
) {
    if let Some(active) = take(id) {
        let result = match status {
            0 => Ok(()),
            1 => Err(Error::Cancelled),
            3 => Err(Error::NotEnrolled),
            4 => Err(Error::Lockout),
            5 => Err(Error::Closed),
            6 => Err(Error::Busy),
            7 => Err(Error::TimedOut),
            _ => Err(Error::Unavailable),
        };
        if active.result.send((Instant::now(), result)).is_ok() {
            active.waker.wake();
        }
    }
}
