use crate::{
    Buffer, BufferId, EditDelta, MappingBias, ViewId, clamp_byte_to_char_boundary,
    utf16::rope_line_content_byte_len,
};
use serde::{Deserialize, Serialize};

/// Directed byte selection range (`anchor` -> `head` cursor).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
    pub goal_column: Option<usize>,
}

impl Selection {
    #[must_use]
    pub const fn cursor(byte_offset: usize) -> Self {
        Self {
            anchor: byte_offset,
            head: byte_offset,
            goal_column: None,
        }
    }

    #[must_use]
    pub const fn new(anchor: usize, head: usize) -> Self {
        Self {
            anchor,
            head,
            goal_column: None,
        }
    }

    #[must_use]
    pub fn start(self) -> usize {
        self.anchor.min(self.head)
    }

    #[must_use]
    pub fn end(self) -> usize {
        self.anchor.max(self.head)
    }

    #[must_use]
    pub const fn is_collapsed(self) -> bool {
        self.anchor == self.head
    }

    #[must_use]
    pub fn len_bytes(self) -> usize {
        self.end().saturating_sub(self.start())
    }

    #[must_use]
    pub fn clamp(self, max_bytes: usize) -> Self {
        Self {
            anchor: self.anchor.min(max_bytes),
            head: self.head.min(max_bytes),
            goal_column: self.goal_column,
        }
    }

    #[must_use]
    pub fn map_forward(self, delta: &EditDelta, bias: MappingBias) -> Self {
        Self {
            anchor: delta.map_byte(self.anchor, bias),
            head: delta.map_byte(self.head, bias),
            goal_column: self.goal_column,
        }
    }
}

/// Non-empty set of multi-cursor `Selection`s with a designated primary cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionSet {
    selections: Vec<Selection>,
    primary_index: usize,
}

impl Default for SelectionSet {
    fn default() -> Self {
        Self::single(Selection::cursor(0))
    }
}

impl SelectionSet {
    #[must_use]
    pub fn single(selection: Selection) -> Self {
        Self {
            selections: vec![selection],
            primary_index: 0,
        }
    }

    #[must_use]
    pub fn from_vec(selections: Vec<Selection>, primary_index: usize) -> Self {
        if selections.is_empty() {
            return Self::default();
        }
        let mut set = Self {
            selections,
            primary_index,
        };
        set.normalize();
        set
    }

    #[must_use]
    pub fn selections(&self) -> &[Selection] {
        &self.selections
    }

    #[must_use]
    pub const fn primary_index(&self) -> usize {
        self.primary_index
    }

    #[must_use]
    pub fn primary(&self) -> Selection {
        self.selections
            .get(self.primary_index)
            .copied()
            .or_else(|| self.selections.first().copied())
            .unwrap_or(Selection::cursor(0))
    }

    pub fn push(&mut self, selection: Selection) {
        self.selections.push(selection);
        self.primary_index = self.selections.len().saturating_sub(1);
        self.normalize();
    }

    pub fn clamp_to_buffer(&mut self, buffer: &Buffer) {
        self.clamp_to_rope(buffer.rope());
    }

    pub fn clamp_to_rope(&mut self, rope: &ropey::Rope) {
        for sel in &mut self.selections {
            sel.anchor = clamp_byte_to_char_boundary(rope, sel.anchor);
            sel.head = clamp_byte_to_char_boundary(rope, sel.head);
        }
        self.normalize();
    }

    /// Extract non-empty selected UTF-8 text segments across all selections in order.
    #[must_use]
    pub fn extract_segments(&self, buffer: &Buffer) -> Vec<String> {
        let rope = buffer.rope();
        let mut segments = Vec::new();
        for sel in &self.selections {
            let start = clamp_byte_to_char_boundary(rope, sel.start());
            let end = clamp_byte_to_char_boundary(rope, sel.end()).max(start);
            if start < end {
                let s_char = rope.byte_to_char(start);
                let e_char = rope.byte_to_char(end);
                segments.push(rope.slice(s_char..e_char).to_string());
            }
        }
        segments
    }

    pub fn map_forward(&mut self, delta: &EditDelta, bias: MappingBias, buffer: &Buffer) {
        for sel in &mut self.selections {
            *sel = sel.map_forward(delta, bias);
        }
        self.clamp_to_buffer(buffer);
    }

    fn normalize(&mut self) {
        if self.selections.is_empty() {
            self.selections.push(Selection::cursor(0));
            self.primary_index = 0;
            return;
        }
        let primary_sel = self.primary();
        self.selections
            .sort_by_key(|sel| (sel.start(), sel.end()));

        let mut merged: Vec<Selection> = Vec::with_capacity(self.selections.len());
        let mut new_primary = 0usize;

        for sel in self.selections.iter().copied() {
            let is_primary = sel == primary_sel;
            if let Some(last) = merged.last_mut() {
                let overlaps = if last.is_collapsed() && sel.is_collapsed() {
                    last.head == sel.head
                } else {
                    sel.start() < last.end()
                        || (sel.start() == last.end()
                            && !last.is_collapsed()
                            && !sel.is_collapsed())
                };
                if overlaps {
                    let forward = last.head >= last.anchor && sel.head >= sel.anchor;
                    let start = last.start().min(sel.start());
                    let end = last.end().max(sel.end());
                    *last = if forward {
                        Selection::new(start, end)
                    } else {
                        Selection::new(end, start)
                    };
                    if is_primary {
                        new_primary = merged.len().saturating_sub(1);
                    }
                    continue;
                }
            }
            if is_primary {
                new_primary = merged.len();
            }
            merged.push(sel);
        }

        self.selections = merged;
        self.primary_index = new_primary.min(self.selections.len().saturating_sub(1));
    }
}

/// Logical line fold range (`start_line + 1..=end_line` hidden under `start_line`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldRange {
    pub start_line: usize,
    pub end_line: usize,
    pub placeholder: Option<String>,
}

/// Per-view viewport dimensions and wrap configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewport {
    pub scroll_line: usize,
    pub scroll_col: usize,
    pub width_cols: usize,
    pub height_rows: usize,
    pub soft_wrap: bool,
    #[serde(default)]
    pub scrolloff: usize,
    #[serde(default)]
    pub relativenumber: bool,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            scroll_line: 0,
            scroll_col: 0,
            width_cols: 80,
            height_rows: 24,
            soft_wrap: false,
            scrolloff: 0,
            relativenumber: false,
        }
    }
}

/// Virtual line annotation anchored after a logical line (diagnostics, blame, hints).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualLine {
    pub after_logical_line: usize,
    pub text: String,
    pub style_token: Option<String>,
}

/// One projected visual row inside the visible viewport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualRow {
    pub visual_row: usize,
    pub logical_line: usize,
    pub wrap_index: usize,
    pub byte_start: usize,
    pub byte_end: usize,
    pub is_folded_summary: bool,
    pub folded_line_count: usize,
    pub virtual_line: Option<VirtualLine>,
}

/// Viewport-bounded logical-to-visual projection output.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VisualProjection {
    pub rows: Vec<VisualRow>,
}

impl VisualProjection {
    /// Map `(logical_line, byte_col_in_line)` within the projected viewport to `(visual_row, char_col)`.
    #[must_use]
    pub fn logical_to_visual(
        &self,
        buffer: &Buffer,
        logical_line: usize,
        byte_col: usize,
    ) -> Option<(usize, usize)> {
        let rope = buffer.rope();
        let line_slice = rope.get_line(logical_line)?;
        let line_start_byte = rope.line_to_byte(logical_line);
        let line_end_byte = line_start_byte.saturating_add(rope_line_content_byte_len(line_slice));
        let target_byte = line_start_byte.saturating_add(byte_col);
        let len_bytes = rope.len_bytes();

        for (idx, row) in self.rows.iter().enumerate() {
            if row.virtual_line.is_some() || row.logical_line != logical_line {
                continue;
            }
            if row.byte_start > len_bytes {
                continue;
            }
            let row_start = row.byte_start;
            let row_end = row.byte_end.min(len_bytes).max(row_start);
            let has_next_segment = self.rows.get(idx + 1..).is_some_and(|rest| {
                rest.iter().any(|r| {
                    r.virtual_line.is_none()
                        && r.logical_line == logical_line
                        && r.byte_start <= len_bytes
                })
            });
            let is_final_segment = !has_next_segment && row_end >= line_end_byte;
            let in_row = if is_final_segment {
                target_byte >= row_start && target_byte <= row_end
            } else {
                target_byte >= row_start && target_byte < row_end
            };
            if in_row {
                let start_char = rope.byte_to_char(row_start);
                let target_char = rope.byte_to_char(target_byte.min(len_bytes));
                return Some((row.visual_row, target_char.saturating_sub(start_char)));
            }
        }
        None
    }

    /// Map `(visual_row, char_col)` in the projected viewport back to `(logical_line, byte_col_in_line)`.
    #[must_use]
    pub fn visual_to_logical(
        &self,
        buffer: &Buffer,
        visual_row: usize,
        visual_col: usize,
    ) -> Option<(usize, usize)> {
        let row = self.rows.get(visual_row)?;
        let rope = buffer.rope();
        let _line = rope.get_line(row.logical_line)?;
        if row.virtual_line.is_some() {
            return Some((row.logical_line, 0));
        }
        let len_bytes = rope.len_bytes();
        if row.byte_start > len_bytes {
            return None;
        }
        let line_start_byte = rope.line_to_byte(row.logical_line);
        let row_start = row.byte_start;
        let row_end = row.byte_end.min(len_bytes).max(row_start);
        let start_char = rope.byte_to_char(row_start);
        let end_char = rope.byte_to_char(row_end);
        let clamped_col = visual_col.min(end_char.saturating_sub(start_char));
        let target_char = start_char.saturating_add(clamped_col).min(rope.len_chars());
        let target_byte = rope.char_to_byte(target_char);
        Some((row.logical_line, target_byte.saturating_sub(line_start_byte)))
    }
}

/// Independent per-window presentation state over one `BufferId`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewState {
    pub id: ViewId,
    pub buffer_id: BufferId,
    selections: SelectionSet,
    pub viewport: Viewport,
    folds: Vec<FoldRange>,
    virtual_lines: Vec<VirtualLine>,
}

impl ViewState {
    #[must_use]
    pub fn new(id: ViewId, buffer_id: BufferId) -> Self {
        Self {
            id,
            buffer_id,
            selections: SelectionSet::default(),
            viewport: Viewport::default(),
            folds: Vec::new(),
            virtual_lines: Vec::new(),
        }
    }

    #[must_use]
    pub const fn selections(&self) -> &SelectionSet {
        &self.selections
    }

    pub fn set_selections(&mut self, mut selections: SelectionSet, buffer: &Buffer) {
        selections.clamp_to_buffer(buffer);
        self.selections = selections;
    }

    pub fn map_selections_forward(
        &mut self,
        delta: &EditDelta,
        bias: MappingBias,
        buffer: &Buffer,
    ) {
        self.selections.map_forward(delta, bias, buffer);
    }

    #[must_use]
    pub fn folds(&self) -> &[FoldRange] {
        &self.folds
    }

    pub fn add_fold(&mut self, fold: FoldRange) {
        if fold.end_line <= fold.start_line {
            return;
        }
        self.folds.retain(|f| f.start_line != fold.start_line);
        self.folds.push(fold);
        self.folds.sort_by_key(|f| f.start_line);
    }

    pub fn remove_fold(&mut self, start_line: usize) {
        self.folds.retain(|f| f.start_line != start_line);
    }

    pub fn clear_folds(&mut self) {
        self.folds.clear();
    }

    #[must_use]
    pub fn virtual_lines(&self) -> &[VirtualLine] {
        &self.virtual_lines
    }

    pub fn add_virtual_line(&mut self, vline: VirtualLine) {
        self.virtual_lines.push(vline);
    }

    pub fn clear_virtual_lines(&mut self) {
        self.virtual_lines.clear();
    }

    /// Compute a viewport-bounded visual line projection (never scans past `viewport.height_rows`).
    #[must_use]
    pub fn project_viewport(&self, buffer: &Buffer) -> VisualProjection {
        let max_rows = self.viewport.height_rows;
        if max_rows == 0 {
            return VisualProjection::default();
        }
        let rope = buffer.rope();
        let total_lines = rope.len_lines().max(1);
        let mut logical_line = self.viewport.scroll_line.min(total_lines.saturating_sub(1));
        let mut rows = Vec::with_capacity(max_rows.min(256));
        let wrap_cols = self.viewport.width_cols.max(1);

        while logical_line < total_lines && rows.len() < max_rows {
            let fold = self
                .folds
                .iter()
                .find(|f| f.start_line == logical_line && f.end_line > f.start_line);

            let Some(line_slice) = rope.get_line(logical_line) else {
                break;
            };
            let line_byte_start = rope.line_to_byte(logical_line);
            let line_content_bytes = rope_line_content_byte_len(line_slice);
            let line_byte_end = line_byte_start.saturating_add(line_content_bytes);

            if let Some(active_fold) = fold {
                let capped_end = active_fold.end_line.min(total_lines.saturating_sub(1));
                let folded_count = capped_end.saturating_sub(logical_line);
                rows.push(VisualRow {
                    visual_row: rows.len(),
                    logical_line,
                    wrap_index: 0,
                    byte_start: line_byte_start,
                    byte_end: line_byte_end,
                    is_folded_summary: folded_count > 0,
                    folded_line_count: folded_count,
                    virtual_line: None,
                });
                self.push_virtual_lines(logical_line, max_rows, &mut rows);
                logical_line = capped_end.saturating_add(1);
                continue;
            }

            if !self.viewport.soft_wrap {
                rows.push(VisualRow {
                    visual_row: rows.len(),
                    logical_line,
                    wrap_index: 0,
                    byte_start: line_byte_start,
                    byte_end: line_byte_end,
                    is_folded_summary: false,
                    folded_line_count: 0,
                    virtual_line: None,
                });
            } else {
                let line_start_char = rope.line_to_char(logical_line);
                let line_end_char = rope.byte_to_char(line_byte_end);
                let total_chars = line_end_char.saturating_sub(line_start_char);

                if total_chars == 0 {
                    rows.push(VisualRow {
                        visual_row: rows.len(),
                        logical_line,
                        wrap_index: 0,
                        byte_start: line_byte_start,
                        byte_end: line_byte_start,
                        is_folded_summary: false,
                        folded_line_count: 0,
                        virtual_line: None,
                    });
                } else {
                    let mut char_offset = 0usize;
                    let mut wrap_index = 0usize;
                    while char_offset < total_chars && rows.len() < max_rows {
                        let next_char_offset = (char_offset.saturating_add(wrap_cols)).min(total_chars);
                        let seg_start_byte =
                            rope.char_to_byte(line_start_char.saturating_add(char_offset));
                        let seg_end_byte =
                            rope.char_to_byte(line_start_char.saturating_add(next_char_offset));
                        rows.push(VisualRow {
                            visual_row: rows.len(),
                            logical_line,
                            wrap_index,
                            byte_start: seg_start_byte,
                            byte_end: seg_end_byte,
                            is_folded_summary: false,
                            folded_line_count: 0,
                            virtual_line: None,
                        });
                        char_offset = next_char_offset;
                        wrap_index = wrap_index.saturating_add(1);
                    }
                }
            }

            if rows.len() < max_rows {
                self.push_virtual_lines(logical_line, max_rows, &mut rows);
            }
            logical_line = logical_line.saturating_add(1);
        }

        VisualProjection { rows }
    }

    fn push_virtual_lines(
        &self,
        logical_line: usize,
        max_rows: usize,
        rows: &mut Vec<VisualRow>,
    ) {
        for vline in &self.virtual_lines {
            if rows.len() >= max_rows {
                break;
            }
            if vline.after_logical_line == logical_line {
                rows.push(VisualRow {
                    visual_row: rows.len(),
                    logical_line,
                    wrap_index: 0,
                    byte_start: 0,
                    byte_end: 0,
                    is_folded_summary: false,
                    folded_line_count: 0,
                    virtual_line: Some(vline.clone()),
                });
            }
        }
    }
}
