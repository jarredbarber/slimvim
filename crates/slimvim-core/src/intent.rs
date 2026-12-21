use crate::Selection;
use serde::{Deserialize, Serialize};

/// Normalized physical keyboard key representation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KeyCode {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Delete,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    F(u8),
}

/// Keyboard modifier flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct KeyModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

/// Normalized keyboard chord emitted by `WebGL2View` or native views.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyChord {
    pub key: KeyCode,
    pub modifiers: KeyModifiers,
}

/// Inclusive-exclusive UTF-8 byte range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ByteRange {
    pub start: usize,
    pub end: usize,
}

/// Direction for semantic deletion intents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeleteDirection {
    Backward,
    Forward,
    Range,
}

/// Semantic text intents produced by touch/IME (`DomTouchView`) or command layers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextIntent {
    Insert {
        text: String,
    },
    Delete {
        range: Option<ByteRange>,
        direction: DeleteDirection,
    },
    ReplaceRange {
        start_byte: usize,
        end_byte: usize,
        text: String,
    },
    ReplaceRangeUtf16 {
        start_utf16: usize,
        end_utf16: usize,
        text: String,
    },
    SetSelections {
        selections: Vec<Selection>,
        primary_index: usize,
    },
    CompositionCommit {
        start_byte: usize,
        end_byte: usize,
        text: String,
    },
    Undo,
    Redo,
}

/// Normalized input events routed from views to plugins/core.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EditIntent {
    KeyChord(KeyChord),
    Text(TextIntent),
    Command { name: String, args: Vec<String> },
}
