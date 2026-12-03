//! Shared JNI boundary for calls through the NativeActivity reference.

use android_activity::AndroidApp;
use jni::{Env, JavaVM, errors::Result, objects::JObject, sys};

pub(crate) fn call<T>(
    app: &AndroidApp,
    operation: impl FnOnce(&mut Env<'_>, &JObject<'_>) -> Result<T>,
) -> Result<T> {
    // The attachment scopes local references and translates Java exceptions.
    JavaVM::singleton()?.attach_current_thread(|env| {
        let raw = app.activity_as_ptr() as sys::jobject;
        // SAFETY: AndroidApp owns this global reference throughout the callback.
        let activity = unsafe { env.as_cast_raw::<JObject>(&raw)? };
        operation(env, &activity)
    })
}
