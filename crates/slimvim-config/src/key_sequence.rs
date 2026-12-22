use thiserror::Error;

/// Errors produced when parsing or validating declarative keymap sequences.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum KeymapError {
    #[error("key sequence cannot be empty")]
    EmptySequence,
    #[error("unclosed '<...>' key token in '{0}'")]
    UnclosedBracket(String),
    #[error("empty key token in '{0}'")]
    EmptyKeyToken(String),
    #[error("unknown key name '{0}'")]
    UnknownKey(String),
    #[error("unknown key modifier '{0}'")]
    UnknownModifier(String),
}

/// Logical key token parsed from a declarative key sequence string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParsedKey {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Delete,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    F(u8),
    Leader,
    LocalLeader,
}

/// Modifier flags parsed from a declarative `<...>` key token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ParsedModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

/// Validate a declarative key sequence string without constructing core `KeyChord`s.
pub fn validate_key_sequence(sequence: &str) -> Result<(), KeymapError> {
    parse_key_sequence_tokens(sequence, |_, _| {})
}

/// Parse a declarative key sequence (e.g., `"g g"`, `"jk"`, `"<Space> f f"`, `"<C-w> v"`, `"<Esc>"`)
/// and emit each `(ParsedKey, ParsedModifiers)` token in order.
pub fn parse_key_sequence_tokens(
    sequence: &str,
    mut emit: impl FnMut(ParsedKey, ParsedModifiers),
) -> Result<(), KeymapError> {
    let mut count = 0usize;
    let mut rest = sequence.trim();

    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(after_open) = rest.strip_prefix('<') {
            let Some((inner, after_close)) = after_open.split_once('>') else {
                return Err(KeymapError::UnclosedBracket(sequence.to_owned()));
            };
            let (key, mods) = parse_bracket_token(inner, sequence)?;
            emit(key, mods);
            count += 1;
            rest = after_close;
        } else {
            let Some(ch) = rest.chars().next() else {
                break;
            };
            emit(ParsedKey::Char(ch), ParsedModifiers::default());
            count += 1;
            rest = rest.get(ch.len_utf8()..).unwrap_or("");
        }
    }

    if count == 0 {
        return Err(KeymapError::EmptySequence);
    }
    Ok(())
}

fn parse_bracket_token(
    inner: &str,
    full_seq: &str,
) -> Result<(ParsedKey, ParsedModifiers), KeymapError> {
    if inner.is_empty() {
        return Err(KeymapError::EmptyKeyToken(full_seq.to_owned()));
    }
    if inner.eq_ignore_ascii_case("lt") {
        return Ok((ParsedKey::Char('<'), ParsedModifiers::default()));
    }

    let mut modifiers = ParsedModifiers::default();
    let mut remaining = inner;

    while remaining.len() > 1 {
        let Some((prefix, tail)) = remaining.split_once('-') else {
            break;
        };
        if prefix.is_empty() {
            return Err(KeymapError::UnknownModifier(prefix.to_owned()));
        }
        match prefix.to_ascii_lowercase().as_str() {
            "c" | "ctrl" | "control" => modifiers.ctrl = true,
            "a" | "alt" => modifiers.alt = true,
            "s" | "shift" => modifiers.shift = true,
            "m" | "meta" | "d" | "super" | "cmd" => modifiers.meta = true,
            _ => return Err(KeymapError::UnknownModifier(prefix.to_owned())),
        }
        remaining = tail;
    }

    if remaining.is_empty() {
        return Err(KeymapError::EmptyKeyToken(full_seq.to_owned()));
    }

    let key = parse_key_name(remaining)?;
    Ok((key, modifiers))
}

fn parse_key_name(token: &str) -> Result<ParsedKey, KeymapError> {
    let mut chars = token.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        return Ok(ParsedKey::Char(ch));
    }

    let lower = token.to_ascii_lowercase();
    match lower.as_str() {
        "esc" | "escape" => Ok(ParsedKey::Escape),
        "cr" | "enter" | "return" => Ok(ParsedKey::Enter),
        "tab" => Ok(ParsedKey::Tab),
        "bs" | "backspace" => Ok(ParsedKey::Backspace),
        "del" | "delete" => Ok(ParsedKey::Delete),
        "space" | "spc" => Ok(ParsedKey::Char(' ')),
        "up" => Ok(ParsedKey::Up),
        "down" => Ok(ParsedKey::Down),
        "left" => Ok(ParsedKey::Left),
        "right" => Ok(ParsedKey::Right),
        "home" => Ok(ParsedKey::Home),
        "end" => Ok(ParsedKey::End),
        "pageup" | "pgup" => Ok(ParsedKey::PageUp),
        "pagedown" | "pgdn" => Ok(ParsedKey::PageDown),
        "lt" => Ok(ParsedKey::Char('<')),
        "leader" => Ok(ParsedKey::Leader),
        "localleader" => Ok(ParsedKey::LocalLeader),
        _ => {
            if let Some(num_str) = lower.strip_prefix('f')
                && let Ok(n) = num_str.parse::<u8>()
                && (1..=24).contains(&n)
            {
                return Ok(ParsedKey::F(n));
            }
            Err(KeymapError::UnknownKey(token.to_owned()))
        }
    }
}
