use std::fmt;

const MAX_CAPTURE_GROUPS: usize = 10;
const MAX_CAPTURE_SLOTS: usize = MAX_CAPTURE_GROUPS * 2;
const MAX_PROG_INSTS: usize = 4096;

/// Error returned when compiling an invalid regex pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegexError {
    EmptyPattern,
    UnclosedGroup,
    UnmatchedParen,
    UnclosedClass,
    InvalidRange,
    TrailingBackslash,
    NothingToRepeat,
    InvalidQuantifier,
    TooComplex,
}

impl fmt::Display for RegexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPattern => f.write_str("empty pattern"),
            Self::UnclosedGroup => f.write_str("unclosed '('"),
            Self::UnmatchedParen => f.write_str("unmatched ')'"),
            Self::UnclosedClass => f.write_str("unclosed '['"),
            Self::InvalidRange => f.write_str("invalid character range in [...]"),
            Self::TrailingBackslash => f.write_str("trailing '\\'"),
            Self::NothingToRepeat => f.write_str("nothing to repeat"),
            Self::InvalidQuantifier => f.write_str("invalid quantifier"),
            Self::TooComplex => f.write_str("pattern too complex"),
        }
    }
}

impl std::error::Error for RegexError {}

/// Match result containing byte offsets for the full match and up to 9 capture groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegexMatch {
    pub start: usize,
    pub end: usize,
    pub captures: [Option<(usize, usize)>; MAX_CAPTURE_GROUPS],
}

impl RegexMatch {
    #[must_use]
    pub const fn from_span(start: usize, end: usize) -> Self {
        Self {
            start,
            end,
            captures: [
                Some((start, end)),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            ],
        }
    }

    #[must_use]
    pub fn group(&self, idx: usize) -> Option<(usize, usize)> {
        self.captures.get(idx).copied().flatten()
    }

    #[must_use]
    pub fn group_str<'a>(&self, text: &'a str, idx: usize) -> Option<&'a str> {
        let (s, e) = self.group(idx)?;
        text.get(s..e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShorthandKind {
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssertKind {
    StartOfLine,
    EndOfLine,
    WordStart,
    WordEnd,
    WordBoundary,
    NonWordBoundary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClassItem {
    Char(char),
    Range(char, char),
    Shorthand(ShorthandKind),
}

#[derive(Debug, Clone)]
enum Ast {
    Empty,
    Char(char),
    AnyChar,
    Shorthand(ShorthandKind),
    Class {
        negated: bool,
        items: Vec<ClassItem>,
    },
    Assert(AssertKind),
    Group {
        index: Option<usize>,
        inner: Box<Ast>,
    },
    Concat(Vec<Ast>),
    Alt(Vec<Ast>),
    Repeat {
        inner: Box<Ast>,
        min: usize,
        max: Option<usize>,
        greedy: bool,
    },
}

#[derive(Debug, Clone)]
enum Inst {
    Char {
        ch: char,
        ignore_case: bool,
    },
    AnyChar,
    AnyCharInclNl,
    Shorthand(ShorthandKind),
    Class {
        negated: bool,
        items: Vec<ClassItem>,
        ignore_case: bool,
    },
    Assert(AssertKind),
    Jump(usize),
    Split(usize, usize),
    Save(usize),
    Match,
}

/// Zero-dependency pure-Rust regex compiled to a Thompson/Pike NFA bytecode VM.
#[derive(Debug, Clone)]
pub struct Regex {
    prog: Vec<Inst>,
    may_match_nl: bool,
    literal: Option<String>,
}

impl Regex {
    /// Compile `pattern` with explicit `ignore_case` (respecting inline `\c` / `\C`).
    pub fn compile(pattern: &str, ignore_case: bool) -> Result<Self, RegexError> {
        Self::compile_with_smartcase(pattern, ignore_case, false)
    }

    /// Compile `pattern` honoring `ignore_case`, `smartcase`, and inline `\c` / `\C`.
    pub fn compile_with_smartcase(
        pattern: &str,
        ignore_case: bool,
        smartcase: bool,
    ) -> Result<Self, RegexError> {
        if pattern.is_empty() {
            return Err(RegexError::EmptyPattern);
        }
        let mut parser = Parser::new(pattern);
        let ast = parser.parse()?;
        let effective_ic = match parser.case_override {
            Some(forced) => forced,
            None => ignore_case && !(smartcase && parser.has_upper_literal),
        };
        let may_match_nl = ast_may_match_newline(&ast);
        let literal = literal_from_ast(&ast, effective_ic);
        let prog = Compiler::compile(&ast, effective_ic)?;
        Ok(Self {
            prog,
            may_match_nl,
            literal,
        })
    }

    #[must_use]
    pub const fn may_match_newline(&self) -> bool {
        self.may_match_nl
    }

    #[must_use]
    pub fn as_case_sensitive_literal(&self) -> Option<&str> {
        self.literal.as_deref()
    }

    #[must_use]
    pub fn is_match(&self, text: &str) -> bool {
        self.find_at(text, 0).is_some()
    }

    #[must_use]
    pub fn find(&self, text: &str) -> Option<RegexMatch> {
        self.find_at(text, 0)
    }

    /// Find the leftmost-first match in `text` starting at or after `start_byte`,
    /// preserving preceding characters for `^`, `\<`, and `\b` assertions.
    #[must_use]
    pub fn find_at(&self, text: &str, start_byte: usize) -> Option<RegexMatch> {
        let pos = clamp_str_boundary(text, start_byte);
        self.pike_find(text, pos)
    }

    pub fn find_iter_from<'a>(&'a self, text: &'a str, start_byte: usize) -> RegexMatches<'a> {
        let pos = clamp_str_boundary(text, start_byte);
        RegexMatches {
            regex: self,
            text,
            pos,
            done: false,
        }
    }

    fn pike_find(&self, text: &str, start_pos: usize) -> Option<RegexMatch> {
        let mut curr: Vec<Thread> = Vec::new();
        let mut next: Vec<Thread> = Vec::new();
        let mut seen = vec![0u32; self.prog.len()];
        let mut step_gen: u32 = 1;
        let mut best: Option<RegexMatch> = None;
        let mut stack: Vec<(usize, [Option<usize>; MAX_CAPTURE_SLOTS])> = Vec::new();

        self.epsilon_closure(
            0,
            start_pos,
            [None; MAX_CAPTURE_SLOTS],
            text,
            &mut curr,
            &mut best,
            &mut seen,
            step_gen,
            &mut stack,
        );

        let Some(tail) = text.get(start_pos..) else {
            return best;
        };

        for (rel_idx, ch) in tail.char_indices() {
            if curr.is_empty() {
                break;
            }
            let next_pos = start_pos.saturating_add(rel_idx).saturating_add(ch.len_utf8());
            next.clear();
            step_gen = step_gen.wrapping_add(1);
            if step_gen == 0 {
                seen.fill(0);
                step_gen = 1;
            }

            for thread in &curr {
                let Some(inst) = self.prog.get(thread.pc) else {
                    continue;
                };
                if inst_matches_char(inst, ch) {
                    let matched = self.epsilon_closure(
                        thread.pc.saturating_add(1),
                        next_pos,
                        thread.caps,
                        text,
                        &mut next,
                        &mut best,
                        &mut seen,
                        step_gen,
                        &mut stack,
                    );
                    if matched {
                        break;
                    }
                }
            }
            std::mem::swap(&mut curr, &mut next);
        }

        best
    }

    #[allow(clippy::too_many_arguments)]
    fn epsilon_closure(
        &self,
        start_pc: usize,
        pos: usize,
        start_caps: [Option<usize>; MAX_CAPTURE_SLOTS],
        text: &str,
        out: &mut Vec<Thread>,
        best: &mut Option<RegexMatch>,
        seen: &mut [u32],
        step_gen: u32,
        stack: &mut Vec<(usize, [Option<usize>; MAX_CAPTURE_SLOTS])>,
    ) -> bool {
        stack.clear();
        stack.push((start_pc, start_caps));

        while let Some((pc, mut caps)) = stack.pop() {
            if seen.get(pc).copied() == Some(step_gen) {
                continue;
            }
            if let Some(slot) = seen.get_mut(pc) {
                *slot = step_gen;
            }
            let Some(inst) = self.prog.get(pc) else {
                continue;
            };
            match inst {
                Inst::Match => {
                    *best = Some(caps_to_match(&caps, pos));
                    return true;
                }
                Inst::Jump(target) => {
                    stack.push((*target, caps));
                }
                Inst::Split(a, b) => {
                    stack.push((*b, caps));
                    stack.push((*a, caps));
                }
                Inst::Save(slot) => {
                    if let Some(entry) = caps.get_mut(*slot) {
                        *entry = Some(pos);
                    }
                    stack.push((pc.saturating_add(1), caps));
                }
                Inst::Assert(kind) => {
                    if check_assert(*kind, text, pos) {
                        stack.push((pc.saturating_add(1), caps));
                    }
                }
                Inst::Char { .. }
                | Inst::AnyChar
                | Inst::AnyCharInclNl
                | Inst::Shorthand(_)
                | Inst::Class { .. } => {
                    out.push(Thread { pc, caps });
                }
            }
        }
        false
    }
}

/// Iterator over non-overlapping matches of a [`Regex`].
pub struct RegexMatches<'a> {
    regex: &'a Regex,
    text: &'a str,
    pos: usize,
    done: bool,
}

impl Iterator for RegexMatches<'_> {
    type Item = RegexMatch;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let m = self.regex.find_at(self.text, self.pos)?;
        if m.end > m.start {
            self.pos = m.end;
        } else if let Some(ch) = self.text.get(m.end..).and_then(|s| s.chars().next()) {
            self.pos = m.end.saturating_add(ch.len_utf8());
        } else {
            self.done = true;
        }
        Some(m)
    }
}

/// Expand replacement template backreferences (`&`, `\0`, `\1`..`\9`, `\n`, `\t`, `\r`, `\\`).
#[must_use]
pub fn expand_replacement(template: &str, text: &str, m: &RegexMatch) -> String {
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '&' => {
                if let Some(slice) = m.group_str(text, 0) {
                    out.push_str(slice);
                }
            }
            '\\' => match chars.next() {
                Some('0') => {
                    if let Some(slice) = m.group_str(text, 0) {
                        out.push_str(slice);
                    }
                }
                Some(d @ '1'..='9') => {
                    let idx = (d as usize).saturating_sub('0' as usize);
                    if let Some(slice) = m.group_str(text, idx) {
                        out.push_str(slice);
                    }
                }
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some('&') => out.push('&'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            },
            other => out.push(other),
        }
    }
    out
}

struct Thread {
    pc: usize,
    caps: [Option<usize>; MAX_CAPTURE_SLOTS],
}

fn caps_to_match(caps: &[Option<usize>; MAX_CAPTURE_SLOTS], fallback_pos: usize) -> RegexMatch {
    let mut groups = [None; MAX_CAPTURE_GROUPS];
    for (idx, group) in groups.iter_mut().enumerate() {
        let s = caps.get(idx * 2).copied().flatten();
        let e = caps.get(idx * 2 + 1).copied().flatten();
        if let (Some(start), Some(end)) = (s, e)
            && end >= start
        {
            *group = Some((start, end));
        }
    }
    let (start, end) = groups.first().copied().flatten().unwrap_or((fallback_pos, fallback_pos));
    RegexMatch {
        start,
        end,
        captures: groups,
    }
}

fn clamp_str_boundary(text: &str, byte_idx: usize) -> usize {
    let mut pos = byte_idx.min(text.len());
    while pos > 0 && !text.is_char_boundary(pos) {
        pos = pos.saturating_sub(1);
    }
    pos
}

#[must_use]
pub(crate) fn is_word_char(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

fn matches_shorthand(kind: ShorthandKind, ch: char) -> bool {
    match kind {
        ShorthandKind::Digit => ch.is_ascii_digit(),
        ShorthandKind::NonDigit => !ch.is_ascii_digit(),
        ShorthandKind::Word => is_word_char(ch),
        ShorthandKind::NonWord => !is_word_char(ch),
        ShorthandKind::Space => ch.is_whitespace(),
        ShorthandKind::NonSpace => !ch.is_whitespace(),
    }
}

fn chars_equal(a: char, b: char, ignore_case: bool) -> bool {
    if !ignore_case {
        return a == b;
    }
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(&b)
    } else {
        a == b || a.to_lowercase().eq(b.to_lowercase())
    }
}

fn char_in_range(ch: char, lo: char, hi: char, ignore_case: bool) -> bool {
    if (lo..=hi).contains(&ch) {
        return true;
    }
    if !ignore_case {
        return false;
    }
    if ch.is_ascii() && lo.is_ascii() && hi.is_ascii() {
        (lo..=hi).contains(&ch.to_ascii_lowercase())
            || (lo..=hi).contains(&ch.to_ascii_uppercase())
    } else {
        ch.to_lowercase().any(|lc| (lo..=hi).contains(&lc))
            || ch.to_uppercase().any(|uc| (lo..=hi).contains(&uc))
    }
}

fn inst_matches_char(inst: &Inst, ch: char) -> bool {
    match inst {
        Inst::Char { ch: target, ignore_case } => chars_equal(ch, *target, *ignore_case),
        Inst::AnyChar => ch != '\n',
        Inst::AnyCharInclNl => true,
        Inst::Shorthand(kind) => matches_shorthand(*kind, ch),
        Inst::Class {
            negated,
            items,
            ignore_case,
        } => {
            let hit = items.iter().any(|item| match item {
                ClassItem::Char(target) => chars_equal(ch, *target, *ignore_case),
                ClassItem::Range(lo, hi) => char_in_range(ch, *lo, *hi, *ignore_case),
                ClassItem::Shorthand(kind) => matches_shorthand(*kind, ch),
            });
            if *negated { !hit } else { hit }
        }
        Inst::Assert(_)
        | Inst::Jump(_)
        | Inst::Split(_, _)
        | Inst::Save(_)
        | Inst::Match => false,
    }
}

fn word_neighbors(text: &str, pos: usize) -> (bool, bool) {
    let prev_w = text
        .get(..pos)
        .and_then(|s| s.chars().next_back())
        .is_some_and(is_word_char);
    let next_w = text
        .get(pos..)
        .and_then(|s| s.chars().next())
        .is_some_and(is_word_char);
    (prev_w, next_w)
}

fn check_assert(kind: AssertKind, text: &str, pos: usize) -> bool {
    let bytes = text.as_bytes();
    match kind {
        AssertKind::StartOfLine => {
            pos == 0 || bytes.get(pos.saturating_sub(1)) == Some(&b'\n')
        }
        AssertKind::EndOfLine => {
            pos >= bytes.len()
                || bytes.get(pos) == Some(&b'\n')
                || (bytes.get(pos) == Some(&b'\r')
                    && bytes.get(pos.saturating_add(1)) == Some(&b'\n'))
        }
        AssertKind::WordStart => {
            let (prev_w, next_w) = word_neighbors(text, pos);
            !prev_w && next_w
        }
        AssertKind::WordEnd => {
            let (prev_w, next_w) = word_neighbors(text, pos);
            prev_w && !next_w
        }
        AssertKind::WordBoundary => {
            let (prev_w, next_w) = word_neighbors(text, pos);
            prev_w != next_w
        }
        AssertKind::NonWordBoundary => {
            let (prev_w, next_w) = word_neighbors(text, pos);
            prev_w == next_w
        }
    }
}

fn ast_may_match_newline(ast: &Ast) -> bool {
    match ast {
        Ast::Empty | Ast::Assert(_) | Ast::AnyChar => false,
        Ast::Char(c) => *c == '\n',
        Ast::Shorthand(
            ShorthandKind::Space | ShorthandKind::NonDigit | ShorthandKind::NonWord,
        ) => true,
        Ast::Shorthand(_) => false,
        Ast::Class { negated, items } => {
            let mentions_nl = items.iter().any(|item| match item {
                ClassItem::Char(c) => *c == '\n',
                ClassItem::Range(lo, hi) => (*lo..=*hi).contains(&'\n'),
                ClassItem::Shorthand(
                    ShorthandKind::Space | ShorthandKind::NonDigit | ShorthandKind::NonWord,
                ) => true,
                ClassItem::Shorthand(_) => false,
            });
            if *negated { !mentions_nl } else { mentions_nl }
        }
        Ast::Group { inner, .. } | Ast::Repeat { inner, .. } => ast_may_match_newline(inner),
        Ast::Concat(parts) | Ast::Alt(parts) => parts.iter().any(ast_may_match_newline),
    }
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    next_group: usize,
    case_override: Option<bool>,
    has_upper_literal: bool,
}

impl<'a> Parser<'a> {
    const fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            next_group: 1,
            case_override: None,
            has_upper_literal: false,
        }
    }

    fn peek(&self) -> Option<char> {
        self.src.get(self.pos..).and_then(|s| s.chars().next())
    }

    fn next_char(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos = self.pos.saturating_add(ch.len_utf8());
        Some(ch)
    }

    fn parse(&mut self) -> Result<Ast, RegexError> {
        let ast = self.parse_alt()?;
        if self.peek().is_some() {
            return Err(RegexError::UnmatchedParen);
        }
        Ok(ast)
    }

    fn parse_alt(&mut self) -> Result<Ast, RegexError> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.next_char();
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap_or(Ast::Empty))
        } else {
            Ok(Ast::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<Ast, RegexError> {
        let mut items = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == ')' || ch == '|' {
                break;
            }
            let atom = self.parse_atom()?;
            let quantified = self.parse_quantifier(atom)?;
            if !matches!(quantified, Ast::Empty) {
                items.push(quantified);
            }
        }
        match items.len() {
            0 => Ok(Ast::Empty),
            1 => Ok(items.pop().unwrap_or(Ast::Empty)),
            _ => Ok(Ast::Concat(items)),
        }
    }

    fn parse_atom(&mut self) -> Result<Ast, RegexError> {
        let Some(ch) = self.next_char() else {
            return Ok(Ast::Empty);
        };
        match ch {
            '.' => Ok(Ast::AnyChar),
            '^' => Ok(Ast::Assert(AssertKind::StartOfLine)),
            '$' => Ok(Ast::Assert(AssertKind::EndOfLine)),
            '*' | '+' | '?' => Err(RegexError::NothingToRepeat),
            '[' => self.parse_class(),
            '(' => {
                let non_capturing = self.src.get(self.pos..).is_some_and(|s| s.starts_with("?:"));
                let group_idx = if non_capturing {
                    self.pos = self.pos.saturating_add(2);
                    None
                } else {
                    let idx = self.next_group;
                    self.next_group = self.next_group.saturating_add(1);
                    (idx < MAX_CAPTURE_GROUPS).then_some(idx)
                };
                let inner = self.parse_alt()?;
                if self.next_char() != Some(')') {
                    return Err(RegexError::UnclosedGroup);
                }
                Ok(Ast::Group {
                    index: group_idx,
                    inner: Box::new(inner),
                })
            }
            '\\' => self.parse_escape(),
            other => {
                if other.is_uppercase() {
                    self.has_upper_literal = true;
                }
                Ok(Ast::Char(other))
            }
        }
    }

    fn parse_escape(&mut self) -> Result<Ast, RegexError> {
        let Some(esc) = self.next_char() else {
            return Err(RegexError::TrailingBackslash);
        };
        match esc {
            'd' => Ok(Ast::Shorthand(ShorthandKind::Digit)),
            'D' => Ok(Ast::Shorthand(ShorthandKind::NonDigit)),
            'w' => Ok(Ast::Shorthand(ShorthandKind::Word)),
            'W' => Ok(Ast::Shorthand(ShorthandKind::NonWord)),
            's' => Ok(Ast::Shorthand(ShorthandKind::Space)),
            'S' => Ok(Ast::Shorthand(ShorthandKind::NonSpace)),
            '<' => Ok(Ast::Assert(AssertKind::WordStart)),
            '>' => Ok(Ast::Assert(AssertKind::WordEnd)),
            'b' => Ok(Ast::Assert(AssertKind::WordBoundary)),
            'B' => Ok(Ast::Assert(AssertKind::NonWordBoundary)),
            'c' => {
                self.case_override = Some(true);
                Ok(Ast::Empty)
            }
            'C' => {
                self.case_override = Some(false);
                Ok(Ast::Empty)
            }
            'n' => Ok(Ast::Char('\n')),
            't' => Ok(Ast::Char('\t')),
            'r' => Ok(Ast::Char('\r')),
            other => {
                if other.is_uppercase() {
                    self.has_upper_literal = true;
                }
                Ok(Ast::Char(other))
            }
        }
    }

    fn parse_class(&mut self) -> Result<Ast, RegexError> {
        let negated = if self.peek() == Some('^') {
            self.next_char();
            true
        } else {
            false
        };

        let mut items = Vec::new();
        let mut first = true;
        loop {
            let Some(ch) = self.next_char() else {
                return Err(RegexError::UnclosedClass);
            };
            if ch == ']' && !first {
                break;
            }
            first = false;

            if ch == '\\' {
                let Some(esc) = self.next_char() else {
                    return Err(RegexError::TrailingBackslash);
                };
                if let Some(sh) = parse_class_shorthand(esc) {
                    items.push(ClassItem::Shorthand(sh));
                    continue;
                }
                let literal = match esc {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    other => {
                        if other.is_uppercase() {
                            self.has_upper_literal = true;
                        }
                        other
                    }
                };
                self.push_class_char_or_range(literal, &mut items)?;
            } else {
                if ch.is_uppercase() {
                    self.has_upper_literal = true;
                }
                self.push_class_char_or_range(ch, &mut items)?;
            }
        }

        Ok(Ast::Class { negated, items })
    }

    fn push_class_char_or_range(
        &mut self,
        start_ch: char,
        items: &mut Vec<ClassItem>,
    ) -> Result<(), RegexError> {
        if self.peek() != Some('-') {
            items.push(ClassItem::Char(start_ch));
            return Ok(());
        }
        let saved = self.pos;
        self.next_char(); // consume '-'
        match self.peek() {
            Some(']') | None => {
                // Trailing '-' in class is literal
                self.pos = saved;
                items.push(ClassItem::Char(start_ch));
                Ok(())
            }
            Some('\\') => {
                self.next_char();
                let Some(esc) = self.next_char() else {
                    return Err(RegexError::TrailingBackslash);
                };
                if parse_class_shorthand(esc).is_some() {
                    self.pos = saved;
                    items.push(ClassItem::Char(start_ch));
                    return Ok(());
                }
                let end_ch = match esc {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    other => {
                        if other.is_uppercase() {
                            self.has_upper_literal = true;
                        }
                        other
                    }
                };
                if start_ch > end_ch {
                    return Err(RegexError::InvalidRange);
                }
                items.push(ClassItem::Range(start_ch, end_ch));
                Ok(())
            }
            Some(_) => {
                let end_ch = self.next_char().unwrap_or(start_ch);
                if end_ch.is_uppercase() {
                    self.has_upper_literal = true;
                }
                if start_ch > end_ch {
                    return Err(RegexError::InvalidRange);
                }
                items.push(ClassItem::Range(start_ch, end_ch));
                Ok(())
            }
        }
    }

    fn parse_quantifier(&mut self, atom: Ast) -> Result<Ast, RegexError> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.next_char();
                (0, None)
            }
            Some('+') => {
                self.next_char();
                (1, None)
            }
            Some('?') => {
                self.next_char();
                (0, Some(1))
            }
            Some('{') => {
                if let Some((lo, hi)) = self.try_parse_brace_quantifier()? {
                    (lo, hi)
                } else {
                    return Ok(atom);
                }
            }
            _ => return Ok(atom),
        };

        if matches!(atom, Ast::Empty) {
            return Err(RegexError::NothingToRepeat);
        }

        let greedy = if self.peek() == Some('?') {
            self.next_char();
            false
        } else {
            true
        };

        Ok(Ast::Repeat {
            inner: Box::new(atom),
            min,
            max,
            greedy,
        })
    }

    fn try_parse_brace_quantifier(&mut self) -> Result<Option<(usize, Option<usize>)>, RegexError> {
        let saved = self.pos;
        self.next_char(); // '{'
        let min_opt = self.parse_uint();
        let mut max_opt = min_opt;
        if self.peek() == Some(',') {
            self.next_char();
            max_opt = self.parse_uint();
        }
        if self.peek() != Some('}') || (min_opt.is_none() && max_opt.is_none()) {
            self.pos = saved;
            return Ok(None);
        }
        self.next_char(); // '}'
        let min = min_opt.unwrap_or(0);
        if let Some(max) = max_opt
            && max < min
        {
            return Err(RegexError::InvalidQuantifier);
        }
        Ok(Some((min, max_opt)))
    }

    fn parse_uint(&mut self) -> Option<usize> {
        let start = self.pos;
        let mut val: usize = 0;
        while let Some(c) = self.peek() {
            if let Some(d) = c.to_digit(10) {
                self.next_char();
                val = val.saturating_mul(10).saturating_add(d as usize);
            } else {
                break;
            }
        }
        (self.pos > start).then_some(val)
    }
}

const fn parse_class_shorthand(esc: char) -> Option<ShorthandKind> {
    match esc {
        'd' => Some(ShorthandKind::Digit),
        'D' => Some(ShorthandKind::NonDigit),
        'w' => Some(ShorthandKind::Word),
        'W' => Some(ShorthandKind::NonWord),
        's' => Some(ShorthandKind::Space),
        'S' => Some(ShorthandKind::NonSpace),
        _ => None,
    }
}

struct Compiler {
    insts: Vec<Inst>,
    ignore_case: bool,
}

impl Compiler {
    fn compile(ast: &Ast, ignore_case: bool) -> Result<Vec<Inst>, RegexError> {
        let mut c = Self {
            insts: Vec::new(),
            ignore_case,
        };
        // Unanchored prefix: `0: Split(3, 1)`, `1: AnyCharInclNl`, `2: Jump(0)`
        c.emit(Inst::Split(3, 1))?;
        c.emit(Inst::AnyCharInclNl)?;
        c.emit(Inst::Jump(0))?;
        c.emit(Inst::Save(0))?;
        c.compile_ast(ast)?;
        c.emit(Inst::Save(1))?;
        c.emit(Inst::Match)?;
        Ok(c.insts)
    }

    fn emit(&mut self, inst: Inst) -> Result<usize, RegexError> {
        if self.insts.len() >= MAX_PROG_INSTS {
            return Err(RegexError::TooComplex);
        }
        let idx = self.insts.len();
        self.insts.push(inst);
        Ok(idx)
    }

    fn patch_split(&mut self, idx: usize, a: usize, b: usize) {
        if let Some(Inst::Split(pa, pb)) = self.insts.get_mut(idx) {
            *pa = a;
            *pb = b;
        }
    }

    fn patch_jump(&mut self, idx: usize, target: usize) {
        if let Some(Inst::Jump(t)) = self.insts.get_mut(idx) {
            *t = target;
        }
    }

    fn compile_ast(&mut self, ast: &Ast) -> Result<(), RegexError> {
        match ast {
            Ast::Empty => Ok(()),
            Ast::Char(ch) => {
                self.emit(Inst::Char {
                    ch: *ch,
                    ignore_case: self.ignore_case,
                })?;
                Ok(())
            }
            Ast::AnyChar => {
                self.emit(Inst::AnyChar)?;
                Ok(())
            }
            Ast::Shorthand(kind) => {
                self.emit(Inst::Shorthand(*kind))?;
                Ok(())
            }
            Ast::Class { negated, items } => {
                self.emit(Inst::Class {
                    negated: *negated,
                    items: items.clone(),
                    ignore_case: self.ignore_case,
                })?;
                Ok(())
            }
            Ast::Assert(kind) => {
                self.emit(Inst::Assert(*kind))?;
                Ok(())
            }
            Ast::Group { index, inner } => {
                if let Some(idx) = index {
                    self.emit(Inst::Save(idx * 2))?;
                    self.compile_ast(inner)?;
                    self.emit(Inst::Save(idx * 2 + 1))?;
                } else {
                    self.compile_ast(inner)?;
                }
                Ok(())
            }
            Ast::Concat(parts) => {
                for part in parts {
                    self.compile_ast(part)?;
                }
                Ok(())
            }
            Ast::Alt(branches) => {
                let mut jump_ends = Vec::with_capacity(branches.len());
                let Some((last, rest)) = branches.split_last() else {
                    return Ok(());
                };
                for branch in rest {
                    let split_idx = self.emit(Inst::Split(0, 0))?;
                    let body_start = self.insts.len();
                    self.compile_ast(branch)?;
                    let jmp_idx = self.emit(Inst::Jump(0))?;
                    jump_ends.push(jmp_idx);
                    let next_branch = self.insts.len();
                    self.patch_split(split_idx, body_start, next_branch);
                }
                self.compile_ast(last)?;
                let end_pc = self.insts.len();
                for jmp in jump_ends {
                    self.patch_jump(jmp, end_pc);
                }
                Ok(())
            }
            Ast::Repeat {
                inner,
                min,
                max,
                greedy,
            } => self.compile_repeat(inner, *min, *max, *greedy),
        }
    }

    fn compile_repeat(
        &mut self,
        inner: &Ast,
        min: usize,
        max: Option<usize>,
        greedy: bool,
    ) -> Result<(), RegexError> {
        if min > MAX_PROG_INSTS {
            return Err(RegexError::TooComplex);
        }
        if let Some(upper) = max
            && upper.saturating_sub(min) > MAX_PROG_INSTS
        {
            return Err(RegexError::TooComplex);
        }
        for i in 0..min {
            let before = self.insts.len();
            self.compile_ast(inner)?;
            if i == 0 && self.insts.len() == before {
                break;
            }
        }
        match max {
            Some(upper) => {
                let optional = upper.saturating_sub(min);
                for _ in 0..optional {
                    let before = self.insts.len();
                    let split_idx = self.emit(Inst::Split(0, 0))?;
                    let body_start = self.insts.len();
                    self.compile_ast(inner)?;
                    if self.insts.len() == body_start {
                        // Inner emitted zero instructions; roll back the empty Split.
                        self.insts.truncate(before);
                        break;
                    }
                    let after = self.insts.len();
                    if greedy {
                        self.patch_split(split_idx, body_start, after);
                    } else {
                        self.patch_split(split_idx, after, body_start);
                    }
                }
                Ok(())
            }
            None => {
                let split_idx = self.emit(Inst::Split(0, 0))?;
                let body_start = self.insts.len();
                self.compile_ast(inner)?;
                if self.insts.len() == body_start {
                    self.insts.truncate(split_idx);
                    return Ok(());
                }
                self.emit(Inst::Jump(split_idx))?;
                let after = self.insts.len();
                if greedy {
                    self.patch_split(split_idx, body_start, after);
                } else {
                    self.patch_split(split_idx, after, body_start);
                }
                Ok(())
            }
        }
    }
}

fn literal_from_ast(ast: &Ast, ignore_case: bool) -> Option<String> {
    if ignore_case {
        return None;
    }
    let mut out = String::new();
    collect_literal_ast(ast, &mut out)
        .then_some(out)
        .filter(|s| !s.is_empty() && !s.contains('\n'))
}

fn collect_literal_ast(ast: &Ast, out: &mut String) -> bool {
    match ast {
        Ast::Char(ch) => {
            out.push(*ch);
            true
        }
        Ast::Concat(parts) => parts.iter().all(|p| collect_literal_ast(p, out)),
        _ => false,
    }
}
