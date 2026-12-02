//! Framework editor offsets are UTF-16. Terminal and egui use Unicode scalars.
pub(super) fn char_index(text: &str, units: usize) -> Option<usize> {
    let mut offset = 0;
    for (index, character) in text.chars().enumerate() {
        if offset == units {
            return Some(index);
        }
        offset += character.len_utf16();
        if offset > units {
            return None;
        }
    }
    (offset == units).then(|| text.chars().count())
}

#[cfg(target_os = "android")]
pub(crate) mod android {
    use android_activity::{AndroidApp, AndroidAppWaker};
    use jni::{
        Env, EnvUnowned, JavaVM,
        errors::{Result, ThrowRuntimeExAndDefault},
        jni_sig, jni_str,
        objects::{JCharArray, JObject, JString},
        sys,
    };
    use std::{
        collections::VecDeque,
        ops::Range,
        sync::{
            Mutex,
            atomic::{AtomicI64, Ordering},
        },
    };
    use zeroize::Zeroizing;

    use super::char_index;

    const MAX_UNITS: usize = 4_096;
    const MAX_EVENTS: usize = 32;

    pub enum Event {
        Edit {
            text: Zeroizing<String>,
            selection: [usize; 2],
            composition: Option<Range<usize>>,
        },
        Preedit(String),
        Commit(String),
        Delete {
            before: usize,
            after: usize,
        },
        Enter,
    }

    static GENERATION: AtomicI64 = AtomicI64::new(1);
    static INPUT: Mutex<Option<Inbox>> = Mutex::new(None);

    struct Inbox {
        token: i64,
        waker: AndroidAppWaker,
        events: VecDeque<Event>,
    }

    #[derive(Default)]
    pub struct Editor(Option<i64>);

    impl Editor {
        pub fn open(
            &mut self,
            app: &AndroidApp,
            mode: i32,
            limit: usize,
            text: &str,
            utf16: [usize; 2],
        ) -> Result<()> {
            self.close(app);
            let token = GENERATION
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
                .expect("IME generation IDs exhausted");
            *INPUT.lock().unwrap() = Some(Inbox {
                token,
                waker: app.create_waker(),
                events: VecDeque::new(),
            });
            self.0 = Some(token);
            let units = Zeroizing::new(text.encode_utf16().collect::<Vec<_>>());
            let result = activity(app, |env, activity| {
                let input = env.new_char_array(units.len())?;
                input.set_region(env, 0, &units)?;
                env.call_method(
                    activity,
                    jni_str!("openNativeEditor"),
                    jni_sig!((long, int, int, [char], int, int) -> void),
                    &[
                        token.into(),
                        mode.into(),
                        (limit as i32).into(),
                        (&input).into(),
                        (utf16[0] as i32).into(),
                        (utf16[1] as i32).into(),
                    ],
                )?;
                Ok(())
            });
            if result.is_err() {
                self.close(app);
            }
            result
        }

        pub fn select(&self, app: &AndroidApp, utf16: [usize; 2]) -> Result<()> {
            if let Some(token) = self.0 {
                activity(app, |env, activity| {
                    env.call_method(
                        activity,
                        jni_str!("selectNativeEditor"),
                        jni_sig!((long, int, int) -> void),
                        &[
                            token.into(),
                            (utf16[0] as i32).into(),
                            (utf16[1] as i32).into(),
                        ],
                    )?;
                    Ok(())
                })?;
            }
            Ok(())
        }

        pub fn drain(&self) -> VecDeque<Event> {
            let mut inbox = INPUT.lock().unwrap();
            inbox
                .as_mut()
                .filter(|queue| self.0 == Some(queue.token))
                .map_or_else(VecDeque::new, |queue| std::mem::take(&mut queue.events))
        }

        pub fn close(&mut self, app: &AndroidApp) {
            if let Some(token) = self.retire() {
                let _ = activity(app, |env, activity| {
                    env.call_method(
                        activity,
                        jni_str!("closeNativeEditor"),
                        jni_sig!((long) -> void),
                        &[token.into()],
                    )?;
                    Ok(())
                });
            }
        }

        fn retire(&mut self) -> Option<i64> {
            let token = self.0.take()?;
            let mut inbox = INPUT.lock().unwrap();
            if inbox.as_ref().is_some_and(|queue| queue.token == token) {
                *inbox = None;
            }
            Some(token)
        }
    }

    impl Drop for Editor {
        fn drop(&mut self) {
            self.retire();
        }
    }

    pub fn read_clipboard(app: &AndroidApp) -> Result<Option<String>> {
        activity(app, |env, activity| {
            let value = env
                .call_method(
                    activity,
                    jni_str!("readClipboardText"),
                    jni_sig!(() -> java.lang.String),
                    &[],
                )?
                .l()?;
            let value = JString::cast_local(env, value)?;
            if value.is_null() {
                Ok(None)
            } else {
                let text = value.try_to_string(env)?;
                Ok((text.len() <= 64 * 1024).then_some(text))
            }
        })
    }

    pub fn copy_clipboard(app: &AndroidApp, text: &str) -> Result<()> {
        activity(app, |env, activity| {
            let text = env.new_string(text)?;
            env.call_method(
                activity,
                jni_str!("copyClipboardText"),
                jni_sig!((java.lang.String) -> void),
                &[(&text).into()],
            )?;
            Ok(())
        })
    }

    fn activity<T>(
        app: &AndroidApp,
        call: impl FnOnce(&mut Env<'_>, &JObject) -> Result<T>,
    ) -> Result<T> {
        JavaVM::singleton()?.attach_current_thread(|env| {
            let raw = app.activity_as_ptr() as sys::jobject;
            // The AndroidApp retains the Activity's global JNI reference.
            let activity = unsafe { env.as_cast_raw::<JObject>(&raw)? };
            call(env, &activity)
        })
    }

    #[unsafe(no_mangle)]
    extern "system" fn Java_tech_lolli_toolbox_NativeInput_deliver(
        env: *mut sys::JNIEnv,
        _class: sys::jclass,
        token: sys::jlong,
        kind: sys::jint,
        raw: sys::jcharArray,
        anchor: sys::jint,
        cursor: sys::jint,
        composing_start: sys::jint,
        composing_end: sys::jint,
    ) -> sys::jboolean {
        // The wrapper borrows this Java callback's local frame.
        let mut env = unsafe { EnvUnowned::from_raw(env) };
        env.with_env(|env| -> Result<sys::jboolean> {
            let array = unsafe { env.as_cast_raw::<JCharArray>(&raw)? };
            let len = array.len(env)?;
            if len > MAX_UNITS {
                return Ok(false);
            }
            let mut units = Zeroizing::new(vec![0; len]);
            array.get_region(env, 0, &mut units)?;
            let Ok(text) = String::from_utf16(&units) else {
                return Ok(false);
            };
            let event = match kind {
                1 => {
                    let text = Zeroizing::new(text);
                    let from_unit = |offset: i32| char_index(&text, usize::try_from(offset).ok()?);
                    let (Some(anchor), Some(cursor)) = (from_unit(anchor), from_unit(cursor))
                    else {
                        return Ok(false);
                    };
                    let composition = from_unit(composing_start)
                        .zip(from_unit(composing_end))
                        .and_then(|(a, b)| (a <= b).then_some(a..b));
                    Event::Edit {
                        text,
                        selection: [anchor, cursor],
                        composition,
                    }
                }
                2 => Event::Preedit(text),
                3 => Event::Commit(text),
                4 if (0..=64).contains(&anchor) && (0..=64).contains(&cursor) => Event::Delete {
                    before: anchor as usize,
                    after: cursor as usize,
                },
                5 => Event::Enter,
                _ => return Ok(false),
            };
            let mut inbox = INPUT.lock().unwrap();
            let Some(queue) = inbox.as_mut().filter(|queue| queue.token == token) else {
                return Ok(false);
            };
            // An entire editor snapshot supersedes the previous snapshot. In
            // the terminal, committed text and keys always stay in order.
            if matches!(
                (&event, queue.events.back()),
                (Event::Edit { .. }, Some(Event::Edit { .. }))
                    | (Event::Preedit(_), Some(Event::Preedit(_)))
            ) {
                queue.events.pop_back();
            }
            if queue.events.len() >= MAX_EVENTS {
                return Ok(false);
            }
            queue.events.push_back(event);
            queue.waker.wake();
            Ok(true)
        })
        .resolve::<ThrowRuntimeExAndDefault>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_selection_preserves_non_bmp_and_combining_boundaries() {
        let text = "甲🗝e\u{301}";
        assert_eq!(char_index(text, 0), Some(0));
        assert_eq!(char_index(text, 1), Some(1));
        assert_eq!(char_index(text, 2), None);
        assert_eq!(char_index(text, 3), Some(2));
        assert_eq!(char_index(text, 5), Some(4));
        assert_eq!(char_index(text, 6), None);
    }
}
