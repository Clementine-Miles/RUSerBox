/// Cursor geometry selected by the remote terminal application.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Bar,
}

/// The cursor shape and requested blinking behavior for a render snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CursorStyle {
    pub shape: CursorShape,
    pub blink: bool,
}

impl CursorStyle {
    pub(super) fn from_parameter(value: usize) -> Option<Self> {
        let shape = match value {
            0..=2 => CursorShape::Block,
            3 | 4 => CursorShape::Underline,
            5 | 6 => CursorShape::Bar,
            _ => return None,
        };
        Some(Self {
            shape,
            blink: value % 2 == 1,
        })
    }

    pub(super) fn parameter(self) -> u8 {
        let steady = match self.shape {
            CursorShape::Block => 2,
            CursorShape::Underline => 4,
            CursorShape::Bar => 6,
        };
        steady - u8::from(self.blink)
    }
}
