//! User-selected terminal font and logical font size.

use std::ops::RangeInclusive;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TerminalFont {
    #[default]
    JetBrainsMono,
    Hack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FontProfile {
    pub family: TerminalFont,
    pub size: u8,
}

impl FontProfile {
    pub const SIZE_RANGE: RangeInclusive<u8> = 10..=32;
}

impl Default for FontProfile {
    fn default() -> Self {
        Self {
            family: TerminalFont::default(),
            size: 16,
        }
    }
}
