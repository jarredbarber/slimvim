use ropey::Rope;

/// Clamp `byte_offset` to `[0, rope.len_bytes()]` and floor to the nearest
/// UTF-8 character boundary without panicking.
#[must_use]
pub fn clamp_byte_to_char_boundary(rope: &Rope, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(rope.len_bytes());
    let char_idx = rope.byte_to_char(clamped);
    rope.char_to_byte(char_idx)
}

/// Return the UTF-8 byte offset of the character immediately before `byte_offset`,
/// or `0` if `byte_offset` is at the start of `rope`.
#[must_use]
pub fn prev_char_byte(rope: &Rope, byte_offset: usize) -> usize {
    let clamped = clamp_byte_to_char_boundary(rope, byte_offset);
    if clamped == 0 {
        return 0;
    }
    let char_idx = rope.byte_to_char(clamped);
    rope.char_to_byte(char_idx.saturating_sub(1))
}

/// Return the UTF-8 byte offset of the character immediately after `byte_offset`,
/// or `rope.len_bytes()` if `byte_offset` is at the end of `rope`.
#[must_use]
pub fn next_char_byte(rope: &Rope, byte_offset: usize) -> usize {
    let clamped = clamp_byte_to_char_boundary(rope, byte_offset);
    let char_idx = rope.byte_to_char(clamped);
    if char_idx < rope.len_chars() {
        rope.char_to_byte(char_idx.saturating_add(1))
    } else {
        clamped
    }
}

/// Convert a UTF-8 byte offset in `rope` to a UTF-16 code unit offset.
/// Out-of-bounds or mid-character byte offsets clamp safely to the floored character.
#[must_use]
pub fn utf8_byte_to_utf16_offset(rope: &Rope, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(rope.len_bytes());
    let char_idx = rope.byte_to_char(clamped);
    rope.char_to_utf16_cu(char_idx)
}

/// Convert a UTF-16 code unit offset in `rope` to a valid UTF-8 char-boundary byte offset.
/// Out-of-bounds or mid-surrogate offsets clamp safely without panicking.
#[must_use]
pub fn utf16_offset_to_utf8_byte(rope: &Rope, utf16_offset: usize) -> usize {
    let clamped = utf16_offset.min(rope.len_utf16_cu());
    let char_idx = rope.utf16_cu_to_char(clamped);
    rope.char_to_byte(char_idx)
}

/// Convert a UTF-8 byte offset in `rope` to `(0-based line, 0-based UTF-16 column)`.
#[must_use]
pub fn utf8_byte_to_line_col_utf16(rope: &Rope, byte_offset: usize) -> (usize, usize) {
    let clamped = byte_offset.min(rope.len_bytes());
    let char_idx = rope.byte_to_char(clamped);
    let line_idx = rope.char_to_line(char_idx);
    let line_start_char = rope.line_to_char(line_idx);
    let line_start_utf16 = rope.char_to_utf16_cu(line_start_char);
    let target_utf16 = rope.char_to_utf16_cu(char_idx);
    (line_idx, target_utf16.saturating_sub(line_start_utf16))
}

/// Convert `(0-based line, 0-based UTF-16 column)` in `rope` to a valid UTF-8 byte offset.
/// Out-of-range lines or columns clamp safely to the end of the line or buffer.
#[must_use]
pub fn line_col_utf16_to_utf8_byte(rope: &Rope, line: usize, utf16_col: usize) -> usize {
    if rope.len_lines() == 0 {
        return 0;
    }
    if line >= rope.len_lines() {
        return rope.len_bytes();
    }
    let line_slice = rope.line(line);
    let line_utf16_len = line_slice.len_utf16_cu();
    let clamped_col = utf16_col.min(line_utf16_len);
    let col_char = line_slice.utf16_cu_to_char(clamped_col);
    let line_start_char = rope.line_to_char(line);
    rope.char_to_byte(line_start_char.saturating_add(col_char))
}

/// Convert a UTF-8 byte offset in `rope` to `(0-based line, 0-based UTF-8 byte column)`.
#[must_use]
pub fn utf8_byte_to_line_col_utf8(rope: &Rope, byte_offset: usize) -> (usize, usize) {
    let aligned = clamp_byte_to_char_boundary(rope, byte_offset);
    let line = rope.byte_to_line(aligned);
    let line_start_byte = rope.line_to_byte(line);
    (line, aligned.saturating_sub(line_start_byte))
}

/// Convert `(0-based line, 0-based UTF-8 byte column)` in `rope` to a valid UTF-8 byte offset.
/// Out-of-range lines or columns clamp safely and snap to char boundaries without panicking.
#[must_use]
pub fn line_col_utf8_to_utf8_byte(rope: &Rope, line: usize, utf8_col: usize) -> usize {
    if rope.len_lines() == 0 {
        return 0;
    }
    if line >= rope.len_lines() {
        return rope.len_bytes();
    }
    let line_slice = rope.line(line);
    let clamped_col = utf8_col.min(line_slice.len_bytes());
    let line_start_byte = rope.line_to_byte(line);
    clamp_byte_to_char_boundary(rope, line_start_byte.saturating_add(clamped_col))
}

/// Convert a UTF-8 byte offset in `s` to a UTF-16 code unit offset without panicking.
#[must_use]
pub fn str_utf8_to_utf16(s: &str, byte_offset: usize) -> usize {
    let mut clamped = byte_offset.min(s.len());
    while clamped > 0 && !s.is_char_boundary(clamped) {
        clamped = clamped.saturating_sub(1);
    }
    s.get(..clamped)
        .map_or(0, |prefix| prefix.chars().map(char::len_utf16).sum())
}

/// Convert a UTF-16 code unit offset in `s` to a UTF-8 char-boundary byte offset without panicking.
#[must_use]
pub fn str_utf16_to_utf8(s: &str, utf16_offset: usize) -> usize {
    let mut utf16_acc = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        let len16 = ch.len_utf16();
        if utf16_acc.saturating_add(len16) > utf16_offset {
            return byte_idx;
        }
        utf16_acc = utf16_acc.saturating_add(len16);
    }
    s.len()
}

fn trailing_eol_len(line: ropey::RopeSlice<'_>) -> usize {
    let mut chars = line.chars_at(line.len_chars());
    if let Some(last) = chars.prev()
        && last == '\n'
    {
        if let Some(prev) = chars.prev()
            && prev == '\r'
        {
            return 2;
        }
        return 1;
    }
    0
}

/// Byte length of `line` excluding a trailing `\n` or `\r\n`.
#[must_use]
pub fn rope_line_content_byte_len(line: ropey::RopeSlice<'_>) -> usize {
    line.len_bytes().saturating_sub(trailing_eol_len(line))
}

pub(crate) fn rope_line_content_char_len(line: ropey::RopeSlice<'_>) -> usize {
    line.len_chars().saturating_sub(trailing_eol_len(line))
}

/// UTF-16 code unit length of `line` excluding any trailing `\n` or `\r\n`.
#[must_use]
pub fn line_content_utf16_len(rope: &Rope, line: usize) -> usize {
    let Some(line_slice) = rope.get_line(line) else {
        return 0;
    };
    let content_chars = rope_line_content_char_len(line_slice);
    line_slice.slice(..content_chars).len_utf16_cu()
}

/// Convert `(0-based line, 0-based UTF-16 column)` to a UTF-8 byte offset clamped
/// to that line's content (never spilling past a trailing `\n` or `\r\n`).
#[must_use]
pub fn line_content_col_utf16_to_utf8_byte(rope: &Rope, line: usize, utf16_col: usize) -> usize {
    if rope.len_lines() == 0 {
        return 0;
    }
    if line >= rope.len_lines() {
        return rope.len_bytes();
    }
    let line_slice = rope.line(line);
    let content_chars = rope_line_content_char_len(line_slice);
    let content_slice = line_slice.slice(..content_chars);
    let clamped_col = utf16_col.min(content_slice.len_utf16_cu());
    let col_char = content_slice.utf16_cu_to_char(clamped_col);
    let line_start_char = rope.line_to_char(line);
    rope.char_to_byte(line_start_char.saturating_add(col_char))
}

/// Compute the minimal `(start_byte, end_byte, replacement)` diff transforming `old` into `new`
/// on valid UTF-8 `char` boundaries (preserving UTF-16 surrogate pairs).
///
/// When `old_cursor_byte_hint` is provided and an edit is ambiguous across repeated characters,
/// shifts the edit window toward `old_cursor_byte_hint`.
#[must_use]
pub fn diff_utf8_strings(
    old: &str,
    new: &str,
    old_cursor_byte_hint: Option<usize>,
) -> Option<(usize, usize, String)> {
    if old == new {
        return None;
    }

    let mut prefix_bytes = 0usize;
    for (oc, nc) in old.chars().zip(new.chars()) {
        if oc != nc {
            break;
        }
        prefix_bytes = prefix_bytes.saturating_add(oc.len_utf8());
    }

    let old_tail = old.get(prefix_bytes..)?;
    let new_tail = new.get(prefix_bytes..)?;
    let mut suffix_bytes = 0usize;
    for (oc, nc) in old_tail.chars().rev().zip(new_tail.chars().rev()) {
        if oc != nc {
            break;
        }
        suffix_bytes = suffix_bytes.saturating_add(oc.len_utf8());
    }

    let mut start_byte = prefix_bytes;
    let mut end_byte = old.len().saturating_sub(suffix_bytes);
    let mut new_end = new.len().saturating_sub(suffix_bytes);

    if let Some(hint) = old_cursor_byte_hint {
        let clamped_hint = hint.min(old.len());
        if start_byte == end_byte && start_byte > clamped_hint {
            while start_byte > clamped_hint {
                let Some(prev_old_ch) = old.get(..start_byte).and_then(|s| s.chars().next_back())
                else {
                    break;
                };
                let Some(last_new_ch) = new
                    .get(start_byte..new_end)
                    .and_then(|s| s.chars().next_back())
                else {
                    break;
                };
                if prev_old_ch != last_new_ch {
                    break;
                }
                let step = prev_old_ch.len_utf8();
                start_byte = start_byte.saturating_sub(step);
                end_byte = end_byte.saturating_sub(step);
                new_end = new_end.saturating_sub(step);
            }
        } else if start_byte == new_end && end_byte > clamped_hint {
            while end_byte > clamped_hint {
                let Some(prev_old_ch) = old.get(..start_byte).and_then(|s| s.chars().next_back())
                else {
                    break;
                };
                let Some(last_del_ch) = old
                    .get(start_byte..end_byte)
                    .and_then(|s| s.chars().next_back())
                else {
                    break;
                };
                if prev_old_ch != last_del_ch {
                    break;
                }
                let step = prev_old_ch.len_utf8();
                start_byte = start_byte.saturating_sub(step);
                end_byte = end_byte.saturating_sub(step);
                new_end = new_end.saturating_sub(step);
            }
        }
    }

    let replacement = new.get(start_byte..new_end)?.to_owned();
    Some((start_byte, end_byte, replacement))
}
