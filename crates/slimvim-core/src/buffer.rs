use crate::{
    BufferId, BufferRevision, CoreError, DEFAULT_DELTA_RING_CAPACITY, Decoration, DecorationOp,
    DeltaRing, EditDelta, MappingBias, SelectionSet, StaleRevisionError, SyntaxEngine, TextChange,
    Transaction, TransactionReceipt, UndoStep, UndoTree, clamp_byte_to_char_boundary,
    line_col_utf8_to_utf8_byte, line_col_utf16_to_utf8_byte,
    utf16::{rope_line_content_byte_len, rope_line_content_char_len},
    utf8_byte_to_line_col_utf8, utf8_byte_to_line_col_utf16, utf8_byte_to_utf16_offset,
    utf16_offset_to_utf8_byte,
};
use ropey::Rope;
use slimvim_protocol::{BaseRevision, Uri};
use slimvim_syntax::{HighlightSpan, InputEdit, ParseReport, Point, SyntaxLanguage};

/// Synchronous shared document state owning text, revisions, undo tree,
/// anchored decorations, bounded edit-delta ring, and incremental syntax tree.
pub struct Buffer {
    id: BufferId,
    uri: Uri,
    rope: Rope,
    revision: BufferRevision,
    base_revision: Option<BaseRevision>,
    dirty: bool,
    undo_tree: UndoTree,
    decorations: Vec<Decoration>,
    delta_ring: DeltaRing,
    syntax: Option<SyntaxEngine>,
    default_syntax_step_limit: Option<usize>,
}

impl Buffer {
    #[must_use]
    pub fn new(id: BufferId, uri: Uri, text: &str) -> Self {
        Self {
            id,
            uri,
            rope: Rope::from_str(text),
            revision: BufferRevision(0),
            base_revision: None,
            dirty: false,
            undo_tree: UndoTree::new(),
            decorations: Vec::new(),
            delta_ring: DeltaRing::new(DEFAULT_DELTA_RING_CAPACITY),
            syntax: None,
            default_syntax_step_limit: None,
        }
    }

    #[must_use]
    pub fn with_base_revision(mut self, base_revision: Option<BaseRevision>) -> Self {
        self.base_revision = base_revision;
        self
    }

    #[must_use]
    pub const fn with_revision(mut self, revision: BufferRevision) -> Self {
        self.revision = revision;
        self
    }

    #[must_use]
    pub fn with_delta_capacity(mut self, capacity: usize) -> Self {
        self.delta_ring = DeltaRing::new(capacity);
        self
    }

    #[must_use]
    pub const fn with_syntax_step_limit(mut self, limit: Option<usize>) -> Self {
        self.default_syntax_step_limit = limit;
        self
    }

    pub fn with_language(mut self, language: Option<SyntaxLanguage>) -> Result<Self, CoreError> {
        self.set_language(language)?;
        Ok(self)
    }

    pub fn set_language(&mut self, language: Option<SyntaxLanguage>) -> Result<(), CoreError> {
        self.syntax = match language {
            Some(lang) => {
                let mut engine = SyntaxEngine::new(lang)?;
                engine.parse_full(&self.rope, self.default_syntax_step_limit)?;
                Some(engine)
            }
            None => None,
        };
        Ok(())
    }

    #[must_use]
    pub const fn id(&self) -> BufferId {
        self.id
    }

    #[must_use]
    pub const fn uri(&self) -> &Uri {
        &self.uri
    }

    pub fn set_uri(&mut self, uri: Uri) {
        self.uri = uri;
    }

    #[must_use]
    pub const fn rope(&self) -> &Rope {
        &self.rope
    }

    #[must_use]
    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    #[must_use]
    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    #[must_use]
    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    #[must_use]
    pub fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }

    /// Byte length of `line_idx` excluding a trailing `\n` or `\r\n`, or `None` if out of bounds.
    #[must_use]
    pub fn line_content_byte_len(&self, line_idx: usize) -> Option<usize> {
        self.rope.get_line(line_idx).map(rope_line_content_byte_len)
    }

    /// Character length of `line_idx` excluding a trailing `\n` or `\r\n`, or `None` if out of bounds.
    #[must_use]
    pub fn line_content_char_len(&self, line_idx: usize) -> Option<usize> {
        self.rope.get_line(line_idx).map(rope_line_content_char_len)
    }

    #[must_use]
    pub const fn revision(&self) -> BufferRevision {
        self.revision
    }

    #[must_use]
    pub const fn base_revision(&self) -> Option<&BaseRevision> {
        self.base_revision.as_ref()
    }

    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    #[must_use]
    pub const fn undo_tree(&self) -> &UndoTree {
        &self.undo_tree
    }

    #[must_use]
    pub fn decorations(&self) -> &[Decoration] {
        &self.decorations
    }

    #[must_use]
    pub const fn delta_ring(&self) -> &DeltaRing {
        &self.delta_ring
    }

    #[must_use]
    pub const fn syntax(&self) -> Option<&SyntaxEngine> {
        self.syntax.as_ref()
    }

    #[must_use]
    pub fn clamp_byte_to_char_boundary(&self, byte_offset: usize) -> usize {
        clamp_byte_to_char_boundary(&self.rope, byte_offset)
    }

    #[must_use]
    pub fn utf8_byte_to_utf16(&self, byte_offset: usize) -> usize {
        utf8_byte_to_utf16_offset(&self.rope, byte_offset)
    }

    #[must_use]
    pub fn utf16_to_utf8_byte(&self, utf16_offset: usize) -> usize {
        utf16_offset_to_utf8_byte(&self.rope, utf16_offset)
    }

    #[must_use]
    pub fn utf8_byte_to_line_col_utf16(&self, byte_offset: usize) -> (usize, usize) {
        utf8_byte_to_line_col_utf16(&self.rope, byte_offset)
    }

    #[must_use]
    pub fn line_col_utf16_to_utf8_byte(&self, line: usize, utf16_col: usize) -> usize {
        line_col_utf16_to_utf8_byte(&self.rope, line, utf16_col)
    }

    #[must_use]
    pub fn utf8_byte_to_line_col_utf8(&self, byte_offset: usize) -> (usize, usize) {
        utf8_byte_to_line_col_utf8(&self.rope, byte_offset)
    }

    #[must_use]
    pub fn line_col_utf8_to_utf8_byte(&self, line: usize, utf8_col: usize) -> usize {
        line_col_utf8_to_utf8_byte(&self.rope, line, utf8_col)
    }

    pub fn map_byte_from_revision(
        &self,
        from_rev: BufferRevision,
        byte_offset: usize,
        bias: MappingBias,
    ) -> Result<usize, StaleRevisionError> {
        self.delta_ring
            .map_byte_from(from_rev, self.revision, byte_offset, bias)
            .map(|b| clamp_byte_to_char_boundary(&self.rope, b))
    }

    pub fn map_range_from_revision(
        &self,
        from_rev: BufferRevision,
        start_byte: usize,
        end_byte: usize,
        start_bias: MappingBias,
        end_bias: MappingBias,
    ) -> Result<(usize, usize), StaleRevisionError> {
        let (s, e) = self.delta_ring.map_range_from(
            from_rev,
            self.revision,
            start_byte,
            end_byte,
            start_bias,
            end_bias,
        )?;
        let cs = clamp_byte_to_char_boundary(&self.rope, s);
        let ce = clamp_byte_to_char_boundary(&self.rope, e).max(cs);
        Ok((cs, ce))
    }

    pub fn resume_syntax_parse(
        &mut self,
        max_steps: Option<usize>,
    ) -> Result<Option<ParseReport>, CoreError> {
        let Some(engine) = self.syntax.as_mut() else {
            return Ok(None);
        };
        let report = engine.resume_parse(&self.rope, max_steps)?;
        Ok(Some(report))
    }

    pub fn highlight_viewport(
        &self,
        start_line: usize,
        end_line_exclusive: usize,
    ) -> Result<Vec<HighlightSpan>, CoreError> {
        let Some(engine) = self.syntax.as_ref() else {
            return Ok(Vec::new());
        };
        Ok(engine.highlight_viewport(&self.rope, start_line, end_line_exclusive)?)
    }

    /// Commit an atomic `Transaction` to this `Buffer`.
    pub fn apply_transaction(&mut self, tx: &Transaction) -> Result<TransactionReceipt, CoreError> {
        self.apply_transaction_with_selections(tx, None)
    }

    pub(crate) fn apply_transaction_with_selections(
        &mut self,
        tx: &Transaction,
        selections_before: Option<SelectionSet>,
    ) -> Result<TransactionReceipt, CoreError> {
        if tx.target_buffer != self.id {
            return Err(CoreError::BufferMismatch {
                expected: self.id,
                actual: tx.target_buffer,
            });
        }

        let sorted_changes = self.validate_and_sort_changes(&tx.changes)?;
        let text_changed = !sorted_changes.is_empty();
        let from_rev = self.revision;

        let metadata_changed = !tx.decoration_ops.is_empty()
            || tx.base_revision_update.is_some()
            || tx.mark_dirty.is_some();

        let to_rev = if text_changed || metadata_changed {
            from_rev.next()
        } else {
            from_rev
        };

        let mut syntax_report = None;
        let delta = if text_changed {
            let inverse_changes = self.build_inverse_changes(&sorted_changes);
            let input_edits = self.apply_changes_descending(&sorted_changes);
            let delta = EditDelta::from_sorted_changes(from_rev, to_rev, &sorted_changes);

            let new_len = self.rope.len_bytes();
            for dec in &mut self.decorations {
                dec.shift_by_delta(&delta, new_len);
            }

            if tx.record_undo {
                self.undo_tree.record(
                    tx.origin.clone(),
                    sorted_changes,
                    inverse_changes,
                    selections_before,
                    tx.selection_update.clone(),
                );
            }

            if let Some(engine) = self.syntax.as_mut() {
                let limit = tx
                    .syntax_step_limit
                    .unwrap_or(self.default_syntax_step_limit);
                syntax_report = Some(engine.apply_edits_and_parse(&input_edits, &self.rope, limit)?);
            }

            self.dirty = tx.mark_dirty.unwrap_or(true);
            delta
        } else {
            if let Some(dirty) = tx.mark_dirty {
                self.dirty = dirty;
            }
            EditDelta::empty(from_rev, to_rev)
        };

        if to_rev != from_rev {
            self.delta_ring.push(to_rev, delta.clone());
            self.revision = to_rev;
        }

        if let Some(base_update) = &tx.base_revision_update {
            self.base_revision = base_update.clone();
        }

        self.apply_decoration_ops(&tx.decoration_ops);

        Ok(TransactionReceipt {
            buffer_id: self.id,
            from_rev,
            to_rev,
            delta,
            text_changed,
            selections_after: tx.selection_update.clone(),
            syntax_report,
        })
    }

    pub fn undo(&mut self) -> Result<Option<TransactionReceipt>, CoreError> {
        let Some(step) = self.undo_tree.undo() else {
            return Ok(None);
        };
        self.apply_undo_step(step).map(Some)
    }

    pub fn redo(&mut self) -> Result<Option<TransactionReceipt>, CoreError> {
        let Some(step) = self.undo_tree.redo() else {
            return Ok(None);
        };
        self.apply_undo_step(step).map(Some)
    }

    pub fn redo_branch(&mut self, branch_index: usize) -> Result<Option<TransactionReceipt>, CoreError> {
        let Some(step) = self.undo_tree.redo_branch(branch_index) else {
            return Ok(None);
        };
        self.apply_undo_step(step).map(Some)
    }

    fn apply_undo_step(&mut self, step: UndoStep) -> Result<TransactionReceipt, CoreError> {
        let mut builder = Transaction::builder(self.id)
            .origin(step.origin)
            .changes(step.changes)
            .record_undo(false);
        if let Some(sel) = step.selections {
            builder = builder.set_selections(sel);
        }
        let tx = builder.build();
        self.apply_transaction_with_selections(&tx, None)
    }

    fn validate_and_sort_changes(&self, changes: &[TextChange]) -> Result<Vec<TextChange>, CoreError> {
        let len = self.rope.len_bytes();
        let mut sorted = changes.to_vec();
        sorted.sort_by_key(|c| (c.start_byte, c.old_end_byte));

        let mut prev_end = 0usize;
        for (idx, change) in sorted.iter().enumerate() {
            if change.start_byte > change.old_end_byte || change.old_end_byte > len {
                return Err(CoreError::InvalidRange {
                    start: change.start_byte,
                    end: change.old_end_byte,
                    len,
                });
            }
            if !is_char_boundary(&self.rope, change.start_byte)
                || !is_char_boundary(&self.rope, change.old_end_byte)
            {
                return Err(CoreError::NonCharBoundary {
                    start: change.start_byte,
                    end: change.old_end_byte,
                });
            }
            if idx > 0 && change.start_byte < prev_end {
                return Err(CoreError::OverlappingEdits);
            }
            prev_end = change.old_end_byte;
        }
        Ok(sorted)
    }

    fn build_inverse_changes(&self, sorted_changes: &[TextChange]) -> Vec<TextChange> {
        let mut inverse = Vec::with_capacity(sorted_changes.len());
        let mut shift: isize = 0;

        for change in sorted_changes {
            let start_char = self.rope.byte_to_char(change.start_byte);
            let end_char = self.rope.byte_to_char(change.old_end_byte);
            let old_text = self.rope.slice(start_char..end_char).to_string();

            let new_start = crate::delta::apply_signed_shift(change.start_byte, shift);
            let new_end = new_start.saturating_add(change.inserted_text.len());
            inverse.push(TextChange {
                start_byte: new_start,
                old_end_byte: new_end,
                inserted_text: old_text,
            });

            let old_len = change.old_end_byte.saturating_sub(change.start_byte) as isize;
            let new_len = change.inserted_text.len() as isize;
            shift = shift.saturating_add(new_len.saturating_sub(old_len));
        }

        inverse
    }

    fn apply_changes_descending(&mut self, sorted_changes: &[TextChange]) -> Vec<InputEdit> {
        let mut edits = Vec::with_capacity(sorted_changes.len());
        for change in sorted_changes.iter().rev() {
            let start_position = byte_to_point(&self.rope, change.start_byte);
            let old_end_position = byte_to_point(&self.rope, change.old_end_byte);

            let start_char = self.rope.byte_to_char(change.start_byte);
            let end_char = self.rope.byte_to_char(change.old_end_byte);
            if start_char < end_char {
                self.rope.remove(start_char..end_char);
            }
            if !change.inserted_text.is_empty() {
                self.rope.insert(start_char, &change.inserted_text);
            }

            let new_end_byte = change.start_byte.saturating_add(change.inserted_text.len());
            let new_end_position = byte_to_point(&self.rope, new_end_byte);

            edits.push(InputEdit {
                start_byte: change.start_byte,
                old_end_byte: change.old_end_byte,
                new_end_byte,
                start_position,
                old_end_position,
                new_end_position,
            });
        }
        edits
    }

    fn apply_decoration_ops(&mut self, ops: &[DecorationOp]) {
        let max_len = self.rope.len_bytes();
        for op in ops {
            match op {
                DecorationOp::Add(dec) => {
                    let mut clamped = dec.clone();
                    clamped.start_byte = clamp_byte_to_char_boundary(&self.rope, clamped.start_byte);
                    clamped.end_byte = clamp_byte_to_char_boundary(&self.rope, clamped.end_byte)
                        .min(max_len)
                        .max(clamped.start_byte);
                    self.decorations.retain(|existing| existing.id != clamped.id);
                    self.decorations.push(clamped);
                }
                DecorationOp::Remove(id) => {
                    self.decorations.retain(|existing| existing.id != *id);
                }
                DecorationOp::ClearNamespace(ns) => {
                    self.decorations.retain(|existing| existing.namespace != *ns);
                }
                DecorationOp::ClearAll => {
                    self.decorations.clear();
                }
            }
        }
    }
}

fn is_char_boundary(rope: &Rope, byte_offset: usize) -> bool {
    if byte_offset > rope.len_bytes() {
        return false;
    }
    let ch = rope.byte_to_char(byte_offset);
    rope.char_to_byte(ch) == byte_offset
}

fn byte_to_point(rope: &Rope, byte_offset: usize) -> Point {
    let (row, col) = utf8_byte_to_line_col_utf8(rope, byte_offset);
    Point::new(row, col)
}
