use std::{os::fd::OwnedFd, sync::Mutex};

use tokio::sync::oneshot;

#[cfg(target_os = "android")]
mod descriptor;
#[cfg(target_os = "android")]
pub(crate) use descriptor::DocumentIo;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafError {
    Busy,
    Cancelled,
    ActivityClosed,
    Denied,
    Unavailable,
    InvalidRequest,
    #[cfg(target_os = "android")]
    MissingName,
}

struct Document {
    descriptor: OwnedFd,
    #[cfg(target_os = "android")]
    name: Option<String>,
}

type Selection = Result<Document, SafError>;

struct Queue(Mutex<Slot>);

struct Slot {
    next: i64,
    pending: Option<(i64, oneshot::Sender<Selection>)>,
}

impl Queue {
    const fn new() -> Self {
        Self(Mutex::new(Slot {
            next: 1,
            pending: None,
        }))
    }

    fn start(&self) -> Result<(i64, oneshot::Receiver<Selection>), SafError> {
        let mut slot = self.0.lock().unwrap();
        if slot.pending.is_some() {
            return Err(SafError::Busy);
        }
        let id = slot.next;
        slot.next = id.checked_add(1).ok_or(SafError::Unavailable)?;
        let (reply, receive) = oneshot::channel();
        slot.pending = Some((id, reply));
        Ok((id, receive))
    }

    fn take(&self, id: i64) -> Option<oneshot::Sender<Selection>> {
        let mut slot = self.0.lock().unwrap();
        if slot
            .pending
            .as_ref()
            .is_some_and(|(current, _)| *current == id)
        {
            slot.pending.take().map(|(_, reply)| reply)
        } else {
            None
        }
    }

    fn deliver(&self, id: i64, result: Selection) {
        if let Some(reply) = self.take(id) {
            let _ = reply.send(result);
        }
        // A result for an abandoned request closes its descriptor here.
    }
}

#[cfg(target_os = "android")]
mod android {
    use std::os::fd::FromRawFd;

    use android_activity::AndroidApp;
    use jni::{
        EnvUnowned, errors::ThrowRuntimeExAndDefault, jni_sig, jni_str, objects::JCharArray, sys,
    };

    use crate::platform::jni_activity;

    use super::*;

    static REQUESTS: Queue = Queue::new();

    /// One user-authorized document request may be pending across the process.
    /// The descriptor is a provider-owned file or stream, with no filesystem-path assumption.
    pub struct DocumentPicker {
        app: AndroidApp,
    }

    impl DocumentPicker {
        pub fn new(app: &AndroidApp) -> Self {
            Self { app: app.clone() }
        }

        pub async fn open_read(&self, mime_type: &str) -> Result<OwnedFd, SafError> {
            Ok(self.pick(mime_type, None, false).await?.descriptor)
        }

        /// Load the provider's display name for the same user-selected descriptor.
        pub async fn open_named(&self, mime_type: &str) -> Result<(OwnedFd, String), SafError> {
            let document = self.pick(mime_type, None, true).await?;
            let name = document
                .name
                .filter(|name| valid_filename(name))
                .ok_or(SafError::MissingName)?;
            Ok((document.descriptor, name))
        }

        /// Ask Android for a new destination. Closing the descriptor does not delete it.
        pub async fn create(&self, mime_type: &str, filename: &str) -> Result<OwnedFd, SafError> {
            Ok(self
                .pick(mime_type, Some(filename), false)
                .await?
                .descriptor)
        }

        async fn pick(&self, mime_type: &str, filename: Option<&str>, named: bool) -> Selection {
            validate(mime_type, filename)?;
            let (id, result) = REQUESTS.start()?;
            let _request = Request { picker: self, id };
            jni_activity::call(&self.app, |env, activity| {
                let mime = env.new_string(mime_type)?;
                let filename = env.new_string(filename.unwrap_or_default())?;
                env.call_method(
                    activity,
                    jni_str!("requestDocument"),
                    jni_sig!((long, java.lang.String, java.lang.String, boolean) -> void),
                    &[id.into(), (&mime).into(), (&filename).into(), named.into()],
                )?;
                Ok(())
            })
            .map_err(|_| SafError::Unavailable)?;
            result.await.unwrap_or(Err(SafError::ActivityClosed))
        }

        fn cancel(&self, id: i64) {
            let _ = jni_activity::call(&self.app, |env, activity| {
                env.call_method(
                    activity,
                    jni_str!("cancelDocument"),
                    jni_sig!((long) -> void),
                    &[id.into()],
                )?;
                Ok(())
            });
        }
    }

    struct Request<'a> {
        picker: &'a DocumentPicker,
        id: i64,
    }

    impl Drop for Request<'_> {
        fn drop(&mut self) {
            if REQUESTS.take(self.id).is_some() {
                self.picker.cancel(self.id);
            }
        }
    }

    #[unsafe(no_mangle)]
    extern "system" fn Java_tech_lolli_toolbox_SafDocuments_deliver(
        env: *mut sys::JNIEnv,
        _class: sys::jclass,
        id: sys::jlong,
        status: sys::jint,
        fd: sys::jint,
        raw_name: sys::jcharArray,
    ) {
        // Java transfers ownership with detachFd, even if this request is now obsolete.
        let owned = (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) });
        let result = decode_status(status).and_then(|()| {
            let descriptor = owned.ok_or(SafError::Unavailable)?;
            let name = if raw_name.is_null() {
                None
            } else {
                // This object is borrowed from the Java callback's local frame.
                let mut env = unsafe { EnvUnowned::from_raw(env) };
                env.with_env(|env| -> jni::errors::Result<Option<String>> {
                    let array = unsafe { env.as_cast_raw::<JCharArray>(&raw_name)? };
                    let len = array.len(env)?;
                    if len > 255 {
                        return Ok(None);
                    }
                    let mut units = [0; 255];
                    array.get_region(env, 0, &mut units[..len])?;
                    Ok(String::from_utf16(&units[..len]).ok())
                })
                .resolve::<ThrowRuntimeExAndDefault>()
            };
            Ok(Document { descriptor, name })
        });
        REQUESTS.deliver(id, result);
    }
}

#[cfg(target_os = "android")]
pub use android::DocumentPicker;

fn decode_status(status: i32) -> Result<(), SafError> {
    match status {
        0 => Ok(()),
        1 => Err(SafError::Cancelled),
        2 => Err(SafError::ActivityClosed),
        3 => Err(SafError::Denied),
        4 => Err(SafError::Busy),
        _ => Err(SafError::Unavailable),
    }
}

fn validate(mime: &str, filename: Option<&str>) -> Result<(), SafError> {
    if !valid_mime_type(mime) || filename.is_some_and(|name| !valid_filename(name)) {
        return Err(SafError::InvalidRequest);
    }
    Ok(())
}

pub(crate) fn valid_filename(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= 255
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

fn valid_mime_type(mime: &str) -> bool {
    fn token(value: &str) -> bool {
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&byte))
    }
    mime.len() <= 127
        && mime.split_once('/').is_some_and(|(kind, subtype)| {
            mime == "*/*" || (token(kind) && (subtype == "*" || token(subtype)))
        })
}

#[cfg(test)]
mod tests {
    use std::{io::Read, os::unix::net::UnixStream};

    use super::*;

    #[test]
    fn document_request_is_bounded_and_stale_descriptors_are_closed() {
        let queue = Queue::new();
        let (cancelled, _) = queue.start().unwrap();
        assert!(matches!(queue.start(), Err(SafError::Busy)));
        assert!(queue.take(cancelled).is_some());
        let (current, result) = queue.start().unwrap();
        assert_ne!(cancelled, current);

        let (fd, mut peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        queue.deliver(
            cancelled,
            Ok(Document {
                descriptor: fd.into(),
                #[cfg(target_os = "android")]
                name: None,
            }),
        );
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        queue.deliver(current, Err(SafError::ActivityClosed));
        assert!(matches!(
            result.blocking_recv().unwrap(),
            Err(SafError::ActivityClosed)
        ));

        let (current, result) = queue.start().unwrap();
        let (fd, mut peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        queue.deliver(
            current,
            Ok(Document {
                descriptor: fd.into(),
                #[cfg(target_os = "android")]
                name: None,
            }),
        );
        assert_eq!(
            peer.read(&mut [0]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        drop(result.blocking_recv().unwrap().unwrap().descriptor);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);

        let (current, result) = queue.start().unwrap();
        drop(result);
        let (fd, mut peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        queue.deliver(
            current,
            Ok(Document {
                descriptor: fd.into(),
                #[cfg(target_os = "android")]
                name: None,
            }),
        );
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn picker_only_accepts_names_and_mime_filters() {
        assert!(valid_filename("备份.age") && valid_mime_type("application/octet-stream"));
        assert!(valid_mime_type("*/*") && valid_mime_type("image/*"));
        for bad in ["", "/", "..", "path/backup", "backup\0.age"] {
            assert!(!valid_filename(bad));
        }
        for bad in ["", "text", "text/html;foo", "*/json", "a/b/c"] {
            assert!(!valid_mime_type(bad));
        }
        assert_eq!(
            validate("application/octet-stream", Some("..")),
            Err(SafError::InvalidRequest)
        );
        assert_eq!(decode_status(1), Err(SafError::Cancelled));
        assert_eq!(decode_status(3), Err(SafError::Denied));
    }
}
