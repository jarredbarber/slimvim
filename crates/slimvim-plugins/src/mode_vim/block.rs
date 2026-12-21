use ropey::Rope;
use slimvim_core::{
    Selection, SelectionSet, TextChange, clamp_byte_to_char_boundary, prev_char_byte,
};

use super::motion::{
    byte_at_line_char_col, char_col_on_line, clamp_insert_cursor, clamp_normal_cursor,
    first_non_blank_byte, line_bounds,
};
use super::repeat::BlockInsertKind;

const BLOCK_SHIFT_WIDTH: usize = 4;

/// Fixed corner of a Visual Block selection in `(line, char_col)` coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlockAnchor {
    pub line: usize,
    pub col: usize,
}

/// Normalized rectangular bounds across lines `top_line..=bottom_line`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlockRect {
    pub top_line: usize,
    pub bottom_line: usize,
    pub left_col: usize,
    pub right_col: usize,
    pub dollar: bool,
}

impl BlockRect {
    pub(crate) fn from_anchor_and_head(
        rope: &Rope,
        anchor: BlockAnchor,
        head_byte: usize,
        dollar: bool,
    ) -> Self {
        let max_line = rope.len_lines().max(1).saturating_sub(1);
        let anchor_line = anchor.line.min(max_line);
        let head = clamp_normal_cursor(rope, head_byte);
        let head_line = rope.byte_to_line(head);
        let head_col = char_col_on_line(rope, head_line, head);
        let top_line = anchor_line.min(head_line);
        let bottom_line = anchor_line.max(head_line);
        let (left_col, right_col) = if dollar {
            (anchor.col, usize::MAX)
        } else {
            (anchor.col.min(head_col), anchor.col.max(head_col))
        };
        Self {
            top_line,
            bottom_line,
            left_col,
            right_col,
            dollar,
        }
    }

    pub(crate) const fn dimensions(&self) -> (usize, usize) {
        let line_count = self.bottom_line.saturating_sub(self.top_line).saturating_add(1);
        let col_count = if self.dollar {
            0
        } else {
            self.right_col.saturating_sub(self.left_col).saturating_add(1)
        };
        (line_count, col_count)
    }
}

pub(crate) fn block_rect_from_repeat(
    rope: &Rope,
    head_byte: usize,
    line_count: usize,
    col_count: usize,
    dollar: bool,
) -> BlockRect {
    let max_line = rope.len_lines().max(1).saturating_sub(1);
    let head = clamp_normal_cursor(rope, head_byte);
    let top_line = rope.byte_to_line(head);
    let left_col = char_col_on_line(rope, top_line, head);
    let bottom_line = top_line
        .saturating_add(line_count.max(1).saturating_sub(1))
        .min(max_line);
    let right_col = if dollar {
        usize::MAX
    } else {
        left_col.saturating_add(col_count.max(1).saturating_sub(1))
    };
    BlockRect {
        top_line,
        bottom_line,
        left_col,
        right_col,
        dollar,
    }
}

/// State captured when entering Insert mode via Visual Block `I`, `A`, `c`, or `s`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlockInsertSession {
    pub kind: BlockInsertKind,
    pub line_count: usize,
    pub col_count: usize,
    pub dollar: bool,
    pub top_line: usize,
    pub bottom_line: usize,
    pub target_col: usize,
    pub insert_start_byte: usize,
    pub top_line_pad: usize,
    pub pad_short_lines: bool,
}

/// Case transformation applied to a Visual Block selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockCaseOp {
    Toggle,
    Lower,
    Upper,
}

fn line_char_len(rope: &Rope, line_idx: usize) -> usize {
    let (line_start, content_end, _) = line_bounds(rope, line_idx);
    rope.byte_to_char(content_end)
        .saturating_sub(rope.byte_to_char(line_start))
}

/// Return the UTF-8 byte range `(start, end_exclusive)` covered by `rect` on `line_idx`.
pub(crate) fn block_line_span(
    rope: &Rope,
    line_idx: usize,
    rect: BlockRect,
) -> Option<(usize, usize)> {
    let (line_start, content_end, _) = line_bounds(rope, line_idx);
    let line_start_char = rope.byte_to_char(line_start);
    let content_end_char = rope.byte_to_char(content_end);
    let line_chars = content_end_char.saturating_sub(line_start_char);
    if rect.left_col >= line_chars {
        return None;
    }
    let start_char = line_start_char.saturating_add(rect.left_col);
    let end_char = if rect.dollar {
        content_end_char
    } else {
        line_start_char
            .saturating_add(rect.right_col.saturating_add(1))
            .min(content_end_char)
    };
    let start_byte = rope.char_to_byte(start_char);
    let end_byte = rope.char_to_byte(end_char);
    (start_byte < end_byte).then_some((start_byte, end_byte))
}

/// Project a Visual Block rectangle into a multi-line `SelectionSet` for `ViewState`.
pub(crate) fn project_block_selections(
    rope: &Rope,
    anchor: BlockAnchor,
    head_byte: usize,
    goal_column: Option<usize>,
    dollar: bool,
) -> SelectionSet {
    let head = clamp_normal_cursor(rope, head_byte);
    let head_line = rope.byte_to_line(head);
    let rect = BlockRect::from_anchor_and_head(rope, anchor, head, dollar);

    let line_count = rect.bottom_line.saturating_sub(rect.top_line).saturating_add(1);
    let mut selections = Vec::with_capacity(line_count);
    let mut primary_index = 0usize;

    for line in rect.top_line..=rect.bottom_line {
        if line == head_line {
            let primary = match block_line_span(rope, line, rect) {
                Some((s, e)) => {
                    if head <= s {
                        Selection {
                            anchor: e,
                            head,
                            goal_column,
                        }
                    } else {
                        Selection {
                            anchor: s,
                            head,
                            goal_column,
                        }
                    }
                }
                None => Selection {
                    anchor: head,
                    head,
                    goal_column,
                },
            };
            primary_index = selections.len();
            selections.push(primary);
        } else if let Some((s, e)) = block_line_span(rope, line, rect) {
            selections.push(Selection::new(s, e));
        }
    }

    SelectionSet::from_vec(selections, primary_index)
}

/// Swap block corners (`o` diagonal or `O` horizontal) and return `(anchor, head_byte, goal_col, dollar)`.
pub(crate) fn swap_block_corners(
    rope: &Rope,
    anchor: BlockAnchor,
    head_byte: usize,
    dollar: bool,
    horizontal_only: bool,
) -> (BlockAnchor, usize, Option<usize>, bool) {
    let max_line = rope.len_lines().max(1).saturating_sub(1);
    let anchor_line = anchor.line.min(max_line);
    let head = clamp_normal_cursor(rope, head_byte);
    let head_line = rope.byte_to_line(head);
    let head_col = char_col_on_line(rope, head_line, head);

    if horizontal_only {
        let (new_anchor_col, new_head_col) = if dollar {
            let line_max = line_char_len(rope, head_line).saturating_sub(1);
            (line_max.max(anchor.col), anchor.col)
        } else {
            (head_col, anchor.col)
        };
        let new_anchor = BlockAnchor {
            line: anchor_line,
            col: new_anchor_col,
        };
        let new_head = byte_at_line_char_col(rope, head_line, new_head_col, false);
        let actual_col = char_col_on_line(rope, head_line, new_head);
        (new_anchor, new_head, Some(actual_col.max(new_head_col)), false)
    } else {
        let new_anchor = BlockAnchor {
            line: head_line,
            col: head_col,
        };
        let new_head = byte_at_line_char_col(rope, anchor_line, anchor.col, false);
        (new_anchor, new_head, Some(anchor.col), false)
    }
}

/// Extract newline-joined rectangular block text for `RegisterKind::Blockwise`.
pub(crate) fn extract_block_text(rope: &Rope, rect: BlockRect) -> String {
    let mut lines = Vec::with_capacity(rect.bottom_line.saturating_sub(rect.top_line).saturating_add(1));
    for line in rect.top_line..=rect.bottom_line {
        if let Some((s, e)) = block_line_span(rope, line, rect) {
            let slice = rope
                .get_byte_slice(s..e)
                .map_or_else(String::new, |r| r.to_string());
            lines.push(slice);
        } else {
            lines.push(String::new());
        }
    }
    lines.join("\n")
}

/// Compute top-left corner cursor after an in-place block edit (`y`, `r`, `~`, `u`, `U`).
pub(crate) fn top_left_cursor(rope: &Rope, rect: BlockRect) -> usize {
    byte_at_line_char_col(rope, rect.top_line, rect.left_col, false)
}

/// Compute `(changes, cursor_after, yanked_text)` for block `d`, `x`, `c`, or `s`.
pub(crate) fn compute_block_delete(
    rope: &Rope,
    rect: BlockRect,
    for_change: bool,
) -> (Vec<TextChange>, usize, String) {
    let yanked = extract_block_text(rope, rect);
    let mut changes = Vec::new();
    for line in rect.top_line..=rect.bottom_line {
        if let Some((s, e)) = block_line_span(rope, line, rect) {
            changes.push(TextChange::new(s, e, ""));
        }
    }

    let preview = apply_changes_preview(rope, &changes);
    let cursor_after = byte_at_line_char_col(&preview, rect.top_line, rect.left_col, for_change);
    (changes, cursor_after, yanked)
}

/// Compute `(changes, cursor_after)` for block `r{char}`.
pub(crate) fn compute_block_replace(
    rope: &Rope,
    rect: BlockRect,
    fill_char: char,
) -> (Vec<TextChange>, usize) {
    let mut changes = Vec::new();
    for line in rect.top_line..=rect.bottom_line {
        if let Some((s, e)) = block_line_span(rope, line, rect) {
            let n_chars = rope
                .byte_to_char(e)
                .saturating_sub(rope.byte_to_char(s));
            if n_chars > 0 {
                let mut fill = String::with_capacity(n_chars.saturating_mul(fill_char.len_utf8()));
                for _ in 0..n_chars {
                    fill.push(fill_char);
                }
                changes.push(TextChange::new(s, e, fill));
            }
        }
    }
    let cursor_after = top_left_cursor(rope, rect);
    (changes, cursor_after)
}

/// Compute `(changes, cursor_after)` for block `~`, `u`, or `U`.
pub(crate) fn compute_block_case(
    rope: &Rope,
    rect: BlockRect,
    op: BlockCaseOp,
) -> (Vec<TextChange>, usize) {
    let mut changes = Vec::new();
    for line in rect.top_line..=rect.bottom_line {
        if let Some((s, e)) = block_line_span(rope, line, rect)
            && let Some(slice) = rope.get_byte_slice(s..e)
        {
            let mut out = String::with_capacity(e.saturating_sub(s));
            let mut changed = false;
            for ch in slice.chars() {
                let transformed = transform_char_case(ch, op);
                if transformed.len() != ch.len_utf8() || !transformed.starts_with(ch) {
                    changed = true;
                }
                out.push_str(&transformed);
            }
            if changed {
                changes.push(TextChange::new(s, e, out));
            }
        }
    }
    let cursor_after = top_left_cursor(rope, rect);
    (changes, cursor_after)
}

fn transform_char_case(ch: char, op: BlockCaseOp) -> String {
    match op {
        BlockCaseOp::Toggle => {
            if ch.is_lowercase() {
                ch.to_uppercase().collect()
            } else if ch.is_uppercase() {
                ch.to_lowercase().collect()
            } else {
                ch.to_string()
            }
        }
        BlockCaseOp::Lower => ch.to_lowercase().collect(),
        BlockCaseOp::Upper => ch.to_uppercase().collect(),
    }
}

/// Compute `(changes, cursor_after)` for block `>` / `<`.
pub(crate) fn compute_block_indent(
    rope: &Rope,
    rect: BlockRect,
    shift_right: bool,
    count: usize,
) -> (Vec<TextChange>, usize) {
    let cols = BLOCK_SHIFT_WIDTH.saturating_mul(count.max(1));
    let mut changes = Vec::new();

    for line in rect.top_line..=rect.bottom_line {
        let (line_start, content_end, _) = line_bounds(rope, line);
        let line_chars = rope
            .byte_to_char(content_end)
            .saturating_sub(rope.byte_to_char(line_start));

        if shift_right {
            let eligible = if rect.left_col == 0 {
                line_chars > 0
            } else {
                line_chars >= rect.left_col
            };
            if eligible {
                let pos = byte_at_line_char_col(rope, line, rect.left_col, true);
                changes.push(TextChange::new(pos, pos, " ".repeat(cols)));
            }
        } else if line_chars > rect.left_col {
            let pos = byte_at_line_char_col(rope, line, rect.left_col, true);
            if let Some(change) = outdent_line_at_byte(rope, pos, content_end, cols) {
                changes.push(change);
            }
        }
    }

    let preview = apply_changes_preview(rope, &changes);
    let cursor_after = if rect.left_col == 0 {
        first_non_blank_byte(&preview, rect.top_line, false)
    } else {
        byte_at_line_char_col(&preview, rect.top_line, rect.left_col, false)
    };
    (changes, cursor_after)
}

fn outdent_line_at_byte(
    rope: &Rope,
    start_byte: usize,
    content_end: usize,
    max_cols: usize,
) -> Option<TextChange> {
    let slice = rope.get_byte_slice(start_byte..content_end)?;
    let mut removed_cols = 0usize;
    let mut end_byte = start_byte;
    let mut replacement = String::new();

    for ch in slice.chars() {
        if removed_cols >= max_cols {
            break;
        }
        match ch {
            ' ' => {
                removed_cols = removed_cols.saturating_add(1);
                end_byte = end_byte.saturating_add(1);
            }
            '\t' => {
                let next_cols = removed_cols.saturating_add(BLOCK_SHIFT_WIDTH);
                end_byte = end_byte.saturating_add(1);
                if next_cols > max_cols {
                    let remainder = next_cols.saturating_sub(max_cols);
                    replacement = " ".repeat(remainder);
                }
                removed_cols = next_cols;
            }
            _ => break,
        }
    }

    (end_byte > start_byte).then(|| TextChange::new(start_byte, end_byte, replacement))
}

/// Initialize a `BlockInsertSession` for Visual Block `I` or `A`.
pub(crate) fn start_block_insert(
    rope: &Rope,
    rect: BlockRect,
    append: bool,
) -> (BlockInsertSession, usize) {
    let (line_count, col_count) = rect.dimensions();
    if !append {
        let pos = byte_at_line_char_col(rope, rect.top_line, rect.left_col, true);
        let session = BlockInsertSession {
            kind: BlockInsertKind::Insert,
            line_count,
            col_count,
            dollar: rect.dollar,
            top_line: rect.top_line,
            bottom_line: rect.bottom_line,
            target_col: rect.left_col,
            insert_start_byte: pos,
            top_line_pad: 0,
            pad_short_lines: false,
        };
        return (session, pos);
    }

    if rect.dollar {
        let (_, content_end, _) = line_bounds(rope, rect.top_line);
        let session = BlockInsertSession {
            kind: BlockInsertKind::Append,
            line_count,
            col_count,
            dollar: true,
            top_line: rect.top_line,
            bottom_line: rect.bottom_line,
            target_col: usize::MAX,
            insert_start_byte: content_end,
            top_line_pad: 0,
            pad_short_lines: false,
        };
        return (session, content_end);
    }

    let target_col = rect.right_col.saturating_add(1);
    let top_chars = line_char_len(rope, rect.top_line);
    let top_line_pad = target_col.saturating_sub(top_chars);
    let pos = byte_at_line_char_col(rope, rect.top_line, target_col, true);
    let session = BlockInsertSession {
        kind: BlockInsertKind::Append,
        line_count,
        col_count,
        dollar: false,
        top_line: rect.top_line,
        bottom_line: rect.bottom_line,
        target_col,
        insert_start_byte: pos,
        top_line_pad,
        pad_short_lines: true,
    };
    (session, pos)
}

/// Initialize a `BlockInsertSession` after Visual Block `c` / `s` has deleted the block.
pub(crate) fn start_block_change_insert(
    rect: BlockRect,
    insert_pos: usize,
    register: Option<char>,
) -> BlockInsertSession {
    let (line_count, col_count) = rect.dimensions();
    BlockInsertSession {
        kind: BlockInsertKind::Change { register },
        line_count,
        col_count,
        dollar: rect.dollar,
        top_line: rect.top_line,
        bottom_line: rect.bottom_line,
        target_col: rect.left_col,
        insert_start_byte: insert_pos,
        top_line_pad: 0,
        pad_short_lines: false,
    }
}

/// Replicate typed text from `top_line` across `session.top_line..=session.bottom_line` on `<Esc>`.
pub(crate) fn finish_block_insert(
    rope: &Rope,
    head_byte: usize,
    session: &BlockInsertSession,
) -> Option<(Vec<TextChange>, usize, String)> {
    let head = clamp_insert_cursor(rope, head_byte);
    if rope.byte_to_line(head) != session.top_line || head < session.insert_start_byte {
        return None;
    }
    let inserted = rope
        .get_byte_slice(session.insert_start_byte..head)
        .map_or_else(String::new, |s| s.to_string());
    if inserted.is_empty() {
        return None;
    }

    let mut changes = Vec::new();
    if session.top_line_pad > 0 {
        changes.push(TextChange::new(
            session.insert_start_byte,
            session.insert_start_byte,
            " ".repeat(session.top_line_pad),
        ));
    }

    let total_lines = rope.len_lines().max(1);
    for line in session.top_line.saturating_add(1)..=session.bottom_line {
        if line >= total_lines {
            break;
        }
        let (_, content_end, _) = line_bounds(rope, line);
        let line_chars = line_char_len(rope, line);

        if session.target_col == usize::MAX {
            changes.push(TextChange::new(content_end, content_end, inserted.clone()));
        } else if session.pad_short_lines {
            let pad = session.target_col.saturating_sub(line_chars);
            let pos = byte_at_line_char_col(rope, line, session.target_col, true);
            let payload = if pad > 0 {
                format!("{}{}", " ".repeat(pad), inserted)
            } else {
                inserted.clone()
            };
            changes.push(TextChange::new(pos, pos, payload));
        } else if line_chars >= session.target_col {
            let pos = byte_at_line_char_col(rope, line, session.target_col, true);
            changes.push(TextChange::new(pos, pos, inserted.clone()));
        }
    }

    if changes.is_empty() {
        let fallback = clamp_normal_cursor(rope, prev_char_byte(rope, head));
        return Some((Vec::new(), fallback, inserted));
    }

    let preview = apply_changes_preview(rope, &changes);
    let cursor_after = clamp_normal_cursor(
        &preview,
        session.insert_start_byte.saturating_add(session.top_line_pad),
    );
    Some((changes, cursor_after, inserted))
}

/// Replay a recorded Visual Block `I`, `A`, or `c`/`s` edit for `.`.
pub(crate) fn compute_block_insert_repeat(
    rope: &Rope,
    rect: BlockRect,
    kind: BlockInsertKind,
    text: &str,
) -> (Vec<TextChange>, usize, Option<String>) {
    let mut changes = Vec::new();
    match kind {
        BlockInsertKind::Insert => {
            if !text.is_empty() {
                for line in rect.top_line..=rect.bottom_line {
                    if line_char_len(rope, line) >= rect.left_col {
                        let pos = byte_at_line_char_col(rope, line, rect.left_col, true);
                        changes.push(TextChange::new(pos, pos, text.to_owned()));
                    }
                }
            }
            let preview = apply_changes_preview(rope, &changes);
            let cursor_after = byte_at_line_char_col(&preview, rect.top_line, rect.left_col, false);
            (changes, cursor_after, None)
        }
        BlockInsertKind::Append => {
            if rect.dollar {
                if !text.is_empty() {
                    for line in rect.top_line..=rect.bottom_line {
                        let (_, content_end, _) = line_bounds(rope, line);
                        changes.push(TextChange::new(content_end, content_end, text.to_owned()));
                    }
                }
                let preview = apply_changes_preview(rope, &changes);
                let (_, top_end, _) = line_bounds(rope, rect.top_line);
                let cursor_after = clamp_normal_cursor(&preview, top_end);
                (changes, cursor_after, None)
            } else {
                let target_col = rect.right_col.saturating_add(1);
                if !text.is_empty() {
                    for line in rect.top_line..=rect.bottom_line {
                        let line_chars = line_char_len(rope, line);
                        let pad = target_col.saturating_sub(line_chars);
                        let pos = byte_at_line_char_col(rope, line, target_col, true);
                        let payload = if pad > 0 {
                            format!("{}{}", " ".repeat(pad), text)
                        } else {
                            text.to_owned()
                        };
                        changes.push(TextChange::new(pos, pos, payload));
                    }
                }
                let preview = apply_changes_preview(rope, &changes);
                let cursor_after = byte_at_line_char_col(&preview, rect.top_line, target_col, false);
                (changes, cursor_after, None)
            }
        }
        BlockInsertKind::Change { .. } => {
            let yanked = extract_block_text(rope, rect);
            for line in rect.top_line..=rect.bottom_line {
                if let Some((s, e)) = block_line_span(rope, line, rect) {
                    changes.push(TextChange::new(s, e, text.to_owned()));
                } else if !text.is_empty() && line_char_len(rope, line) == rect.left_col {
                    let pos = byte_at_line_char_col(rope, line, rect.left_col, true);
                    changes.push(TextChange::new(pos, pos, text.to_owned()));
                }
            }
            let preview = apply_changes_preview(rope, &changes);
            let cursor_after = byte_at_line_char_col(&preview, rect.top_line, rect.left_col, false);
            (changes, cursor_after, Some(yanked))
        }
    }
}

/// Compute `(changes, cursor_after)` for blockwise `p` / `P` register put.
pub(crate) fn compute_block_put(
    rope: &Rope,
    head_byte: usize,
    text: &str,
    after: bool,
    count: usize,
) -> Option<(Vec<TextChange>, usize)> {
    if text.is_empty() {
        return None;
    }

    let count = count.max(1);
    let head = clamp_normal_cursor(rope, head_byte);
    let cur_line = rope.byte_to_line(head);
    let (line_start, content_end, _) = line_bounds(rope, cur_line);
    let cur_col = char_col_on_line(rope, cur_line, head);
    let insert_col = if after && content_end > line_start {
        cur_col.saturating_add(1)
    } else {
        cur_col
    };

    let total_lines = rope.len_lines().max(1);
    let eof = rope.len_bytes();
    let mut changes: Vec<TextChange> = Vec::new();
    let mut overflow = String::new();

    for (row_idx, raw_row) in text.split('\n').enumerate() {
        let row_text = raw_row.repeat(count);
        let target_line = cur_line.saturating_add(row_idx);

        if target_line < total_lines {
            if row_text.is_empty() {
                continue;
            }
            let (_, t_content_end, _) = line_bounds(rope, target_line);
            let t_chars = line_char_len(rope, target_line);
            if t_chars < insert_col {
                let pad = insert_col.saturating_sub(t_chars);
                changes.push(TextChange::new(
                    t_content_end,
                    t_content_end,
                    format!("{}{}", " ".repeat(pad), row_text),
                ));
            } else {
                let pos = byte_at_line_char_col(rope, target_line, insert_col, true);
                changes.push(TextChange::new(pos, pos, row_text));
            }
        } else {
            overflow.push('\n');
            if !row_text.is_empty() {
                overflow.push_str(&" ".repeat(insert_col));
                overflow.push_str(&row_text);
            }
        }
    }

    if !overflow.is_empty() {
        if let Some(last) = changes.last_mut()
            && last.start_byte == eof
            && last.old_end_byte == eof
        {
            last.inserted_text.push_str(&overflow);
        } else {
            changes.push(TextChange::new(eof, eof, overflow));
        }
    }

    if changes.is_empty() {
        return None;
    }

    let preview = apply_changes_preview(rope, &changes);
    let cursor_after = byte_at_line_char_col(&preview, cur_line, insert_col, false);
    Some((changes, cursor_after))
}

fn apply_changes_preview(rope: &Rope, changes: &[TextChange]) -> Rope {
    let mut preview = rope.clone();
    for change in changes.iter().rev() {
        let start_b = clamp_byte_to_char_boundary(&preview, change.start_byte);
        let end_b = clamp_byte_to_char_boundary(&preview, change.old_end_byte).max(start_b);
        let start_c = preview.byte_to_char(start_b);
        let end_c = preview.byte_to_char(end_b);
        if start_c < end_c {
            preview.remove(start_c..end_c);
        }
        if !change.inserted_text.is_empty() {
            preview.insert(start_c, &change.inserted_text);
        }
    }
    preview
}
