//! VT100 character set designation and invocation for the GL range.

#[derive(Clone, Copy, Default)]
pub(super) enum Register {
    #[default]
    G0,
    G1,
    G2,
    G3,
}

#[derive(Clone, Copy, Default)]
enum Charset {
    #[default]
    Ascii,
    DecSpecialGraphics,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Charsets {
    designations: [Charset; 4],
    locked: Register,
    single_shift: Option<Register>,
}

impl Charsets {
    pub(super) fn designate(&mut self, intermediate: u8, final_byte: u8) {
        let slot = match intermediate {
            b'(' => Register::G0,
            b')' => Register::G1,
            b'*' => Register::G2,
            b'+' => Register::G3,
            _ => return,
        };
        self.designations[slot as usize] = match final_byte {
            b'B' => Charset::Ascii,
            b'0' => Charset::DecSpecialGraphics,
            _ => return,
        };
    }

    pub(super) fn lock(&mut self, slot: Register) {
        self.locked = slot;
        self.single_shift = None;
    }

    pub(super) fn shift_once(&mut self, slot: Register) {
        self.single_shift = Some(slot);
    }

    pub(super) fn translate(&mut self, ch: char) -> char {
        if !ch.is_ascii() {
            return ch;
        }

        let slot = self.single_shift.take().unwrap_or(self.locked);
        if matches!(
            self.designations[slot as usize],
            Charset::DecSpecialGraphics
        ) && ('`'..='~').contains(&ch)
        {
            DEC_SPECIAL_GRAPHICS[ch as usize - '`' as usize]
        } else {
            ch
        }
    }
}

// The VT100 line-drawing repertoire in foot 1.28.0 terminal.c, term_print.
const DEC_SPECIAL_GRAPHICS: [char; 31] = [
    '◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└', '┼', '⎺', '⎻', '─', '⎼',
    '⎽', '├', '┤', '┴', '┬', '│', '≤', '≥', 'π', '≠', '£', '·',
];
