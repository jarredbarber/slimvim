use crate::mode_vim::motion::{
    char_len_at_byte, clamp_normal_cursor, classify_char, line_bounds, CharClass,
};
use ropey::Rope;

/// Supported Vim text objects for operators and Visual selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextObject {
    InnerWord,
    AroundWord,
    InnerQuote(char),
    AroundQuote(char),
    InnerPair(char, char),
    AroundPair(char, char),
}

impl TextObject {
    #[must_use]
    pub const fn from_spec(inner: bool, ch: char) -> Option<Self> {
        match (inner, ch) {
            (true, 'w') => Some(Self::InnerWord),
            (false, 'w') => Some(Self::AroundWord),
            (true, '"' | '\'') => Some(Self::InnerQuote(ch)),
            (false, '"' | '\'') => Some(Self::AroundQuote(ch)),
            (true, '(' | ')' | 'b') => Some(Self::InnerPair('(', ')')),
            (false, '(' | ')' | 'b') => Some(Self::AroundPair('(', ')')),
            (true, '{' | '}' | 'B') => Some(Self::InnerPair('{', '}')),
            (false, '{' | '}' | 'B') => Some(Self::AroundPair('{', '}')),
            (true, '[' | ']') => Some(Self::InnerPair('[', ']')),
            (false, '[' | ']') => Some(Self::AroundPair('[', ']')),
            _ => None,
        }
    }
}

/// Resolve a `TextObject` to an inclusive-exclusive UTF-8 byte range `(start, end)`.
#[must_use]
pub fn resolve_text_object(
    rope: &Rope,
    head: usize,
    obj: TextObject,
    count: usize,
) -> Option<(usize, usize)> {
    let head = clamp_normal_cursor(rope, head);
    match obj {
        TextObject::InnerWord => resolve_word_object(rope, head, false),
        TextObject::AroundWord => resolve_word_object(rope, head, true),
        TextObject::InnerQuote(q) => resolve_quote_object(rope, head, q, false),
        TextObject::AroundQuote(q) => resolve_quote_object(rope, head, q, true),
        TextObject::InnerPair(open, close) => {
            resolve_pair_object(rope, head, open, close, false, count.max(1))
        }
        TextObject::AroundPair(open, close) => {
            resolve_pair_object(rope, head, open, close, true, count.max(1))
        }
    }
}

fn resolve_word_object(rope: &Rope, head: usize, around: bool) -> Option<(usize, usize)> {
    let line_idx = rope.byte_to_line(head);
    let (line_start, content_end, _) = line_bounds(rope, line_idx);
    if content_end <= line_start {
        return None;
    }

    let line_start_char = rope.byte_to_char(line_start);
    let line_end_char = rope.byte_to_char(content_end);
    let head_char = rope.byte_to_char(head).clamp(line_start_char, line_end_char.saturating_sub(1));
    let cls = classify_char(rope.get_char(head_char)?);

    let mut start_char = head_char;
    while start_char > line_start_char {
        let prev = start_char.saturating_sub(1);
        if rope.get_char(prev).map(classify_char) != Some(cls) {
            break;
        }
        start_char = prev;
    }

    let mut end_char = head_char.saturating_add(1);
    while end_char < line_end_char {
        if rope.get_char(end_char).map(classify_char) != Some(cls) {
            break;
        }
        end_char = end_char.saturating_add(1);
    }

    if !around {
        return Some((rope.char_to_byte(start_char), rope.char_to_byte(end_char)));
    }

    if cls != CharClass::Whitespace {
        let mut trailing_ws = end_char;
        while trailing_ws < line_end_char {
            if rope.get_char(trailing_ws).map(classify_char) != Some(CharClass::Whitespace) {
                break;
            }
            trailing_ws = trailing_ws.saturating_add(1);
        }
        if trailing_ws > end_char {
            end_char = trailing_ws;
        } else {
            while start_char > line_start_char {
                let prev = start_char.saturating_sub(1);
                if rope.get_char(prev).map(classify_char) != Some(CharClass::Whitespace) {
                    break;
                }
                start_char = prev;
            }
        }
    } else if end_char < line_end_char {
        let next_cls = rope.get_char(end_char).map(classify_char);
        while end_char < line_end_char && rope.get_char(end_char).map(classify_char) == next_cls {
            end_char = end_char.saturating_add(1);
        }
    }

    Some((rope.char_to_byte(start_char), rope.char_to_byte(end_char)))
}

fn resolve_quote_object(
    rope: &Rope,
    head: usize,
    quote: char,
    around: bool,
) -> Option<(usize, usize)> {
    let line_idx = rope.byte_to_line(head);
    let (line_start, content_end, _) = line_bounds(rope, line_idx);
    let start_char = rope.byte_to_char(line_start);
    let end_char = rope.byte_to_char(content_end);

    let mut quote_bytes = Vec::new();
    let mut escaped = false;
    for char_idx in start_char..end_char {
        let Some(ch) = rope.get_char(char_idx) else {
            break;
        };
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == quote {
            quote_bytes.push(rope.char_to_byte(char_idx));
        }
    }

    let mut idx = 0usize;
    while idx.saturating_add(1) < quote_bytes.len() {
        let open_byte = *quote_bytes.get(idx)?;
        let close_byte = *quote_bytes.get(idx.saturating_add(1))?;
        if head <= close_byte {
            let q_len = quote.len_utf8();
            return if around {
                Some((open_byte, close_byte.saturating_add(q_len)))
            } else {
                Some((open_byte.saturating_add(q_len), close_byte))
            };
        }
        idx = idx.saturating_add(2);
    }

    None
}

fn resolve_pair_object(
    rope: &Rope,
    head: usize,
    open: char,
    close: char,
    around: bool,
    count: usize,
) -> Option<(usize, usize)> {
    let mut search_from = rope.byte_to_char(head);
    let mut found_pair: Option<(usize, usize)> = None;

    for step in 0..count {
        let (open_char, close_char) = find_enclosing_pair(rope, search_from, open, close, step == 0)?;
        let open_byte = rope.char_to_byte(open_char);
        let close_byte = rope.char_to_byte(close_char);
        found_pair = Some((open_byte, close_byte));
        if step.saturating_add(1) < count {
            if open_char == 0 {
                return None;
            }
            search_from = open_char.saturating_sub(1);
        }
    }

    let (open_byte, close_byte) = found_pair?;
    if around {
        Some((open_byte, close_byte.saturating_add(char_len_at_byte(rope, close_byte))))
    } else {
        Some((open_byte.saturating_add(char_len_at_byte(rope, open_byte)), close_byte))
    }
}

fn find_enclosing_pair(
    rope: &Rope,
    from_char: usize,
    open: char,
    close: char,
    allow_forward_on_line: bool,
) -> Option<(usize, usize)> {
    let total_chars = rope.len_chars();
    let cur = rope.get_char(from_char);

    if cur == Some(open) {
        let close_char = scan_matching_close(rope, from_char, open, close)?;
        return Some((from_char, close_char));
    }

    // Search backward for an unmatched `open`.
    let mut depth = 0usize;
    let mut scan = from_char;
    let mut open_found = None;
    while scan > 0 {
        scan = scan.saturating_sub(1);
        match rope.get_char(scan) {
            Some(c) if c == close => depth = depth.saturating_add(1),
            Some(c) if c == open => {
                if depth == 0 {
                    open_found = Some(scan);
                    break;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    if let Some(open_char) = open_found
        && let Some(close_char) = scan_matching_close(rope, open_char, open, close)
        && close_char >= from_char
    {
        return Some((open_char, close_char));
    }

    // If not inside a pair, look forward on the current line for the next `open`.
    if allow_forward_on_line {
        let from_byte = rope.char_to_byte(from_char.min(total_chars));
        let line_idx = rope.byte_to_line(from_byte);
        let (_, content_end, _) = line_bounds(rope, line_idx);
        let line_end_char = rope.byte_to_char(content_end);
        for idx in from_char..line_end_char {
            if rope.get_char(idx) == Some(open) {
                let close_char = scan_matching_close(rope, idx, open, close)?;
                return Some((idx, close_char));
            }
        }
    }

    None
}

fn scan_matching_close(rope: &Rope, open_char: usize, open: char, close: char) -> Option<usize> {
    let total_chars = rope.len_chars();
    let mut depth = 0usize;
    for idx in open_char.saturating_add(1)..total_chars {
        match rope.get_char(idx) {
            Some(c) if c == open => depth = depth.saturating_add(1),
            Some(c) if c == close => {
                if depth == 0 {
                    return Some(idx);
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    None
}
