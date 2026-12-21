use super::register::RegisterStore;
use slimvim_core::{KeyChord, KeyCode, KeyModifiers};
use std::collections::BTreeMap;

pub const MAX_MACRO_DEPTH: usize = 8;
const MAX_REPLAY_CHORDS: usize = 10_000;

#[derive(Debug, Clone)]
struct MacroRecording {
    reg: char,
    chords: Vec<KeyChord>,
}

/// Records and replays Vim keyboard macros (`q{a-zA-Z}`, `@{a-z}`, `@@`).
#[derive(Debug, Clone, Default)]
pub struct MacroRecorder {
    recording: Option<MacroRecording>,
    macros: BTreeMap<char, Vec<KeyChord>>,
    last_played: Option<char>,
    replay_depth: usize,
}

impl MacroRecorder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn is_recording(&self) -> bool {
        self.recording.is_some()
    }

    #[must_use]
    pub fn recording_register(&self) -> Option<char> {
        self.recording.as_ref().map(|r| r.reg)
    }

    #[must_use]
    pub const fn is_replaying(&self) -> bool {
        self.replay_depth > 0
    }

    #[must_use]
    pub const fn last_played(&self) -> Option<char> {
        self.last_played
    }

    pub fn start_recording(&mut self, reg_char: char) -> Option<char> {
        if !reg_char.is_ascii_alphabetic() {
            return None;
        }
        let lower = reg_char.to_ascii_lowercase();
        let chords = if reg_char.is_ascii_uppercase() {
            self.macros.get(&lower).cloned().unwrap_or_default()
        } else {
            Vec::new()
        };
        self.recording = Some(MacroRecording { reg: lower, chords });
        Some(lower)
    }

    pub fn stop_recording(&mut self) -> Option<char> {
        let rec = self.recording.take()?;
        let reg = rec.reg;
        self.macros.insert(reg, rec.chords);
        Some(reg)
    }

    pub fn record_chord(&mut self, chord: KeyChord) {
        if self.replay_depth == 0
            && let Some(rec) = &mut self.recording
        {
            rec.chords.push(chord);
        }
    }

    pub fn clear_slot(&mut self, reg: char) {
        if reg.is_ascii_alphabetic() {
            self.macros.remove(&reg.to_ascii_lowercase());
        }
    }

    pub fn prepare_replay(
        &mut self,
        reg_char: char,
        count: usize,
        registers: &RegisterStore,
    ) -> Result<Vec<KeyChord>, String> {
        if self.replay_depth >= MAX_MACRO_DEPTH {
            return Err("E223: Macro recursion limit exceeded".to_owned());
        }
        if !reg_char.is_ascii_alphabetic() {
            return Ok(Vec::new());
        }
        let lower = reg_char.to_ascii_lowercase();
        let unit = if let Some(chords) = self.macros.get(&lower) {
            chords.clone()
        } else if let Some(entry) = registers.get(Some(lower)) {
            chords_from_register_text(&entry.text)
        } else {
            Vec::new()
        };
        self.last_played = Some(lower);
        if unit.is_empty() {
            return Ok(Vec::new());
        }

        let reps = count.max(1);
        let total = unit.len().saturating_mul(reps);
        if total > MAX_REPLAY_CHORDS {
            return Err("Macro expansion limit exceeded".to_owned());
        }
        let mut expanded = Vec::with_capacity(total);
        for _ in 0..reps {
            expanded.extend(unit.iter().cloned());
        }
        Ok(expanded)
    }

    pub const fn enter_replay(&mut self) {
        self.replay_depth = self.replay_depth.saturating_add(1);
    }

    pub const fn exit_replay(&mut self) {
        self.replay_depth = self.replay_depth.saturating_sub(1);
    }

    pub fn reset_runtime(&mut self) {
        self.recording = None;
        self.replay_depth = 0;
    }
}

fn chords_from_register_text(text: &str) -> Vec<KeyChord> {
    text.chars()
        .map(|c| {
            let key = match c {
                '\n' | '\r' => KeyCode::Enter,
                '\t' => KeyCode::Tab,
                '\x1b' => KeyCode::Escape,
                other => KeyCode::Char(other),
            };
            KeyChord {
                key,
                modifiers: KeyModifiers::default(),
            }
        })
        .collect()
}
