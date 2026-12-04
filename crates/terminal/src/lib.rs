//! Platform-independent VT processing for ordered remote terminal streams.

#![forbid(unsafe_code)]

pub mod parser;

mod input;
mod rendition;
mod screen;
mod terminal;

pub use input::{
    Key, KeypadKey, Modifiers, MouseAction, MouseButton, MouseEvent, MouseTracking, PasteTooLarge,
    WheelDirection,
};
pub use rendition::{Color, Rendition, Underline};
pub use screen::text::{
    GridPoint, MAX_SEARCH_BYTES, SearchResults, SearchTooLong, SelectionError, TextRange,
};
pub use screen::{Cell, Cursor, Dimensions, Screen};
pub use terminal::{CursorShape, CursorStyle, Modes, SSH_TERM, Terminal, TerminalEvent};
