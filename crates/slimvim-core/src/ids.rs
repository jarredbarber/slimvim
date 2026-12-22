use serde::{Deserialize, Serialize};
use slimvim_protocol::Uri;
use thiserror::Error;

/// Unique identifier for an open `Buffer` inside a `Workspace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BufferId(pub u64);

/// Unique identifier for a `ViewState` split window inside a `Workspace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ViewId(pub u64);

/// Unique identifier for a `TabPage` inside a `Workspace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TabId(pub u64);

/// Unique identifier for an anchored `Decoration` inside a `Buffer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DecorationId(pub u64);

/// Monotonically increasing revision number for a `Buffer`.
/// Increments on every committed `Transaction` (including undo and redo).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BufferRevision(pub u64);

impl BufferRevision {
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Client attribution for an edit or transaction in `UndoTree`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum EditOrigin {
    #[default]
    User,
    Plugin(String),
    Lsp,
    System,
}

/// Direction a point moves when text is inserted directly at that offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MappingBias {
    Left,
    Right,
}

/// Rejection returned when mapping a position from an unsupported `BufferRevision`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StaleRevisionError {
    #[error(
        "revision {requested:?} is older than delta ring floor {oldest_available:?} (current: {current:?})"
    )]
    Stale {
        requested: BufferRevision,
        oldest_available: BufferRevision,
        current: BufferRevision,
    },
    #[error("revision {requested:?} is ahead of current revision {current:?}")]
    Future {
        requested: BufferRevision,
        current: BufferRevision,
    },
}

/// Errors returned by `slimvim-core` operations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CoreError {
    #[error("buffer {0:?} not found")]
    BufferNotFound(BufferId),
    #[error("view {0:?} not found")]
    ViewNotFound(ViewId),
    #[error("syntax error: {0}")]
    Syntax(#[from] slimvim_syntax::SyntaxError),
    #[error("invalid edit range {start}..{end} for buffer byte length {len}")]
    InvalidRange {
        start: usize,
        end: usize,
        len: usize,
    },
    #[error("edit range {start}..{end} does not fall on UTF-8 char boundaries")]
    NonCharBoundary { start: usize, end: usize },
    #[error("transaction contains overlapping text changes")]
    OverlappingEdits,
    #[error("target buffer mismatch: expected {expected:?}, got {actual:?}")]
    BufferMismatch {
        expected: BufferId,
        actual: BufferId,
    },
    #[error("view {view_id:?} belongs to buffer {view_buffer:?}, expected {target_buffer:?}")]
    ViewBufferMismatch {
        view_id: ViewId,
        view_buffer: BufferId,
        target_buffer: BufferId,
    },
    #[error(transparent)]
    StaleRevision(#[from] StaleRevisionError),
    #[error("cannot close the last remaining view")]
    CannotCloseLastView,
    #[error("tab {0:?} not found")]
    TabNotFound(TabId),
    #[error("tab index {index} out of bounds for {len} tabs")]
    TabIndexOutOfBounds { index: usize, len: usize },
    #[error("cannot close the last remaining tab")]
    CannotCloseLastTab,
    #[error("URI is already open in another buffer: {0}")]
    UriAlreadyOpen(Uri),
}
