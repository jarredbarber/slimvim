use crate::mode_vim::motion::{char_len_at_byte, clamp_normal_cursor, line_bounds};
use ropey::Rope;
use slimvim_core::{TextChange, clamp_byte_to_char_boundary, next_char_byte, prev_char_byte};

/// Indentation configuration for `>`, `<`, and `=` operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndentConfig {
    pub shiftwidth: usize,
    pub tabstop: usize,
    pub expandtab: bool,
}

impl Default for IndentConfig {
    fn default() -> Self {
        Self {
            shiftwidth: 4,
            tabstop: 4,
            expandtab: true,
        }
    }
}

impl IndentConfig {
    #[must_use]
    pub fn from_settings(settings: Option<&serde_json::Value>) -> Self {
        let mut cfg = Self::default();
        let Some(obj) = settings else {
            return cfg;
        };
        if let Some(ts) = obj
            .get("tabstop")
            .or_else(|| obj.get("tab_width"))
            .and_then(serde_json::Value::as_u64)
        {
            cfg.tabstop = ts.clamp(1, 32) as usize;
        }
        if let Some(sw) = obj.get("shiftwidth").and_then(serde_json::Value::as_u64) {
            cfg.shiftwidth = sw.clamp(1, 32) as usize;
        }
        if let Some(et) = obj.get("expandtab").and_then(serde_json::Value::as_bool) {
            cfg.expandtab = et;
        }
        cfg
    }
}

/// Planned buffer changes and resulting cursor byte offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedEdit {
    pub changes: Vec<TextChange>,
    pub cursor: usize,
}

/// Case transformation mode for `~`, `gu`, `gU`, and `g~`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseTransform {
    Lower,
    Upper,
    Toggle,
}

/// Linewise indentation action for `>`, `<`, and `=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndentAction {
    Indent,
    Outdent,
    AutoIndent,
}

/// Plan a single overtype/insert step in `VimMode::Replace`.
/// Returns `(change, next_cursor, overwritten_char)`.
#[must_use]
pub fn plan_replace_char_step(
    rope: &Rope,
    byte_pos: usize,
    ch: char,
) -> (TextChange, usize, Option<char>) {
    let pos = clamp_byte_to_char_boundary(rope, byte_pos);
    let line = rope.byte_to_line(pos);
    let (line_start, content_end, _) = line_bounds(rope, line);
    let pos = pos.clamp(line_start, content_end);
    let inserted = ch.to_string();
    let next_cursor = pos.saturating_add(inserted.len());

    if ch != '\n' && pos < content_end {
        let end = next_char_byte(rope, pos);
        let overwritten = rope.get_char(rope.byte_to_char(pos));
        (TextChange::new(pos, end, inserted), next_cursor, overwritten)
    } else {
        (TextChange::new(pos, pos, inserted), next_cursor, None)
    }
}

/// Plan overwriting/appending a multi-char string in Replace mode starting at `byte_pos`.
/// Returns `(change, next_cursor, overwritten_chars_stack)`.
#[must_use]
pub fn plan_replace_text_step(
    rope: &Rope,
    byte_pos: usize,
    text: &str,
) -> (TextChange, usize, Vec<Option<char>>) {
    plan_replace_range_step(rope, byte_pos, byte_pos, text)
}

/// Plan replacing `start_byte..end_byte` and overtyping any remaining chars of `text` in Replace mode.
/// Returns `(change, next_cursor, overwritten_chars_stack)` with `stack.len() == text.chars().count()`.
#[must_use]
pub fn plan_replace_range_step(
    rope: &Rope,
    start_byte: usize,
    end_byte: usize,
    text: &str,
) -> (TextChange, usize, Vec<Option<char>>) {
    let start = clamp_byte_to_char_boundary(rope, start_byte);
    let end = clamp_byte_to_char_boundary(rope, end_byte).max(start);
    let start_line = rope.byte_to_line(start);
    let (line_start, start_content_end, _) = line_bounds(rope, start_line);
    let pos = if start == end {
        start.clamp(line_start, start_content_end)
    } else {
        start
    };
    let end_line = rope.byte_to_line(end);
    let (_, end_content_end, _) = line_bounds(rope, end_line);

    let mut scan = pos;
    let mut stack = Vec::with_capacity(text.chars().count());
    for ch in text.chars() {
        if scan < end || (ch != '\n' && scan < end_content_end) {
            stack.push(rope.get_char(rope.byte_to_char(scan)));
            scan = next_char_byte(rope, scan);
        } else {
            stack.push(None);
        }
    }
    scan = scan.max(end);

    let next_cursor = pos.saturating_add(text.len());
    (TextChange::new(pos, scan, text), next_cursor, stack)
}

/// Plan `r{char}` replacing `count` characters on the current line.
/// Returns `None` if fewer than `count` characters remain before EOL.
#[must_use]
pub fn plan_replace_fixed_chars(
    rope: &Rope,
    head: usize,
    count: usize,
    ch: char,
) -> Option<PlannedEdit> {
    let count = count.max(1);
    let head = clamp_normal_cursor(rope, head);
    let line = rope.byte_to_line(head);
    let (_, content_end, _) = line_bounds(rope, line);

    let mut end = head;
    for _ in 0..count {
        if end >= content_end {
            return None;
        }
        end = next_char_byte(rope, end);
    }

    if ch == '\n' {
        return Some(PlannedEdit {
            changes: vec![TextChange::new(head, end, "\n")],
            cursor: head.saturating_add(1),
        });
    }

    let unit = ch.to_string();
    let unit_len = unit.len();
    let inserted = unit.repeat(count);
    let cursor = head.saturating_add(unit_len.saturating_mul(count.saturating_sub(1)));
    Some(PlannedEdit {
        changes: vec![TextChange::new(head, end, inserted)],
        cursor,
    })
}

/// Plan `[count]J` or `[count]gJ` across `start_line..=end_line`.
#[must_use]
pub fn plan_join_lines(
    rope: &Rope,
    start_line: usize,
    end_line: usize,
    raw: bool,
) -> Option<PlannedEdit> {
    let total_lines = rope.len_lines().max(1);
    let lo = start_line.min(total_lines.saturating_sub(1));
    let hi = end_line.min(total_lines.saturating_sub(1));
    if hi <= lo {
        return None;
    }

    let (range_start, first_content_end, _) = line_bounds(rope, lo);
    let (_, range_end, _) = line_bounds(rope, hi);

    let mut out = rope
        .get_byte_slice(range_start..first_content_end)
        .map_or_else(String::new, |s| s.to_string());
    let mut join_cursor = range_start;

    for line_idx in lo.saturating_add(1)..=hi {
        let (ls, lc, _) = line_bounds(rope, line_idx);
        let line_str = rope
            .get_byte_slice(ls..lc)
            .map_or_else(String::new, |s| s.to_string());

        if raw {
            join_cursor = range_start.saturating_add(out.len());
            out.push_str(&line_str);
        } else {
            let trimmed = line_str.trim_start_matches([' ', '\t']);
            if trimmed.is_empty() {
                join_cursor = range_start.saturating_add(out.len());
            } else if out.is_empty() || out.ends_with(' ') || out.ends_with('\t') {
                join_cursor = range_start.saturating_add(out.len());
                out.push_str(trimmed);
            } else {
                join_cursor = range_start.saturating_add(out.len());
                out.push(' ');
                out.push_str(trimmed);
            }
        }
    }

    let max_cursor = if out.is_empty() {
        range_start
    } else {
        let last_len = out.chars().next_back().map_or(0, char::len_utf8);
        range_start.saturating_add(out.len()).saturating_sub(last_len)
    };
    let cursor = join_cursor.min(max_cursor);

    Some(PlannedEdit {
        changes: vec![TextChange::new(range_start, range_end, out)],
        cursor,
    })
}

/// Transform a string's character casing according to `mode`.
#[must_use]
pub fn transform_case(text: &str, mode: CaseTransform) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match mode {
            CaseTransform::Lower => {
                for c in ch.to_lowercase() {
                    out.push(c);
                }
            }
            CaseTransform::Upper => {
                for c in ch.to_uppercase() {
                    out.push(c);
                }
            }
            CaseTransform::Toggle => {
                if ch.is_lowercase() {
                    for c in ch.to_uppercase() {
                        out.push(c);
                    }
                } else if ch.is_uppercase() {
                    for c in ch.to_lowercase() {
                        out.push(c);
                    }
                } else {
                    out.push(ch);
                }
            }
        }
    }
    out
}

/// Plan `[count]~` toggling case under the cursor on the current line.
#[must_use]
pub fn plan_toggle_chars(rope: &Rope, head: usize, count: usize) -> Option<PlannedEdit> {
    let count = count.max(1);
    let head = clamp_normal_cursor(rope, head);
    let line = rope.byte_to_line(head);
    let (_, content_end, _) = line_bounds(rope, line);
    if head >= content_end {
        return None;
    }

    let mut end = head;
    for _ in 0..count {
        if end >= content_end {
            break;
        }
        end = next_char_byte(rope, end);
    }

    let slice = rope
        .get_byte_slice(head..end)
        .map_or_else(String::new, |s| s.to_string());
    let replaced = transform_case(&slice, CaseTransform::Toggle);
    let cursor = if end < content_end {
        head.saturating_add(replaced.len())
    } else {
        let last_len = replaced.chars().next_back().map_or(0, char::len_utf8);
        head.saturating_add(replaced.len()).saturating_sub(last_len)
    };

    Some(PlannedEdit {
        changes: vec![TextChange::new(head, end, replaced)],
        cursor,
    })
}

/// Plan case transformation for an arbitrary byte range `[start, end)`.
#[must_use]
pub fn plan_case_range(
    rope: &Rope,
    start: usize,
    end: usize,
    mode: CaseTransform,
    cursor: usize,
) -> Option<PlannedEdit> {
    let s = clamp_byte_to_char_boundary(rope, start);
    let e = clamp_byte_to_char_boundary(rope, end).max(s);
    if e <= s {
        return None;
    }
    let slice = rope
        .get_byte_slice(s..e)
        .map_or_else(String::new, |sl| sl.to_string());
    let replaced = transform_case(&slice, mode);
    Some(PlannedEdit {
        changes: vec![TextChange::new(s, e, replaced)],
        cursor,
    })
}

/// Resolve a charwise byte range `[start, end)` to linewise `start_line..=end_line` for indent ops.
#[must_use]
pub fn char_range_to_indent_lines(rope: &Rope, start: usize, end: usize) -> (usize, usize) {
    let total_lines = rope.len_lines().max(1);
    let s = clamp_byte_to_char_boundary(rope, start);
    let e = clamp_byte_to_char_boundary(rope, end).max(s);

    let mut start_line = rope.byte_to_line(s);
    let (_, s_content_end, _) = line_bounds(rope, start_line);
    if s >= s_content_end && start_line.saturating_add(1) < total_lines && e > s {
        start_line = start_line.saturating_add(1);
    }

    let mut end_line = if e > s {
        rope.byte_to_line(prev_char_byte(rope, e))
    } else {
        start_line
    };
    if end_line > start_line {
        let (e_line_start, _, _) = line_bounds(rope, end_line);
        let prefix = rope
            .get_byte_slice(e_line_start..e)
            .map_or_else(String::new, |sl| sl.to_string());
        if prefix.chars().all(|c| c == ' ' || c == '\t') {
            end_line = end_line.saturating_sub(1);
        }
    }

    (start_line, end_line.max(start_line))
}

/// Plan `>`, `<`, or `=` across `start_line..=end_line`.
#[must_use]
pub fn plan_indent_lines(
    rope: &Rope,
    start_line: usize,
    end_line: usize,
    action: IndentAction,
    levels: usize,
    cfg: IndentConfig,
) -> PlannedEdit {
    let total_lines = rope.len_lines().max(1);
    let lo = start_line.min(total_lines.saturating_sub(1));
    let hi = end_line.min(total_lines.saturating_sub(1)).max(lo);
    let levels = levels.max(1);

    let auto_depths = if action == IndentAction::AutoIndent {
        Some(compute_autoindent_depths(rope, hi))
    } else {
        None
    };

    let mut changes = Vec::new();
    let mut first_line_cursor = line_bounds(rope, lo).0;

    for line_idx in lo..=hi {
        let (ls, lc, _) = line_bounds(rope, line_idx);
        let line_str = rope
            .get_byte_slice(ls..lc)
            .map_or_else(String::new, |s| s.to_string());
        let (ws_bytes, cur_cols) = measure_leading_indent(&line_str, cfg.tabstop);
        let is_blank = ws_bytes == line_str.len();

        let new_ws = match action {
            IndentAction::Indent => {
                if is_blank {
                    if line_idx == lo {
                        first_line_cursor = ls;
                    }
                    continue;
                }
                let target_cols = cur_cols.saturating_add(cfg.shiftwidth.saturating_mul(levels));
                format_indent(target_cols, cfg)
            }
            IndentAction::Outdent => {
                if is_blank {
                    if ws_bytes > 0 {
                        changes.push(TextChange::new(ls, ls.saturating_add(ws_bytes), ""));
                    }
                    if line_idx == lo {
                        first_line_cursor = ls;
                    }
                    continue;
                }
                let target_cols = cur_cols.saturating_sub(cfg.shiftwidth.saturating_mul(levels));
                format_indent(target_cols, cfg)
            }
            IndentAction::AutoIndent => {
                if is_blank {
                    if ws_bytes > 0 {
                        changes.push(TextChange::new(ls, ls.saturating_add(ws_bytes), ""));
                    }
                    if line_idx == lo {
                        first_line_cursor = ls;
                    }
                    continue;
                }
                let depth = auto_depths
                    .as_ref()
                    .and_then(|d| d.get(line_idx).copied())
                    .unwrap_or(0);
                format_indent(depth.saturating_mul(cfg.shiftwidth), cfg)
            }
        };

        if line_idx == lo {
            first_line_cursor = ls.saturating_add(new_ws.len());
        }
        let existing_ws = line_str.get(..ws_bytes).unwrap_or("");
        if new_ws != existing_ws {
            changes.push(TextChange::new(ls, ls.saturating_add(ws_bytes), new_ws));
        }
    }

    PlannedEdit {
        changes,
        cursor: first_line_cursor,
    }
}

fn measure_leading_indent(line: &str, tabstop: usize) -> (usize, usize) {
    let tabstop = tabstop.max(1);
    let mut bytes = 0usize;
    let mut cols = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => {
                bytes = bytes.saturating_add(1);
                cols = cols.saturating_add(1);
            }
            '\t' => {
                bytes = bytes.saturating_add(1);
                cols = cols.saturating_add(tabstop.saturating_sub(cols % tabstop));
            }
            _ => break,
        }
    }
    (bytes, cols)
}

fn format_indent(cols: usize, cfg: IndentConfig) -> String {
    if cols == 0 {
        return String::new();
    }
    if cfg.expandtab {
        " ".repeat(cols)
    } else {
        let ts = cfg.tabstop.max(1);
        let tabs = cols / ts;
        let spaces = cols % ts;
        format!("{}{}", "\t".repeat(tabs), " ".repeat(spaces))
    }
}

fn compute_autoindent_depths(rope: &Rope, end_line: usize) -> Vec<usize> {
    let mut depths = Vec::with_capacity(end_line.saturating_add(1));
    let mut depth = 0usize;
    let mut in_block_comment = false;

    for line_idx in 0..=end_line {
        let (ls, lc, _) = line_bounds(rope, line_idx);
        let line_str = rope
            .get_byte_slice(ls..lc)
            .map_or_else(String::new, |s| s.to_string());
        let trimmed = line_str.trim_start_matches([' ', '\t']);

        let mut scan_start = 0usize;
        if !in_block_comment {
            for (idx, ch) in trimmed.char_indices() {
                if ch == ' ' || ch == '\t' {
                    scan_start = idx.saturating_add(1);
                    continue;
                }
                if matches!(ch, '}' | ')' | ']') {
                    depth = depth.saturating_sub(1);
                    scan_start = idx.saturating_add(1);
                } else {
                    break;
                }
            }
        }
        depths.push(depth);

        let rest = trimmed.get(scan_start..).unwrap_or("");
        let chars: Vec<char> = rest.chars().collect();
        let mut i = 0usize;
        let mut in_double_quote = false;
        let mut escaped = false;

        while i < chars.len() {
            let Some(&ch) = chars.get(i) else {
                break;
            };
            if in_block_comment {
                if ch == '*' && chars.get(i.saturating_add(1)) == Some(&'/') {
                    in_block_comment = false;
                    i = i.saturating_add(2);
                } else {
                    i = i.saturating_add(1);
                }
                continue;
            }
            if in_double_quote {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_double_quote = false;
                }
                i = i.saturating_add(1);
                continue;
            }

            if ch == '/' && chars.get(i.saturating_add(1)) == Some(&'/') {
                break;
            }
            if ch == '/' && chars.get(i.saturating_add(1)) == Some(&'*') {
                in_block_comment = true;
                i = i.saturating_add(2);
                continue;
            }
            if ch == '"' {
                in_double_quote = true;
                i = i.saturating_add(1);
                continue;
            }
            if ch == '\'' {
                // Skip char literals like `'{'`, `'\''`, `'\n'` without misreading Rust lifetimes (`'a`).
                if chars.get(i.saturating_add(1)) == Some(&'\\')
                    && chars.get(i.saturating_add(3)) == Some(&'\'')
                {
                    i = i.saturating_add(4);
                    continue;
                }
                if chars.get(i.saturating_add(2)) == Some(&'\'') {
                    i = i.saturating_add(3);
                    continue;
                }
            }

            match ch {
                '{' | '(' | '[' => depth = depth.saturating_add(1),
                '}' | ')' | ']' => depth = depth.saturating_sub(1),
                _ => {}
            }
            i = i.saturating_add(1);
        }
    }

    depths
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NumberKind {
    Decimal { value: i128 },
    Hex {
        prefix: &'static str,
        uppercase_digits: bool,
        pad_width: Option<usize>,
        value: u64,
    },
    Binary {
        prefix: &'static str,
        pad_width: Option<usize>,
        value: u64,
    },
}

struct NumberToken {
    start: usize,
    end: usize,
    kind: NumberKind,
}

fn scan_number_tokens(line: &str) -> Vec<NumberToken> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0usize;

    while i < len {
        let Some(&b) = bytes.get(i) else {
            break;
        };

        // `0x` / `0X` hex or `0b` / `0B` binary
        if b == b'0' && let Some(&next) = bytes.get(i.saturating_add(1)) {
            if (next == b'x' || next == b'X')
                && bytes
                    .get(i.saturating_add(2))
                    .is_some_and(u8::is_ascii_hexdigit)
            {
                let start = i;
                let mut end = i.saturating_add(2);
                while bytes.get(end).is_some_and(u8::is_ascii_hexdigit) {
                    end = end.saturating_add(1);
                }
                let digits = line.get(i.saturating_add(2)..end).unwrap_or("");
                if let Ok(value) = u64::from_str_radix(digits, 16) {
                    let has_upper = digits.bytes().any(|d| d.is_ascii_uppercase());
                    let has_lower = digits.bytes().any(|d| d.is_ascii_lowercase());
                    let pad_width = (digits.starts_with('0') && digits.len() > 1)
                        .then_some(digits.len());
                    tokens.push(NumberToken {
                        start,
                        end,
                        kind: NumberKind::Hex {
                            prefix: if next == b'X' { "0X" } else { "0x" },
                            uppercase_digits: has_upper && !has_lower,
                            pad_width,
                            value,
                        },
                    });
                    i = end;
                    continue;
                }
            } else if (next == b'b' || next == b'B')
                && bytes
                    .get(i.saturating_add(2))
                    .is_some_and(|d| *d == b'0' || *d == b'1')
            {
                let start = i;
                let mut end = i.saturating_add(2);
                while bytes.get(end).is_some_and(|d| *d == b'0' || *d == b'1') {
                    end = end.saturating_add(1);
                }
                let digits = line.get(i.saturating_add(2)..end).unwrap_or("");
                if let Ok(value) = u64::from_str_radix(digits, 2) {
                    let pad_width = (digits.starts_with('0') && digits.len() > 1)
                        .then_some(digits.len());
                    tokens.push(NumberToken {
                        start,
                        end,
                        kind: NumberKind::Binary {
                            prefix: if next == b'B' { "0B" } else { "0b" },
                            pad_width,
                            value,
                        },
                    });
                    i = end;
                    continue;
                }
            }
        }

        // Signed or unsigned decimal (but `-0x...` / `-0b...` leaves `-` outside unsigned literal)
        let is_neg_decimal = b == b'-'
            && bytes
                .get(i.saturating_add(1))
                .is_some_and(u8::is_ascii_digit)
            && !is_prefixed_non_decimal(bytes, i.saturating_add(1));

        if b.is_ascii_digit() || is_neg_decimal {
            let start = i;
            let mut end = if is_neg_decimal {
                i.saturating_add(1)
            } else {
                i
            };
            while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                end = end.saturating_add(1);
            }
            if let Some(raw) = line.get(start..end)
                && let Ok(value) = raw.parse::<i128>()
            {
                tokens.push(NumberToken {
                    start,
                    end,
                    kind: NumberKind::Decimal { value },
                });
                i = end;
                continue;
            }
        }

        let step = line
            .get(i..)
            .and_then(|s| s.chars().next())
            .map_or(1, char::len_utf8);
        i = i.saturating_add(step);
    }

    tokens
}

fn is_prefixed_non_decimal(bytes: &[u8], zero_idx: usize) -> bool {
    if bytes.get(zero_idx) != Some(&b'0') {
        return false;
    }
    match bytes.get(zero_idx.saturating_add(1)) {
        Some(b'x' | b'X') => bytes
            .get(zero_idx.saturating_add(2))
            .is_some_and(u8::is_ascii_hexdigit),
        Some(b'b' | b'B') => bytes
            .get(zero_idx.saturating_add(2))
            .is_some_and(|d| *d == b'0' || *d == b'1'),
        _ => false,
    }
}

fn format_adjusted_number(kind: &NumberKind, increment: bool, count: usize) -> String {
    match kind {
        NumberKind::Decimal { value } => {
            let delta = i128::try_from(count).unwrap_or(i128::MAX);
            let next = if increment {
                value.saturating_add(delta)
            } else {
                value.saturating_sub(delta)
            };
            next.to_string()
        }
        NumberKind::Hex {
            prefix,
            uppercase_digits,
            pad_width,
            value,
        } => {
            let delta = u64::try_from(count).unwrap_or(u64::MAX);
            let next = if increment {
                value.wrapping_add(delta)
            } else {
                value.wrapping_sub(delta)
            };
            let formatted = match (uppercase_digits, pad_width) {
                (true, Some(w)) => format!("{next:0w$X}"),
                (true, None) => format!("{next:X}"),
                (false, Some(w)) => format!("{next:0w$x}"),
                (false, None) => format!("{next:x}"),
            };
            format!("{prefix}{formatted}")
        }
        NumberKind::Binary {
            prefix,
            pad_width,
            value,
        } => {
            let delta = u64::try_from(count).unwrap_or(u64::MAX);
            let next = if increment {
                value.wrapping_add(delta)
            } else {
                value.wrapping_sub(delta)
            };
            let formatted = match pad_width {
                Some(w) => format!("{next:0w$b}"),
                None => format!("{next:b}"),
            };
            format!("{prefix}{formatted}")
        }
    }
}

/// Plan `[count]<C-a>` or `[count]<C-x>` in Normal mode on the current line.
#[must_use]
pub fn plan_adjust_number_normal(
    rope: &Rope,
    head: usize,
    increment: bool,
    count: usize,
) -> Option<PlannedEdit> {
    let count = count.max(1);
    let head = clamp_normal_cursor(rope, head);
    let line_idx = rope.byte_to_line(head);
    let (ls, lc, _) = line_bounds(rope, line_idx);
    let rel_head = head.saturating_sub(ls);
    let line_str = rope
        .get_byte_slice(ls..lc)
        .map_or_else(String::new, |s| s.to_string());

    let tokens = scan_number_tokens(&line_str);
    let token = tokens.iter().find(|t| t.end > rel_head)?;
    let replacement = format_adjusted_number(&token.kind, increment, count);
    let abs_start = ls.saturating_add(token.start);
    let abs_end = ls.saturating_add(token.end);
    let cursor = abs_start
        .saturating_add(replacement.len())
        .saturating_sub(1);

    Some(PlannedEdit {
        changes: vec![TextChange::new(abs_start, abs_end, replacement)],
        cursor,
    })
}

/// Plan `[count]<C-a>` or `[count]<C-x>` across a Visual or VisualLine range.
#[must_use]
pub fn plan_adjust_number_visual(
    rope: &Rope,
    anchor: usize,
    head: usize,
    linewise: bool,
    increment: bool,
    count: usize,
) -> Option<PlannedEdit> {
    let count = count.max(1);
    let total_lines = rope.len_lines().max(1);

    let (lo_line, hi_line, char_bounds) = if linewise {
        let l1 = rope.byte_to_line(clamp_byte_to_char_boundary(rope, anchor));
        let l2 = rope.byte_to_line(clamp_byte_to_char_boundary(rope, head));
        (l1.min(l2), l1.max(l2).min(total_lines.saturating_sub(1)), None)
    } else {
        let a = clamp_normal_cursor(rope, anchor);
        let b = clamp_normal_cursor(rope, head);
        let lo = a.min(b);
        let hi = a.max(b);
        let hi_line = rope.byte_to_line(hi);
        let (_, hi_content_end, _) = line_bounds(rope, hi_line);
        let end = if hi < hi_content_end {
            hi.saturating_add(char_len_at_byte(rope, hi))
        } else {
            hi
        };
        (rope.byte_to_line(lo), hi_line, Some((lo, end)))
    };

    let mut changes = Vec::new();
    for line_idx in lo_line..=hi_line {
        let (ls, lc, _) = line_bounds(rope, line_idx);
        let (sub_lo, sub_hi) = match char_bounds {
            Some((lo, end)) => {
                let s = if line_idx == lo_line { lo.clamp(ls, lc) } else { ls };
                let e = if line_idx == hi_line { end.clamp(ls, lc) } else { lc };
                (s.saturating_sub(ls), e.saturating_sub(ls))
            }
            None => (0, lc.saturating_sub(ls)),
        };
        if sub_hi <= sub_lo {
            continue;
        }
        let line_slice = rope
            .get_byte_slice(ls.saturating_add(sub_lo)..ls.saturating_add(sub_hi))
            .map_or_else(String::new, |s| s.to_string());
        let tokens = scan_number_tokens(&line_slice);
        if let Some(tok) = tokens.first() {
            let replacement = format_adjusted_number(&tok.kind, increment, count);
            let abs_start = ls.saturating_add(sub_lo).saturating_add(tok.start);
            let abs_end = ls.saturating_add(sub_lo).saturating_add(tok.end);
            changes.push(TextChange::new(abs_start, abs_end, replacement));
        }
    }

    if changes.is_empty() {
        return None;
    }

    let cursor = match char_bounds {
        Some((lo, _)) => clamp_normal_cursor(rope, lo),
        None => line_bounds(rope, lo_line).0,
    };
    Some(PlannedEdit { changes, cursor })
}
