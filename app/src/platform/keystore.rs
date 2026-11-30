//! Device-bound client master-key wrapper. Run database operations on the storage worker.

use android_activity::AndroidApp;
use jni::{
    JavaVM, jni_sig, jni_str,
    objects::{JByteArray, JClass, JObject},
    refs::Global,
    strings::JNIStr,
};
use ruserbox_storage::{KeyError, KeyProvider};
use zeroize::Zeroizing;

const MASTER_BYTES: usize = 32;
const WRAPPED_BYTES: usize = 1 + 12 + MASTER_BYTES + 16;
const AAD_CONTEXT: &[u8; 23] = b"RUSerBox/client/wrap/v1";

/// Holds a reference to the application's Java class, independent of the Activity instance.
pub struct AndroidKeystore {
    class: Global<JClass<'static>>,
}

impl AndroidKeystore {
    pub fn new(app: &AndroidApp) -> Result<Self, KeyError> {
        let result: jni::errors::Result<_> = (|| {
            JavaVM::singleton()?.attach_current_thread(|env| {
                let raw = app.activity_as_ptr() as jni::sys::jobject;
                // AndroidApp owns the reference while we resolve its class.
                let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
                let class = env.get_object_class(activity)?;
                Ok(Self {
                    class: env.new_global_ref(class)?,
                })
            })
        })();
        result.map_err(|_| KeyError::Unavailable)
    }

    fn call<const N: usize>(
        &self,
        method: &JNIStr,
        database: &[u8; 16],
        id: u32,
        input: &[u8],
        input_is_secret: bool,
    ) -> Result<Zeroizing<[u8; N]>, KeyError> {
        let mut aad = [0u8; AAD_CONTEXT.len() + 16 + 4];
        aad[..AAD_CONTEXT.len()].copy_from_slice(AAD_CONTEXT);
        aad[AAD_CONTEXT.len()..AAD_CONTEXT.len() + 16].copy_from_slice(database);
        aad[AAD_CONTEXT.len() + 16..].copy_from_slice(&id.to_be_bytes());

        let result: jni::errors::Result<_> = (|| {
            JavaVM::singleton()?.attach_current_thread(|env| {
                let aad = env.byte_array_from_slice(&aad)?;
                let argument = env.byte_array_from_slice(input)?;
                let response = env.call_static_method(
                    &self.class,
                    method,
                    jni_sig!(([byte], [byte]) -> [byte]),
                    &[(&aad).into(), (&argument).into()],
                );
                if env.exception_check() {
                    env.exception_clear();
                }
                if input_is_secret {
                    argument.set_region(env, 0, &[0; MASTER_BYTES])?;
                }

                let response = JByteArray::cast_local(env, response?.l()?)?;
                let len = response.len(env)?;
                if len != 1 && len != N + 1 {
                    return Ok(Err(KeyError::Unavailable));
                }
                let mut bytes = Zeroizing::new([0i8; WRAPPED_BYTES + 1]);
                let copy = response.get_region(env, 0, &mut bytes[..len]);
                response.set_region(env, 0, &[0; WRAPPED_BYTES + 1][..len])?;
                copy?;
                Ok(decode(&bytes[..len]))
            })
        })();
        result.map_err(|_| KeyError::Unavailable)?
    }
}

fn decode<const N: usize>(bytes: &[i8]) -> Result<Zeroizing<[u8; N]>, KeyError> {
    match bytes {
        [0, payload @ ..] if payload.len() == N => {
            let mut key = Zeroizing::new([0; N]);
            for (output, byte) in key.iter_mut().zip(payload) {
                *output = *byte as u8;
            }
            Ok(key)
        }
        [1] => Err(KeyError::Missing),
        [3] => Err(KeyError::AuthenticationRequired),
        [4] => Err(KeyError::Invalidated),
        [5] => Err(KeyError::Authentication),
        _ => Err(KeyError::Unavailable),
    }
}

impl KeyProvider for AndroidKeystore {
    fn wrap(&self, database: &[u8; 16], id: u32, master: &[u8; 32]) -> Result<Vec<u8>, KeyError> {
        let wrapped = self.call::<WRAPPED_BYTES>(
            jni_str!("wrapClientMasterKey"),
            database,
            id,
            master,
            true,
        )?;
        Ok(wrapped.to_vec())
    }

    fn unwrap(
        &self,
        database: &[u8; 16],
        id: u32,
        wrapped: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, KeyError> {
        if wrapped.len() != WRAPPED_BYTES || wrapped[0] != 1 {
            return Err(KeyError::Authentication);
        }
        self.call(
            jni_str!("unwrapClientMasterKey"),
            database,
            id,
            wrapped,
            false,
        )
    }
}
