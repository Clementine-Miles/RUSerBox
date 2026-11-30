//! Streaming VT state transitions derived from foot 1.28.0, `vt.c`.
//!
//! The parser emits syntax events synchronously and holds no event queue. It
//! preserves incomplete sequences across individual calls to [`Parser::feed`].
//! It rejects malformed UTF-8 and suppresses cancelled, oversized, or
//! unterminated OSC and DCS strings. These stricter cases intentionally differ
//! from foot's handling of some malformed streams.

mod header;

use header::Header;
pub use header::{Parameter, Sequence};

const MAX_OSC_BYTES: usize = 8 * 1024;
const MAX_DCS_BYTES: usize = 64 * 1024;
const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;

/// An event borrows the parser's bounded scratch storage for the callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<'a> {
    Print(char),
    Execute(u8),
    Escape(Sequence<'a>),
    Csi(Sequence<'a>),
    Osc {
        payload: &'a [u8],
        terminator: StringTerminator,
    },
    Dcs {
        sequence: Sequence<'a>,
        payload: &'a [u8],
    },
}

/// OSC replies can preserve the framing chosen by the remote terminal peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StringTerminator {
    Bell,
    /// Seven-bit ST (ESC followed by a backslash).
    St,
}

#[derive(Clone, Copy, Default)]
enum State {
    #[default]
    Ground,
    Escape,
    EscapeIgnore,
    Header(HeaderKind, HeaderState),
    String(StringKind),
    StringEscape(StringKind),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeaderKind {
    Csi,
    Dcs,
}

#[derive(Clone, Copy)]
enum HeaderState {
    Entry,
    Parameter,
    Intermediate,
    Ignore,
}

#[derive(Clone, Copy)]
enum StringKind {
    Osc,
    Dcs(u8),
    Ignore,
}

/// A seven-bit VT parser for an incremental UTF-8 byte stream.
#[derive(Default)]
pub struct Parser {
    state: State,
    header: Header,
    payload: Vec<u8>,
    discard_payload: bool,
    utf8: Utf8,
}

impl Parser {
    /// Process remote bytes in stream order. Fragment boundaries carry no meaning.
    pub fn feed(&mut self, bytes: &[u8], mut emit: impl FnMut(Event<'_>)) {
        for &byte in bytes {
            self.advance(byte, &mut emit);
        }
    }

    /// Finish a disconnected stream and discard incomplete control sequences.
    pub fn finish(&mut self, mut emit: impl FnMut(Event<'_>)) {
        if self.utf8.len > 0 {
            emit(Event::Print(char::REPLACEMENT_CHARACTER));
            self.utf8.len = 0;
        }
        self.state = State::Ground;
        self.header.clear();
        self.payload.clear();
    }

    fn advance(&mut self, byte: u8, emit: &mut impl FnMut(Event<'_>)) {
        if self.utf8.len > 0 {
            if (0x80..=0xbf).contains(&byte) {
                if let Some(ch) = self.utf8.continue_with(byte) {
                    emit(Event::Print(ch));
                }
                return;
            }
            emit(Event::Print(char::REPLACEMENT_CHARACTER));
            self.utf8.len = 0;
        }

        if let State::StringEscape(kind) = self.state {
            if byte == b'\\' {
                self.end_string(kind, StringTerminator::St, emit);
                return;
            }
            // The preceding ESC introduces a new sequence. The old string was
            // unterminated, so it is discarded.
            self.begin_escape();
        }

        match self.state {
            State::String(kind) => self.advance_string(kind, byte, emit),
            State::StringEscape(_) => unreachable!(),
            _ if byte == ESC => self.begin_escape(),
            _ if matches!(byte, CAN | SUB) => {
                self.state = State::Ground;
                emit(Event::Execute(byte));
            }
            _ if (0x80..=0x9f).contains(&byte) => {
                // As in foot, raw eight-bit C1 controls are unsupported.
                self.state = State::Ground;
            }
            State::Ground => self.advance_ground(byte, emit),
            State::Escape => self.advance_escape(byte, emit),
            State::EscapeIgnore => match byte {
                0x00..=0x1f => emit(Event::Execute(byte)),
                0x30..=0x7e => self.state = State::Ground,
                _ => {}
            },
            State::Header(kind, stage) => self.advance_header(kind, stage, byte, emit),
        }
    }

    fn begin_escape(&mut self) {
        self.header.clear();
        self.payload.clear();
        self.discard_payload = false;
        self.state = State::Escape;
    }

    fn advance_ground(&mut self, byte: u8, emit: &mut impl FnMut(Event<'_>)) {
        match byte {
            0x00..=0x1f => emit(Event::Execute(byte)),
            0x20..=0x7e => emit(Event::Print(char::from(byte))),
            0xc2..=0xf4 => self.utf8.start(byte),
            0x7f => {}
            _ => emit(Event::Print(char::REPLACEMENT_CHARACTER)),
        }
    }

    fn advance_escape(&mut self, byte: u8, emit: &mut impl FnMut(Event<'_>)) {
        match byte {
            0x00..=0x1f => emit(Event::Execute(byte)),
            0x20..=0x2f => {
                if !self.header.collect_intermediate(byte) {
                    self.state = State::EscapeIgnore;
                }
            }
            0x30..=0x7e => {
                let sequence = self.header.sequence(byte);
                self.state = if sequence.intermediates.is_empty() {
                    match byte {
                        b'[' => State::Header(HeaderKind::Csi, HeaderState::Entry),
                        b'P' => State::Header(HeaderKind::Dcs, HeaderState::Entry),
                        b']' => State::String(StringKind::Osc),
                        b'X' | b'^' | b'_' => State::String(StringKind::Ignore),
                        _ => {
                            emit(Event::Escape(sequence));
                            State::Ground
                        }
                    }
                } else {
                    emit(Event::Escape(sequence));
                    State::Ground
                };
            }
            _ => {}
        }
    }

    fn advance_header(
        &mut self,
        kind: HeaderKind,
        stage: HeaderState,
        byte: u8,
        emit: &mut impl FnMut(Event<'_>),
    ) {
        use HeaderState::{Entry, Ignore, Intermediate, Parameter};

        let next = match (stage, byte) {
            (_, 0x00..=0x1f) => {
                if kind == HeaderKind::Csi {
                    emit(Event::Execute(byte));
                }
                return;
            }
            (Ignore, 0x40..=0x7e) => {
                self.state = if kind == HeaderKind::Dcs {
                    State::String(StringKind::Ignore)
                } else {
                    State::Ground
                };
                return;
            }
            (Ignore, _) => return,
            (_, 0x20..=0x2f) if self.header.collect_intermediate(byte) => Intermediate,
            (_, 0x20..=0x2f) => Ignore,
            (Entry | Parameter, b':') if kind == HeaderKind::Dcs => Ignore,
            (Entry | Parameter, 0x30..=0x3b) if self.header.push_parameter_byte(byte) => Parameter,
            (Entry, 0x3c..=0x3f) => {
                self.header.set_private(byte);
                Parameter
            }
            (_, 0x30..=0x3f) => Ignore,
            (_, 0x40..=0x7e) => {
                self.state = match kind {
                    HeaderKind::Csi => {
                        emit(Event::Csi(self.header.sequence(byte)));
                        State::Ground
                    }
                    HeaderKind::Dcs => State::String(StringKind::Dcs(byte)),
                };
                return;
            }
            _ => return,
        };
        self.state = State::Header(kind, next);
    }

    fn advance_string(&mut self, kind: StringKind, byte: u8, emit: &mut impl FnMut(Event<'_>)) {
        let max_bytes = match (kind, byte) {
            (StringKind::Osc, BEL) => {
                self.end_string(kind, StringTerminator::Bell, emit);
                return;
            }
            (_, ESC) => {
                self.state = State::StringEscape(kind);
                return;
            }
            (_, CAN | SUB) => {
                self.payload.clear();
                self.state = State::Ground;
                emit(Event::Execute(byte));
                return;
            }
            (StringKind::Osc, 0x20..=0xff) => MAX_OSC_BYTES,
            (StringKind::Dcs(_), 0x00..=0x7e) => MAX_DCS_BYTES,
            (StringKind::Dcs(_) | StringKind::Ignore, 0x80..=0x9f) => {
                self.payload.clear();
                self.state = State::Ground;
                return;
            }
            _ => return,
        };
        if self.discard_payload {
            return;
        }
        if self.payload.len() == max_bytes {
            self.payload.clear();
            self.discard_payload = true;
            return;
        }
        self.payload.push(byte);
    }

    fn end_string(
        &mut self,
        kind: StringKind,
        terminator: StringTerminator,
        emit: &mut impl FnMut(Event<'_>),
    ) {
        match kind {
            _ if self.discard_payload => {}
            StringKind::Osc => emit(Event::Osc {
                payload: &self.payload,
                terminator,
            }),
            StringKind::Dcs(final_byte) => emit(Event::Dcs {
                sequence: self.header.sequence(final_byte),
                payload: &self.payload,
            }),
            StringKind::Ignore => {}
        }
        self.payload.clear();
        self.state = State::Ground;
    }
}

#[derive(Default)]
struct Utf8 {
    bytes: [u8; 4],
    len: usize,
    expected: usize,
}

impl Utf8 {
    fn start(&mut self, byte: u8) {
        self.bytes[0] = byte;
        self.len = 1;
        self.expected = match byte {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            _ => 4,
        };
    }

    fn continue_with(&mut self, byte: u8) -> Option<char> {
        self.bytes[self.len] = byte;
        self.len += 1;
        if self.len < self.expected {
            return None;
        }
        self.len = 0;
        let ch = str::from_utf8(&self.bytes[..self.expected])
            .ok()
            .and_then(|text| text.chars().next())
            .unwrap_or(char::REPLACEMENT_CHARACTER);
        Some(ch)
    }
}

#[cfg(test)]
mod tests;
