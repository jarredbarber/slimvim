use super::register::RegisterStore;
use std::iter::Peekable;
use std::str::CharIndices;

const MAX_EXPR_DEPTH: usize = 64;

/// Evaluation context for Vim `=` expression register expressions.
pub struct ExprContext<'a> {
    pub registers: &'a RegisterStore,
    pub clipboard_text: &'a str,
    pub active_path: Option<&'a str>,
    pub cursor_line_1based: usize,
    pub cursor_col_1based: usize,
    pub total_lines: usize,
    pub line_len_plus_1: usize,
}

#[derive(Debug, Clone, PartialEq)]
enum ExprValue {
    Int(i64),
    Float(f64),
    Str(String),
}

impl ExprValue {
    fn into_string(self) -> String {
        match self {
            Self::Int(n) => n.to_string(),
            Self::Float(f) => f.to_string(),
            Self::Str(s) => s,
        }
    }

    fn into_number(self) -> Result<Number, String> {
        match self {
            Self::Int(n) => Ok(Number::Int(n)),
            Self::Float(f) => Ok(Number::Float(f)),
            Self::Str(s) => {
                let trimmed = s.trim();
                if let Ok(n) = trimmed.parse::<i64>() {
                    Ok(Number::Int(n))
                } else if let Ok(f) = trimmed.parse::<f64>()
                    && f.is_finite()
                {
                    Ok(Number::Float(f))
                } else {
                    Err(format!("Expected number, got '{s}'"))
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Number {
    Int(i64),
    Float(f64),
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Int(i64),
    Float(f64),
    Str(String),
    Register(char),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Dot,
    LParen,
    RParen,
}

/// Evaluate a safe subset of Vim expressions (`+`, `-`, `*`, `/`, `%`, `.`, `@reg`, `line('.')`, `col('.')`).
pub fn eval_expression(input: &str, ctx: &ExprContext<'_>) -> Result<String, String> {
    let tokens = tokenize(input)?;
    if tokens.is_empty() {
        return Err("Empty expression".to_owned());
    }
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        ctx,
    };
    let val = parser.parse_expr(0)?;
    if parser.peek().is_some() {
        return Err("Unexpected trailing tokens in expression".to_owned());
    }
    Ok(val.into_string())
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let mut chars = input.char_indices().peekable();

    while let Some(&(idx, ch)) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }

        match ch {
            '+' => {
                chars.next();
                tokens.push(Token::Plus);
            }
            '-' => {
                chars.next();
                tokens.push(Token::Minus);
            }
            '*' => {
                chars.next();
                tokens.push(Token::Star);
            }
            '/' => {
                chars.next();
                tokens.push(Token::Slash);
            }
            '%' => {
                chars.next();
                tokens.push(Token::Percent);
            }
            '.' => {
                chars.next();
                tokens.push(Token::Dot);
            }
            '(' => {
                chars.next();
                tokens.push(Token::LParen);
            }
            ')' => {
                chars.next();
                tokens.push(Token::RParen);
            }
            '"' => {
                let s = lex_double_quoted(&mut chars)?;
                tokens.push(Token::Str(s));
            }
            '\'' => {
                let s = lex_single_quoted(&mut chars)?;
                tokens.push(Token::Str(s));
            }
            '@' => {
                chars.next();
                let Some((_, reg)) = chars.next() else {
                    return Err("Expected register name after '@'".to_owned());
                };
                if !RegisterStore::is_valid_register(reg) {
                    return Err(format!("Invalid register '@{reg}'"));
                }
                tokens.push(Token::Register(reg));
            }
            c if c.is_ascii_digit() => {
                let num_tok = lex_number(input, idx, &mut chars)?;
                tokens.push(num_tok);
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let ident = lex_ident(input, idx, &mut chars);
                tokens.push(Token::Ident(ident));
            }
            other => {
                return Err(format!("Unexpected character '{other}' in expression"));
            }
        }
    }

    Ok(tokens)
}

fn lex_double_quoted(chars: &mut Peekable<CharIndices<'_>>) -> Result<String, String> {
    chars.next(); // consume opening '"'
    let mut out = String::new();
    while let Some((_, ch)) = chars.next() {
        match ch {
            '"' => return Ok(out),
            '\\' => {
                let Some((_, esc)) = chars.next() else {
                    return Err("Unterminated escape in string literal".to_owned());
                };
                match esc {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    Err("Unterminated double-quoted string".to_owned())
}

fn lex_single_quoted(chars: &mut Peekable<CharIndices<'_>>) -> Result<String, String> {
    chars.next(); // consume opening '\''
    let mut out = String::new();
    while let Some((_, ch)) = chars.next() {
        if ch == '\'' {
            if chars.peek().is_some_and(|&(_, next_ch)| next_ch == '\'') {
                chars.next();
                out.push('\'');
            } else {
                return Ok(out);
            }
        } else {
            out.push(ch);
        }
    }
    Err("Unterminated single-quoted string".to_owned())
}

fn lex_number(
    input: &str,
    start: usize,
    chars: &mut Peekable<CharIndices<'_>>,
) -> Result<Token, String> {
    let mut end = start;
    let mut saw_dot = false;

    while let Some(&(idx, ch)) = chars.peek() {
        if ch.is_ascii_digit() {
            end = idx.saturating_add(ch.len_utf8());
            chars.next();
        } else if ch == '.' && !saw_dot {
            let after_dot = idx.saturating_add(1);
            let next_is_digit = input
                .get(after_dot..)
                .and_then(|rest| rest.chars().next())
                .is_some_and(|c| c.is_ascii_digit());
            if next_is_digit {
                saw_dot = true;
                end = after_dot;
                chars.next();
            } else {
                break;
            }
        } else {
            break;
        }
    }

    let slice = input.get(start..end).unwrap_or("");
    if saw_dot {
        let f = slice
            .parse::<f64>()
            .map_err(|_| format!("Invalid float literal '{slice}'"))?;
        if !f.is_finite() {
            return Err("Non-finite float literal".to_owned());
        }
        Ok(Token::Float(f))
    } else {
        let n = slice
            .parse::<i64>()
            .map_err(|_| format!("Invalid integer literal '{slice}'"))?;
        Ok(Token::Int(n))
    }
}

fn lex_ident(input: &str, start: usize, chars: &mut Peekable<CharIndices<'_>>) -> String {
    let mut end = start;
    while let Some(&(idx, ch)) = chars.peek() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            end = idx.saturating_add(ch.len_utf8());
            chars.next();
        } else {
            break;
        }
    }
    input.get(start..end).unwrap_or("").to_owned()
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    ctx: &'a ExprContext<'a>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&Token> {
        let tok = self.tokens.get(self.pos)?;
        self.pos = self.pos.saturating_add(1);
        Some(tok)
    }

    fn parse_expr(&mut self, depth: usize) -> Result<ExprValue, String> {
        if depth > MAX_EXPR_DEPTH {
            return Err("Expression nesting depth exceeded".to_owned());
        }
        self.parse_concat(depth)
    }

    fn parse_concat(&mut self, depth: usize) -> Result<ExprValue, String> {
        let mut left = self.parse_add_sub(depth)?;
        while matches!(self.peek(), Some(Token::Dot)) {
            self.next();
            let right = self.parse_add_sub(depth)?;
            let mut combined = left.into_string();
            combined.push_str(&right.into_string());
            left = ExprValue::Str(combined);
        }
        Ok(left)
    }

    fn parse_add_sub(&mut self, depth: usize) -> Result<ExprValue, String> {
        let mut left = self.parse_mul_div(depth)?;
        loop {
            match self.peek() {
                Some(Token::Plus) => {
                    self.next();
                    let right = self.parse_mul_div(depth)?;
                    left = apply_arith(ArithOp::Add, left, right)?;
                }
                Some(Token::Minus) => {
                    self.next();
                    let right = self.parse_mul_div(depth)?;
                    left = apply_arith(ArithOp::Sub, left, right)?;
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn parse_mul_div(&mut self, depth: usize) -> Result<ExprValue, String> {
        let mut left = self.parse_unary(depth)?;
        loop {
            match self.peek() {
                Some(Token::Star) => {
                    self.next();
                    let right = self.parse_unary(depth)?;
                    left = apply_arith(ArithOp::Mul, left, right)?;
                }
                Some(Token::Slash) => {
                    self.next();
                    let right = self.parse_unary(depth)?;
                    left = apply_arith(ArithOp::Div, left, right)?;
                }
                Some(Token::Percent) => {
                    self.next();
                    let right = self.parse_unary(depth)?;
                    left = apply_arith(ArithOp::Rem, left, right)?;
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn parse_unary(&mut self, depth: usize) -> Result<ExprValue, String> {
        if depth > MAX_EXPR_DEPTH {
            return Err("Expression nesting depth exceeded".to_owned());
        }
        match self.peek() {
            Some(Token::Plus) => {
                self.next();
                let val = self.parse_unary(depth.saturating_add(1))?;
                match val.into_number()? {
                    Number::Int(n) => Ok(ExprValue::Int(n)),
                    Number::Float(f) => Ok(ExprValue::Float(f)),
                }
            }
            Some(Token::Minus) => {
                self.next();
                let val = self.parse_unary(depth.saturating_add(1))?;
                match val.into_number()? {
                    Number::Int(n) => n
                        .checked_neg()
                        .map(ExprValue::Int)
                        .ok_or_else(|| "Integer overflow".to_owned()),
                    Number::Float(f) => Ok(ExprValue::Float(-f)),
                }
            }
            _ => self.parse_primary(depth),
        }
    }

    fn parse_primary(&mut self, depth: usize) -> Result<ExprValue, String> {
        let Some(tok) = self.next().cloned() else {
            return Err("Unexpected end of expression".to_owned());
        };
        match tok {
            Token::Int(n) => Ok(ExprValue::Int(n)),
            Token::Float(f) => Ok(ExprValue::Float(f)),
            Token::Str(s) => Ok(ExprValue::Str(s)),
            Token::Register(reg) => Ok(ExprValue::Str(self.resolve_register_text(reg))),
            Token::Ident(name) => self.parse_call(&name, depth),
            Token::LParen => {
                let inner = self.parse_expr(depth.saturating_add(1))?;
                if !matches!(self.next(), Some(Token::RParen)) {
                    return Err("Expected closing ')'".to_owned());
                }
                Ok(inner)
            }
            _ => Err("Unexpected token in expression".to_owned()),
        }
    }

    fn parse_call(&mut self, name: &str, depth: usize) -> Result<ExprValue, String> {
        if !matches!(self.next(), Some(Token::LParen)) {
            return Err(format!("Unknown identifier '{name}'"));
        }
        let arg = self.parse_expr(depth.saturating_add(1))?;
        if !matches!(self.next(), Some(Token::RParen)) {
            return Err(format!("Expected ')' after {name}(...)"));
        }
        let arg_str = arg.into_string();
        match (name, arg_str.as_str()) {
            ("line", ".") => Ok(ExprValue::Int(
                i64::try_from(self.ctx.cursor_line_1based).unwrap_or(i64::MAX),
            )),
            ("line", "$") => Ok(ExprValue::Int(
                i64::try_from(self.ctx.total_lines).unwrap_or(i64::MAX),
            )),
            ("col", ".") => Ok(ExprValue::Int(
                i64::try_from(self.ctx.cursor_col_1based).unwrap_or(i64::MAX),
            )),
            ("col", "$") => Ok(ExprValue::Int(
                i64::try_from(self.ctx.line_len_plus_1).unwrap_or(i64::MAX),
            )),
            ("line" | "col", other) => {
                Err(format!("Unsupported argument '{other}' for {name}()"))
            }
            _ => Err(format!("Unsupported function '{name}'")),
        }
    }

    fn resolve_register_text(&self, reg: char) -> String {
        match reg {
            '+' | '*' => self.ctx.clipboard_text.to_owned(),
            '%' => self
                .ctx
                .active_path
                .map(ToOwned::to_owned)
                .or_else(|| self.ctx.registers.get(Some('%')).map(|e| e.text.clone()))
                .unwrap_or_default(),
            other => self
                .ctx
                .registers
                .get(Some(other))
                .map(|e| e.text.clone())
                .unwrap_or_default(),
        }
    }
}

#[derive(Clone, Copy)]
enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

fn apply_arith(op: ArithOp, left: ExprValue, right: ExprValue) -> Result<ExprValue, String> {
    match (left.into_number()?, right.into_number()?) {
        (Number::Int(a), Number::Int(b)) => match op {
            ArithOp::Add => a
                .checked_add(b)
                .map(ExprValue::Int)
                .ok_or_else(|| "Integer overflow".to_owned()),
            ArithOp::Sub => a
                .checked_sub(b)
                .map(ExprValue::Int)
                .ok_or_else(|| "Integer overflow".to_owned()),
            ArithOp::Mul => a
                .checked_mul(b)
                .map(ExprValue::Int)
                .ok_or_else(|| "Integer overflow".to_owned()),
            ArithOp::Div => {
                if b == 0 {
                    Err("Division by zero".to_owned())
                } else {
                    a.checked_div(b)
                        .map(ExprValue::Int)
                        .ok_or_else(|| "Integer overflow".to_owned())
                }
            }
            ArithOp::Rem => {
                if b == 0 {
                    Err("Modulo by zero".to_owned())
                } else {
                    a.checked_rem(b)
                        .map(ExprValue::Int)
                        .ok_or_else(|| "Integer overflow".to_owned())
                }
            }
        },
        (a, b) => {
            let fa = match a {
                Number::Int(n) => n as f64,
                Number::Float(f) => f,
            };
            let fb = match b {
                Number::Int(n) => n as f64,
                Number::Float(f) => f,
            };
            let res = match op {
                ArithOp::Add => fa + fb,
                ArithOp::Sub => fa - fb,
                ArithOp::Mul => fa * fb,
                ArithOp::Div => {
                    if fb == 0.0 {
                        return Err("Division by zero".to_owned());
                    }
                    fa / fb
                }
                ArithOp::Rem => {
                    if fb == 0.0 {
                        return Err("Modulo by zero".to_owned());
                    }
                    fa % fb
                }
            };
            if !res.is_finite() {
                return Err("Arithmetic result is not finite".to_owned());
            }
            Ok(ExprValue::Float(res))
        }
    }
}
