use crate::mode_vim::motion::{
    CharClass, char_len_at_byte, clamp_normal_cursor, classify_char, is_blank_line, line_bounds,
};
use ropey::Rope;

/// Supported Vim text objects for operators and Visual selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextObject {
    InnerWord,
    AroundWord,
    InnerBigWord,
    AroundBigWord,
    InnerQuote(char),
    AroundQuote(char),
    InnerPair(char, char),
    AroundPair(char, char),
    InnerSentence,
    AroundSentence,
    InnerParagraph,
    AroundParagraph,
    InnerTag,
    AroundTag,
}

impl TextObject {
    #[must_use]
    pub const fn from_spec(inner: bool, ch: char) -> Option<Self> {
        match (inner, ch) {
            (true, 'w') => Some(Self::InnerWord),
            (false, 'w') => Some(Self::AroundWord),
            (true, 'W') => Some(Self::InnerBigWord),
            (false, 'W') => Some(Self::AroundBigWord),
            (true, '"' | '\'' | '`') => Some(Self::InnerQuote(ch)),
            (false, '"' | '\'' | '`') => Some(Self::AroundQuote(ch)),
            (true, '(' | ')' | 'b') => Some(Self::InnerPair('(', ')')),
            (false, '(' | ')' | 'b') => Some(Self::AroundPair('(', ')')),
            (true, '{' | '}' | 'B') => Some(Self::InnerPair('{', '}')),
            (false, '{' | '}' | 'B') => Some(Self::AroundPair('{', '}')),
            (true, '[' | ']') => Some(Self::InnerPair('[', ']')),
            (false, '[' | ']') => Some(Self::AroundPair('[', ']')),
            (true, '<' | '>') => Some(Self::InnerPair('<', '>')),
            (false, '<' | '>') => Some(Self::AroundPair('<', '>')),
            (true, 's') => Some(Self::InnerSentence),
            (false, 's') => Some(Self::AroundSentence),
            (true, 'p') => Some(Self::InnerParagraph),
            (false, 'p') => Some(Self::AroundParagraph),
            (true, 't') => Some(Self::InnerTag),
            (false, 't') => Some(Self::AroundTag),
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
        TextObject::InnerWord => resolve_word_object(rope, head, false, false),
        TextObject::AroundWord => resolve_word_object(rope, head, true, false),
        TextObject::InnerBigWord => resolve_word_object(rope, head, false, true),
        TextObject::AroundBigWord => resolve_word_object(rope, head, true, true),
        TextObject::InnerQuote(q) => resolve_quote_object(rope, head, q, false),
        TextObject::AroundQuote(q) => resolve_quote_object(rope, head, q, true),
        TextObject::InnerPair(open, close) => {
            resolve_pair_object(rope, head, open, close, false, count.max(1))
        }
        TextObject::AroundPair(open, close) => {
            resolve_pair_object(rope, head, open, close, true, count.max(1))
        }
        TextObject::InnerSentence => resolve_sentence_object(rope, head, false, count.max(1)),
        TextObject::AroundSentence => resolve_sentence_object(rope, head, true, count.max(1)),
        TextObject::InnerParagraph | TextObject::AroundParagraph => {
            let (s_line, e_line) = resolve_paragraph_lines(rope, head, obj, count)?;
            let (start, _, _) = line_bounds(rope, s_line);
            let (_, _, end) = line_bounds(rope, e_line);
            (end > start).then_some((start, end))
        }
        TextObject::InnerTag => resolve_tag_object(rope, head, false, count.max(1)),
        TextObject::AroundTag => resolve_tag_object(rope, head, true, count.max(1)),
    }
}

/// Resolve linewise `(start_line, end_line)` for `ip` / `ap` text objects.
#[must_use]
pub fn resolve_paragraph_lines(
    rope: &Rope,
    head: usize,
    obj: TextObject,
    count: usize,
) -> Option<(usize, usize)> {
    let around = match obj {
        TextObject::InnerParagraph => false,
        TextObject::AroundParagraph => true,
        _ => return None,
    };
    let total_lines = rope.len_lines().max(1);
    let head = clamp_normal_cursor(rope, head);
    let cur_line = rope.byte_to_line(head);
    let cur_blank = is_blank_line(rope, cur_line);
    let count = count.max(1);

    let mut start_line = cur_line;
    while start_line > 0 && is_blank_line(rope, start_line.saturating_sub(1)) == cur_blank {
        start_line = start_line.saturating_sub(1);
    }

    let mut end_line = cur_line;
    while end_line.saturating_add(1) < total_lines
        && is_blank_line(rope, end_line.saturating_add(1)) == cur_blank
    {
        end_line = end_line.saturating_add(1);
    }

    if !around {
        for _ in 1..count {
            if end_line.saturating_add(1) >= total_lines {
                break;
            }
            end_line = end_line.saturating_add(1);
            let next_blank = is_blank_line(rope, end_line);
            while end_line.saturating_add(1) < total_lines
                && is_blank_line(rope, end_line.saturating_add(1)) == next_blank
            {
                end_line = end_line.saturating_add(1);
            }
        }
    } else {
        for step in 0..count {
            if step > 0 {
                if end_line.saturating_add(1) >= total_lines {
                    break;
                }
                end_line = end_line.saturating_add(1);
                while end_line.saturating_add(1) < total_lines
                    && is_blank_line(rope, end_line.saturating_add(1)) == cur_blank
                {
                    end_line = end_line.saturating_add(1);
                }
            }
            if end_line.saturating_add(1) < total_lines {
                let trailing_blank = !cur_blank;
                while end_line.saturating_add(1) < total_lines
                    && is_blank_line(rope, end_line.saturating_add(1)) == trailing_blank
                {
                    end_line = end_line.saturating_add(1);
                }
            } else if step == 0 && !cur_blank && start_line > 0 {
                while start_line > 0 && is_blank_line(rope, start_line.saturating_sub(1)) {
                    start_line = start_line.saturating_sub(1);
                }
            }
        }
    }

    Some((start_line, end_line))
}

fn word_unit_eq(a: char, b: char, big_word: bool) -> bool {
    if big_word {
        a.is_whitespace() == b.is_whitespace()
    } else {
        classify_char(a) == classify_char(b)
    }
}

fn resolve_word_object(
    rope: &Rope,
    head: usize,
    around: bool,
    big_word: bool,
) -> Option<(usize, usize)> {
    let line_idx = rope.byte_to_line(head);
    let (line_start, content_end, _) = line_bounds(rope, line_idx);
    if content_end <= line_start {
        return None;
    }

    let line_start_char = rope.byte_to_char(line_start);
    let line_end_char = rope.byte_to_char(content_end);
    let head_char = rope.byte_to_char(head).clamp(line_start_char, line_end_char.saturating_sub(1));
    let head_ch = rope.get_char(head_char)?;

    let mut start_char = head_char;
    while start_char > line_start_char {
        let prev = start_char.saturating_sub(1);
        let Some(pc) = rope.get_char(prev) else {
            break;
        };
        if !word_unit_eq(pc, head_ch, big_word) {
            break;
        }
        start_char = prev;
    }

    let mut end_char = head_char.saturating_add(1);
    while end_char < line_end_char {
        let Some(nc) = rope.get_char(end_char) else {
            break;
        };
        if !word_unit_eq(nc, head_ch, big_word) {
            break;
        }
        end_char = end_char.saturating_add(1);
    }

    if !around {
        return Some((rope.char_to_byte(start_char), rope.char_to_byte(end_char)));
    }

    if !head_ch.is_whitespace() {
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
    } else if end_char < line_end_char
        && let Some(next_ch) = rope.get_char(end_char)
    {
        while end_char < line_end_char
            && rope
                .get_char(end_char)
                .is_some_and(|c| word_unit_eq(c, next_ch, big_word))
        {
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

fn sentence_end_after(rope: &Rope, punct_idx: usize) -> Option<usize> {
    let total_chars = rope.len_chars();
    let ch = rope.get_char(punct_idx)?;
    if !matches!(ch, '.' | '!' | '?') {
        return None;
    }
    let mut end = punct_idx.saturating_add(1);
    while end < total_chars
        && rope
            .get_char(end)
            .is_some_and(|c| matches!(c, ')' | ']' | '"' | '\''))
    {
        end = end.saturating_add(1);
    }
    if end == total_chars || rope.get_char(end).is_some_and(char::is_whitespace) {
        Some(end)
    } else {
        None
    }
}

fn resolve_sentence_object(
    rope: &Rope,
    head: usize,
    around: bool,
    count: usize,
) -> Option<(usize, usize)> {
    let total_chars = rope.len_chars();
    if total_chars == 0 {
        return None;
    }
    let head_char = rope.byte_to_char(head).min(total_chars.saturating_sub(1));
    let cur_line = rope.byte_to_line(head);
    if is_blank_line(rope, cur_line) {
        return None;
    }

    // If cursor is on whitespace, determine if it is between sentences or leading indent.
    let mut anchor_char = head_char;
    if rope.get_char(head_char).is_some_and(char::is_whitespace) {
        let mut back = head_char;
        while back > 0 && rope.get_char(back.saturating_sub(1)).is_some_and(char::is_whitespace) {
            back = back.saturating_sub(1);
        }
        let mut fwd = head_char;
        while fwd < total_chars && rope.get_char(fwd).is_some_and(char::is_whitespace) {
            fwd = fwd.saturating_add(1);
        }
        if back > 0 && fwd < total_chars {
            let mut p = back.saturating_sub(1);
            while p > 0
                && rope
                    .get_char(p)
                    .is_some_and(|c| matches!(c, ')' | ']' | '"' | '\''))
            {
                p = p.saturating_sub(1);
            }
            if sentence_end_after(rope, p) == Some(back) {
                if !around {
                    return Some((rope.char_to_byte(back), rope.char_to_byte(fwd)));
                }
                anchor_char = fwd;
            }
        }
        if anchor_char == head_char {
            if fwd < total_chars {
                let fwd_line = rope.byte_to_line(rope.char_to_byte(fwd));
                if !is_blank_line(rope, fwd_line) {
                    anchor_char = fwd;
                }
            } else {
                return None;
            }
        }
    }

    // Scan backward for start of sentence (blank line or previous sentence terminator).
    let mut sent_start = 0usize;
    let mut scan = anchor_char;
    while scan > 0 {
        let prev = scan.saturating_sub(1);
        let prev_line = rope.byte_to_line(rope.char_to_byte(prev));
        if is_blank_line(rope, prev_line) {
            sent_start = scan;
            break;
        }
        if let Some(term_end) = sentence_end_after(rope, prev)
            && term_end <= anchor_char
        {
            sent_start = term_end;
            break;
        }
        scan = prev;
    }
    while sent_start < total_chars && rope.get_char(sent_start).is_some_and(char::is_whitespace) {
        sent_start = sent_start.saturating_add(1);
    }
    if sent_start >= total_chars {
        return None;
    }

    // Scan forward for end of `count` sentences.
    let mut sent_end = sent_start;
    let mut fwd = sent_start;
    for step in 0..count {
        if step > 0 {
            while fwd < total_chars && rope.get_char(fwd).is_some_and(char::is_whitespace) {
                let l = rope.byte_to_line(rope.char_to_byte(fwd));
                if is_blank_line(rope, l) {
                    break;
                }
                fwd = fwd.saturating_add(1);
            }
        }
        let mut found_term = false;
        while fwd < total_chars {
            let l = rope.byte_to_line(rope.char_to_byte(fwd));
            if is_blank_line(rope, l) {
                let mut trim = fwd;
                while trim > sent_start
                    && rope
                        .get_char(trim.saturating_sub(1))
                        .is_some_and(char::is_whitespace)
                {
                    trim = trim.saturating_sub(1);
                }
                sent_end = trim;
                found_term = true;
                break;
            }
            if let Some(term_end) = sentence_end_after(rope, fwd) {
                sent_end = term_end;
                fwd = term_end;
                found_term = true;
                break;
            }
            fwd = fwd.saturating_add(1);
        }
        if !found_term {
            let mut trim = total_chars;
            while trim > sent_start
                && rope
                    .get_char(trim.saturating_sub(1))
                    .is_some_and(char::is_whitespace)
            {
                trim = trim.saturating_sub(1);
            }
            sent_end = trim;
            break;
        }
    }

    if sent_end <= sent_start {
        return None;
    }

    if !around {
        return Some((rope.char_to_byte(sent_start), rope.char_to_byte(sent_end)));
    }

    // For `as`, include trailing whitespace (without crossing into a blank line), or leading horizontal whitespace.
    let mut ws_end = sent_end;
    while ws_end < total_chars {
        let Some(ch) = rope.get_char(ws_end) else {
            break;
        };
        if !ch.is_whitespace() {
            break;
        }
        if ch == '\n' {
            let cur_l = rope.byte_to_line(rope.char_to_byte(ws_end));
            if cur_l.saturating_add(1) < rope.len_lines()
                && is_blank_line(rope, cur_l.saturating_add(1))
            {
                break;
            }
        }
        ws_end = ws_end.saturating_add(1);
    }

    if ws_end > sent_end {
        return Some((rope.char_to_byte(sent_start), rope.char_to_byte(ws_end)));
    }

    let mut ws_start = sent_start;
    while ws_start > 0 {
        let prev = ws_start.saturating_sub(1);
        let Some(ch) = rope.get_char(prev) else {
            break;
        };
        if ch == '\n' || ch == '\r' || !ch.is_whitespace() {
            break;
        }
        ws_start = prev;
    }

    Some((rope.char_to_byte(ws_start), rope.char_to_byte(sent_end)))
}

#[derive(Debug, Clone)]
enum TagToken {
    Open {
        name: String,
        start_byte: usize,
        end_byte: usize,
    },
    Close {
        name: String,
        start_byte: usize,
        end_byte: usize,
    },
}

#[derive(Debug, Clone, Copy)]
struct TagPair {
    open_start: usize,
    open_end: usize,
    close_start: usize,
    close_end: usize,
}

const fn is_tag_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == ':'
}

const fn is_tag_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.')
}

fn scan_tag_pairs(rope: &Rope) -> Vec<TagPair> {
    let total_chars = rope.len_chars();
    let mut tokens = Vec::new();
    let mut idx = 0usize;

    while idx < total_chars {
        if rope.get_char(idx) != Some('<') {
            idx = idx.saturating_add(1);
            continue;
        }
        let start_byte = rope.char_to_byte(idx);
        let next_idx = idx.saturating_add(1);
        let Some(next_ch) = rope.get_char(next_idx) else {
            break;
        };

        if next_ch == '!' {
            if rope.get_char(next_idx.saturating_add(1)) == Some('-')
                && rope.get_char(next_idx.saturating_add(2)) == Some('-')
            {
                let mut c_idx = next_idx.saturating_add(3);
                while c_idx.saturating_add(2) < total_chars {
                    if rope.get_char(c_idx) == Some('-')
                        && rope.get_char(c_idx.saturating_add(1)) == Some('-')
                        && rope.get_char(c_idx.saturating_add(2)) == Some('>')
                    {
                        c_idx = c_idx.saturating_add(3);
                        break;
                    }
                    c_idx = c_idx.saturating_add(1);
                }
                idx = c_idx;
            } else {
                idx = next_idx.saturating_add(1);
            }
            continue;
        }

        if next_ch == '?' {
            let mut p_idx = next_idx.saturating_add(1);
            while p_idx.saturating_add(1) < total_chars {
                if rope.get_char(p_idx) == Some('?')
                    && rope.get_char(p_idx.saturating_add(1)) == Some('>')
                {
                    p_idx = p_idx.saturating_add(2);
                    break;
                }
                p_idx = p_idx.saturating_add(1);
            }
            idx = p_idx;
            continue;
        }

        if next_ch == '/' {
            let mut scan = next_idx.saturating_add(1);
            if !rope.get_char(scan).is_some_and(is_tag_name_start) {
                idx = next_idx;
                continue;
            }
            let mut name = String::new();
            while scan < total_chars
                && let Some(c) = rope.get_char(scan)
                && is_tag_name_char(c)
            {
                name.push(c);
                scan = scan.saturating_add(1);
            }
            while scan < total_chars
                && rope.get_char(scan).is_some_and(char::is_whitespace)
            {
                scan = scan.saturating_add(1);
            }
            if rope.get_char(scan) == Some('>') {
                let end_byte = rope.char_to_byte(scan.saturating_add(1));
                tokens.push(TagToken::Close {
                    name,
                    start_byte,
                    end_byte,
                });
                idx = scan.saturating_add(1);
            } else {
                idx = next_idx;
            }
            continue;
        }

        if !is_tag_name_start(next_ch) {
            idx = next_idx;
            continue;
        }

        let mut scan = next_idx;
        let mut name = String::new();
        while scan < total_chars
            && let Some(c) = rope.get_char(scan)
            && is_tag_name_char(c)
        {
            name.push(c);
            scan = scan.saturating_add(1);
        }

        let mut in_quote: Option<char> = None;
        let mut last_non_ws = None;
        let mut close_gt = None;
        while scan < total_chars {
            let Some(c) = rope.get_char(scan) else {
                break;
            };
            if let Some(q) = in_quote {
                if c == q {
                    in_quote = None;
                }
            } else if c == '"' || c == '\'' {
                in_quote = Some(c);
                last_non_ws = Some(c);
            } else if c == '>' {
                close_gt = Some(scan);
                break;
            } else if !c.is_whitespace() {
                last_non_ws = Some(c);
            }
            scan = scan.saturating_add(1);
        }

        let Some(gt_idx) = close_gt else {
            idx = next_idx;
            continue;
        };

        if last_non_ws != Some('/') {
            let end_byte = rope.char_to_byte(gt_idx.saturating_add(1));
            tokens.push(TagToken::Open {
                name,
                start_byte,
                end_byte,
            });
        }
        idx = gt_idx.saturating_add(1);
    }

    let mut stack: Vec<(String, usize, usize)> = Vec::new();
    let mut pairs = Vec::new();
    for tok in tokens {
        match tok {
            TagToken::Open {
                name,
                start_byte,
                end_byte,
            } => stack.push((name, start_byte, end_byte)),
            TagToken::Close {
                name,
                start_byte,
                end_byte,
            } => {
                if let Some(pos) = stack
                    .iter()
                    .rposition(|(open_name, _, _)| open_name.eq_ignore_ascii_case(&name))
                    && let Some((_, open_start, open_end)) = stack.drain(pos..).next()
                {
                    pairs.push(TagPair {
                        open_start,
                        open_end,
                        close_start: start_byte,
                        close_end: end_byte,
                    });
                }
            }
        }
    }
    pairs
}

fn resolve_tag_object(
    rope: &Rope,
    head: usize,
    around: bool,
    count: usize,
) -> Option<(usize, usize)> {
    let pairs = scan_tag_pairs(rope);
    let mut enclosing: Vec<TagPair> = pairs
        .iter()
        .copied()
        .filter(|p| p.open_start <= head && head < p.close_end)
        .collect();
    enclosing.sort_by_key(|p| p.close_end.saturating_sub(p.open_start));

    if enclosing.is_empty() {
        let line_idx = rope.byte_to_line(head);
        let (_, content_end, _) = line_bounds(rope, line_idx);
        let mut forward = pairs
            .into_iter()
            .filter(|p| p.open_start >= head && p.open_start < content_end)
            .collect::<Vec<_>>();
        forward.sort_by_key(|p| p.open_start);
        if let Some(first) = forward.first().copied() {
            enclosing.push(first);
        }
    }

    let chosen = enclosing.get(count.saturating_sub(1)).copied()?;
    if around {
        Some((chosen.open_start, chosen.close_end))
    } else {
        Some((chosen.open_end, chosen.close_start))
    }
}
