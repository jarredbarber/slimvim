#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

//! Synchronous, single-threaded, browser-free editing engine for `slimvim`.

pub mod buffer;
pub mod decoration;
pub mod delta;
pub mod ids;
pub mod intent;
pub mod syntax;
pub mod transaction;
pub mod undo;
pub mod utf16;
pub mod view;
pub mod wal;
pub mod workspace;

pub use buffer::Buffer;
pub use decoration::{Decoration, DecorationKind, DecorationOp};
pub use delta::{
    DEFAULT_DELTA_RING_CAPACITY, DeltaRing, EditDelta, TextChange, TextSpanChange,
    apply_signed_shift,
};
pub use ids::{
    BufferId, BufferRevision, CoreError, DecorationId, EditOrigin, MappingBias,
    StaleRevisionError, TabId, ViewId,
};
pub use intent::{
    ByteRange, DeleteDirection, EditIntent, KeyChord, KeyCode, KeyModifiers, TextIntent,
};
pub use syntax::SyntaxEngine;
pub use transaction::{Transaction, TransactionBuilder, TransactionReceipt};
pub use undo::{UndoStep, UndoTree};
pub use utf16::{
    clamp_byte_to_char_boundary, diff_utf8_strings, line_col_utf8_to_utf8_byte,
    line_col_utf16_to_utf8_byte, line_content_col_utf16_to_utf8_byte, line_content_utf16_len,
    next_char_byte, prev_char_byte, rope_line_content_byte_len, str_utf8_to_utf16,
    str_utf16_to_utf8, utf8_byte_to_line_col_utf8, utf8_byte_to_line_col_utf16,
    utf8_byte_to_utf16_offset, utf16_offset_to_utf8_byte,
};
pub use view::{
    FoldRange, Selection, SelectionSet, ViewState, Viewport, VirtualLine, VisualProjection,
    VisualRow,
};
pub use workspace::{
    BufferSessionState, SplitDirection, SplitNode, TabPage, ViewSessionState, Workspace,
    WorkspaceSession,
};
