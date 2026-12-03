use std::{ops::Range, time::Duration};

use crate::parser::{Event, Parser, Sequence};
use crate::{Color, Cursor, Dimensions, MouseTracking, Rendition, Screen};

mod charset;
mod cursor;

use charset::{Charsets, Register};
pub use cursor::{CursorShape, CursorStyle};

const SYNC_UPDATE_LIMIT: Duration = Duration::from_secs(1);

/// Conservative terminal profile used when requesting an SSH PTY.
pub const SSH_TERM: &str = "vt100";
// Primary device attributes for VT100 with the advanced video option.
const DEVICE_ATTRIBUTES: &[u8] = b"\x1b[?1;2c";

#[derive(Default)]
enum SyncUpdate {
    #[default]
    Idle,
    Active(Duration),
    Expired,
}

/// Input and cursor modes selected by the remote application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Modes {
    pub application_cursor: bool,
    pub application_keypad: bool,
    pub bracketed_paste: bool,
    pub mouse_tracking: MouseTracking,
    pub sgr_mouse: bool,
    pub cursor_visible: bool,
    pub cursor_style: CursorStyle,
    pub auto_wrap: bool,
    pub origin_relative: bool,
}

impl Default for Modes {
    fn default() -> Self {
        Self {
            application_cursor: false,
            application_keypad: false,
            bracketed_paste: false,
            mouse_tracking: MouseTracking::Off,
            sgr_mouse: false,
            cursor_visible: true,
            cursor_style: CursorStyle::default(),
            auto_wrap: true,
            origin_relative: false,
        }
    }
}

/// Host notifications and protocol replies produced in byte-stream order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalEvent<'a> {
    Bell,
    Title(&'a str),
    Reply(&'a [u8]),
}

/// A terminal byte stream with independent normal and alternate visible grids.
///
/// External services perform network and platform operations for the terminal.
pub struct Terminal {
    parser: Parser,
    state: State,
}

impl Terminal {
    pub fn new(dimensions: Dimensions) -> Self {
        Self {
            parser: Parser::default(),
            state: State {
                screens: [
                    Screen::new(dimensions, true),
                    Screen::new(dimensions, false),
                ],
                saved: [SavedCursor::default(); 2],
                alternate: false,
                rendition: Rendition::default(),
                modes: Modes::default(),
                insert_mode: false,
                dec_cursor_blink: false,
                charsets: Charsets::default(),
                region: 0..dimensions.rows(),
                tabs: default_tabs(dimensions.columns()),
                sync: SyncUpdate::Idle,
            },
        }
    }

    pub fn feed(&mut self, bytes: &[u8], mut emit: impl FnMut(TerminalEvent<'_>)) {
        self.parser
            .feed(bytes, |event| self.state.process(event, &mut emit));
    }

    pub fn finish(&mut self, mut emit: impl FnMut(TerminalEvent<'_>)) {
        self.parser
            .finish(|event| self.state.process(event, &mut emit));
        self.state.sync = SyncUpdate::Idle;
    }

    pub fn screen(&self) -> &Screen {
        &self.state.screens[usize::from(self.state.alternate)]
    }

    /// Reflow the normal grid and its scrollback, and crop the alternate grid.
    pub fn resize(&mut self, dimensions: Dimensions) {
        let previous = self.screen().dimensions();
        if previous == dimensions {
            return;
        }
        for (screen, saved) in self.state.screens.iter_mut().zip(&mut self.state.saved) {
            (saved.position, saved.wrap_pending) =
                screen.resize(dimensions, saved.position, saved.wrap_pending);
        }
        let region = &mut self.state.region;
        if region.start >= dimensions.rows() {
            region.start = 0;
        }
        if region.end == previous.rows() {
            region.end = dimensions.rows();
        } else {
            region.end = region.end.min(dimensions.rows());
        }
        self.state.tabs = default_tabs(dimensions.columns());
        self.state.clamp_origin_cursor();
    }

    pub fn modes(&self) -> Modes {
        Modes {
            cursor_style: self.state.effective_cursor_style(),
            ..self.state.modes
        }
    }

    pub fn alternate_screen(&self) -> bool {
        self.state.alternate
    }

    /// Return damaged visible rows after any synchronized batch is ready.
    pub fn take_damage(&mut self) -> Vec<usize> {
        if self.synchronized_update_remaining().is_some() {
            Vec::new()
        } else {
            self.state.screen().take_damage()
        }
    }

    pub fn synchronized_update_remaining(&self) -> Option<Duration> {
        match self.state.sync {
            SyncUpdate::Active(remaining) => Some(remaining),
            _ => None,
        }
    }

    /// Advances the caller's monotonic timer. Expiration releases a stalled batch.
    pub fn advance_time(&mut self, elapsed: Duration) {
        if let SyncUpdate::Active(remaining) = &mut self.state.sync {
            if elapsed >= *remaining {
                self.state.sync = SyncUpdate::Expired;
            } else {
                *remaining -= elapsed;
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct SavedCursor {
    position: Cursor,
    wrap_pending: bool,
    rendition: Rendition,
    origin_relative: bool,
    charsets: Charsets,
}

struct State {
    screens: [Screen; 2],
    saved: [SavedCursor; 2],
    alternate: bool,
    rendition: Rendition,
    modes: Modes,
    insert_mode: bool,
    dec_cursor_blink: bool,
    charsets: Charsets,
    region: Range<usize>,
    tabs: Vec<bool>,
    sync: SyncUpdate,
}

impl State {
    fn screen(&mut self) -> &mut Screen {
        &mut self.screens[usize::from(self.alternate)]
    }

    fn process(&mut self, event: Event<'_>, emit: &mut impl FnMut(TerminalEvent<'_>)) {
        match event {
            Event::Print(ch) => {
                let ch = self.charsets.translate(ch);
                let rendition = self.rendition;
                let region = self.region.clone();
                let auto_wrap = self.modes.auto_wrap;
                let insert = self.insert_mode;
                self.screen()
                    .write(ch, rendition, region, auto_wrap, insert);
            }
            Event::Execute(byte) => self.execute(byte, emit),
            Event::Escape(sequence) => self.escape(sequence, emit),
            Event::Csi(sequence) => self.csi(sequence, emit),
            Event::Osc { payload, .. } => {
                if let Some(separator) = payload.iter().position(|&byte| byte == b';') {
                    let (command, title) = payload.split_at(separator);
                    if matches!(command, b"0" | b"2")
                        && let Ok(title) = str::from_utf8(&title[1..])
                    {
                        emit(TerminalEvent::Title(title));
                    }
                }
            }
            Event::Dcs { sequence, payload }
                if sequence.private.is_none()
                    && sequence.intermediates == b"$"
                    && sequence.final_byte == b'q' =>
            {
                let reply = match payload {
                    b"r" => format!(
                        "\x1bP1$r{};{}r\x1b\\",
                        self.region.start + 1,
                        self.region.end
                    ),
                    b" q" => format!("\x1bP1$r{} q\x1b\\", self.modes.cursor_style.parameter()),
                    _ => return emit(TerminalEvent::Reply(b"\x1bP0$r\x1b\\")),
                };
                emit(TerminalEvent::Reply(reply.as_bytes()));
            }
            Event::Dcs { sequence, .. }
                if sequence.private == Some(b'=')
                    && sequence.intermediates.is_empty()
                    && sequence.final_byte == b's' =>
            {
                match parameter(sequence, 0, 0) {
                    1 => self.synchronized_update(true),
                    2 => self.synchronized_update(false),
                    _ => {}
                }
            }
            Event::Dcs { .. } => {}
        }
    }

    fn execute(&mut self, byte: u8, emit: &mut impl FnMut(TerminalEvent<'_>)) {
        let row = self.screen().cursor().row;
        match byte {
            b'\x07' => emit(TerminalEvent::Bell),
            b'\x08' => self.screen().backspace(),
            b'\t' => self.tab(1, true, true),
            b'\n' | b'\x0b' | b'\x0c' => self.index(),
            b'\r' => self.screen().set_cursor(row, 0),
            b'\x0e' => self.charsets.lock(Register::G1),
            b'\x0f' => self.charsets.lock(Register::G0),
            _ => {}
        }
    }

    fn escape(&mut self, sequence: Sequence<'_>, emit: &mut impl FnMut(TerminalEvent<'_>)) {
        match sequence.intermediates {
            [intermediate] => {
                self.charsets.designate(*intermediate, sequence.final_byte);
                return;
            }
            [] => {}
            _ => return,
        }
        match sequence.final_byte {
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            b'D' => self.index(),
            b'E' => {
                let row = self.screen().cursor().row;
                self.screen().set_cursor(row, 0);
                self.index();
            }
            b'M' => {
                let region = self.region.clone();
                let background = self.rendition.background;
                self.screen().reverse_index(region, background);
            }
            b'H' => {
                let column = self.screen().cursor().column;
                self.tabs[column] = true;
            }
            b'Z' => emit(TerminalEvent::Reply(DEVICE_ATTRIBUTES)),
            b'n' => self.charsets.lock(Register::G2),
            b'o' => self.charsets.lock(Register::G3),
            b'N' => self.charsets.shift_once(Register::G2),
            b'O' => self.charsets.shift_once(Register::G3),
            b'=' => self.modes.application_keypad = true,
            b'>' => self.modes.application_keypad = false,
            b'c' => self.reset(),
            _ => {}
        }
    }

    fn index(&mut self) {
        let region = self.region.clone();
        let background = self.rendition.background;
        self.screen().line_feed(region, background);
    }

    fn csi(&mut self, sequence: Sequence<'_>, emit: &mut impl FnMut(TerminalEvent<'_>)) {
        if sequence.final_byte != b'm'
            && sequence
                .parameters
                .iter()
                .any(|p| !p.subparameters().is_empty())
        {
            return;
        }
        match (
            sequence.private,
            sequence.intermediates,
            sequence.final_byte,
        ) {
            (Some(b'?'), b"$", b'p') => {
                let mode = parameter(sequence, 0, 0);
                let enabled = match mode {
                    12 => self.dec_cursor_blink,
                    25 => self.modes.cursor_visible,
                    2026 => matches!(self.sync, SyncUpdate::Active(_)),
                    _ => return,
                };
                let status = if enabled { 1 } else { 2 };
                let reply = format!("\x1b[?{mode};{status}$y");
                emit(TerminalEvent::Reply(reply.as_bytes()));
                return;
            }
            (None, b" ", b'q') => {
                if let Some(style) = CursorStyle::from_parameter(parameter(sequence, 0, 0)) {
                    let previous = self.effective_cursor_style();
                    self.modes.cursor_style = style;
                    if previous != self.effective_cursor_style() {
                        self.screen().damage_cursor();
                    }
                }
                return;
            }
            _ => {}
        }
        if sequence.private == Some(b'?') && sequence.intermediates.is_empty() {
            if matches!(sequence.final_byte, b'h' | b'l') {
                let enable = sequence.final_byte == b'h';
                for parameter in sequence.parameters {
                    self.dec_mode(parameter.value.unwrap_or(0), enable);
                }
            }
            return;
        }
        if sequence.private.is_some() || !sequence.intermediates.is_empty() {
            return;
        }

        let Cursor { row, column } = self.screen().cursor();
        let size = self.screen().dimensions();
        let a = parameter(sequence, 0, 1);
        let (top, bottom) = if self.modes.origin_relative {
            (self.region.start, self.region.end - 1)
        } else {
            (0, size.rows() - 1)
        };
        let background = self.rendition.background;
        match sequence.final_byte {
            b'A' => self
                .screen()
                .set_cursor(row.saturating_sub(a).max(top), column),
            b'B' | b'e' => self.screen().set_cursor((row + a).min(bottom), column),
            b'C' | b'a' => self.screen().set_cursor(row, column + a),
            b'D' => self.screen().set_cursor(row, column.saturating_sub(a)),
            b'E' => self.screen().set_cursor((row + a).min(bottom), 0),
            b'F' => self.screen().set_cursor(row.saturating_sub(a).max(top), 0),
            b'G' | b'`' => self.screen().set_cursor(row, a - 1),
            b'd' => {
                let row = self.absolute_row(a - 1);
                self.screen().set_cursor(row, column);
            }
            b'H' | b'f' => {
                let row = self.absolute_row(a - 1);
                self.screen().set_cursor(row, parameter(sequence, 1, 1) - 1);
            }
            b'J' | b'K' | b'X' => self.erase(sequence),
            b'@' | b'P' => self
                .screen()
                .edit_chars(a, background, sequence.final_byte == b'@'),
            b'L' | b'M' if self.region.contains(&row) => {
                let region = row..self.region.end;
                self.screen()
                    .scroll(region, a, background, sequence.final_byte == b'M');
                self.screen().set_cursor(row, 0);
            }
            b'S' | b'T' => {
                let region = self.region.clone();
                self.screen()
                    .scroll(region, a, background, sequence.final_byte == b'S');
            }
            b'I' => self.tab(a, true, false),
            b'Z' => self.tab(a, false, false),
            b'g' => match parameter(sequence, 0, 0) {
                0 => self.tabs[column] = false,
                3 => self.tabs.fill(false),
                _ => {}
            },
            b'c' if sequence.parameters.len() <= 1 && parameter(sequence, 0, 0) == 0 => {
                emit(TerminalEvent::Reply(DEVICE_ATTRIBUTES));
            }
            b'h' | b'l' if sequence.parameters.iter().any(|p| p.value == Some(4)) => {
                self.insert_mode = sequence.final_byte == b'h';
                self.screen().break_cluster();
            }
            b'm' => self.rendition.apply(sequence.parameters),
            b'n' => match a {
                5 => emit(TerminalEvent::Reply(b"\x1b[0n")),
                6 => {
                    let row = if self.modes.origin_relative {
                        row.saturating_sub(self.region.start)
                    } else {
                        row
                    };
                    let reply = format!("\x1b[{};{}R", row + 1, column + 1);
                    emit(TerminalEvent::Reply(reply.as_bytes()));
                }
                _ => {}
            },
            b'r' => {
                let bottom = parameter(sequence, 1, size.rows()).min(size.rows());
                if a < bottom {
                    self.region = a - 1..bottom;
                    let row = self.absolute_row(0);
                    self.screen().set_cursor(row, 0);
                }
            }
            b's' => self.save_cursor(),
            b'u' => self.restore_cursor(),
            _ => {}
        }
    }

    fn tab(&mut self, count: usize, forward: bool, to_margin: bool) {
        let Cursor { row, column } = self.screen().cursor();
        let tab_stop = |(index, &set): (usize, &bool)| set.then_some(index);
        let next = if forward {
            self.tabs
                .iter()
                .enumerate()
                .skip(column + 1)
                .filter_map(tab_stop)
                .take(count)
                .last()
        } else {
            self.tabs[..column]
                .iter()
                .enumerate()
                .rev()
                .filter_map(tab_stop)
                .take(count)
                .last()
        }
        .unwrap_or(if to_margin {
            self.tabs.len() - 1
        } else {
            column
        });
        let pending = forward && self.screen().wrap_pending();
        self.screen().set_cursor(row, next);
        self.screen().restore_wrap(pending);
    }

    fn erase(&mut self, sequence: Sequence<'_>) {
        let size = self.screen().dimensions();
        let cursor = self.screen().cursor_index();
        let line_start = self.screen().cursor().row * size.columns();
        let line_end = line_start + size.columns();
        let screen_end = size.rows() * size.columns();
        let range = match (sequence.final_byte, parameter(sequence, 0, 0)) {
            (b'J', 0) => cursor..screen_end,
            (b'J', 1) => 0..cursor + 1,
            (b'J', 2) => 0..screen_end,
            (b'J', 3) => return self.screen().clear_scrollback(),
            (b'K', 0) => cursor..line_end,
            (b'K', 1) => line_start..cursor + 1,
            (b'K', 2) => line_start..line_end,
            (b'X', count) => cursor..(cursor + count.max(1)).min(line_end),
            _ => return,
        };
        let background = self.rendition.background;
        self.screen().erase(range, background);
    }

    fn absolute_row(&self, row: usize) -> usize {
        if self.modes.origin_relative {
            (row + self.region.start).min(self.region.end - 1)
        } else {
            row
        }
    }

    fn save_cursor(&mut self) {
        self.saved[usize::from(self.alternate)] = SavedCursor {
            position: self.screen().cursor(),
            wrap_pending: self.screen().wrap_pending(),
            rendition: self.rendition,
            origin_relative: self.modes.origin_relative,
            charsets: self.charsets,
        };
    }

    fn restore_cursor(&mut self) {
        let saved = self.saved[usize::from(self.alternate)];
        self.screen()
            .set_cursor(saved.position.row, saved.position.column);
        let wrap = self.modes.auto_wrap && saved.wrap_pending;
        self.screen().restore_wrap(wrap);
        self.rendition = saved.rendition;
        self.modes.origin_relative = saved.origin_relative;
        self.charsets = saved.charsets;
        self.clamp_origin_cursor();
    }

    fn clamp_origin_cursor(&mut self) {
        if self.modes.origin_relative {
            let Cursor { row, column } = self.screen().cursor();
            let clipped = row.clamp(self.region.start, self.region.end - 1);
            if row != clipped {
                self.screen().set_cursor(clipped, column);
            }
        }
    }

    fn dec_mode(&mut self, mode: u32, enabled: bool) {
        match mode {
            1 => self.modes.application_cursor = enabled,
            6 => {
                self.modes.origin_relative = enabled;
                let row = self.absolute_row(0);
                self.screen().set_cursor(row, 0);
            }
            7 => {
                self.modes.auto_wrap = enabled;
                self.screen().restore_wrap(false);
            }
            12 => {
                let previous = self.effective_cursor_style();
                self.dec_cursor_blink = enabled;
                if previous != self.effective_cursor_style() {
                    self.screen().damage_cursor();
                }
            }
            25 if self.modes.cursor_visible != enabled => {
                self.modes.cursor_visible = enabled;
                self.screen().damage_cursor();
            }
            47 | 1047 | 1049 => self.switch_screen(enabled, mode == 1049),
            66 => self.modes.application_keypad = enabled,
            1000 => self.mouse_tracking(MouseTracking::Click, enabled),
            1002 => self.mouse_tracking(MouseTracking::Drag, enabled),
            1003 => self.mouse_tracking(MouseTracking::Motion, enabled),
            1006 => self.modes.sgr_mouse = enabled,
            1048 if enabled => self.save_cursor(),
            1048 => self.restore_cursor(),
            2004 => self.modes.bracketed_paste = enabled,
            2026 => self.synchronized_update(enabled),
            _ => {}
        }
    }

    fn effective_cursor_style(&self) -> CursorStyle {
        CursorStyle {
            blink: self.modes.cursor_style.blink || self.dec_cursor_blink,
            ..self.modes.cursor_style
        }
    }

    fn synchronized_update(&mut self, enabled: bool) {
        match (enabled, &self.sync) {
            (false, _) => self.sync = SyncUpdate::Idle,
            (true, SyncUpdate::Idle) => self.sync = SyncUpdate::Active(SYNC_UPDATE_LIMIT),
            // A timed-out batch must end before a new one can suppress damage.
            _ => {}
        }
    }

    fn mouse_tracking(&mut self, tracking: MouseTracking, enabled: bool) {
        if enabled {
            self.modes.mouse_tracking = tracking;
        } else if self.modes.mouse_tracking == tracking {
            self.modes.mouse_tracking = MouseTracking::Off;
        }
    }

    fn switch_screen(&mut self, alternate: bool, restore_position: bool) {
        if self.alternate == alternate {
            return;
        }
        if alternate && restore_position {
            self.save_cursor();
        }
        let position = self.screen().cursor();
        self.screen().break_cluster();
        self.alternate = alternate;
        self.screen().set_cursor(position.row, position.column);
        if alternate {
            let size = self.screen().dimensions();
            let background = self.rendition.background;
            self.screen()
                .erase(0..size.rows() * size.columns(), background);
        } else if restore_position {
            self.restore_cursor();
        }
        self.clamp_origin_cursor();
        self.screen().invalidate();
    }

    fn reset(&mut self) {
        let size = self.screen().dimensions();
        for screen in &mut self.screens {
            screen.set_cursor(0, 0);
            screen.erase(0..size.rows() * size.columns(), Color::Default);
            screen.clear_scrollback();
        }
        self.alternate = false;
        self.saved = [SavedCursor::default(); 2];
        self.region = 0..size.rows();
        self.tabs = default_tabs(size.columns());
        self.sync = SyncUpdate::Idle;
        self.modes = Modes::default();
        self.insert_mode = false;
        self.dec_cursor_blink = false;
        self.charsets = Charsets::default();
        self.rendition = Rendition::default();
    }
}

fn default_tabs(columns: usize) -> Vec<bool> {
    (0..columns).map(|column| column % 8 == 0).collect()
}

fn parameter(sequence: Sequence<'_>, index: usize, default: usize) -> usize {
    sequence
        .parameters
        .get(index)
        .and_then(|parameter| parameter.value)
        .filter(|&count| count > 0)
        .map_or(default, |count| count.min(i32::MAX as u32) as usize)
}

#[cfg(test)]
mod tests;
