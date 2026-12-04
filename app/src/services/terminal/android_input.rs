//! Modifier latches shared by the virtual keybar and the active IME lease.

use std::sync::{Arc, Mutex};

use ruserbox_terminal::{Key, Modifiers};

use super::Input;

#[derive(Clone, Copy)]
pub(crate) enum Modifier {
    Ctrl,
    Alt,
    Shift,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Level {
    #[default]
    Off,
    Once,
    Locked,
}

#[derive(Default)]
struct Latches {
    ctrl: Level,
    alt: Level,
    shift: Level,
}

impl Latches {
    fn level(&mut self, modifier: Modifier) -> &mut Level {
        match modifier {
            Modifier::Ctrl => &mut self.ctrl,
            Modifier::Alt => &mut self.alt,
            Modifier::Shift => &mut self.shift,
        }
    }

    fn consume(&mut self) {
        for level in [&mut self.ctrl, &mut self.alt, &mut self.shift] {
            if *level == Level::Once {
                *level = Level::Off;
            }
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct KeyModifiers(Arc<Mutex<Latches>>);

impl KeyModifiers {
    pub fn level(&self, modifier: Modifier) -> Level {
        *self.0.lock().unwrap().level(modifier)
    }

    pub fn cycle(&self, modifier: Modifier) {
        let mut state = self.0.lock().unwrap();
        let level = state.level(modifier);
        *level = match level {
            Level::Off => Level::Once,
            Level::Once => Level::Locked,
            Level::Locked => Level::Off,
        };
    }

    pub fn clear(&self) {
        *self.0.lock().unwrap() = Latches::default();
    }

    /// The lock covers only a synchronous, nonblocking queue submission. A
    /// busy session leaves its one-shot modifiers available for the next key.
    pub fn submit(&self, input: Input, send: impl FnOnce(Input) -> bool) -> bool {
        let mut state = self.0.lock().unwrap();
        let virtual_shift = state.shift != Level::Off;
        let virtual_ctrl = state.ctrl != Level::Off;
        let virtual_alt = state.alt != Level::Off;
        let (key, physical) = match input {
            Input::Key(key, physical) => (key, physical),
            Input::Commit(text) if virtual_shift || virtual_ctrl || virtual_alt => {
                // A soft keyboard can commit a single ASCII key while a
                // latch is held. Preserve composed and multi-character text.
                let [byte] = *text.as_bytes() else {
                    return send(Input::Commit(text));
                };
                if byte.is_ascii_control() {
                    return send(Input::Commit(text));
                }
                let letter = if virtual_shift {
                    byte.to_ascii_uppercase()
                } else {
                    byte
                };
                (Key::Character(char::from(letter)), Modifiers::default())
            }
            other => return send(other),
        };
        let combined = Modifiers {
            shift: physical.shift || virtual_shift,
            ctrl: physical.ctrl || virtual_ctrl,
            alt: physical.alt || virtual_alt,
            meta: physical.meta,
        };
        let accepted = send(Input::Key(key, combined));
        if accepted {
            state.consume();
        }
        accepted
    }
}
