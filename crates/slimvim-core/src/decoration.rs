use crate::{DecorationId, EditDelta, MappingBias};
use serde::{Deserialize, Serialize};

/// Semantic category for an anchored buffer decoration.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DecorationKind {
    Diagnostic,
    Search,
    Highlight,
    Bookmark,
    Custom(String),
}

/// Anchored byte-range decoration maintained across buffer edits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decoration {
    pub id: DecorationId,
    pub namespace: String,
    pub kind: DecorationKind,
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_bias: MappingBias,
    pub end_bias: MappingBias,
    pub label: Option<String>,
    pub style_token: Option<String>,
}

impl Decoration {
    pub fn shift_by_delta(&mut self, delta: &EditDelta, max_len: usize) {
        let (start, end) = delta.map_range(
            self.start_byte,
            self.end_byte,
            self.start_bias,
            self.end_bias,
        );
        self.start_byte = start.min(max_len);
        self.end_byte = end.min(max_len).max(self.start_byte);
    }
}

/// Decoration mutation bundled into an atomic `Transaction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecorationOp {
    Add(Decoration),
    Remove(DecorationId),
    ClearNamespace(String),
    ClearAll,
}
