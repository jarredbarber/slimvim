use crate::{
    BufferId, BufferRevision, Decoration, DecorationOp, EditDelta, EditOrigin, SelectionSet,
    TextChange, ViewId, Viewport,
};
use serde::{Deserialize, Serialize};
use slimvim_protocol::BaseRevision;
use slimvim_syntax::ParseReport;

/// Optional view scroll/dimension update bundled into a `Transaction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewportUpdate {
    pub viewport: Viewport,
}

/// Atomic mutation payload applied to a `Buffer` and optionally a target `ViewState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transaction {
    pub target_buffer: BufferId,
    pub target_view: Option<ViewId>,
    pub origin: EditOrigin,
    pub changes: Vec<TextChange>,
    pub selection_update: Option<SelectionSet>,
    pub viewport_update: Option<Viewport>,
    pub decoration_ops: Vec<DecorationOp>,
    pub record_undo: bool,
    pub mark_dirty: Option<bool>,
    pub base_revision_update: Option<Option<BaseRevision>>,
    pub syntax_step_limit: Option<Option<usize>>,
}

impl Transaction {
    #[must_use]
    pub fn builder(target_buffer: BufferId) -> TransactionBuilder {
        TransactionBuilder::new(target_buffer)
    }
}

/// Ergonomic builder for constructing atomic `Transaction`s.
#[derive(Debug, Clone)]
pub struct TransactionBuilder {
    tx: Transaction,
}

impl TransactionBuilder {
    #[must_use]
    pub fn new(target_buffer: BufferId) -> Self {
        Self {
            tx: Transaction {
                target_buffer,
                target_view: None,
                origin: EditOrigin::User,
                changes: Vec::new(),
                selection_update: None,
                viewport_update: None,
                decoration_ops: Vec::new(),
                record_undo: true,
                mark_dirty: None,
                base_revision_update: None,
                syntax_step_limit: None,
            },
        }
    }

    #[must_use]
    pub const fn target_view(mut self, view_id: ViewId) -> Self {
        self.tx.target_view = Some(view_id);
        self
    }

    #[must_use]
    pub fn origin(mut self, origin: EditOrigin) -> Self {
        self.tx.origin = origin;
        self
    }

    #[must_use]
    pub fn replace(
        mut self,
        start_byte: usize,
        old_end_byte: usize,
        inserted_text: impl Into<String>,
    ) -> Self {
        self.tx
            .changes
            .push(TextChange::new(start_byte, old_end_byte, inserted_text));
        self
    }

    #[must_use]
    pub fn changes(mut self, changes: Vec<TextChange>) -> Self {
        self.tx.changes = changes;
        self
    }

    #[must_use]
    pub fn set_selections(mut self, selections: SelectionSet) -> Self {
        self.tx.selection_update = Some(selections);
        self
    }

    #[must_use]
    pub const fn viewport(mut self, viewport: Viewport) -> Self {
        self.tx.viewport_update = Some(viewport);
        self
    }

    #[must_use]
    pub fn add_decoration(mut self, decoration: Decoration) -> Self {
        self.tx.decoration_ops.push(DecorationOp::Add(decoration));
        self
    }

    #[must_use]
    pub fn decoration_op(mut self, op: DecorationOp) -> Self {
        self.tx.decoration_ops.push(op);
        self
    }

    #[must_use]
    pub const fn record_undo(mut self, record: bool) -> Self {
        self.tx.record_undo = record;
        self
    }

    #[must_use]
    pub const fn mark_dirty(mut self, dirty: bool) -> Self {
        self.tx.mark_dirty = Some(dirty);
        self
    }

    #[must_use]
    pub fn base_revision(mut self, rev: Option<BaseRevision>) -> Self {
        self.tx.base_revision_update = Some(rev);
        self
    }

    #[must_use]
    pub const fn syntax_step_limit(mut self, limit: Option<usize>) -> Self {
        self.tx.syntax_step_limit = Some(limit);
        self
    }

    #[must_use]
    pub fn build(self) -> Transaction {
        self.tx
    }
}

/// Receipt produced when a `Transaction` is committed to a `Buffer` (and `Workspace`).
#[derive(Debug, Clone)]
pub struct TransactionReceipt {
    pub from_rev: BufferRevision,
    pub to_rev: BufferRevision,
    pub delta: EditDelta,
    pub text_changed: bool,
    pub selections_after: Option<SelectionSet>,
    pub syntax_report: Option<ParseReport>,
}
