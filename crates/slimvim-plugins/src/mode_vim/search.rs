use ropey::Rope;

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
