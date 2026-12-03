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
        EnvUnowned,
        errors::{Result, ThrowRuntimeExAndDefault},
        jni_sig, jni_str,
        objects::{JCharArray, JString},
        sys,
    };
    use ruserbox_terminal::{Key, Modifiers};
    use std::{
        ops::Range,
        sync::{
            Mutex,
            atomic::{AtomicI64, Ordering},
        },
    };
    use zeroize::Zeroizing;

    use super::super::jni_activity;
    use crate::services::client::{TerminalEditor, TerminalInput};

    use super::char_index;

    const MAX_UNITS: usize = 4_096;

    pub enum Event {
        Edit {
            text: Zeroizing<String>,
            selection: [usize; 2],
            composition: Option<Range<usize>>,
        },
        Preedit(String),
    }

    static GENERATION: AtomicI64 = AtomicI64::new(1);
    static INPUT: Mutex<Option<Inbox>> = Mutex::new(None);

    struct Inbox {
        token: i64,
        waker: AndroidAppWaker,
        visual: Option<Event>,
        terminal: Option<TerminalEditor>,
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
            terminal: Option<TerminalEditor>,
        ) -> Result<()> {
            self.close(app);
            let token = GENERATION
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
                .expect("IME generation IDs exhausted");
            *INPUT.lock().unwrap() = Some(Inbox {
                token,
                waker: app.create_waker(),
                visual: None,
                terminal,
            });
            self.0 = Some(token);
            let units = Zeroizing::new(text.encode_utf16().collect::<Vec<_>>());
            let result = jni_activity::call(app, |env, activity| {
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
                jni_activity::call(app, |env, activity| {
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

        pub fn take_visual(&self) -> Option<Event> {
            let mut inbox = INPUT.lock().unwrap();
            inbox
                .as_mut()
                .filter(|queue| self.0 == Some(queue.token))?
                .visual
                .take()
        }

        pub fn close(&mut self, app: &AndroidApp) {
            if let Some(token) = self.retire() {
                let _ = jni_activity::call(app, |env, activity| {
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
        jni_activity::call(app, |env, activity| {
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
        jni_activity::call(app, |env, activity| {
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
            let mut inbox = INPUT.lock().unwrap();
            let Some(queue) = inbox.as_mut().filter(|queue| queue.token == token) else {
                return Ok(false);
            };
            let Ok(text) = String::from_utf16(&units) else {
                return Ok(false);
            };
            let mut text = Zeroizing::new(text);
            let visual = match (kind, &queue.terminal) {
                (1, None) => {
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
                (2, Some(_)) => Event::Preedit(std::mem::take(&mut *text)),
                (3, Some(terminal)) => {
                    let input = match text.as_str() {
                        "\r" | "\n" => TerminalInput::Key(Key::Enter, Modifiers::default()),
                        "\t" => TerminalInput::Key(Key::Tab, Modifiers::default()),
                        _ if text.chars().any(char::is_control) => return Ok(false),
                        _ => TerminalInput::Commit(std::mem::take(&mut *text)),
                    };
                    if !terminal.send(input) {
                        return Ok(false);
                    }
                    Event::Preedit(String::new())
                }
                (4, Some(terminal)) if (0..=64).contains(&anchor) && (0..=64).contains(&cursor) => {
                    return Ok(terminal.send(TerminalInput::Delete {
                        before: anchor as usize,
                        after: cursor as usize,
                    }));
                }
                (5, Some(terminal)) => {
                    return Ok(terminal.send(TerminalInput::Key(Key::Enter, Modifiers::default())));
                }
                _ => return Ok(false),
            };
            // Only visuals coalesce. Accepted terminal input already belongs
            // to the command queue of this editor's original session.
            queue.visual = Some(visual);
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
