use crate::host::FocusTarget;
use serde::{Deserialize, Serialize};
use slimvim_config::{ParsedKey, parse_key_sequence_tokens};
use slimvim_core::{KeyChord, KeyCode, KeyModifiers};
use std::collections::VecDeque;

pub use slimvim_config::KeymapError;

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

/// Parse a declarative key sequence (e.g., `"g g"`, `"jk"`, `"<Space> f f"`, `"<C-w> v"`, `"<Esc>"`),
/// expanding `<leader>` to `<Space>` and `<localleader>` to `\`.
pub fn parse_key_sequence(sequence: &str) -> Result<Vec<KeyChord>, KeymapError> {
    let default_leader = [KeyChord {
        key: KeyCode::Char(' '),
        modifiers: KeyModifiers::default(),
    }];
    let default_local = [KeyChord {
        key: KeyCode::Char('\\'),
        modifiers: KeyModifiers::default(),
    }];
    parse_key_sequence_with_leaders(sequence, &default_leader, &default_local)
}

/// Parse a declarative key sequence, expanding `<leader>` and `<localleader>` to the
/// provided chord sequences.
pub fn parse_key_sequence_with_leaders(
    sequence: &str,
    leader: &[KeyChord],
    localleader: &[KeyChord],
) -> Result<Vec<KeyChord>, KeymapError> {
    let default_leader = [KeyChord {
        key: KeyCode::Char(' '),
        modifiers: KeyModifiers::default(),
    }];
    let default_local = [KeyChord {
        key: KeyCode::Char('\\'),
        modifiers: KeyModifiers::default(),
    }];
    let eff_leader = if leader.is_empty() {
        &default_leader[..]
    } else {
        leader
    };
    let eff_local = if localleader.is_empty() {
        &default_local[..]
    } else {
        localleader
    };

    let mut chords = Vec::new();
    parse_key_sequence_tokens(sequence, |key, mods| match key {
        ParsedKey::Leader => {
            for c in eff_leader {
                chords.push(normalize_key_chord(combine_chord_modifiers(c, mods)));
            }
        }
        ParsedKey::LocalLeader => {
            for c in eff_local {
                chords.push(normalize_key_chord(combine_chord_modifiers(c, mods)));
            }
        }
        other => {
            let key_code = match other {
                ParsedKey::Char(ch) => KeyCode::Char(ch),
                ParsedKey::Enter => KeyCode::Enter,
                ParsedKey::Tab => KeyCode::Tab,
                ParsedKey::Backspace => KeyCode::Backspace,
                ParsedKey::Delete => KeyCode::Delete,
                ParsedKey::Escape => KeyCode::Escape,
                ParsedKey::Up => KeyCode::Up,
                ParsedKey::Down => KeyCode::Down,
                ParsedKey::Left => KeyCode::Left,
                ParsedKey::Right => KeyCode::Right,
                ParsedKey::Home => KeyCode::Home,
                ParsedKey::End => KeyCode::End,
                ParsedKey::PageUp => KeyCode::PageUp,
                ParsedKey::PageDown => KeyCode::PageDown,
                ParsedKey::F(n) => KeyCode::F(n),
                ParsedKey::Leader | ParsedKey::LocalLeader => return,
            };
            let modifiers = KeyModifiers {
                ctrl: mods.ctrl,
                alt: mods.alt,
                shift: mods.shift,
                meta: mods.meta,
            };
            chords.push(normalize_key_chord(KeyChord {
                key: key_code,
                modifiers,
            }));
        }
    })?;
    Ok(chords)
}

/// Parse a literal key sequence (rejecting `<leader>` / `<localleader>` tokens to prevent recursion).
pub(crate) fn parse_literal_key_sequence(sequence: &str) -> Result<Vec<KeyChord>, KeymapError> {
    let mut has_leader_token = false;
    parse_key_sequence_tokens(sequence, |key, _| {
        if matches!(key, ParsedKey::Leader | ParsedKey::LocalLeader) {
            has_leader_token = true;
        }
    })?;
    if has_leader_token {
        return Err(KeymapError::UnknownKey("leader".to_owned()));
    }
    parse_key_sequence(sequence)
}

fn combine_chord_modifiers(
    base: &KeyChord,
    extra: slimvim_config::ParsedModifiers,
) -> KeyChord {
    KeyChord {
        key: base.key.clone(),
        modifiers: KeyModifiers {
            ctrl: base.modifiers.ctrl || extra.ctrl,
            alt: base.modifiers.alt || extra.alt,
            shift: base.modifiers.shift || extra.shift,
            meta: base.modifiers.meta || extra.meta,
        },
    }
}

/// Format a `KeyChord` into a human-readable key token (e.g., `<Space>`, `<C-k>`, `<M-k>`, `\`, `f`).
#[must_use]
pub fn format_key_chord(chord: &KeyChord) -> String {
    let chord = normalize_key_chord(chord.clone());
    let has_non_shift_mod = chord.modifiers.ctrl || chord.modifiers.alt || chord.modifiers.meta;
    let printable_non_space = matches!(chord.key, KeyCode::Char(c) if c != ' ' && c != '<' && !c.is_control());

    if !has_non_shift_mod
        && !chord.modifiers.shift
        && printable_non_space
        && let KeyCode::Char(c) = chord.key
    {
        return c.to_string();
    }

    let key_name = match chord.key {
        KeyCode::Char(' ') => "Space".to_owned(),
        KeyCode::Char('<') => "lt".to_owned(),
        KeyCode::Char(c) => c.to_string(),
        KeyCode::Enter => "CR".to_owned(),
        KeyCode::Tab => "Tab".to_owned(),
        KeyCode::Backspace => "BS".to_owned(),
        KeyCode::Delete => "Del".to_owned(),
        KeyCode::Escape => "Esc".to_owned(),
        KeyCode::Up => "Up".to_owned(),
        KeyCode::Down => "Down".to_owned(),
        KeyCode::Left => "Left".to_owned(),
        KeyCode::Right => "Right".to_owned(),
        KeyCode::Home => "Home".to_owned(),
        KeyCode::End => "End".to_owned(),
        KeyCode::PageUp => "PageUp".to_owned(),
        KeyCode::PageDown => "PageDown".to_owned(),
        KeyCode::F(n) => format!("F{n}"),
    };

    let mut prefix = String::new();
    if chord.modifiers.ctrl {
        prefix.push_str("C-");
    }
    if chord.modifiers.alt {
        prefix.push_str("A-");
    }
    if chord.modifiers.shift && (has_non_shift_mod || !printable_non_space) {
        prefix.push_str("S-");
    }
    if chord.modifiers.meta {
        prefix.push_str("M-");
    }

    format!("<{prefix}{key_name}>")
}

/// Format a slice of `KeyChord`s into a space-separated readable sequence.
#[must_use]
pub fn format_key_sequence(sequence: &[KeyChord]) -> String {
    sequence
        .iter()
        .map(format_key_chord)
        .collect::<Vec<_>>()
        .join(" ")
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
    leader_timeout_ms: u64,
    leader_prefixes: Vec<Vec<KeyChord>>,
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
    pub const DEFAULT_LEADER_TIMEOUT_MS: u64 = 5000;

    #[must_use]
    pub const fn new(timeout_ms: u64) -> Self {
        Self {
            timeout_ms,
            leader_timeout_ms: Self::DEFAULT_LEADER_TIMEOUT_MS,
            leader_prefixes: Vec::new(),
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

    #[must_use]
    pub const fn leader_timeout_ms(&self) -> u64 {
        self.leader_timeout_ms
    }

    pub const fn set_leader_timeout_ms(&mut self, leader_timeout_ms: u64) {
        self.leader_timeout_ms = leader_timeout_ms;
    }

    pub fn set_leader_prefixes(&mut self, prefixes: Vec<Vec<KeyChord>>) {
        self.leader_prefixes = prefixes
            .into_iter()
            .map(|seq| seq.into_iter().map(normalize_key_chord).collect::<Vec<_>>())
            .filter(|seq| !seq.is_empty())
            .collect();
    }

    #[must_use]
    pub fn entries(&self) -> &[KeymapEntry] {
        &self.entries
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

    pub fn clear_pending_sequence(&mut self) {
        self.pending_sequence.clear();
        self.pending_started_ms = None;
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

        if !self.pending_sequence.is_empty()
            && chord.key == KeyCode::Escape
            && chord.modifiers == KeyModifiers::default()
        {
            let mut with_esc = self.pending_sequence.clone();
            with_esc.push(chord.clone());
            if !self.has_longer_prefix(mode, focus, &with_esc)
                && self.best_exact_match(mode, focus, &with_esc).is_none()
            {
                self.pending_sequence.clear();
                self.pending_started_ms = None;
                return ChordOutcome::Pass { chords: Vec::new() };
            }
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

    fn is_leader_pending(&self) -> bool {
        !self.pending_sequence.is_empty()
            && self
                .leader_prefixes
                .iter()
                .any(|prefix| !prefix.is_empty() && self.pending_sequence.starts_with(prefix))
    }

    pub fn tick(&mut self, mode: &str, focus: &FocusTarget, now_ms: u64) -> Option<ChordOutcome> {
        let effective_timeout_ms = if self.is_leader_pending() {
            self.leader_timeout_ms
        } else {
            self.timeout_ms
        };
        let chord_expired = self.pending_started_ms.is_some_and(|started| {
            !self.pending_sequence.is_empty()
                && now_ms.saturating_sub(started) >= effective_timeout_ms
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
