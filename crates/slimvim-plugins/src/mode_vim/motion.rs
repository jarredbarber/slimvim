use ropey::Rope;
use slimvim_core::{
    Selection, Viewport, clamp_byte_to_char_boundary, next_char_byte, prev_char_byte,
    rope_line_content_byte_len,
};

/// Character class for Vim `w`, `b`, `e`, `iw`, `aw` boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CharClass {
    Whitespace,
    Word,
    Punct,
}

#[must_use]
pub fn classify_char(ch: char) -> CharClass {
    if ch.is_whitespace() {
        CharClass::Whitespace
    } else if ch == '_' || ch.is_alphanumeric() {
        CharClass::Word
    } else {
        CharClass::Punct
    }
}

/// Supported Vim motions for Normal/Visual navigation and operator targeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    Down,
    Up,
    WordForward,
    WordBackward,
    WordEnd,
    WordEndBackward,
    BigWordForward,
    BigWordBackward,
    BigWordEnd,
    BigWordEndBackward,
    MatchingBracket,
    ParagraphBackward,
    ParagraphForward,
    ViewportTop,
    ViewportMiddle,
    ViewportBottom,
    LineStart,
    LineFirstNonBlank,
    LineEnd,
    FileStart { line: Option<usize> },
    FileEnd { line: Option<usize> },
    HalfPageDown,
    HalfPageUp,
    FindCharForward { ch: char, till: bool },
    FindCharBackward { ch: char, till: bool },
    RepeatFindChar { ch: char, backward: bool, till: bool },
}

/// Computed result of applying a `Motion` from a cursor position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionOutcome {
    pub cursor: usize,
    pub goal_column: Option<usize>,
    pub viewport: Option<Viewport>,
    /// `(start_byte, end_byte, is_linewise)` for operators when the motion succeeds.
    pub op_range: Option<(usize, usize, bool)>,
}

#[must_use]
pub fn line_bounds(rope: &Rope, line_idx: usize) -> (usize, usize, usize) {
    let total_lines = rope.len_lines().max(1);
    let safe_line = line_idx.min(total_lines.saturating_sub(1));
    let start = rope.line_to_byte(safe_line);
    let Some(slice) = rope.get_line(safe_line) else {
        return (start, start, start);
    };
    let content_end = start.saturating_add(rope_line_content_byte_len(slice));
    let full_end = start.saturating_add(slice.len_bytes());
    (start, content_end, full_end)
}

#[must_use]
pub fn is_blank_line(rope: &Rope, line_idx: usize) -> bool {
    let (start, content_end, _) = line_bounds(rope, line_idx);
    let start_char = rope.byte_to_char(start);
    let end_char = rope.byte_to_char(content_end);
    (start_char..end_char).all(|idx| rope.get_char(idx).is_some_and(char::is_whitespace))
}

#[must_use]
pub fn char_len_at_byte(rope: &Rope, byte_offset: usize) -> usize {
    let clamped = clamp_byte_to_char_boundary(rope, byte_offset);
    let char_idx = rope.byte_to_char(clamped);
    rope.get_char(char_idx).map_or(0, char::len_utf8)
}

#[must_use]
pub fn clamp_normal_cursor(rope: &Rope, byte_offset: usize) -> usize {
    let aligned = clamp_byte_to_char_boundary(rope, byte_offset);
    let line_idx = rope.byte_to_line(aligned);
    let (line_start, content_end, _) = line_bounds(rope, line_idx);
    if content_end <= line_start {
        return line_start;
    }
    let last_char = prev_char_byte(rope, content_end);
    aligned.clamp(line_start, last_char)
}

#[must_use]
pub fn clamp_insert_cursor(rope: &Rope, byte_offset: usize) -> usize {
    let aligned = clamp_byte_to_char_boundary(rope, byte_offset);
    let line_idx = rope.byte_to_line(aligned);
    let (line_start, content_end, _) = line_bounds(rope, line_idx);
    aligned.clamp(line_start, content_end)
}

#[must_use]
pub fn char_col_on_line(rope: &Rope, line_idx: usize, byte_offset: usize) -> usize {
    let aligned = clamp_byte_to_char_boundary(rope, byte_offset);
    let line_start_char = rope.line_to_char(line_idx.min(rope.len_lines().saturating_sub(1)));
    let cur_char = rope.byte_to_char(aligned);
    cur_char.saturating_sub(line_start_char)
}

#[must_use]
pub fn byte_at_line_char_col(
    rope: &Rope,
    line_idx: usize,
    col_chars: usize,
    allow_line_end: bool,
) -> usize {
    let total_lines = rope.len_lines().max(1);
    let safe_line = line_idx.min(total_lines.saturating_sub(1));
    let (line_start, content_end, _) = line_bounds(rope, safe_line);
    if content_end <= line_start {
        return line_start;
    }
    let line_start_char = rope.line_to_char(safe_line);
    let content_end_char = rope.byte_to_char(content_end);
    let line_chars = content_end_char.saturating_sub(line_start_char);
    let max_col = if allow_line_end {
        line_chars
    } else {
        line_chars.saturating_sub(1)
    };
    let target_char = line_start_char.saturating_add(col_chars.min(max_col));
    rope.char_to_byte(target_char)
}

#[must_use]
pub fn first_non_blank_byte(rope: &Rope, line_idx: usize, allow_line_end: bool) -> usize {
    let total_lines = rope.len_lines().max(1);
    let safe_line = line_idx.min(total_lines.saturating_sub(1));
    let (line_start, content_end, _) = line_bounds(rope, safe_line);
    let start_char = rope.byte_to_char(line_start);
    let end_char = rope.byte_to_char(content_end);

    for char_idx in start_char..end_char {
        if let Some(ch) = rope.get_char(char_idx)
            && !ch.is_whitespace()
        {
            return rope.char_to_byte(char_idx);
        }
    }

    if allow_line_end {
        content_end
    } else {
        clamp_normal_cursor(rope, content_end)
    }
}

/// Compute the byte deletion range and yanked text for deleting/yanking lines `start_line..=end_line`.
#[must_use]
pub fn linewise_span(rope: &Rope, start_line: usize, end_line: usize) -> (usize, usize, String) {
    let total_lines = rope.len_lines().max(1);
    let lo = start_line.min(end_line).min(total_lines.saturating_sub(1));
    let hi = start_line.max(end_line).min(total_lines.saturating_sub(1));

    let (first_start, _, _) = line_bounds(rope, lo);
    let (_, _, last_full_end) = line_bounds(rope, hi);

    let mut yanked = rope
        .get_byte_slice(first_start..last_full_end)
        .map_or_else(String::new, |s| s.to_string());
    if !yanked.ends_with('\n') {
        yanked.push('\n');
    }

    let (del_start, del_end) = if hi.saturating_add(1) < total_lines {
        (first_start, last_full_end)
    } else if lo > 0 {
        let (_, prev_content_end, _) = line_bounds(rope, lo.saturating_sub(1));
        (prev_content_end, last_full_end)
    } else {
        (first_start, last_full_end)
    };

    (del_start, del_end, yanked)
}

#[must_use]
pub fn ensure_cursor_visible(
    rope: &Rope,
    viewport: Viewport,
    cursor_byte: usize,
    scrolloff: usize,
) -> Option<Viewport> {
    if viewport.height_rows == 0 {
        return None;
    }
    let line = rope.byte_to_line(clamp_byte_to_char_boundary(rope, cursor_byte));
    let total_lines = rope.len_lines().max(1);
    let margin = scrolloff.min(viewport.height_rows.saturating_sub(1) / 2);
    let mut updated = viewport;

    let top_limit = updated.scroll_line.saturating_add(margin);
    let bottom_limit = updated
        .scroll_line
        .saturating_add(viewport.height_rows.saturating_sub(1))
        .saturating_sub(margin);

    if line < top_limit {
        updated.scroll_line = line.saturating_sub(margin);
    } else if line > bottom_limit {
        let max_scroll = total_lines
            .saturating_sub(viewport.height_rows)
            .max(viewport.scroll_line);
        updated.scroll_line = line
            .saturating_add(1)
            .saturating_add(margin)
            .saturating_sub(viewport.height_rows)
            .min(max_scroll);
    }
    (updated != viewport).then_some(updated)
}

/// Resolve a `Motion` from `(head, goal_column, viewport)` with repeat `count`.
/// Set `for_change` when resolving for the `c` operator (`cw` / `cW` stops before trailing whitespace).
#[must_use]
pub fn resolve_motion(
    rope: &Rope,
    head: usize,
    goal_column: Option<usize>,
    viewport: Viewport,
    motion: Motion,
    count: usize,
    for_change: bool,
) -> MotionOutcome {
    resolve_motion_with_scrolloff(rope, head, goal_column, viewport, motion, count, for_change, 0)
}

/// Resolve a `Motion` while keeping `scrolloff` lines of viewport margin around the cursor.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn resolve_motion_with_scrolloff(
    rope: &Rope,
    head: usize,
    goal_column: Option<usize>,
    viewport: Viewport,
    motion: Motion,
    count: usize,
    for_change: bool,
    scrolloff: usize,
) -> MotionOutcome {
    let count = count.max(1);
    let head = clamp_normal_cursor(rope, head);
    let cur_line = rope.byte_to_line(head);
    let (line_start, content_end, _) = line_bounds(rope, cur_line);
    let total_lines = rope.len_lines().max(1);

    match motion {
        Motion::Left => {
            let mut pos = head;
            for _ in 0..count {
                if pos <= line_start {
                    break;
                }
                pos = prev_char_byte(rope, pos);
            }
            let col = char_col_on_line(rope, cur_line, pos);
            let op_range = (pos < head).then_some((pos, head, false));
            MotionOutcome {
                cursor: pos,
                goal_column: Some(col),
                viewport: None,
                op_range,
            }
        }
        Motion::Right => {
            let mut pos = head;
            let mut op_end = head;
            for _ in 0..count {
                if op_end < content_end {
                    op_end = next_char_byte(rope, op_end);
                }
                let last_char = if content_end > line_start {
                    prev_char_byte(rope, content_end)
                } else {
                    line_start
                };
                if pos < last_char {
                    pos = next_char_byte(rope, pos);
                }
            }
            let col = char_col_on_line(rope, cur_line, pos);
            let op_range = (op_end > head).then_some((head, op_end, false));
            MotionOutcome {
                cursor: pos,
                goal_column: Some(col),
                viewport: None,
                op_range,
            }
        }
        Motion::Down | Motion::Up => {
            let desired_col = goal_column.unwrap_or_else(|| char_col_on_line(rope, cur_line, head));
            let target_line = match motion {
                Motion::Down => cur_line
                    .saturating_add(count)
                    .min(total_lines.saturating_sub(1)),
                Motion::Up => cur_line.saturating_sub(count),
                _ => cur_line,
            };
            let cursor = byte_at_line_char_col(rope, target_line, desired_col, false);
            let vp = ensure_cursor_visible(rope, viewport, cursor, scrolloff);
            let (s, e, _) = linewise_span(rope, cur_line, target_line);
            MotionOutcome {
                cursor,
                goal_column: Some(desired_col),
                viewport: vp,
                op_range: Some((s, e, true)),
            }
        }
        Motion::LineStart => {
            let op_range = (line_start < head).then_some((line_start, head, false));
            MotionOutcome {
                cursor: line_start,
                goal_column: Some(0),
                viewport: None,
                op_range,
            }
        }
        Motion::LineFirstNonBlank => {
            let target = first_non_blank_byte(rope, cur_line, false);
            let col = char_col_on_line(rope, cur_line, target);
            let lo = head.min(target);
            let hi = head.max(target);
            let op_range = (lo < hi).then_some((lo, hi, false));
            MotionOutcome {
                cursor: target,
                goal_column: Some(col),
                viewport: None,
                op_range,
            }
        }
        Motion::LineEnd => {
            let mut target_line = cur_line;
            if count > 1 {
                target_line = cur_line
                    .saturating_add(count.saturating_sub(1))
                    .min(total_lines.saturating_sub(1));
            }
            let (t_start, t_content_end, _) = line_bounds(rope, target_line);
            let cursor = if t_content_end > t_start {
                prev_char_byte(rope, t_content_end)
            } else {
                t_start
            };
            let op_range = (t_content_end > head).then_some((head, t_content_end, false));
            MotionOutcome {
                cursor,
                goal_column: Some(usize::MAX),
                viewport: ensure_cursor_visible(rope, viewport, cursor, scrolloff),
                op_range,
            }
        }
        Motion::FileStart { line } | Motion::FileEnd { line } => {
            let target_line = match (motion, line) {
                (_, Some(one_based)) => one_based
                    .saturating_sub(1)
                    .min(total_lines.saturating_sub(1)),
                (Motion::FileStart { .. }, None) => 0,
                (Motion::FileEnd { .. }, None) => total_lines.saturating_sub(1),
                _ => cur_line,
            };
            let cursor = first_non_blank_byte(rope, target_line, false);
            let col = char_col_on_line(rope, target_line, cursor);
            let (s, e, _) = linewise_span(rope, cur_line, target_line);
            MotionOutcome {
                cursor,
                goal_column: Some(col),
                viewport: ensure_cursor_visible(rope, viewport, cursor, scrolloff),
                op_range: Some((s, e, true)),
            }
        }
        Motion::HalfPageDown | Motion::HalfPageUp => {
            let half = (viewport.height_rows / 2).max(1);
            let step = half.saturating_mul(count);
            let desired_col = goal_column.unwrap_or_else(|| char_col_on_line(rope, cur_line, head));
            let max_line = total_lines.saturating_sub(1);
            let (target_line, new_scroll) = match motion {
                Motion::HalfPageDown => (
                    cur_line.saturating_add(step).min(max_line),
                    viewport.scroll_line.saturating_add(step).min(max_line),
                ),
                Motion::HalfPageUp => (
                    cur_line.saturating_sub(step),
                    viewport.scroll_line.saturating_sub(step),
                ),
                _ => (cur_line, viewport.scroll_line),
            };
            let cursor = byte_at_line_char_col(rope, target_line, desired_col, false);
            let mut updated_vp = viewport;
            updated_vp.scroll_line = new_scroll;
            let (s, e, _) = linewise_span(rope, cur_line, target_line);
            MotionOutcome {
                cursor,
                goal_column: Some(desired_col),
                viewport: Some(updated_vp),
                op_range: Some((s, e, true)),
            }
        }
        Motion::WordForward => {
            resolve_word_forward(rope, head, viewport, count, for_change, false, scrolloff)
        }
        Motion::WordBackward => resolve_word_backward(rope, head, viewport, count, false, scrolloff),
        Motion::WordEnd => resolve_word_end(rope, head, viewport, count, false, scrolloff),
        Motion::WordEndBackward => {
            resolve_word_end_backward(rope, head, viewport, count, false, scrolloff)
        }
        Motion::BigWordForward => {
            resolve_word_forward(rope, head, viewport, count, for_change, true, scrolloff)
        }
        Motion::BigWordBackward => resolve_word_backward(rope, head, viewport, count, true, scrolloff),
        Motion::BigWordEnd => resolve_word_end(rope, head, viewport, count, true, scrolloff),
        Motion::BigWordEndBackward => {
            resolve_word_end_backward(rope, head, viewport, count, true, scrolloff)
        }
        Motion::MatchingBracket => resolve_matching_bracket(rope, head, cur_line, viewport, scrolloff),
        Motion::ParagraphBackward => {
            resolve_paragraph_backward(rope, head, viewport, count, scrolloff)
        }
        Motion::ParagraphForward => resolve_paragraph_forward(rope, head, viewport, count, scrolloff),
        Motion::ViewportTop | Motion::ViewportMiddle | Motion::ViewportBottom => {
            resolve_viewport_motion(rope, cur_line, viewport, motion, count, scrolloff)
        }
        Motion::FindCharForward { ch, till } => {
            resolve_find_forward(rope, head, cur_line, ch, till, count, false)
        }
        Motion::FindCharBackward { ch, till } => {
            resolve_find_backward(rope, head, cur_line, ch, till, count, false)
        }
        Motion::RepeatFindChar { ch, backward, till } => {
            if backward {
                resolve_find_backward(rope, head, cur_line, ch, till, count, till)
            } else {
                resolve_find_forward(rope, head, cur_line, ch, till, count, till)
            }
        }
    }
}

fn same_word_unit(a: char, b: char, big_word: bool) -> bool {
    if big_word {
        !a.is_whitespace() && !b.is_whitespace()
    } else {
        classify_char(a) == classify_char(b)
    }
}

fn resolve_word_forward(
    rope: &Rope,
    head: usize,
    viewport: Viewport,
    count: usize,
    for_change: bool,
    big_word: bool,
    scrolloff: usize,
) -> MotionOutcome {
    if for_change {
        let head_char_idx = rope.byte_to_char(head);
        if let Some(ch) = rope.get_char(head_char_idx)
            && !ch.is_whitespace()
        {
            return resolve_change_word_forward(rope, head, viewport, count, big_word, scrolloff);
        }
    }

    let total_chars = rope.len_chars();
    let mut char_idx = rope.byte_to_char(head);
    let mut prev_step_start = char_idx;

    for _ in 0..count {
        prev_step_start = char_idx;
        if char_idx >= total_chars {
            break;
        }
        let Some(c0) = rope.get_char(char_idx) else {
            break;
        };

        if c0 == '\n' {
            char_idx = char_idx.saturating_add(1);
            char_idx = skip_leading_horizontal_ws_if_non_empty_line(rope, char_idx);
        } else if c0.is_whitespace() {
            while char_idx < total_chars {
                let Some(c) = rope.get_char(char_idx) else {
                    break;
                };
                if c == '\n' {
                    char_idx = char_idx.saturating_add(1);
                    char_idx = skip_leading_horizontal_ws_if_non_empty_line(rope, char_idx);
                    break;
                }
                if !c.is_whitespace() {
                    break;
                }
                char_idx = char_idx.saturating_add(1);
            }
        } else {
            while char_idx < total_chars {
                let Some(c) = rope.get_char(char_idx) else {
                    break;
                };
                if !same_word_unit(c, c0, big_word) {
                    break;
                }
                char_idx = char_idx.saturating_add(1);
            }
            while char_idx < total_chars {
                let Some(c) = rope.get_char(char_idx) else {
                    break;
                };
                if c == '\n' {
                    char_idx = char_idx.saturating_add(1);
                    char_idx = skip_leading_horizontal_ws_if_non_empty_line(rope, char_idx);
                    break;
                }
                if !c.is_whitespace() {
                    break;
                }
                char_idx = char_idx.saturating_add(1);
            }
        }
    }

    let raw_target_byte = rope.char_to_byte(char_idx.min(total_chars));
    let cursor = if raw_target_byte >= rope.len_bytes() {
        clamp_normal_cursor(rope, rope.len_bytes())
    } else {
        clamp_normal_cursor(rope, raw_target_byte)
    };
    let cursor_line = rope.byte_to_line(cursor);
    let col = char_col_on_line(rope, cursor_line, cursor);

    // Operator range: if the final step crossed a newline, clamp to end of the line where that step started.
    let prev_byte = rope.char_to_byte(prev_step_start.min(total_chars));
    let prev_line = rope.byte_to_line(prev_byte);
    let target_line = if raw_target_byte >= rope.len_bytes() {
        rope.len_lines().saturating_sub(1)
    } else {
        rope.byte_to_line(raw_target_byte)
    };

    let op_end = if raw_target_byte >= rope.len_bytes() {
        rope.len_bytes()
    } else if target_line > prev_line {
        let (p_start, p_content_end, _) = line_bounds(rope, prev_line);
        if p_content_end > p_start && head < p_content_end {
            p_content_end
        } else {
            raw_target_byte
        }
    } else {
        raw_target_byte
    };

    let op_range = (op_end > head).then_some((head, op_end, false));
    MotionOutcome {
        cursor,
        goal_column: Some(col),
        viewport: ensure_cursor_visible(rope, viewport, cursor, scrolloff),
        op_range,
    }
}

fn resolve_change_word_forward(
    rope: &Rope,
    head: usize,
    viewport: Viewport,
    count: usize,
    big_word: bool,
    scrolloff: usize,
) -> MotionOutcome {
    let total_chars = rope.len_chars();
    let mut char_idx = rope.byte_to_char(head);

    for step in 0..count {
        if step > 0 {
            while char_idx < total_chars {
                let Some(c) = rope.get_char(char_idx) else {
                    break;
                };
                if !c.is_whitespace() {
                    break;
                }
                char_idx = char_idx.saturating_add(1);
            }
        }
        if char_idx >= total_chars {
            break;
        }
        if let Some(c0) = rope.get_char(char_idx) {
            while char_idx < total_chars {
                let Some(c) = rope.get_char(char_idx) else {
                    break;
                };
                if c.is_whitespace() || !same_word_unit(c, c0, big_word) {
                    break;
                }
                char_idx = char_idx.saturating_add(1);
            }
        }
    }

    let op_end = rope.char_to_byte(char_idx.min(total_chars));
    let cursor = if op_end > head {
        clamp_normal_cursor(rope, prev_char_byte(rope, op_end))
    } else {
        head
    };
    let line = rope.byte_to_line(cursor);
    let col = char_col_on_line(rope, line, cursor);
    let op_range = (op_end > head).then_some((head, op_end, false));

    MotionOutcome {
        cursor,
        goal_column: Some(col),
        viewport: ensure_cursor_visible(rope, viewport, cursor, scrolloff),
        op_range,
    }
}

fn skip_leading_horizontal_ws_if_non_empty_line(rope: &Rope, mut char_idx: usize) -> usize {
    let total = rope.len_chars();
    if char_idx >= total {
        return char_idx;
    }
    if rope.get_char(char_idx) == Some('\n') || rope.get_char(char_idx) == Some('\r') {
        return char_idx;
    }
    while char_idx < total {
        let Some(c) = rope.get_char(char_idx) else {
            break;
        };
        if c == '\n' || !c.is_whitespace() {
            break;
        }
        char_idx = char_idx.saturating_add(1);
    }
    char_idx
}

fn resolve_word_backward(
    rope: &Rope,
    head: usize,
    viewport: Viewport,
    count: usize,
    big_word: bool,
    scrolloff: usize,
) -> MotionOutcome {
    let mut char_idx = rope.byte_to_char(head);
    for _ in 0..count {
        if char_idx == 0 {
            break;
        }
        char_idx = char_idx.saturating_sub(1);

        while char_idx > 0 {
            let Some(c) = rope.get_char(char_idx) else {
                break;
            };
            if !c.is_whitespace() {
                break;
            }
            if c == '\n' {
                let prev_idx = char_idx.saturating_sub(1);
                let prev_char = (char_idx > 0).then(|| rope.get_char(prev_idx)).flatten();
                let is_empty_line = char_idx == 0
                    || prev_char == Some('\n')
                    || (prev_char == Some('\r')
                        && (prev_idx == 0
                            || rope.get_char(prev_idx.saturating_sub(1)) == Some('\n')));
                if is_empty_line {
                    break;
                }
            }
            char_idx = char_idx.saturating_sub(1);
        }

        if let Some(c0) = rope.get_char(char_idx)
            && !c0.is_whitespace()
        {
            while char_idx > 0 {
                let prev = char_idx.saturating_sub(1);
                let Some(pc) = rope.get_char(prev) else {
                    break;
                };
                if pc == '\n' || !same_word_unit(pc, c0, big_word) {
                    break;
                }
                char_idx = prev;
            }
        }
    }

    let cursor = clamp_normal_cursor(rope, rope.char_to_byte(char_idx));
    let line = rope.byte_to_line(cursor);
    let col = char_col_on_line(rope, line, cursor);
    let op_range = (cursor < head).then_some((cursor, head, false));
    MotionOutcome {
        cursor,
        goal_column: Some(col),
        viewport: ensure_cursor_visible(rope, viewport, cursor, scrolloff),
        op_range,
    }
}

fn resolve_word_end(
    rope: &Rope,
    head: usize,
    viewport: Viewport,
    count: usize,
    big_word: bool,
    scrolloff: usize,
) -> MotionOutcome {
    let total_chars = rope.len_chars();
    let mut char_idx = rope.byte_to_char(head);

    for _ in 0..count {
        if char_idx.saturating_add(1) >= total_chars {
            break;
        }
        char_idx = char_idx.saturating_add(1);
        while char_idx < total_chars {
            let Some(c) = rope.get_char(char_idx) else {
                break;
            };
            if !c.is_whitespace() {
                break;
            }
            char_idx = char_idx.saturating_add(1);
        }
        if char_idx >= total_chars {
            break;
        }
        if let Some(c0) = rope.get_char(char_idx) {
            while char_idx.saturating_add(1) < total_chars {
                let next = char_idx.saturating_add(1);
                let Some(nc) = rope.get_char(next) else {
                    break;
                };
                if nc.is_whitespace() || !same_word_unit(nc, c0, big_word) {
                    break;
                }
                char_idx = next;
            }
        }
    }

    let raw_byte = rope.char_to_byte(char_idx.min(total_chars));
    let cursor = clamp_normal_cursor(rope, raw_byte);
    let line = rope.byte_to_line(cursor);
    let col = char_col_on_line(rope, line, cursor);
    let end_byte = cursor.saturating_add(char_len_at_byte(rope, cursor));
    let op_range = (end_byte > head).then_some((head, end_byte, false));

    MotionOutcome {
        cursor,
        goal_column: Some(col),
        viewport: ensure_cursor_visible(rope, viewport, cursor, scrolloff),
        op_range,
    }
}

fn resolve_word_end_backward(
    rope: &Rope,
    head: usize,
    viewport: Viewport,
    count: usize,
    big_word: bool,
    scrolloff: usize,
) -> MotionOutcome {
    let mut char_idx = rope.byte_to_char(head);
    for _ in 0..count {
        if char_idx == 0 {
            break;
        }
        if let Some(c0) = rope.get_char(char_idx)
            && !c0.is_whitespace()
        {
            while char_idx > 0 {
                let prev = char_idx.saturating_sub(1);
                let Some(pc) = rope.get_char(prev) else {
                    break;
                };
                if pc.is_whitespace() || !same_word_unit(pc, c0, big_word) {
                    break;
                }
                char_idx = prev;
            }
        }
        if char_idx == 0 {
            break;
        }
        char_idx = char_idx.saturating_sub(1);
        while char_idx > 0 {
            let Some(c) = rope.get_char(char_idx) else {
                break;
            };
            if !c.is_whitespace() {
                break;
            }
            char_idx = char_idx.saturating_sub(1);
        }
    }

    let cursor = clamp_normal_cursor(rope, rope.char_to_byte(char_idx));
    let line = rope.byte_to_line(cursor);
    let col = char_col_on_line(rope, line, cursor);
    let (_, head_content_end, _) = line_bounds(rope, rope.byte_to_line(head));
    let op_end = if head < head_content_end {
        head.saturating_add(char_len_at_byte(rope, head))
    } else {
        head
    };
    let op_range = (cursor < head).then_some((cursor, op_end, false));
    MotionOutcome {
        cursor,
        goal_column: Some(col),
        viewport: ensure_cursor_visible(rope, viewport, cursor, scrolloff),
        op_range,
    }
}

const fn bracket_pair_for(ch: char) -> Option<(char, char, bool)> {
    match ch {
        '(' => Some(('(', ')', true)),
        ')' => Some(('(', ')', false)),
        '[' => Some(('[', ']', true)),
        ']' => Some(('[', ']', false)),
        '{' => Some(('{', '}', true)),
        '}' => Some(('{', '}', false)),
        '<' => Some(('<', '>', true)),
        '>' => Some(('<', '>', false)),
        _ => None,
    }
}

fn resolve_matching_bracket(
    rope: &Rope,
    head: usize,
    cur_line: usize,
    viewport: Viewport,
    scrolloff: usize,
) -> MotionOutcome {
    let head_char = rope.byte_to_char(head);
    let (_, content_end, _) = line_bounds(rope, cur_line);
    let line_end_char = rope.byte_to_char(content_end);

    let mut found_start = None;
    for idx in head_char..line_end_char {
        if let Some(ch) = rope.get_char(idx)
            && let Some(spec) = bracket_pair_for(ch)
        {
            found_start = Some((idx, spec));
            break;
        }
    }

    let Some((start_idx, (open, close, forward))) = found_start else {
        return MotionOutcome {
            cursor: head,
            goal_column: None,
            viewport: None,
            op_range: None,
        };
    };

    let total_chars = rope.len_chars();
    let mut depth = 0usize;
    let match_idx = if forward {
        let mut res = None;
        for idx in start_idx.saturating_add(1)..total_chars {
            match rope.get_char(idx) {
                Some(c) if c == open => depth = depth.saturating_add(1),
                Some(c) if c == close => {
                    if depth == 0 {
                        res = Some(idx);
                        break;
                    }
                    depth = depth.saturating_sub(1);
                }
                _ => {}
            }
        }
        res
    } else {
        let mut res = None;
        for idx in (0..start_idx).rev() {
            match rope.get_char(idx) {
                Some(c) if c == close => depth = depth.saturating_add(1),
                Some(c) if c == open => {
                    if depth == 0 {
                        res = Some(idx);
                        break;
                    }
                    depth = depth.saturating_sub(1);
                }
                _ => {}
            }
        }
        res
    };

    let Some(target_idx) = match_idx else {
        return MotionOutcome {
            cursor: head,
            goal_column: None,
            viewport: None,
            op_range: None,
        };
    };

    let cursor = clamp_normal_cursor(rope, rope.char_to_byte(target_idx));
    let target_line = rope.byte_to_line(cursor);
    let col = char_col_on_line(rope, target_line, cursor);
    let lo = head.min(cursor);
    let hi = head.max(cursor);
    let op_end = inclusive_char_end_byte(rope, hi, false);
    let op_range = (op_end > lo).then_some((lo, op_end, false));

    MotionOutcome {
        cursor,
        goal_column: Some(col),
        viewport: ensure_cursor_visible(rope, viewport, cursor, scrolloff),
        op_range,
    }
}

fn resolve_paragraph_forward(
    rope: &Rope,
    head: usize,
    viewport: Viewport,
    count: usize,
    scrolloff: usize,
) -> MotionOutcome {
    let total_lines = rope.len_lines().max(1);
    let mut line = rope.byte_to_line(head);
    let mut hit_eof = false;

    for _ in 0..count {
        while line < total_lines && is_blank_line(rope, line) {
            line = line.saturating_add(1);
        }
        while line < total_lines && !is_blank_line(rope, line) {
            line = line.saturating_add(1);
        }
        if line >= total_lines {
            hit_eof = true;
            break;
        }
    }

    if !hit_eof && line < total_lines {
        let (target, _, _) = line_bounds(rope, line);
        let col = char_col_on_line(rope, line, target);
        let op_range = (target > head).then_some((head, target, false));
        MotionOutcome {
            cursor: target,
            goal_column: Some(col),
            viewport: ensure_cursor_visible(rope, viewport, target, scrolloff),
            op_range,
        }
    } else {
        let cursor = clamp_normal_cursor(rope, rope.len_bytes());
        let cursor_line = rope.byte_to_line(cursor);
        let col = char_col_on_line(rope, cursor_line, cursor);
        let op_end = rope.len_bytes();
        let op_range = (op_end > head).then_some((head, op_end, false));
        MotionOutcome {
            cursor,
            goal_column: Some(col),
            viewport: ensure_cursor_visible(rope, viewport, cursor, scrolloff),
            op_range,
        }
    }
}

fn resolve_paragraph_backward(
    rope: &Rope,
    head: usize,
    viewport: Viewport,
    count: usize,
    scrolloff: usize,
) -> MotionOutcome {
    let mut line = rope.byte_to_line(head);

    for _ in 0..count {
        if line == 0 {
            break;
        }
        while line > 0 && is_blank_line(rope, line) {
            line = line.saturating_sub(1);
        }
        while line > 0 && !is_blank_line(rope, line) {
            line = line.saturating_sub(1);
        }
    }

    let (cursor, _, _) = line_bounds(rope, line);
    let col = char_col_on_line(rope, line, cursor);
    let op_range = (cursor < head).then_some((cursor, head, false));
    MotionOutcome {
        cursor,
        goal_column: Some(col),
        viewport: ensure_cursor_visible(rope, viewport, cursor, scrolloff),
        op_range,
    }
}

fn resolve_viewport_motion(
    rope: &Rope,
    cur_line: usize,
    viewport: Viewport,
    motion: Motion,
    count: usize,
    scrolloff: usize,
) -> MotionOutcome {
    let total_lines = rope.len_lines().max(1);
    let max_line = total_lines.saturating_sub(1);
    let top = viewport.scroll_line.min(max_line);
    let height = viewport.height_rows.max(1);
    let visible_end = top.saturating_add(height.saturating_sub(1)).min(max_line);
    let margin = scrolloff.min(height.saturating_sub(1) / 2);

    let target_line = match motion {
        Motion::ViewportTop => {
            let min_off = if top > 0 { margin } else { 0 };
            top.saturating_add(count.saturating_sub(1).max(min_off))
                .min(visible_end)
        }
        Motion::ViewportMiddle => top.saturating_add(visible_end.saturating_sub(top) / 2),
        Motion::ViewportBottom => {
            let min_off = if visible_end < max_line { margin } else { 0 };
            visible_end
                .saturating_sub(count.saturating_sub(1).max(min_off))
                .max(top)
        }
        _ => cur_line,
    };

    let cursor = first_non_blank_byte(rope, target_line, false);
    let col = char_col_on_line(rope, target_line, cursor);
    let (s, e, _) = linewise_span(rope, cur_line, target_line);
    MotionOutcome {
        cursor,
        goal_column: Some(col),
        viewport: ensure_cursor_visible(rope, viewport, cursor, scrolloff),
        op_range: Some((s, e, true)),
    }
}

fn resolve_find_forward(
    rope: &Rope,
    head: usize,
    cur_line: usize,
    target: char,
    till: bool,
    count: usize,
    skip_adjacent_till: bool,
) -> MotionOutcome {
    let (_, content_end, _) = line_bounds(rope, cur_line);
    let mut start_char = rope.byte_to_char(next_char_byte(rope, head));
    let end_char = rope.byte_to_char(content_end);
    if skip_adjacent_till && start_char < end_char && rope.get_char(start_char) == Some(target) {
        start_char = start_char.saturating_add(1);
    }

    let mut remaining = count;
    let mut found_char_idx = None;
    for idx in start_char..end_char {
        if rope.get_char(idx) == Some(target) {
            remaining = remaining.saturating_sub(1);
            if remaining == 0 {
                found_char_idx = Some(idx);
                break;
            }
        }
    }

    let Some(match_char_idx) = found_char_idx else {
        return MotionOutcome {
            cursor: head,
            goal_column: None,
            viewport: None,
            op_range: None,
        };
    };

    let target_char_idx = if till {
        match_char_idx.saturating_sub(1)
    } else {
        match_char_idx
    };
    let cursor = clamp_normal_cursor(rope, rope.char_to_byte(target_char_idx));
    let col = char_col_on_line(rope, cur_line, cursor);
    let end_byte = cursor.saturating_add(char_len_at_byte(rope, cursor));
    let op_range = (end_byte > head).then_some((head, end_byte, false));

    MotionOutcome {
        cursor,
        goal_column: Some(col),
        viewport: None,
        op_range,
    }
}

fn resolve_find_backward(
    rope: &Rope,
    head: usize,
    cur_line: usize,
    target: char,
    till: bool,
    count: usize,
    skip_adjacent_till: bool,
) -> MotionOutcome {
    let (line_start, _, _) = line_bounds(rope, cur_line);
    let start_char = rope.byte_to_char(line_start);
    let mut head_char = rope.byte_to_char(head);
    if skip_adjacent_till
        && head_char > start_char
        && rope.get_char(head_char.saturating_sub(1)) == Some(target)
    {
        head_char = head_char.saturating_sub(1);
    }

    let mut remaining = count;
    let mut found_char_idx = None;
    for idx in (start_char..head_char).rev() {
        if rope.get_char(idx) == Some(target) {
            remaining = remaining.saturating_sub(1);
            if remaining == 0 {
                found_char_idx = Some(idx);
                break;
            }
        }
    }

    let Some(match_char_idx) = found_char_idx else {
        return MotionOutcome {
            cursor: head,
            goal_column: None,
            viewport: None,
            op_range: None,
        };
    };

    let target_char_idx = if till {
        match_char_idx.saturating_add(1)
    } else {
        match_char_idx
    };
    let cursor = clamp_normal_cursor(rope, rope.char_to_byte(target_char_idx));
    let col = char_col_on_line(rope, cur_line, cursor);
    let op_range = (cursor < head).then_some((cursor, head, false));

    MotionOutcome {
        cursor,
        goal_column: Some(col),
        viewport: None,
        op_range,
    }
}

/// Return the exclusive end byte covering the character (or newline when `include_newline`) at `hi`.
#[must_use]
pub(crate) fn inclusive_char_end_byte(rope: &Rope, hi: usize, include_newline: bool) -> usize {
    let hi_line = rope.byte_to_line(hi);
    let (_, hi_content_end, hi_full_end) = line_bounds(rope, hi_line);
    if hi < hi_content_end {
        hi.saturating_add(char_len_at_byte(rope, hi))
    } else if include_newline && hi < hi_full_end {
        hi_full_end
    } else {
        hi
    }
}

/// Return the inclusive charwise byte range `(start, end_exclusive)` for a visual `Selection`.
#[must_use]
pub(crate) fn visual_charwise_range(rope: &Rope, sel: Selection) -> (usize, usize) {
    let a = clamp_byte_to_char_boundary(rope, sel.anchor);
    let b = clamp_byte_to_char_boundary(rope, sel.head);
    let lo = a.min(b);
    let hi = a.max(b);
    (lo, inclusive_char_end_byte(rope, hi, true))
}

/// Return the ordered 0-based line range `(lo, hi)` spanned by `anchor` and `head`.
#[must_use]
pub(crate) fn visual_line_range(rope: &Rope, anchor: usize, head: usize) -> (usize, usize) {
    let l1 = rope.byte_to_line(clamp_byte_to_char_boundary(rope, anchor));
    let l2 = rope.byte_to_line(clamp_byte_to_char_boundary(rope, head));
    (l1.min(l2), l1.max(l2))
}
