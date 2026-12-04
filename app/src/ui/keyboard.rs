use android_activity::{
    AndroidApp,
    input::{KeyAction, KeyEvent, KeyMapChar, Keycode, MetaState},
};
use egui::Event;
use ruserbox_terminal::{Key, Modifiers};

use crate::services::{
    terminal::android_input::{Level, Modifier},
    workspace::TabId,
};

use super::workspace::WorkspaceUi;

const MAX_EVENTS: usize = 128;

#[derive(Default)]
pub(super) struct Keyboard {
    events: Vec<Event>,
    accent: Option<char>,
    owner: Option<TabId>,
}

impl Keyboard {
    pub fn reset(&mut self) {
        self.events.clear();
        self.accent = None;
    }

    pub fn take(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    pub fn push(&mut self, event: Event) {
        if self.events.len() < MAX_EVENTS {
            self.events.push(event);
        }
    }

    pub fn event(
        &mut self,
        app: &AndroidApp,
        event: &KeyEvent<'_>,
        terminal: bool,
        workspace: &mut WorkspaceUi,
    ) -> bool {
        let owner = terminal.then(|| workspace.client.focused()).flatten();
        if self.owner != owner {
            self.reset();
            self.owner = owner;
        }
        if !matches!(event.action(), KeyAction::Down | KeyAction::Up) {
            return false;
        }
        // Leave Android Back and system keys with the framework.
        let pressed = event.action() == KeyAction::Down;
        let code = event.key_code();
        let meta = event.meta_state();
        let modifiers = Modifiers {
            ctrl: meta.ctrl_on(),
            alt: meta.alt_on(),
            shift: meta.shift_on(),
            meta: meta.meta_on(),
        };
        if terminal
            && modifiers.ctrl
            && modifiers.shift
            && !modifiers.alt
            && !modifiers.meta
            && matches!(code, Keycode::F | Keycode::V)
        {
            if pressed && event.repeat_count() == 0 {
                if code == Keycode::F {
                    workspace.open_history(app, true);
                } else {
                    workspace.paste_clipboard(app);
                }
            }
            return true;
        }
        let mut text = [None; 2];
        let key = if let Some(key) = special(code) {
            if pressed {
                self.accent = None;
            }
            key
        } else {
            let Ok(map) = app.device_key_character_map(event.device_id()) else {
                return false;
            };
            let meta = if terminal
                && workspace.client.key_modifiers.level(Modifier::Shift) != Level::Off
            {
                MetaState(meta.0 | ndk_sys::AMETA_SHIFT_ON)
            } else {
                meta
            };
            let plain = MetaState(
                meta.0
                    & (ndk_sys::AMETA_SHIFT_ON
                        | ndk_sys::AMETA_SHIFT_LEFT_ON
                        | ndk_sys::AMETA_SHIFT_RIGHT_ON
                        | ndk_sys::AMETA_CAPS_LOCK_ON
                        | ndk_sys::AMETA_NUM_LOCK_ON),
            );
            let character = match map.get(
                code,
                if modifiers.ctrl || terminal && modifiers.alt {
                    plain
                } else {
                    meta
                },
            ) {
                Ok(KeyMapChar::Unicode(character)) if !character.is_control() => character,
                Ok(KeyMapChar::CombiningAccent(accent)) => {
                    if pressed {
                        self.accent = Some(accent);
                    }
                    return true;
                }
                _ => return false,
            };
            if pressed {
                text[0] = Some(character);
                if let Some(accent) = self.accent.take() {
                    if let Ok(Some(combined)) = map.get_dead_char(accent, character) {
                        text[0] = Some(combined);
                    } else {
                        text = [Some(accent), Some(character)];
                    }
                }
            }
            Key::Character(character)
        };

        if terminal {
            if pressed {
                if matches!(key, Key::Character(_)) {
                    for character in text.into_iter().flatten() {
                        workspace.key(Key::Character(character), modifiers);
                    }
                } else {
                    workspace.key(key, modifiers);
                }
            }
        } else {
            let modifiers = egui::Modifiers {
                alt: modifiers.alt,
                ctrl: modifiers.ctrl,
                shift: modifiers.shift,
                mac_cmd: false,
                command: modifiers.ctrl,
            };
            let needed = 1 + usize::from(pressed && text[0].is_some());
            if self.events.len() + needed > MAX_EVENTS {
                self.reset();
                self.events.push(Event::WindowFocused(false));
                return false;
            }
            if let Some(key) = egui_key(key) {
                self.events.push(Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: event.repeat_count() != 0,
                    modifiers,
                });
            }
            if pressed && !modifiers.command && text[0].is_some() {
                self.events
                    .push(Event::Text(text.into_iter().flatten().collect()));
            }
        }
        true
    }
}

fn special(code: Keycode) -> Option<Key> {
    Some(match code {
        Keycode::Escape => Key::Escape,
        Keycode::Enter | Keycode::NumpadEnter => Key::Enter,
        Keycode::Tab => Key::Tab,
        Keycode::Del => Key::Backspace,
        Keycode::DpadUp => Key::Up,
        Keycode::DpadDown => Key::Down,
        Keycode::DpadLeft => Key::Left,
        Keycode::DpadRight => Key::Right,
        Keycode::MoveHome => Key::Home,
        Keycode::MoveEnd => Key::End,
        Keycode::Insert => Key::Insert,
        Keycode::ForwardDel => Key::Delete,
        Keycode::PageUp => Key::PageUp,
        Keycode::PageDown => Key::PageDown,
        Keycode::F1
        | Keycode::F2
        | Keycode::F3
        | Keycode::F4
        | Keycode::F5
        | Keycode::F6
        | Keycode::F7
        | Keycode::F8
        | Keycode::F9
        | Keycode::F10
        | Keycode::F11
        | Keycode::F12 => Key::Function((u32::from(code) - u32::from(Keycode::F1) + 1) as u8),
        _ => return None,
    })
}

fn egui_key(key: Key) -> Option<egui::Key> {
    use egui::Key as E;
    Some(match key {
        Key::Character(character) => {
            E::from_name(character.to_ascii_uppercase().encode_utf8(&mut [0; 4]))?
        }
        Key::Escape => E::Escape,
        Key::Enter => E::Enter,
        Key::Tab => E::Tab,
        Key::Backspace => E::Backspace,
        Key::Up => E::ArrowUp,
        Key::Down => E::ArrowDown,
        Key::Left => E::ArrowLeft,
        Key::Right => E::ArrowRight,
        Key::Home => E::Home,
        Key::End => E::End,
        Key::Insert => E::Insert,
        Key::Delete => E::Delete,
        Key::PageUp => E::PageUp,
        Key::PageDown => E::PageDown,
        Key::Function(number) => E::from_name(&format!("F{number}"))?,
        Key::Keypad(_) => return None,
    })
}
