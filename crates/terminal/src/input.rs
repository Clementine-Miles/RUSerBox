//! Legacy VT keyboard and mouse sequences, following foot 1.28.0.

use std::{error::Error, fmt};

use crate::Terminal;

const MAX_PASTE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub meta: bool,
}

impl Modifiers {
    fn key_parameter(self) -> u8 {
        1 + u8::from(self.shift)
            + 2 * u8::from(self.alt)
            + 4 * u8::from(self.ctrl)
            + 8 * u8::from(self.meta)
    }

    fn mouse_bits(self) -> u8 {
        4 * u8::from(self.shift) + 8 * u8::from(self.alt) + 16 * u8::from(self.ctrl)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A character resolved by the keyboard layout, including any Shift effect.
    Character(char),
    Escape,
    Enter,
    Tab,
    Backspace,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Insert,
    Delete,
    PageUp,
    PageDown,
    Function(u8),
    Keypad(KeypadKey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeypadKey {
    Digit(u8),
    Enter,
    Add,
    Subtract,
    Multiply,
    Divide,
    Decimal,
    Separator,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseTracking {
    #[default]
    Off,
    Click,
    Drag,
    Motion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

impl MouseButton {
    fn code(self) -> u8 {
        match self {
            Self::Left => 0,
            Self::Middle => 1,
            Self::Right => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelDirection {
    Up,
    Down,
    Left,
    Right,
}

impl WheelDirection {
    fn code(self) -> u8 {
        match self {
            Self::Up => 64,
            Self::Down => 65,
            Self::Left => 66,
            Self::Right => 67,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press(MouseButton),
    Release(MouseButton),
    Move(Option<MouseButton>),
    Scroll(WheelDirection),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseEvent {
    /// Zero-based visible cell coordinates.
    pub row: usize,
    pub column: usize,
    pub action: MouseAction,
    pub modifiers: Modifiers,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PasteTooLarge;

impl fmt::Display for PasteTooLarge {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("terminal paste exceeds 1 MiB")
    }
}

impl Error for PasteTooLarge {}

impl Terminal {
    pub fn encode_key(&self, key: Key, modifiers: Modifiers) -> Option<Vec<u8>> {
        let mode = self.modes();
        let parameter = modifiers.key_parameter();
        let bytes = match key {
            Key::Character(character) => character_key(character, modifiers)?,
            Key::Escape => control_key(27, parameter),
            Key::Enter => control_key(13, parameter),
            Key::Tab if parameter == 2 => b"\x1b[Z".to_vec(),
            Key::Tab => control_key(9, parameter),
            Key::Backspace => {
                let byte = if modifiers.ctrl { b'\x08' } else { b'\x7f' };
                with_alt(&[byte], modifiers.alt)
            }
            Key::Up => cursor_key('A', parameter, mode.application_cursor),
            Key::Down => cursor_key('B', parameter, mode.application_cursor),
            Key::Right => cursor_key('C', parameter, mode.application_cursor),
            Key::Left => cursor_key('D', parameter, mode.application_cursor),
            Key::Home => cursor_key('H', parameter, mode.application_cursor),
            Key::End => cursor_key('F', parameter, mode.application_cursor),
            Key::Insert => tilde_key(2, parameter),
            Key::Delete => tilde_key(3, parameter),
            Key::PageUp => tilde_key(5, parameter),
            Key::PageDown => tilde_key(6, parameter),
            Key::Function(number @ 1..=4) => {
                cursor_key(char::from(b'P' + number - 1), parameter, true)
            }
            Key::Function(number @ 5..=12) => {
                let code = [15, 17, 18, 19, 20, 21, 23, 24][usize::from(number - 5)];
                tilde_key(code, parameter)
            }
            Key::Function(_) => return None,
            Key::Keypad(key) => keypad(key, modifiers, mode.application_keypad)?,
        };
        Some(bytes)
    }

    /// Encode an explicitly requested clipboard paste with the active session mode.
    /// Excluding ESC and C1 controls keeps clipboard text inside the paste markers.
    pub fn encode_paste(&self, text: &str) -> Result<Vec<u8>, PasteTooLarge> {
        if text.len() > MAX_PASTE_BYTES {
            return Err(PasteTooLarge);
        }
        let bracketed = self.modes().bracketed_paste;
        let mut bytes = Vec::with_capacity(text.len() + if bracketed { 12 } else { 0 });
        if bracketed {
            bytes.extend_from_slice(b"\x1b[200~");
        }
        let mut characters = text.chars().peekable();
        while let Some(character) = characters.next() {
            let output = match character {
                '\r' if !bracketed => {
                    if characters.peek() == Some(&'\n') {
                        characters.next();
                    }
                    '\r'
                }
                '\n' if !bracketed => '\r',
                '\x08' | '\x7f' | '\0' if bracketed => character,
                '\t' | '\n' | '\r' | '\x0b' | '\x0c' => character,
                control if control.is_control() => continue,
                text => text,
            };
            bytes.extend_from_slice(output.encode_utf8(&mut [0; 4]).as_bytes());
        }
        if bracketed {
            bytes.extend_from_slice(b"\x1b[201~");
        }
        Ok(bytes)
    }

    pub fn encode_mouse(&self, event: MouseEvent) -> Option<Vec<u8>> {
        let modes = self.modes();
        let dimensions = self.screen().dimensions();
        if modes.mouse_tracking == MouseTracking::Off
            || event.row >= dimensions.rows()
            || event.column >= dimensions.columns()
        {
            return None;
        }

        let (button, release) = match event.action {
            MouseAction::Press(button) => (button.code(), false),
            MouseAction::Release(button) => (button.code(), true),
            MouseAction::Scroll(wheel) => (wheel.code(), false),
            MouseAction::Move(button) => {
                let tracks_move = modes.mouse_tracking == MouseTracking::Motion
                    || (modes.mouse_tracking == MouseTracking::Drag && button.is_some());
                if !tracks_move {
                    return None;
                }
                (32 + button.map_or(3, MouseButton::code), false)
            }
        };
        let button = button + event.modifiers.mouse_bits();
        let column = event.column + 1;
        let row = event.row + 1;
        if modes.sgr_mouse {
            let suffix = if release { 'm' } else { 'M' };
            return Some(format!("\x1b[<{button};{column};{row}{suffix}").into_bytes());
        }
        let button = if release { 3 } else { button };
        Some(vec![
            b'\x1b',
            b'[',
            b'M',
            32 + button,
            (32 + column).try_into().ok()?,
            (32 + row).try_into().ok()?,
        ])
    }
}

fn with_alt(bytes: &[u8], alt: bool) -> Vec<u8> {
    let mut input = Vec::with_capacity(bytes.len() + usize::from(alt));
    if alt {
        input.push(b'\x1b');
    }
    input.extend_from_slice(bytes);
    input
}

fn character_key(character: char, modifiers: Modifiers) -> Option<Vec<u8>> {
    if character.is_control() {
        return None;
    }
    let control = match character.to_ascii_uppercase() {
        ch @ '@'..='_' if modifiers.ctrl => Some(ch as u8 & 0x1f),
        ' ' | '2' if modifiers.ctrl => Some(0),
        '?' | '8' if modifiers.ctrl => Some(127),
        '3'..='7' if modifiers.ctrl => Some(character as u8 - b'3' + 27),
        _ => None,
    };
    let mut utf8 = [0; 4];
    Some(match control {
        Some(byte) => with_alt(&[byte], modifiers.alt),
        None => with_alt(character.encode_utf8(&mut utf8).as_bytes(), modifiers.alt),
    })
}

fn control_key(byte: u8, parameter: u8) -> Vec<u8> {
    match parameter {
        1 => vec![byte],
        3 => vec![b'\x1b', byte],
        _ => format!("\x1b[27;{parameter};{byte}~").into_bytes(),
    }
}

fn cursor_key(suffix: char, parameter: u8, application: bool) -> Vec<u8> {
    if parameter == 1 {
        return vec![b'\x1b', if application { b'O' } else { b'[' }, suffix as u8];
    }
    format!("\x1b[1;{parameter}{suffix}").into_bytes()
}

fn tilde_key(code: u8, parameter: u8) -> Vec<u8> {
    if parameter == 1 {
        return format!("\x1b[{code}~").into_bytes();
    }
    format!("\x1b[{code};{parameter}~").into_bytes()
}

fn keypad(key: KeypadKey, modifiers: Modifiers, application: bool) -> Option<Vec<u8>> {
    let (plain, suffix) = match key {
        KeypadKey::Digit(digit @ 0..=9) => (b'0' + digit, b'p' + digit),
        KeypadKey::Digit(_) => return None,
        KeypadKey::Enter => (b'\r', b'M'),
        KeypadKey::Add => (b'+', b'k'),
        KeypadKey::Subtract => (b'-', b'm'),
        KeypadKey::Multiply => (b'*', b'j'),
        KeypadKey::Divide => (b'/', b'o'),
        KeypadKey::Decimal => (b'.', b'n'),
        KeypadKey::Separator => (b',', b'l'),
    };
    if application {
        let parameter = modifiers.key_parameter();
        if parameter == 1 {
            return Some(vec![b'\x1b', b'O', suffix]);
        }
        return Some(format!("\x1bO{parameter}{}", char::from(suffix)).into_bytes());
    }
    Some(with_alt(&[plain], modifiers.alt))
}

#[cfg(test)]
mod tests;
