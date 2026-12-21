use crate::mode_vim::motion::{clamp_normal_cursor, line_bounds};
use crate::mode_vim::regex::{Regex, RegexMatch, is_word_char};
use ropey::Rope;
use slimvim_core::clamp_byte_to_char_boundary;
use std::borrow::Cow;

/// Direction of literal buffer search (`/` vs `?`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchDirection {
    Forward,
    Backward,
}

impl SearchDirection {
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Forward => Self::Backward,
            Self::Backward => Self::Forward,
        }
    }

    #[must_use]
    pub const fn prompt(self) -> &'static str {
        match self {
            Self::Forward => "/",
            Self::Backward => "?",
        }
    }
}

/// Last executed literal search pattern and direction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    pub pattern: String,
    pub direction: SearchDirection,
}

/// Find the `count`-th literal match in `rope` starting from `from_byte` with wrap-around,
/// streaming over `Rope::chunks()` without materializing the buffer as a `String`.
#[must_use]
pub fn find_next_match(
    rope: &Rope,
    pattern: &str,
    from_byte: usize,
    direction: SearchDirection,
    count: usize,
) -> Option<usize> {
    let needle = pattern.as_bytes();
    let m = needle.len();
    let total_bytes = rope.len_bytes();
    if m == 0 || count == 0 || total_bytes < m {
        return None;
    }

    let clamped_from = from_byte.min(total_bytes);
    let (phase1_range, phase2_range) = match direction {
        SearchDirection::Forward => {
            let tail_start = clamped_from.saturating_add(1);
            let head_end = clamped_from.saturating_add(m).min(total_bytes);
            ((tail_start, total_bytes), (0, head_end))
        }
        SearchDirection::Backward => {
            let head_end = if clamped_from == 0 {
                0
            } else {
                clamped_from
                    .saturating_sub(1)
                    .saturating_add(m)
                    .min(total_bytes)
            };
            ((0, head_end), (clamped_from, total_bytes))
        }
    };

    let (t1, hit1) = scan_range(rope, needle, phase1_range, direction, count);
    if hit1.is_some() {
        return hit1;
    }

    let remaining = count.saturating_sub(t1);
    let (t2, hit2) = scan_range(rope, needle, phase2_range, direction, remaining);
    if hit2.is_some() {
        return hit2;
    }

    let total_matches = t1.saturating_add(t2);
    if total_matches == 0 {
        return None;
    }

    let wrapped_idx = count.saturating_sub(1) % total_matches;
    if wrapped_idx < t1 {
        scan_range(
            rope,
            needle,
            phase1_range,
            direction,
            wrapped_idx.saturating_add(1),
        )
        .1
    } else {
        scan_range(
            rope,
            needle,
            phase2_range,
            direction,
            wrapped_idx.saturating_sub(t1).saturating_add(1),
        )
        .1
    }
}

fn scan_range(
    rope: &Rope,
    needle: &[u8],
    range: (usize, usize),
    direction: SearchDirection,
    target_ordinal: usize,
) -> (usize, Option<usize>) {
    match direction {
        SearchDirection::Forward => {
            scan_forward_range(rope, needle, range.0, range.1, target_ordinal)
        }
        SearchDirection::Backward => {
            scan_backward_range(rope, needle, range.0, range.1, target_ordinal)
        }
    }
}

fn scan_forward_range(
    rope: &Rope,
    needle: &[u8],
    range_start: usize,
    range_end: usize,
    target_ordinal: usize,
) -> (usize, Option<usize>) {
    let m = needle.len();
    if m == 0 || target_ordinal == 0 || range_end.saturating_sub(range_start) < m {
        return (0, None);
    }

    let Some((chunks, mut chunk_abs_byte, _, _)) = rope.get_chunks_at_byte(range_start) else {
        return (0, None);
    };

    let overlap = m.saturating_sub(1);
    let mut carry: Vec<u8> = Vec::new();
    let mut carry_start_abs = range_start;
    let mut matches_seen = 0usize;

    for chunk_str in chunks {
        if chunk_abs_byte >= range_end {
            break;
        }
        let raw = chunk_str.as_bytes();
        let chunk_len = raw.len();
        let chunk_end_abs = chunk_abs_byte.saturating_add(chunk_len);

        let slice_start = range_start.saturating_sub(chunk_abs_byte);
        let slice_end = range_end.saturating_sub(chunk_abs_byte).min(chunk_len);
        let effective_abs = chunk_abs_byte.saturating_add(slice_start);
        chunk_abs_byte = chunk_end_abs;

        if slice_start >= slice_end {
            continue;
        }
        let Some(chunk_bytes) = raw.get(slice_start..slice_end) else {
            continue;
        };

        let mut scan_start = 0usize;
        if !carry.is_empty() {
            let orig_carry_len = carry.len();
            let take = chunk_bytes.len().min(overlap);
            if let Some(prefix) = chunk_bytes.get(..take) {
                carry.extend_from_slice(prefix);
            }

            if let Some(k) = find_first_bytes(&carry, needle)
                && k < orig_carry_len
            {
                let pos = carry_start_abs.saturating_add(k);
                matches_seen = matches_seen.saturating_add(1);
                if matches_seen == target_ordinal {
                    return (matches_seen, Some(pos));
                }
                scan_start = k.saturating_add(m).saturating_sub(orig_carry_len);
                carry.clear();
            } else if chunk_bytes.len() < overlap {
                let keep = carry.len().min(overlap);
                let drop_bytes = carry.len().saturating_sub(keep);
                if drop_bytes > 0 {
                    carry.drain(..drop_bytes);
                    carry_start_abs = carry_start_abs.saturating_add(drop_bytes);
                }
                continue;
            } else {
                carry.clear();
            }
        }

        while let Some(tail) = chunk_bytes.get(scan_start..) {
            if tail.len() < m {
                break;
            }
            let Some(rel) = find_first_bytes(tail, needle) else {
                break;
            };
            let pos = effective_abs.saturating_add(scan_start).saturating_add(rel);
            matches_seen = matches_seen.saturating_add(1);
            if matches_seen == target_ordinal {
                return (matches_seen, Some(pos));
            }
            scan_start = scan_start.saturating_add(rel).saturating_add(m);
        }

        if overlap > 0 {
            let rem_len = chunk_bytes.len().saturating_sub(scan_start);
            let keep = rem_len.min(overlap);
            if keep > 0 {
                let keep_from = chunk_bytes.len().saturating_sub(keep);
                if let Some(tail) = chunk_bytes.get(keep_from..) {
                    carry.extend_from_slice(tail);
                    carry_start_abs = effective_abs.saturating_add(keep_from);
                }
            }
        }
    }

    (matches_seen, None)
}

fn scan_backward_range(
    rope: &Rope,
    needle: &[u8],
    range_start: usize,
    range_end: usize,
    target_ordinal: usize,
) -> (usize, Option<usize>) {
    let m = needle.len();
    if m == 0 || target_ordinal == 0 || range_end.saturating_sub(range_start) < m {
        return (0, None);
    }

    let Some((mut chunks, first_chunk_start, _, _)) = rope.get_chunks_at_byte(range_end) else {
        return (0, None);
    };

    let overlap = m.saturating_sub(1);
    let mut carry: Vec<u8> = Vec::new();
    let mut bridge: Vec<u8> = Vec::new();
    let mut matches_seen = 0usize;

    let mut process_chunk = |raw: &[u8], chunk_abs_byte: usize| -> Option<usize> {
        let slice_start = range_start.saturating_sub(chunk_abs_byte);
        let slice_end = range_end.saturating_sub(chunk_abs_byte).min(raw.len());
        if slice_start >= slice_end {
            return None;
        }
        let chunk_bytes = raw.get(slice_start..slice_end)?;
        let effective_abs = chunk_abs_byte.saturating_add(slice_start);

        let mut scan_end = chunk_bytes.len();
        if !carry.is_empty() {
            let take = chunk_bytes.len().min(overlap);
            let suffix_start = chunk_bytes.len().saturating_sub(take);
            bridge.clear();
            if let Some(suffix) = chunk_bytes.get(suffix_start..) {
                bridge.extend_from_slice(suffix);
            }
            bridge.extend_from_slice(&carry);

            if let Some(k) = find_last_bytes(&bridge, needle) {
                let pos = effective_abs.saturating_add(suffix_start).saturating_add(k);
                matches_seen = matches_seen.saturating_add(1);
                if matches_seen == target_ordinal {
                    return Some(pos);
                }
                scan_end = suffix_start.saturating_add(k);
                carry.clear();
            } else if chunk_bytes.len() < overlap {
                let keep = bridge.len().min(overlap);
                carry.clear();
                if let Some(kept) = bridge.get(..keep) {
                    carry.extend_from_slice(kept);
                }
                return None;
            } else {
                carry.clear();
            }
        }

        while scan_end >= m {
            let Some(head) = chunk_bytes.get(..scan_end) else {
                break;
            };
            let Some(rel) = find_last_bytes(head, needle) else {
                break;
            };
            let pos = effective_abs.saturating_add(rel);
            matches_seen = matches_seen.saturating_add(1);
            if matches_seen == target_ordinal {
                return Some(pos);
            }
            scan_end = rel;
        }

        if overlap > 0 {
            let keep = scan_end.min(overlap);
            if let Some(head) = chunk_bytes.get(..keep) {
                carry.extend_from_slice(head);
            }
        }

        None
    };

    if range_end > first_chunk_start
        && let Some(first_chunk) = chunks.next()
    {
        let _ = chunks.prev();
        if let Some(hit) = process_chunk(first_chunk.as_bytes(), first_chunk_start) {
            return (matches_seen, Some(hit));
        }
    }

    let mut cursor_end_abs = first_chunk_start;
    while cursor_end_abs > range_start {
        let Some(chunk_str) = chunks.prev() else {
            break;
        };
        let raw = chunk_str.as_bytes();
        let chunk_abs_byte = cursor_end_abs.saturating_sub(raw.len());
        cursor_end_abs = chunk_abs_byte;
        if let Some(hit) = process_chunk(raw, chunk_abs_byte) {
            return (matches_seen, Some(hit));
        }
    }

    (matches_seen, None)
}

fn find_first_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let (&first, _) = needle.split_first()?;
    let m = needle.len();
    let mut offset = 0usize;
    while let Some(sub) = haystack.get(offset..) {
        let rel = sub.iter().position(|&b| b == first)?;
        let idx = offset.saturating_add(rel);
        let end = idx.saturating_add(m);
        if haystack.get(idx..end) == Some(needle) {
            return Some(idx);
        }
        offset = idx.saturating_add(1);
    }
    None
}

fn find_last_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let (&first, _) = needle.split_first()?;
    let m = needle.len();
    if haystack.len() < m {
        return None;
    }
    let mut limit = haystack.len().saturating_sub(m).saturating_add(1);
    while let Some(sub) = haystack.get(..limit) {
        let idx = sub.iter().rposition(|&b| b == first)?;
        let end = idx.saturating_add(m);
        if haystack.get(idx..end) == Some(needle) {
            return Some(idx);
        }
        limit = idx;
    }
    None
}

/// Number of logical lines excluding the phantom empty trailing slice after a final `\n`.
#[must_use]
pub fn effective_line_count(rope: &Rope) -> usize {
    let total = rope.len_lines().max(1);
    let len_bytes = rope.len_bytes();
    if len_bytes > 0
        && rope.get_byte(len_bytes.saturating_sub(1)) == Some(b'\n')
        && total >= 2
    {
        total.saturating_sub(1)
    } else {
        total
    }
}

/// Find the `count`-th regex match in `rope` starting from `from_byte` with wrap-around.
#[must_use]
pub fn find_next_regex_match(
    rope: &Rope,
    regex: &Regex,
    from_byte: usize,
    direction: SearchDirection,
    count: usize,
) -> Option<RegexMatch> {
    if count == 0 {
        return None;
    }
    let clamped_from = clamp_byte_to_char_boundary(rope, from_byte);

    if let Some(literal) = regex.as_case_sensitive_literal() {
        let start = find_next_match(rope, literal, clamped_from, direction, count)?;
        return Some(RegexMatch::from_span(start, start.saturating_add(literal.len())));
    }

    if regex.may_match_newline() {
        let full = rope.to_string();
        return find_regex_in_str(&full, regex, clamped_from, direction, count);
    }

    let line_count = effective_line_count(rope);
    let start_line = rope
        .byte_to_line(clamped_from)
        .min(line_count.saturating_sub(1));

    let mut total = 0usize;
    if let Some(m) = find_regex_linewise_pass(
        rope,
        regex,
        clamped_from,
        start_line,
        line_count,
        direction,
        count,
        &mut total,
    ) {
        return Some(m);
    }
    if total == 0 {
        return None;
    }
    let wrapped_ordinal = count.saturating_sub(1) % total + 1;
    let mut ignored = 0usize;
    find_regex_linewise_pass(
        rope,
        regex,
        clamped_from,
        start_line,
        line_count,
        direction,
        wrapped_ordinal,
        &mut ignored,
    )
}

/// Collect up to `max_matches` non-overlapping regex match byte spans `(start, end)` in `rope`.
#[must_use]
pub fn find_all_regex_matches(
    rope: &Rope,
    regex: &Regex,
    max_matches: usize,
) -> Vec<(usize, usize)> {
    if max_matches == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    if regex.may_match_newline() {
        let full = rope.to_string();
        for m in regex.find_iter_from(&full, 0) {
            out.push((m.start, m.end));
            if out.len() >= max_matches {
                break;
            }
        }
        return out;
    }

    let line_count = effective_line_count(rope);
    for line_idx in 0..line_count {
        let (line_start, content_end, _) = line_bounds(rope, line_idx);
        let Some(slice) = rope.get_byte_slice(line_start..content_end) else {
            continue;
        };
        let cow: Cow<'_, str> = slice
            .as_str()
            .map_or_else(|| Cow::Owned(slice.to_string()), Cow::Borrowed);
        for m in regex.find_iter_from(&cow, 0) {
            out.push((
                line_start.saturating_add(m.start),
                line_start.saturating_add(m.end),
            ));
            if out.len() >= max_matches {
                return out;
            }
        }
    }
    out
}

/// Extract the whole word under or after `head` on the current line (`*` / `#`).
/// Returns `(word, word_start_byte, word_end_byte)`.
#[must_use]
pub fn word_under_or_after_cursor(rope: &Rope, head: usize) -> Option<(String, usize, usize)> {
    let clamped = clamp_normal_cursor(rope, head);
    let line_idx = rope.byte_to_line(clamped);
    let (line_start, content_end, _) = line_bounds(rope, line_idx);
    let slice = rope.get_byte_slice(line_start..content_end)?;
    let line_str: Cow<'_, str> = slice
        .as_str()
        .map_or_else(|| Cow::Owned(slice.to_string()), Cow::Borrowed);
    let rel_head = clamped.saturating_sub(line_start).min(line_str.len());

    let mut word_start = None;
    if let Some(ch) = line_str.get(rel_head..).and_then(|s| s.chars().next())
        && is_word_char(ch)
    {
        let mut s = rel_head;
        while let Some(prev) = line_str.get(..s).and_then(|p| p.chars().next_back()) {
            if !is_word_char(prev) {
                break;
            }
            s = s.saturating_sub(prev.len_utf8());
        }
        word_start = Some(s);
    } else if let Some(tail) = line_str.get(rel_head..) {
        for (offset, ch) in tail.char_indices() {
            if is_word_char(ch) {
                word_start = Some(rel_head.saturating_add(offset));
                break;
            }
        }
    }

    let start_rel = word_start?;
    let mut end_rel = start_rel;
    if let Some(tail) = line_str.get(start_rel..) {
        for ch in tail.chars() {
            if !is_word_char(ch) {
                break;
            }
            end_rel = end_rel.saturating_add(ch.len_utf8());
        }
    }
    let word = line_str.get(start_rel..end_rel)?.to_owned();
    if word.is_empty() {
        return None;
    }
    Some((
        word,
        line_start.saturating_add(start_rel),
        line_start.saturating_add(end_rel),
    ))
}

#[allow(clippy::too_many_arguments)]
fn find_regex_linewise_pass(
    rope: &Rope,
    regex: &Regex,
    from_byte: usize,
    start_line: usize,
    line_count: usize,
    direction: SearchDirection,
    target_ordinal: usize,
    out_total: &mut usize,
) -> Option<RegexMatch> {
    let mut seen = 0usize;
    let mut line_matches = Vec::new();

    match direction {
        SearchDirection::Forward => {
            // Phase 1: start_line after from_byte, then start_line + 1 .. line_count
            collect_line_matches(rope, start_line, regex, &mut line_matches);
            for m in &line_matches {
                if m.start > from_byte {
                    seen = seen.saturating_add(1);
                    if seen == target_ordinal {
                        return Some(*m);
                    }
                }
            }
            for line_idx in start_line.saturating_add(1)..line_count {
                collect_line_matches(rope, line_idx, regex, &mut line_matches);
                for m in &line_matches {
                    seen = seen.saturating_add(1);
                    if seen == target_ordinal {
                        return Some(*m);
                    }
                }
            }
            // Phase 2: 0 .. start_line, then start_line at or before from_byte
            for line_idx in 0..start_line {
                collect_line_matches(rope, line_idx, regex, &mut line_matches);
                for m in &line_matches {
                    seen = seen.saturating_add(1);
                    if seen == target_ordinal {
                        return Some(*m);
                    }
                }
            }
            collect_line_matches(rope, start_line, regex, &mut line_matches);
            for m in &line_matches {
                if m.start <= from_byte {
                    seen = seen.saturating_add(1);
                    if seen == target_ordinal {
                        return Some(*m);
                    }
                }
            }
        }
        SearchDirection::Backward => {
            // Phase 1: start_line strictly before from_byte (reverse), then 0..start_line (reverse)
            collect_line_matches(rope, start_line, regex, &mut line_matches);
            for m in line_matches.iter().rev() {
                if m.start < from_byte {
                    seen = seen.saturating_add(1);
                    if seen == target_ordinal {
                        return Some(*m);
                    }
                }
            }
            for line_idx in (0..start_line).rev() {
                collect_line_matches(rope, line_idx, regex, &mut line_matches);
                for m in line_matches.iter().rev() {
                    seen = seen.saturating_add(1);
                    if seen == target_ordinal {
                        return Some(*m);
                    }
                }
            }
            // Phase 2: start_line + 1 .. line_count (reverse), then start_line >= from_byte (reverse)
            for line_idx in (start_line.saturating_add(1)..line_count).rev() {
                collect_line_matches(rope, line_idx, regex, &mut line_matches);
                for m in line_matches.iter().rev() {
                    seen = seen.saturating_add(1);
                    if seen == target_ordinal {
                        return Some(*m);
                    }
                }
            }
            collect_line_matches(rope, start_line, regex, &mut line_matches);
            for m in line_matches.iter().rev() {
                if m.start >= from_byte {
                    seen = seen.saturating_add(1);
                    if seen == target_ordinal {
                        return Some(*m);
                    }
                }
            }
        }
    }

    *out_total = seen;
    None
}

fn collect_line_matches(
    rope: &Rope,
    line_idx: usize,
    regex: &Regex,
    out: &mut Vec<RegexMatch>,
) {
    out.clear();
    let (line_start, content_end, _) = line_bounds(rope, line_idx);
    let Some(slice) = rope.get_byte_slice(line_start..content_end) else {
        return;
    };
    let cow: Cow<'_, str> = slice
        .as_str()
        .map_or_else(|| Cow::Owned(slice.to_string()), Cow::Borrowed);
    for mut m in regex.find_iter_from(&cow, 0) {
        m.start = m.start.saturating_add(line_start);
        m.end = m.end.saturating_add(line_start);
        for (s, e) in m.captures.iter_mut().flatten() {
            *s = s.saturating_add(line_start);
            *e = e.saturating_add(line_start);
        }
        out.push(m);
    }
}

fn find_regex_in_str(
    text: &str,
    regex: &Regex,
    from_byte: usize,
    direction: SearchDirection,
    count: usize,
) -> Option<RegexMatch> {
    let matches: Vec<RegexMatch> = regex.find_iter_from(text, 0).collect();
    if matches.is_empty() {
        return None;
    }
    let ordered: Vec<RegexMatch> = match direction {
        SearchDirection::Forward => matches
            .iter()
            .copied()
            .filter(|m| m.start > from_byte)
            .chain(matches.iter().copied().filter(|m| m.start <= from_byte))
            .collect(),
        SearchDirection::Backward => matches
            .iter()
            .copied()
            .rev()
            .filter(|m| m.start < from_byte)
            .chain(matches.iter().copied().rev().filter(|m| m.start >= from_byte))
            .collect(),
    };
    let idx = count.saturating_sub(1) % ordered.len();
    ordered.get(idx).copied()
}
