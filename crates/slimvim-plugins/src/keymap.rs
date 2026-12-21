use crate::host::FocusTarget;
use serde::{Deserialize, Serialize};
use slimvim_core::{KeyChord, KeyCode, KeyModifiers};
use std::collections::VecDeque;
use thiserror::Error;

/// Errors produced when parsing declarative keymap sequences.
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

/// Normalize a `KeyChord` so shifted printable characters from browser/native
/// events match declarative keymap strings like `"G"` or `"?"`.
#[must_use]
pub fn normalize_key_chord(mut chord: KeyChord) -> KeyChord {
    if let KeyCode::Char(c) = chord.key {
        let has_non_shift_mod = chord.modifiers.ctrl || chord.modifiers.alt || chord.modifiers.meta;
        if !has_non_shift_mod && !c.is_control() && c != ' ' {
            chord.modifiers.shift = false;
        } else if has_non_shift_mod && chord.modifiers.shift && c.is_ascii_lowercase() {
            chord.key = KeyCode::Char(c.to_ascii_uppercase());
        } else if has_non_shift_mod && !chord.modifiers.shift && c.is_ascii_uppercase() {
            chord.modifiers.shift = true;
        }
    }
    chord
}

/// Parse a declarative key sequence (e.g., `"g g"`, `"jk"`, `"<Space> f f"`, `"<C-w> v"`, `"<Esc>"`).
pub fn parse_key_sequence(sequence: &str) -> Result<Vec<KeyChord>, KeymapError> {
    let mut chords = Vec::new();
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
            chords.push(parse_bracket_chord(inner, sequence)?);
            rest = after_close;
        } else {
            let Some(ch) = rest.chars().next() else {
                break;
            };
            chords.push(normalize_key_chord(KeyChord {
                key: KeyCode::Char(ch),
                modifiers: KeyModifiers::default(),
            }));
            rest = rest.get(ch.len_utf8()..).unwrap_or("");
        }
    }

    if chords.is_empty() {
        return Err(KeymapError::EmptySequence);
    }
    Ok(chords)
}

fn parse_bracket_chord(inner: &str, full_seq: &str) -> Result<KeyChord, KeymapError> {
    if inner.is_empty() {
        return Err(KeymapError::EmptyKeyToken(full_seq.to_owned()));
    }
    if inner.eq_ignore_ascii_case("lt") {
        return Ok(normalize_key_chord(KeyChord {
            key: KeyCode::Char('<'),
            modifiers: KeyModifiers::default(),
        }));
    }

    let mut modifiers = KeyModifiers::default();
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
    Ok(normalize_key_chord(KeyChord { key, modifiers }))
}

fn parse_key_name(token: &str) -> Result<KeyCode, KeymapError> {
    let mut chars = token.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        return Ok(KeyCode::Char(ch));
    }

    let lower = token.to_ascii_lowercase();
    match lower.as_str() {
        "esc" | "escape" => Ok(KeyCode::Escape),
        "cr" | "enter" | "return" => Ok(KeyCode::Enter),
        "tab" => Ok(KeyCode::Tab),
        "bs" | "backspace" => Ok(KeyCode::Backspace),
        "del" | "delete" => Ok(KeyCode::Delete),
        "space" | "spc" => Ok(KeyCode::Char(' ')),
        "up" => Ok(KeyCode::Up),
        "down" => Ok(KeyCode::Down),
        "left" => Ok(KeyCode::Left),
        "right" => Ok(KeyCode::Right),
        "home" => Ok(KeyCode::Home),
        "end" => Ok(KeyCode::End),
        "pageup" | "pgup" => Ok(KeyCode::PageUp),
        "pagedown" | "pgdn" => Ok(KeyCode::PageDown),
        "lt" => Ok(KeyCode::Char('<')),
        _ => {
            if let Some(num_str) = lower.strip_prefix('f')
                && let Ok(n) = num_str.parse::<u8>()
                && (1..=24).contains(&n)
            {
                return Ok(KeyCode::F(n));
            }
            Err(KeymapError::UnknownKey(token.to_owned()))
        }
    }
}

/// Precedence tier for a keymap binding.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KeymapSource {
    Overlay(String),
    User,
    Plugin { plugin_id: String },
}

/// Normalized keymap rule registered in `KeymapResolver`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeymapEntry {
    pub source: KeymapSource,
    pub mode: String,
    pub sequence: Vec<KeyChord>,
    pub command: String,
    pub args: Vec<String>,
}

/// Command resolved from a matched keymap entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBinding {
    pub command: String,
    pub args: Vec<String>,
    pub source: KeymapSource,
}

/// Operator request queued by a plugin via `PluginContext`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOperatorSpec {
    pub operator: String,
    pub count: Option<u32>,
    pub register: Option<char>,
}

/// Active pending-operator state tracked with deterministic timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOperator {
    pub plugin_id: String,
    pub operator: String,
    pub count: Option<u32>,
    pub register: Option<char>,
    pub started_at_ms: u64,
}

/// Outcome of feeding a `KeyChord` or advancing timeouts on `KeymapResolver`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChordOutcome {
    Matched(ResolvedBinding),
    Pending {
        sequence: Vec<KeyChord>,
    },
    Pass {
        chords: Vec<KeyChord>,
    },
    TimedOut {
        expired_sequence: Vec<KeyChord>,
        fallback: Option<ResolvedBinding>,
        expired_operator: Option<PendingOperator>,
    },
}

/// Deterministic multi-key chord and pending-operator timeout resolver.
#[derive(Debug, Clone)]
pub struct KeymapResolver {
    timeout_ms: u64,
    entries: Vec<KeymapEntry>,
    active_overlay_id: Option<String>,
    pending_sequence: Vec<KeyChord>,
    pending_started_ms: Option<u64>,
    pending_operator: Option<PendingOperator>,
    pending_replay: VecDeque<KeyChord>,
}

impl Default for KeymapResolver {
    fn default() -> Self {
        Self::new(Self::DEFAULT_TIMEOUT_MS)
    }
}

impl KeymapResolver {
    pub const DEFAULT_TIMEOUT_MS: u64 = 500;

    #[must_use]
    pub const fn new(timeout_ms: u64) -> Self {
        Self {
            timeout_ms,
            entries: Vec::new(),
            active_overlay_id: None,
            pending_sequence: Vec::new(),
            pending_started_ms: None,
            pending_operator: None,
            pending_replay: VecDeque::new(),
        }
    }

    pub fn set_active_overlay_id(&mut self, id: Option<String>) {
        self.active_overlay_id = id;
    }

    #[must_use]
    pub const fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }

    pub const fn set_timeout_ms(&mut self, timeout_ms: u64) {
        self.timeout_ms = timeout_ms;
    }

    pub fn set_entries(&mut self, entries: Vec<KeymapEntry>) {
        self.entries = entries
            .into_iter()
            .map(|mut e| {
                e.sequence = e.sequence.into_iter().map(normalize_key_chord).collect();
                e
            })
            .collect();
    }

    #[must_use]
    pub fn pending_sequence(&self) -> &[KeyChord] {
        &self.pending_sequence
    }

    #[must_use]
    pub const fn pending_operator(&self) -> Option<&PendingOperator> {
        self.pending_operator.as_ref()
    }

    pub fn set_pending_operator(&mut self, op: Option<PendingOperator>) {
        self.pending_operator = op;
    }

    pub fn clear_pending(&mut self) {
        self.pending_sequence.clear();
        self.pending_started_ms = None;
        self.pending_operator = None;
        self.pending_replay.clear();
    }

    pub fn take_replay(&mut self) -> Vec<KeyChord> {
        self.pending_replay.drain(..).collect()
    }

    pub fn resolve_key(
        &mut self,
        mode: &str,
        focus: &FocusTarget,
        chord: KeyChord,
        now_ms: u64,
    ) -> ChordOutcome {
        let chord = normalize_key_chord(chord);

        if let Some(timeout_outcome) = self.tick(mode, focus, now_ms) {
            self.pending_replay.push_back(chord);
            return timeout_outcome;
        }

        self.pending_sequence.push(chord.clone());
        if self.pending_sequence.len() == 1 {
            self.pending_started_ms = Some(now_ms);
        }

        let has_longer_prefix = self.has_longer_prefix(mode, focus, &self.pending_sequence);
        if has_longer_prefix {
            return ChordOutcome::Pending {
                sequence: self.pending_sequence.clone(),
            };
        }

        if let Some(matched) = self.best_exact_match(mode, focus, &self.pending_sequence) {
            self.pending_sequence.clear();
            self.pending_started_ms = None;
            return ChordOutcome::Matched(matched);
        }

        if self.pending_sequence.len() > 1 {
            let prefix_len = self.pending_sequence.len().saturating_sub(1);
            if let Some(prev_slice) = self.pending_sequence.get(..prefix_len)
                && let Some(prev_match) = self.best_exact_match(mode, focus, prev_slice)
            {
                self.pending_sequence.clear();
                self.pending_started_ms = None;
                self.pending_replay.push_back(chord);
                return ChordOutcome::Matched(prev_match);
            }
        }

        let chords = std::mem::take(&mut self.pending_sequence);
        self.pending_started_ms = None;
        ChordOutcome::Pass { chords }
    }

    pub fn tick(&mut self, mode: &str, focus: &FocusTarget, now_ms: u64) -> Option<ChordOutcome> {
        let chord_expired = self.pending_started_ms.is_some_and(|started| {
            !self.pending_sequence.is_empty() && now_ms.saturating_sub(started) >= self.timeout_ms
        });
        let op_expired = self
            .pending_operator
            .as_ref()
            .is_some_and(|op| now_ms.saturating_sub(op.started_at_ms) >= self.timeout_ms);

        if !chord_expired && !op_expired {
            return None;
        }

        let (expired_sequence, fallback) = if chord_expired {
            let fb = self.best_exact_match(mode, focus, &self.pending_sequence);
            let seq = std::mem::take(&mut self.pending_sequence);
            self.pending_started_ms = None;
            (seq, fb)
        } else {
            (Vec::new(), None)
        };

        let expired_operator = if op_expired {
            self.pending_operator.take()
        } else {
            None
        };

        Some(ChordOutcome::TimedOut {
            expired_sequence,
            fallback,
            expired_operator,
        })
    }

    fn has_longer_prefix(&self, mode: &str, focus: &FocusTarget, prefix: &[KeyChord]) -> bool {
        let active_overlay_id = self.active_overlay_id.as_deref();
        self.entries.iter().any(|entry| {
            entry_rank(entry, mode, focus, active_overlay_id).is_some()
                && entry.sequence.len() > prefix.len()
                && entry.sequence.starts_with(prefix)
        })
    }

    fn best_exact_match(
        &self,
        mode: &str,
        focus: &FocusTarget,
        sequence: &[KeyChord],
    ) -> Option<ResolvedBinding> {
        let mut best: Option<((u8, u8), usize, &KeymapEntry)> = None;
        let active_overlay_id = self.active_overlay_id.as_deref();

        for (idx, entry) in self.entries.iter().enumerate() {
            if entry.sequence != sequence {
                continue;
            }
            let Some(rank) = entry_rank(entry, mode, focus, active_overlay_id) else {
                continue;
            };
            let replace = match best {
                None => true,
                Some((best_rank, _, _)) => {
                    if rank > best_rank {
                        true
                    } else if rank == best_rank {
                        // User config: later entry overrides earlier; plugins: earlier registration wins.
                        matches!(entry.source, KeymapSource::User | KeymapSource::Overlay(_))
                    } else {
                        false
                    }
                }
            };
            if replace {
                best = Some((rank, idx, entry));
            }
        }

        best.map(|(_, _, entry)| ResolvedBinding {
            command: entry.command.clone(),
            args: entry.args.clone(),
            source: entry.source.clone(),
        })
    }
}

fn entry_rank(
    entry: &KeymapEntry,
    mode: &str,
    focus: &FocusTarget,
    active_overlay_id: Option<&str>,
) -> Option<(u8, u8)> {
    let mode_rank = if entry.mode == mode {
        1
    } else if entry.mode == "*" {
        0
    } else {
        return None;
    };

    match focus {
        FocusTarget::Overlay(active_id) => match &entry.source {
            KeymapSource::Overlay(overlay_id) if overlay_id == active_id => Some((3, mode_rank)),
            _ => None,
        },
        FocusTarget::CommandLine => match &entry.source {
            KeymapSource::Overlay(overlay_id)
                if active_overlay_id == Some(overlay_id.as_str())
                    || overlay_id == "cmdline"
                    || overlay_id == "commandline" =>
            {
                Some((3, mode_rank))
            }
            _ => None,
        },
        FocusTarget::BufferView(_) | FocusTarget::None => match &entry.source {
            KeymapSource::Overlay(_) => None,
            KeymapSource::User => Some((2, mode_rank)),
            KeymapSource::Plugin { .. } => Some((1, mode_rank)),
        },
    }
}
