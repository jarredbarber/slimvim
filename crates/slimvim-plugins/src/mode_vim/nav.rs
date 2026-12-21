use crate::mode_vim::motion::{clamp_normal_cursor, line_bounds};
use ropey::Rope;
use slimvim_core::{
    BufferId, FoldRange, MappingBias, TransactionReceipt, ViewId, clamp_byte_to_char_boundary,
    prev_char_byte,
};
use slimvim_protocol::Uri;
use std::collections::HashMap;

use super::Motion;

const MAX_HISTORY_ENTRIES: usize = 100;

/// Global mark target storing buffer `Uri` and UTF-8 byte offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalMark {
    pub uri: Uri,
    pub byte_offset: usize,
}

/// Jumplist entry storing buffer `Uri` and UTF-8 byte offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpEntry {
    pub uri: Uri,
    pub byte_offset: usize,
}

/// Resolved target of jumping to a mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkTarget {
    SameBuffer { byte_offset: usize },
    OtherBuffer { uri: Uri, byte_offset: usize },
}

/// Result of stepping backward or forward through a buffer's changelist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeStepOutcome {
    Moved(usize),
    Empty,
    AtStart,
    AtEnd,
}

#[derive(Debug, Clone, Default)]
struct BufferNavState {
    local_marks: HashMap<char, usize>,
    last_edit: Option<usize>,
    last_insert: Option<usize>,
    visual_start: Option<usize>,
    visual_end: Option<usize>,
    changelist: Vec<usize>,
    changelist_cursor: usize,
}

#[derive(Debug, Clone, Default)]
struct ViewNavState {
    jumplist: Vec<JumpEntry>,
    jumplist_cursor: usize,
    last_jump: Option<JumpEntry>,
    known_folds: HashMap<BufferId, Vec<FoldRange>>,
}

/// Tracks Vim marks, jumplist, changelist, and remembered folds across edits and buffers.
#[derive(Debug, Clone, Default)]
pub struct NavState {
    buffers: HashMap<BufferId, BufferNavState>,
    views: HashMap<ViewId, ViewNavState>,
    global_marks: HashMap<char, GlobalMark>,
    insert_change_active: bool,
}

impl NavState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn is_jump_motion(motion: Motion) -> bool {
        matches!(
            motion,
            Motion::FileStart { .. }
                | Motion::FileEnd { .. }
                | Motion::MatchingBracket
                | Motion::ParagraphBackward
                | Motion::ParagraphForward
        )
    }

    pub const fn reset_insert_change(&mut self) {
        self.insert_change_active = false;
    }

    pub fn set_mark(&mut self, buf_id: BufferId, uri: &Uri, mark: char, byte_offset: usize) -> bool {
        match mark {
            'a'..='z' => {
                self.buffers
                    .entry(buf_id)
                    .or_default()
                    .local_marks
                    .insert(mark, byte_offset);
                true
            }
            'A'..='Z' => {
                self.global_marks.insert(
                    mark,
                    GlobalMark {
                        uri: uri.clone(),
                        byte_offset,
                    },
                );
                true
            }
            _ => false,
        }
    }

    #[must_use]
    pub fn resolve_mark(
        &self,
        buf_id: BufferId,
        active_uri: &Uri,
        view_id: ViewId,
        mark: char,
    ) -> Option<MarkTarget> {
        match mark {
            'a'..='z' => self
                .buffers
                .get(&buf_id)
                .and_then(|b| b.local_marks.get(&mark).copied())
                .map(|byte_offset| MarkTarget::SameBuffer { byte_offset }),
            'A'..='Z' => self.global_marks.get(&mark).map(|gm| {
                if &gm.uri == active_uri {
                    MarkTarget::SameBuffer {
                        byte_offset: gm.byte_offset,
                    }
                } else {
                    MarkTarget::OtherBuffer {
                        uri: gm.uri.clone(),
                        byte_offset: gm.byte_offset,
                    }
                }
            }),
            '.' => self
                .buffers
                .get(&buf_id)
                .and_then(|b| b.last_edit)
                .map(|byte_offset| MarkTarget::SameBuffer { byte_offset }),
            '^' => self
                .buffers
                .get(&buf_id)
                .and_then(|b| b.last_insert)
                .map(|byte_offset| MarkTarget::SameBuffer { byte_offset }),
            '<' => self
                .buffers
                .get(&buf_id)
                .and_then(|b| b.visual_start)
                .map(|byte_offset| MarkTarget::SameBuffer { byte_offset }),
            '>' => self
                .buffers
                .get(&buf_id)
                .and_then(|b| b.visual_end)
                .map(|byte_offset| MarkTarget::SameBuffer { byte_offset }),
            '\'' | '`' => self
                .views
                .get(&view_id)
                .and_then(|v| v.last_jump.as_ref())
                .map(|entry| {
                    if &entry.uri == active_uri {
                        MarkTarget::SameBuffer {
                            byte_offset: entry.byte_offset,
                        }
                    } else {
                        MarkTarget::OtherBuffer {
                            uri: entry.uri.clone(),
                            byte_offset: entry.byte_offset,
                        }
                    }
                }),
            _ => None,
        }
    }

    pub fn set_last_insert(&mut self, buf_id: BufferId, byte_offset: usize) {
        self.buffers.entry(buf_id).or_default().last_insert = Some(byte_offset);
    }

    pub fn set_visual_bounds(&mut self, buf_id: BufferId, start_byte: usize, end_byte: usize) {
        let buf = self.buffers.entry(buf_id).or_default();
        buf.visual_start = Some(start_byte.min(end_byte));
        buf.visual_end = Some(start_byte.max(end_byte));
    }

    #[must_use]
    pub fn mark_byte_in_buffer(
        &self,
        buf_id: BufferId,
        active_uri: &Uri,
        view_id: ViewId,
        mark: char,
    ) -> Option<usize> {
        match self.resolve_mark(buf_id, active_uri, view_id, mark)? {
            MarkTarget::SameBuffer { byte_offset } => Some(byte_offset),
            MarkTarget::OtherBuffer { .. } => None,
        }
    }

    #[must_use]
    pub fn visual_bounds(&self, buf_id: BufferId) -> Option<(usize, usize)> {
        let buf = self.buffers.get(&buf_id)?;
        Some((buf.visual_start?, buf.visual_end?))
    }

    pub fn record_jump(&mut self, view_id: ViewId, uri: Uri, byte_offset: usize) {
        let view = self.views.entry(view_id).or_default();
        view.last_jump = Some(JumpEntry {
            uri: uri.clone(),
            byte_offset,
        });

        if view.jumplist_cursor < view.jumplist.len() {
            view.jumplist.truncate(view.jumplist_cursor);
        }

        let is_dup = view
            .jumplist
            .last()
            .is_some_and(|e| e.uri == uri && e.byte_offset == byte_offset);
        if !is_dup {
            view.jumplist.push(JumpEntry { uri, byte_offset });
            if view.jumplist.len() > MAX_HISTORY_ENTRIES {
                let excess = view.jumplist.len().saturating_sub(MAX_HISTORY_ENTRIES);
                view.jumplist.drain(..excess);
            }
        }
        view.jumplist_cursor = view.jumplist.len();
    }

    pub fn step_jumplist(
        &mut self,
        view_id: ViewId,
        current_uri: &Uri,
        current_byte: usize,
        backward: bool,
        count: usize,
    ) -> Option<JumpEntry> {
        let view = self.views.get_mut(&view_id)?;
        if view.jumplist.is_empty() {
            return None;
        }
        let step = count.max(1);

        if backward {
            if view.jumplist_cursor >= view.jumplist.len() {
                let same_as_last = view
                    .jumplist
                    .last()
                    .is_some_and(|e| e.uri == *current_uri && e.byte_offset == current_byte);
                if !same_as_last {
                    view.jumplist.push(JumpEntry {
                        uri: current_uri.clone(),
                        byte_offset: current_byte,
                    });
                    if view.jumplist.len() > MAX_HISTORY_ENTRIES {
                        let excess = view.jumplist.len().saturating_sub(MAX_HISTORY_ENTRIES);
                        view.jumplist.drain(..excess);
                    }
                }
                view.jumplist_cursor = view.jumplist.len().saturating_sub(1);
            }
            if view.jumplist_cursor == 0 {
                return None;
            }
            view.jumplist_cursor = view.jumplist_cursor.saturating_sub(step);
            view.jumplist.get(view.jumplist_cursor).cloned()
        } else {
            if view.jumplist_cursor.saturating_add(1) >= view.jumplist.len() {
                return None;
            }
            view.jumplist_cursor = view
                .jumplist_cursor
                .saturating_add(step)
                .min(view.jumplist.len().saturating_sub(1));
            view.jumplist.get(view.jumplist_cursor).cloned()
        }
    }

    pub fn inherit_view_if_new(&mut self, from_view: ViewId, to_view: ViewId) {
        if self.views.contains_key(&to_view) {
            return;
        }
        if let Some(prev) = self.views.get(&from_view).cloned() {
            self.views.insert(
                to_view,
                ViewNavState {
                    jumplist: prev.jumplist,
                    jumplist_cursor: prev.jumplist_cursor,
                    last_jump: prev.last_jump,
                    known_folds: HashMap::new(),
                },
            );
        }
    }

    pub fn on_buffer_close(&mut self, buf_id: BufferId) {
        self.buffers.remove(&buf_id);
        for view in self.views.values_mut() {
            view.known_folds.remove(&buf_id);
        }
    }

    pub fn on_transaction(
        &mut self,
        receipt: &TransactionReceipt,
        post_rope: &Rope,
        post_uri: &Uri,
        in_insert_mode: bool,
    ) {
        if !receipt.text_changed {
            return;
        }

        let delta = &receipt.delta;
        let map_pos = |pos: usize| -> usize {
            let mapped = delta.map_byte(pos, MappingBias::Right);
            clamp_byte_to_char_boundary(post_rope, mapped)
        };

        let edit_pos = compute_last_edit_pos(receipt, post_rope);

        let buf = self.buffers.entry(receipt.buffer_id).or_default();
        for pos in buf.local_marks.values_mut() {
            *pos = map_pos(*pos);
        }
        if let Some(pos) = buf.last_insert.as_mut() {
            *pos = map_pos(*pos);
        }
        if let Some(pos) = buf.visual_start.as_mut() {
            *pos = map_pos(*pos);
        }
        if let Some(pos) = buf.visual_end.as_mut() {
            *pos = map_pos(*pos);
        }
        buf.last_edit = Some(edit_pos);

        for pos in &mut buf.changelist {
            *pos = map_pos(*pos);
        }
        if in_insert_mode && self.insert_change_active {
            if let Some(last) = buf.changelist.last_mut() {
                *last = edit_pos;
            } else {
                buf.changelist.push(edit_pos);
            }
        } else {
            if buf.changelist.last() != Some(&edit_pos) {
                buf.changelist.push(edit_pos);
                if buf.changelist.len() > MAX_HISTORY_ENTRIES {
                    let excess = buf.changelist.len().saturating_sub(MAX_HISTORY_ENTRIES);
                    buf.changelist.drain(..excess);
                }
            }
            if in_insert_mode {
                self.insert_change_active = true;
            }
        }
        buf.changelist_cursor = buf.changelist.len();

        for gm in self.global_marks.values_mut() {
            if &gm.uri == post_uri {
                gm.byte_offset = map_pos(gm.byte_offset);
            }
        }

        for view in self.views.values_mut() {
            for entry in &mut view.jumplist {
                if &entry.uri == post_uri {
                    entry.byte_offset = map_pos(entry.byte_offset);
                }
            }
            if let Some(last_jump) = view.last_jump.as_mut()
                && &last_jump.uri == post_uri
            {
                last_jump.byte_offset = map_pos(last_jump.byte_offset);
            }
        }
    }

    pub fn step_changelist(
        &mut self,
        buf_id: BufferId,
        current_byte: usize,
        backward: bool,
        count: usize,
    ) -> ChangeStepOutcome {
        let Some(buf) = self.buffers.get_mut(&buf_id) else {
            return ChangeStepOutcome::Empty;
        };
        if buf.changelist.is_empty() {
            return ChangeStepOutcome::Empty;
        }
        let mut steps = count.max(1);

        if backward {
            if buf.changelist_cursor >= buf.changelist.len() {
                buf.changelist_cursor = buf.changelist.len().saturating_sub(1);
                if buf.changelist.get(buf.changelist_cursor) == Some(&current_byte) {
                    if buf.changelist_cursor == 0 {
                        return ChangeStepOutcome::AtStart;
                    }
                    buf.changelist_cursor = buf.changelist_cursor.saturating_sub(1);
                }
                steps = steps.saturating_sub(1);
            }
            if steps > 0 {
                if buf.changelist_cursor == 0 {
                    return ChangeStepOutcome::AtStart;
                }
                buf.changelist_cursor = buf.changelist_cursor.saturating_sub(steps);
            }
            buf.changelist
                .get(buf.changelist_cursor)
                .copied()
                .map_or(ChangeStepOutcome::AtStart, ChangeStepOutcome::Moved)
        } else {
            if buf.changelist_cursor.saturating_add(1) >= buf.changelist.len() {
                return ChangeStepOutcome::AtEnd;
            }
            buf.changelist_cursor = buf
                .changelist_cursor
                .saturating_add(steps)
                .min(buf.changelist.len().saturating_sub(1));
            buf.changelist
                .get(buf.changelist_cursor)
                .copied()
                .map_or(ChangeStepOutcome::AtEnd, ChangeStepOutcome::Moved)
        }
    }

    pub fn remember_fold(&mut self, view_id: ViewId, buf_id: BufferId, fold: FoldRange) {
        if fold.end_line <= fold.start_line {
            return;
        }
        let folds = self
            .views
            .entry(view_id)
            .or_default()
            .known_folds
            .entry(buf_id)
            .or_default();
        insert_sorted_fold(folds, fold);
    }

    pub fn sync_active_folds(
        &mut self,
        view_id: ViewId,
        buf_id: BufferId,
        active_folds: &[FoldRange],
    ) {
        if active_folds.is_empty() {
            return;
        }
        let folds = self
            .views
            .entry(view_id)
            .or_default()
            .known_folds
            .entry(buf_id)
            .or_default();
        for fold in active_folds {
            if fold.end_line > fold.start_line {
                insert_sorted_fold(folds, fold.clone());
            }
        }
    }

    #[must_use]
    pub fn find_closed_fold_at(
        active_folds: &[FoldRange],
        line: usize,
    ) -> Option<&FoldRange> {
        active_folds
            .iter()
            .filter(|f| f.start_line <= line && line <= f.end_line && f.end_line > f.start_line)
            .max_by_key(|f| f.start_line)
    }

    #[must_use]
    pub fn find_open_fold_at(
        &self,
        view_id: ViewId,
        buf_id: BufferId,
        active_folds: &[FoldRange],
        rope: &Rope,
        line: usize,
    ) -> Option<FoldRange> {
        let is_closed = |start_line: usize| {
            active_folds
                .iter()
                .any(|f| f.start_line == start_line && f.end_line > f.start_line)
        };

        if let Some(known) = self
            .views
            .get(&view_id)
            .and_then(|v| v.known_folds.get(&buf_id))
            .and_then(|folds| {
                folds
                    .iter()
                    .filter(|f| {
                        f.start_line <= line
                            && line <= f.end_line
                            && f.end_line > f.start_line
                            && !is_closed(f.start_line)
                    })
                    .max_by_key(|f| f.start_line)
                    .cloned()
            })
        {
            return Some(known);
        }

        discover_folds(rope)
            .into_iter()
            .filter(|f| f.start_line <= line && line <= f.end_line && !is_closed(f.start_line))
            .max_by_key(|f| f.start_line)
    }

    pub fn collect_all_folds_for_close(
        &mut self,
        view_id: ViewId,
        buf_id: BufferId,
        active_folds: &[FoldRange],
        rope: &Rope,
    ) -> Vec<FoldRange> {
        self.sync_active_folds(view_id, buf_id, active_folds);
        let discovered = discover_folds(rope);
        let known_folds = self
            .views
            .entry(view_id)
            .or_default()
            .known_folds
            .entry(buf_id)
            .or_default();
        let max_line = rope.len_lines().max(1).saturating_sub(1);
        for fold in discovered {
            let clamped = FoldRange {
                start_line: fold.start_line,
                end_line: fold.end_line.min(max_line),
                placeholder: fold.placeholder,
            };
            if clamped.end_line > clamped.start_line
                && !known_folds
                    .iter()
                    .any(|k| k.start_line == clamped.start_line)
            {
                insert_sorted_fold(known_folds, clamped);
            }
        }
        known_folds
            .iter()
            .filter_map(|f| {
                let end_line = f.end_line.min(max_line);
                (end_line > f.start_line).then(|| FoldRange {
                    start_line: f.start_line,
                    end_line,
                    placeholder: f.placeholder.clone(),
                })
            })
            .collect()
    }
}

fn insert_sorted_fold(folds: &mut Vec<FoldRange>, fold: FoldRange) {
    folds.retain(|f| f.start_line != fold.start_line);
    folds.push(fold);
    folds.sort_by_key(|f| f.start_line);
}

fn compute_last_edit_pos(receipt: &TransactionReceipt, post_rope: &Rope) -> usize {
    let Some(span) = receipt.delta.spans.first() else {
        return clamp_normal_cursor(post_rope, 0);
    };
    if span.new_len_bytes > 0 {
        let raw_end = span
            .old_start_byte
            .saturating_add(span.new_len_bytes)
            .min(post_rope.len_bytes());
        let aligned = clamp_byte_to_char_boundary(post_rope, raw_end);
        let pos = if aligned > 0 {
            prev_char_byte(post_rope, aligned)
        } else {
            0
        };
        clamp_normal_cursor(post_rope, pos)
    } else {
        let mapped = receipt.delta.map_byte(span.old_start_byte, MappingBias::Left);
        clamp_normal_cursor(post_rope, mapped)
    }
}

/// Discover multi-line `{ ... }` brace folds, or indent-based folds when no brace folds exist.
#[must_use]
pub fn discover_folds(rope: &Rope) -> Vec<FoldRange> {
    let brace_folds = discover_brace_folds(rope);
    if !brace_folds.is_empty() {
        return brace_folds;
    }
    discover_indent_folds(rope)
}

fn discover_brace_folds(rope: &Rope) -> Vec<FoldRange> {
    let total_lines = rope.len_lines();
    let mut stack: Vec<usize> = Vec::new();
    let mut folds: Vec<FoldRange> = Vec::new();

    for line_idx in 0..total_lines {
        let (start, content_end, _) = line_bounds(rope, line_idx);
        let start_char = rope.byte_to_char(start);
        let end_char = rope.byte_to_char(content_end);
        let mut in_double_quote = false;
        let mut escaped = false;
        let mut ch_idx = start_char;

        while ch_idx < end_char {
            let Some(ch) = rope.get_char(ch_idx) else {
                ch_idx = ch_idx.saturating_add(1);
                continue;
            };
            if in_double_quote {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_double_quote = false;
                }
                ch_idx = ch_idx.saturating_add(1);
                continue;
            }
            if ch == '"' {
                in_double_quote = true;
                ch_idx = ch_idx.saturating_add(1);
                continue;
            }
            if ch == '\'' {
                if ch_idx.saturating_add(3) < end_char
                    && rope.get_char(ch_idx.saturating_add(1)) == Some('\\')
                    && rope.get_char(ch_idx.saturating_add(3)) == Some('\'')
                {
                    ch_idx = ch_idx.saturating_add(4);
                    continue;
                }
                if ch_idx.saturating_add(2) < end_char
                    && rope.get_char(ch_idx.saturating_add(1)) != Some('\\')
                    && rope.get_char(ch_idx.saturating_add(2)) == Some('\'')
                {
                    ch_idx = ch_idx.saturating_add(3);
                    continue;
                }
                ch_idx = ch_idx.saturating_add(1);
                continue;
            }
            if ch == '{' {
                stack.push(line_idx);
            } else if ch == '}'
                && let Some(open_line) = stack.pop()
                && line_idx > open_line
            {
                insert_sorted_fold(
                    &mut folds,
                    FoldRange {
                        start_line: open_line,
                        end_line: line_idx,
                        placeholder: None,
                    },
                );
            }
            ch_idx = ch_idx.saturating_add(1);
        }
    }

    folds
}

fn discover_indent_folds(rope: &Rope) -> Vec<FoldRange> {
    let total_lines = rope.len_lines();
    let mut indents: Vec<Option<usize>> = Vec::with_capacity(total_lines);
    for line_idx in 0..total_lines {
        indents.push(line_indent(rope, line_idx));
    }

    let mut folds: Vec<FoldRange> = Vec::new();
    for start_line in 0..total_lines {
        let Some(Some(start_ind)) = indents.get(start_line).copied() else {
            continue;
        };

        let mut next_non_blank = start_line.saturating_add(1);
        while next_non_blank < total_lines
            && indents.get(next_non_blank).copied().flatten().is_none()
        {
            next_non_blank = next_non_blank.saturating_add(1);
        }
        let Some(Some(next_ind)) = indents.get(next_non_blank).copied() else {
            continue;
        };
        if next_ind <= start_ind {
            continue;
        }

        let mut last_body_line = next_non_blank;
        let mut scan = next_non_blank.saturating_add(1);
        while scan < total_lines {
            if let Some(Some(ind)) = indents.get(scan).copied() {
                if ind <= start_ind {
                    break;
                }
                last_body_line = scan;
            }
            scan = scan.saturating_add(1);
        }

        if last_body_line > start_line {
            insert_sorted_fold(
                &mut folds,
                FoldRange {
                    start_line,
                    end_line: last_body_line,
                    placeholder: None,
                },
            );
        }
    }
    folds
}

fn line_indent(rope: &Rope, line_idx: usize) -> Option<usize> {
    let (start, content_end, _) = line_bounds(rope, line_idx);
    let start_char = rope.byte_to_char(start);
    let end_char = rope.byte_to_char(content_end);
    let mut indent = 0usize;
    for ch_idx in start_char..end_char {
        let ch = rope.get_char(ch_idx)?;
        if ch == ' ' {
            indent = indent.saturating_add(1);
        } else if ch == '\t' {
            indent = indent.saturating_add(4);
        } else {
            return Some(indent);
        }
    }
    None
}
