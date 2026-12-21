use crate::context::{OverlayItem, OverlayKind, OverlaySpec, PluginContext};
use crate::mode_vim::motion::ensure_cursor_visible;
use crate::plugin::PluginDispatch;
use slimvim_core::{
    BufferId, BufferRevision, Decoration, DecorationId, DecorationKind, DecorationOp, EditIntent,
    EditOrigin, KeyCode, MappingBias, Selection, SelectionSet, TextIntent, Transaction, ViewId,
};
use std::collections::HashSet;

pub const SPELL_DECORATION_NAMESPACE: &str = "mode_vim.spell";
pub const SPELL_OVERLAY_ID: &str = "mode_vim.spell_suggest";
const SPELL_DECORATION_ID_BASE: u64 = 0x5350_454C_0000_0000;
const MAX_SUGGESTIONS: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub text: String,
}

#[derive(Debug, Clone)]
struct PendingSuggestion {
    buf_id: BufferId,
    view_id: ViewId,
    revision: BufferRevision,
    start_byte: usize,
    end_byte: usize,
    original: String,
    suggestions: Vec<(String, usize)>,
    selected_index: usize,
}

#[derive(Debug, Default)]
pub struct SpellState {
    enabled: bool,
    good_words: HashSet<String>,
    bad_words: HashSet<String>,
    settings_words: HashSet<String>,
    decorated_buffers: HashSet<BufferId>,
    pending_suggestion: Option<PendingSuggestion>,
    next_dec_seq: u64,
}

impl SpellState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn apply_settings(
        &mut self,
        settings: Option<&serde_json::Value>,
        origin: EditOrigin,
        ctx: &mut PluginContext<'_>,
    ) {
        self.settings_words.clear();
        if let Some(arr) = settings
            .and_then(|s| s.get("spell_words"))
            .and_then(serde_json::Value::as_array)
        {
            for val in arr {
                if let Some(w) = val.as_str() {
                    let trimmed = w.trim().to_ascii_lowercase();
                    if !trimmed.is_empty() {
                        self.settings_words.insert(trimmed);
                    }
                }
            }
        }
        if let Some(enabled) = settings
            .and_then(|s| s.get("spell"))
            .and_then(serde_json::Value::as_bool)
        {
            self.enabled = enabled;
        }
        if self.enabled {
            self.refresh_active_buffer(origin, ctx);
        } else {
            self.clear_all_decorations(origin, ctx);
        }
    }

    pub fn set_spell(&mut self, state: Option<bool>, origin: EditOrigin, ctx: &mut PluginContext<'_>) {
        let next = state.unwrap_or(!self.enabled);
        self.enabled = next;
        if next {
            self.refresh_active_buffer(origin, ctx);
            ctx.set_status_message(Some("spell enabled".to_owned()));
        } else {
            self.clear_all_decorations(origin, ctx);
            ctx.set_status_message(Some("spell disabled".to_owned()));
        }
    }

    pub fn refresh_active_buffer(&mut self, origin: EditOrigin, ctx: &mut PluginContext<'_>) {
        if !self.enabled {
            return;
        }
        let Some(buf_id) = ctx.active_buffer().map(slimvim_core::Buffer::id) else {
            return;
        };
        self.refresh_buffer_id(buf_id, origin, ctx);
    }

    pub fn refresh_buffer_id(
        &mut self,
        buf_id: BufferId,
        origin: EditOrigin,
        ctx: &mut PluginContext<'_>,
    ) {
        if !self.enabled {
            return;
        }
        let Some(buf) = ctx.workspace().buffer(buf_id) else {
            return;
        };
        let text = buf.text();
        let misspellings = self.find_misspellings(&text);
        let existing: Vec<(usize, usize, Option<&str>)> = buf
            .decorations()
            .iter()
            .filter(|d| {
                d.namespace == SPELL_DECORATION_NAMESPACE && d.kind == DecorationKind::Diagnostic
            })
            .map(|d| (d.start_byte, d.end_byte, d.label.as_deref()))
            .collect();
        let unchanged = existing.len() == misspellings.len()
            && existing.iter().zip(&misspellings).all(|(&(es, ee, el), span)| {
                es == span.start_byte
                    && ee == span.end_byte
                    && el.and_then(|s| s.strip_prefix("Unknown word: "))
                        == Some(span.text.as_str())
            });
        if unchanged {
            if misspellings.is_empty() {
                self.decorated_buffers.remove(&buf_id);
            } else {
                self.decorated_buffers.insert(buf_id);
            }
            return;
        }
        let has_any_spell_dec = buf
            .decorations()
            .iter()
            .any(|d| d.namespace == SPELL_DECORATION_NAMESPACE);
        let mut builder = Transaction::builder(buf_id)
            .origin(origin)
            .record_undo(false);
        if has_any_spell_dec {
            builder = builder.decoration_op(DecorationOp::ClearNamespace(
                SPELL_DECORATION_NAMESPACE.to_owned(),
            ));
        }
        if misspellings.is_empty() {
            self.decorated_buffers.remove(&buf_id);
        } else {
            self.decorated_buffers.insert(buf_id);
            for span in misspellings {
                self.next_dec_seq = self.next_dec_seq.saturating_add(1);
                let dec_id = DecorationId(SPELL_DECORATION_ID_BASE.saturating_add(self.next_dec_seq));
                builder = builder.add_decoration(Decoration {
                    id: dec_id,
                    namespace: SPELL_DECORATION_NAMESPACE.to_owned(),
                    kind: DecorationKind::Diagnostic,
                    start_byte: span.start_byte,
                    end_byte: span.end_byte,
                    start_bias: MappingBias::Left,
                    end_bias: MappingBias::Right,
                    label: Some(format!("Unknown word: {}", span.text)),
                    style_token: Some("diagnostic.warning".to_owned()),
                });
            }
        }
        ctx.queue_transaction(builder.build());
    }

    fn clear_all_decorations(&mut self, origin: EditOrigin, ctx: &mut PluginContext<'_>) {
        let bufs: Vec<BufferId> = self.decorated_buffers.drain().collect();
        for buf_id in bufs {
            if let Some(buf) = ctx.workspace().buffer(buf_id)
                && buf
                    .decorations()
                    .iter()
                    .any(|d| d.namespace == SPELL_DECORATION_NAMESPACE)
            {
                let tx = Transaction::builder(buf_id)
                    .origin(origin.clone())
                    .record_undo(false)
                    .decoration_op(DecorationOp::ClearNamespace(
                        SPELL_DECORATION_NAMESPACE.to_owned(),
                    ))
                    .build();
                ctx.queue_transaction(tx);
            }
        }
    }

    pub fn jump_misspelling(
        &self,
        forward: bool,
        count: usize,
        scrolloff: usize,
        origin: EditOrigin,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(view) = ctx.active_view() else {
            return;
        };
        let Some(buf) = ctx.workspace().buffer(view.buffer_id) else {
            return;
        };
        let text = buf.text();
        let misspellings = self.find_misspellings(&text);
        if misspellings.is_empty() {
            ctx.set_status_message(Some("No spelling errors".to_owned()));
            return;
        }
        let head = view.selections().primary().head;
        let n = count.max(1);
        let target = if forward {
            let after: Vec<&WordSpan> = misspellings
                .iter()
                .filter(|s| s.start_byte > head)
                .collect();
            if after.len() >= n {
                after.get(n.saturating_sub(1)).copied()
            } else {
                let rem = n.saturating_sub(after.len()).saturating_sub(1);
                misspellings.get(rem % misspellings.len())
            }
        } else {
            let before: Vec<&WordSpan> = misspellings
                .iter()
                .rev()
                .filter(|s| s.start_byte < head)
                .collect();
            if before.len() >= n {
                before.get(n.saturating_sub(1)).copied()
            } else {
                let rem = n.saturating_sub(before.len()).saturating_sub(1);
                misspellings.iter().rev().nth(rem % misspellings.len())
            }
        };
        let Some(span) = target else {
            return;
        };
        let vp = ensure_cursor_visible(buf.rope(), view.viewport, span.start_byte, scrolloff);
        let mut builder = Transaction::builder(buf.id())
            .target_view(view.id)
            .origin(origin)
            .record_undo(false)
            .set_selections(SelectionSet::single(Selection::cursor(span.start_byte)));
        if let Some(vp) = vp {
            builder = builder.viewport(vp);
        }
        ctx.queue_transaction(builder.build());
    }

    pub fn mark_good(&mut self, origin: EditOrigin, ctx: &mut PluginContext<'_>) {
        let Some((_, _, _, span)) = word_under_cursor(ctx) else {
            ctx.set_status_message(Some("No word under cursor".to_owned()));
            return;
        };
        let lower = span.text.to_ascii_lowercase();
        self.bad_words.remove(&lower);
        self.good_words.insert(lower);
        ctx.set_status_message(Some(format!("Added '{}' to good words", span.text)));
        self.refresh_active_buffer(origin, ctx);
    }

    pub fn mark_bad(&mut self, origin: EditOrigin, ctx: &mut PluginContext<'_>) {
        let Some((_, _, _, span)) = word_under_cursor(ctx) else {
            ctx.set_status_message(Some("No word under cursor".to_owned()));
            return;
        };
        let lower = span.text.to_ascii_lowercase();
        self.good_words.remove(&lower);
        self.bad_words.insert(lower);
        ctx.set_status_message(Some(format!("Marked '{}' as bad word", span.text)));
        self.refresh_active_buffer(origin, ctx);
    }

    pub fn open_suggestions(&mut self, ctx: &mut PluginContext<'_>) {
        let Some((buf_id, revision, view_id, span)) = word_under_cursor(ctx) else {
            ctx.set_status_message(Some("No word under cursor".to_owned()));
            return;
        };
        let suggestions = self.suggest_for(&span.text);
        if suggestions.is_empty() {
            ctx.set_status_message(Some(format!("No suggestions for '{}'", span.text)));
            return;
        }
        self.pending_suggestion = Some(PendingSuggestion {
            buf_id,
            view_id,
            revision,
            start_byte: span.start_byte,
            end_byte: span.end_byte,
            original: span.text,
            suggestions,
            selected_index: 0,
        });
        self.refresh_suggestion_overlay(ctx);
    }

    pub fn close_overlay(&mut self, ctx: &mut PluginContext<'_>) {
        if self.pending_suggestion.take().is_some() {
            ctx.clear_overlay();
        }
    }

    pub fn clear_stale_overlay_state(&mut self) {
        self.pending_suggestion = None;
    }

    pub fn handle_overlay_intent(
        &mut self,
        intent: &EditIntent,
        origin: EditOrigin,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        let Some(pending) = &self.pending_suggestion else {
            return PluginDispatch::Pass;
        };
        let stale_reason = match ctx.workspace().buffer(pending.buf_id) {
            None => Some("Spell suggestion aborted: buffer closed"),
            Some(buf) if buf.revision() != pending.revision => {
                Some("Spell suggestion aborted: buffer modified")
            }
            Some(_) if ctx.workspace().view(pending.view_id).is_none() => {
                Some("Spell suggestion aborted: view closed")
            }
            Some(_) => None,
        };
        if let Some(msg) = stale_reason {
            self.pending_suggestion = None;
            ctx.clear_overlay();
            ctx.set_status_message(Some(msg.to_owned()));
            return PluginDispatch::Handled;
        }
        match intent {
            EditIntent::KeyChord(chord) => {
                if chord.modifiers.alt || chord.modifiers.meta {
                    return PluginDispatch::Handled;
                }
                match chord.key {
                    KeyCode::Escape => {
                        self.pending_suggestion = None;
                        ctx.clear_overlay();
                    }
                    KeyCode::Char('q') if !chord.modifiers.ctrl => {
                        self.pending_suggestion = None;
                        ctx.clear_overlay();
                    }
                    KeyCode::Down => self.move_suggestion_selection(1, ctx),
                    KeyCode::Up => self.move_suggestion_selection(-1, ctx),
                    KeyCode::Char('j') if !chord.modifiers.ctrl => {
                        self.move_suggestion_selection(1, ctx);
                    }
                    KeyCode::Char('k') if !chord.modifiers.ctrl => {
                        self.move_suggestion_selection(-1, ctx);
                    }
                    KeyCode::Char('n') if chord.modifiers.ctrl => {
                        self.move_suggestion_selection(1, ctx);
                    }
                    KeyCode::Char('p') if chord.modifiers.ctrl => {
                        self.move_suggestion_selection(-1, ctx);
                    }
                    KeyCode::Char(c @ '1'..='9') if !chord.modifiers.ctrl => {
                        let idx = (c as usize).saturating_sub('1' as usize);
                        if idx < pending.suggestions.len() {
                            self.apply_suggestion(idx, origin, ctx);
                        }
                    }
                    KeyCode::Enter => {
                        let idx = pending.selected_index;
                        self.apply_suggestion(idx, origin, ctx);
                    }
                    _ => {}
                }
                PluginDispatch::Handled
            }
            EditIntent::Text(TextIntent::Insert { .. }) => PluginDispatch::Handled,
            _ => PluginDispatch::Pass,
        }
    }

    pub fn select_index(&mut self, index: usize, ctx: &mut PluginContext<'_>) {
        let Some(pending) = &mut self.pending_suggestion else {
            return;
        };
        let len = pending.suggestions.len();
        pending.selected_index = if len == 0 {
            0
        } else {
            index.min(len.saturating_sub(1))
        };
        self.refresh_suggestion_overlay(ctx);
    }

    pub fn scroll_overlay(&mut self, delta: isize, ctx: &mut PluginContext<'_>) {
        let Some(pending) = &mut self.pending_suggestion else {
            return;
        };
        let len = pending.suggestions.len();
        pending.selected_index = if len == 0 {
            0
        } else if delta >= 0 {
            pending
                .selected_index
                .saturating_add(delta.unsigned_abs())
                .min(len.saturating_sub(1))
        } else {
            pending
                .selected_index
                .saturating_sub(delta.unsigned_abs())
        };
        self.refresh_suggestion_overlay(ctx);
    }

    pub fn confirm_overlay(&mut self, origin: EditOrigin, ctx: &mut PluginContext<'_>) {
        let Some(idx) = self.pending_suggestion.as_ref().map(|p| p.selected_index) else {
            return;
        };
        self.apply_suggestion(idx, origin, ctx);
    }

    fn move_suggestion_selection(&mut self, delta: isize, ctx: &mut PluginContext<'_>) {
        let Some(pending) = &mut self.pending_suggestion else {
            return;
        };
        let len = pending.suggestions.len();
        if len == 0 {
            pending.selected_index = 0;
        } else if delta >= 0 {
            pending.selected_index =
                pending.selected_index.saturating_add(delta.unsigned_abs()) % len;
        } else {
            let back = delta.unsigned_abs() % len;
            pending.selected_index = (pending.selected_index + len - back) % len;
        }
        self.refresh_suggestion_overlay(ctx);
    }

    fn apply_suggestion(&mut self, index: usize, origin: EditOrigin, ctx: &mut PluginContext<'_>) {
        let Some(pending) = self.pending_suggestion.take() else {
            return;
        };
        ctx.clear_overlay();
        let Some(buf) = ctx.workspace().buffer(pending.buf_id) else {
            ctx.set_status_message(Some("Spell suggestion aborted: buffer closed".to_owned()));
            return;
        };
        if buf.revision() != pending.revision {
            ctx.set_status_message(Some("Spell suggestion aborted: buffer modified".to_owned()));
            return;
        }
        if ctx.workspace().view(pending.view_id).is_none() {
            ctx.set_status_message(Some("Spell suggestion aborted: view closed".to_owned()));
            return;
        }
        let Some((replacement, _)) = pending.suggestions.get(index) else {
            return;
        };
        let new_cursor = pending.start_byte;
        let tx = Transaction::builder(pending.buf_id)
            .target_view(pending.view_id)
            .origin(origin)
            .replace(pending.start_byte, pending.end_byte, replacement.clone())
            .set_selections(SelectionSet::single(Selection::cursor(new_cursor)))
            .build();
        ctx.queue_transaction(tx);
    }

    fn refresh_suggestion_overlay(&self, ctx: &mut PluginContext<'_>) {
        let Some(pending) = &self.pending_suggestion else {
            return;
        };
        let items: Vec<OverlayItem> = pending
            .suggestions
            .iter()
            .enumerate()
            .map(|(idx, (word, dist))| OverlayItem {
                id: format!("spell:{idx}:{word}"),
                label: word.clone(),
                detail: Some(format!("{} (dist {dist})", idx.saturating_add(1))),
            })
            .collect();
        ctx.set_overlay(OverlaySpec {
            id: SPELL_OVERLAY_ID.to_owned(),
            kind: OverlayKind::Picker,
            title: format!("Spelling suggestions for \"{}\"", pending.original),
            prompt: "z=> ".to_owned(),
            input: String::new(),
            items,
            selected_index: pending.selected_index,
            captures_focus: true,
        });
    }

    #[must_use]
    pub fn find_misspellings(&self, text: &str) -> Vec<WordSpan> {
        tokenize_words(text)
            .into_iter()
            .filter(|span| span.text.len() >= 2 && !self.is_word_correct(&span.text))
            .collect()
    }

    #[must_use]
    pub fn is_word_correct(&self, word: &str) -> bool {
        if word.len() < 2 {
            return true;
        }
        let lower = word.to_ascii_lowercase();
        if self.bad_words.contains(&lower) {
            return false;
        }
        if self.good_words.contains(&lower) || self.settings_words.contains(&lower) {
            return true;
        }
        if is_in_builtin_dict(&lower) {
            return true;
        }
        check_regular_inflection(&lower)
    }

    #[must_use]
    pub fn suggest_for(&self, word: &str) -> Vec<(String, usize)> {
        let lower = word.to_ascii_lowercase();
        let max_dist = (lower.len() / 2).clamp(2, 3);
        let mut candidates: Vec<(usize, usize, String)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        let all_words = self
            .good_words
            .iter()
            .map(String::as_str)
            .chain(self.settings_words.iter().map(String::as_str))
            .chain(BUILTIN_WORDS.iter().copied());

        for cand in all_words {
            if self.bad_words.contains(cand) || cand == lower {
                continue;
            }
            if cand.len().abs_diff(lower.len()) > max_dist {
                continue;
            }
            let dist = damerau_levenshtein(&lower, cand);
            if dist <= max_dist && seen.insert(cand.to_owned()) {
                let len_diff = cand.len().abs_diff(lower.len());
                candidates.push((dist, len_diff, cand.to_owned()));
            }
        }

        candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
        candidates
            .into_iter()
            .take(MAX_SUGGESTIONS)
            .map(|(dist, _, cand)| (match_casing(word, &cand), dist))
            .collect()
    }
}

fn word_under_cursor(ctx: &PluginContext<'_>) -> Option<(BufferId, BufferRevision, ViewId, WordSpan)> {
    let view = ctx.active_view()?;
    let buf = ctx.workspace().buffer(view.buffer_id)?;
    let text = buf.text();
    let head = view.selections().primary().head.min(text.len());
    let spans = tokenize_words(&text);
    let found = spans
        .into_iter()
        .find(|s| head >= s.start_byte && head < s.end_byte)?;
    Some((buf.id(), buf.revision(), view.id, found))
}

#[must_use]
pub fn tokenize_words(text: &str) -> Vec<WordSpan> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        let Some(&b) = bytes.get(idx) else {
            break;
        };
        if !b.is_ascii_alphabetic() {
            idx = idx.saturating_add(1);
            continue;
        }
        let run_start = idx;
        while idx < bytes.len() && bytes.get(idx).is_some_and(u8::is_ascii_alphabetic) {
            idx = idx.saturating_add(1);
        }
        let run_end = idx;
        split_camel_case(text, run_start, run_end, &mut out);
    }
    out
}

fn split_camel_case(text: &str, start: usize, end: usize, out: &mut Vec<WordSpan>) {
    let bytes = text.as_bytes();
    let mut tok_start = start;
    let mut i = start.saturating_add(1);
    while i < end {
        let prev = bytes.get(i.saturating_sub(1)).copied().unwrap_or(0);
        let cur = bytes.get(i).copied().unwrap_or(0);
        let next = bytes.get(i.saturating_add(1)).copied().unwrap_or(0);
        let boundary = (prev.is_ascii_lowercase() && cur.is_ascii_uppercase())
            || (prev.is_ascii_uppercase()
                && cur.is_ascii_uppercase()
                && next.is_ascii_lowercase());
        if boundary && i > tok_start {
            if let Some(slice) = text.get(tok_start..i) {
                out.push(WordSpan {
                    start_byte: tok_start,
                    end_byte: i,
                    text: slice.to_owned(),
                });
            }
            tok_start = i;
        }
        i = i.saturating_add(1);
    }
    if end > tok_start
        && let Some(slice) = text.get(tok_start..end)
    {
        out.push(WordSpan {
            start_byte: tok_start,
            end_byte: end,
            text: slice.to_owned(),
        });
    }
}

fn is_in_builtin_dict(lower: &str) -> bool {
    BUILTIN_WORDS.binary_search(&lower).is_ok()
}

fn check_regular_inflection(lower: &str) -> bool {
    if let Some(stem) = lower.strip_suffix('s')
        && stem.len() >= 3
        && is_in_builtin_dict(stem)
    {
        return true;
    }
    if let Some(stem) = lower.strip_suffix("es")
        && stem.len() >= 3
        && is_in_builtin_dict(stem)
    {
        return true;
    }
    if let Some(stem) = lower.strip_suffix("ed")
        && stem.len() >= 3
        && (is_in_builtin_dict(stem) || is_in_builtin_dict(&format!("{stem}e")))
    {
        return true;
    }
    if let Some(stem) = lower.strip_suffix("ing")
        && stem.len() >= 3
        && (is_in_builtin_dict(stem) || is_in_builtin_dict(&format!("{stem}e")))
    {
        return true;
    }
    if let Some(stem) = lower.strip_suffix("ly")
        && stem.len() >= 3
        && is_in_builtin_dict(stem)
    {
        return true;
    }
    false
}

fn match_casing(template: &str, candidate: &str) -> String {
    if template.chars().all(|c| !c.is_ascii_lowercase()) && template.chars().any(|c| c.is_ascii_uppercase()) {
        return candidate.to_ascii_uppercase();
    }
    if template.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
        let mut chars = candidate.chars();
        if let Some(first) = chars.next() {
            let mut out = String::with_capacity(candidate.len());
            out.push(first.to_ascii_uppercase());
            out.extend(chars);
            return out;
        }
    }
    candidate.to_owned()
}

fn damerau_levenshtein(a: &str, b: &str) -> usize {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    let n = a_bytes.len();
    let m = b_bytes.len();
    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }
    let cols = m.saturating_add(1);
    let mut dp = vec![0usize; n.saturating_add(1).saturating_mul(cols)];
    for i in 0..=n {
        if let Some(slot) = dp.get_mut(i.saturating_mul(cols)) {
            *slot = i;
        }
    }
    for j in 0..=m {
        if let Some(slot) = dp.get_mut(j) {
            *slot = j;
        }
    }
    for i in 1..=n {
        for j in 1..=m {
            let ca = a_bytes.get(i.saturating_sub(1)).copied();
            let cb = b_bytes.get(j.saturating_sub(1)).copied();
            let cost = usize::from(ca != cb);
            let del = dp
                .get(i.saturating_sub(1).saturating_mul(cols).saturating_add(j))
                .copied()
                .unwrap_or(usize::MAX)
                .saturating_add(1);
            let ins = dp
                .get(i.saturating_mul(cols).saturating_add(j.saturating_sub(1)))
                .copied()
                .unwrap_or(usize::MAX)
                .saturating_add(1);
            let sub = dp
                .get(i.saturating_sub(1).saturating_mul(cols).saturating_add(j.saturating_sub(1)))
                .copied()
                .unwrap_or(usize::MAX)
                .saturating_add(cost);
            let mut best = del.min(ins).min(sub);
            if i > 1
                && j > 1
                && ca == b_bytes.get(j.saturating_sub(2)).copied()
                && a_bytes.get(i.saturating_sub(2)).copied() == cb
            {
                let trans = dp
                    .get(i.saturating_sub(2).saturating_mul(cols).saturating_add(j.saturating_sub(2)))
                    .copied()
                    .unwrap_or(usize::MAX)
                    .saturating_add(1);
                best = best.min(trans);
            }
            if let Some(slot) = dp.get_mut(i.saturating_mul(cols).saturating_add(j)) {
                *slot = best;
            }
        }
    }
    dp.get(n.saturating_mul(cols).saturating_add(m))
        .copied()
        .unwrap_or(usize::MAX)
}

/// Compact sorted dictionary of common English words and code identifiers.
const BUILTIN_WORDS: &[&str] = &[
    "about", "above", "accept", "access", "account", "action", "active", "actual", "add",
    "address", "adjust", "after", "again", "against", "agent", "agree", "ahead", "alert",
    "alias", "align", "all", "alloc", "allow", "almost", "alone", "along", "alpha", "already",
    "also", "alt", "alter", "always", "among", "amount", "an", "anchor", "and", "angle",
    "another", "answer", "any", "api", "app", "appear", "append", "apple", "apply", "archive",
    "are", "area", "arg", "args", "argument", "around", "array", "arrive", "arrow", "as",
    "ascii", "ask", "assert", "assign", "async", "at", "atlas", "atom", "attach", "attempt",
    "attr", "audio", "auth", "author", "auto", "await", "away", "back", "background", "bad",
    "balance", "bar", "base", "basic", "batch", "be", "because", "become", "been", "before",
    "begin", "behavior", "behind", "being", "below", "best", "beta", "better", "between",
    "beyond", "bias", "big", "binary", "bind", "binding", "bit", "black", "blank", "block",
    "blue", "body", "book", "bool", "boolean", "border", "both", "bottom", "bound", "bounds",
    "box", "branch", "break", "brief", "bright", "bring", "broad", "browser", "buf", "buffer",
    "bug", "build", "builder", "built", "bundle", "button", "by", "byte", "bytes", "cache",
    "call", "callback", "called", "caller", "came", "can", "cancel", "candidate", "cannot",
    "cap", "capacity", "capture", "card", "care", "carry", "cas", "case", "cat", "catch",
    "cause", "cell", "cells", "center", "cfg", "chain", "change", "channel", "char", "chars",
    "check", "child", "choice", "choose", "chord", "chunk", "chunks", "clamp", "class",
    "clean", "clear", "cli", "click", "client", "clip", "clipboard", "close", "closed",
    "closure", "cmd", "code", "col", "collapse", "collect", "color", "column", "combine",
    "come", "command", "comment", "commit", "common", "compare", "compile", "complete",
    "compose", "compute", "config", "confirm", "conflict", "connect", "console", "const",
    "contain", "content", "context", "continue", "control", "convert", "copy", "core",
    "correct", "cost", "could", "count", "counter", "course", "cover", "crate", "create",
    "credit", "cross", "css", "ctrl", "current", "cursor", "custom", "cut", "cycle", "daemon",
    "dark", "data", "date", "day", "dead", "deal", "debug", "decay", "decide", "decimal",
    "declare", "decode", "default", "defer", "define", "degree", "delay", "delete", "delta",
    "deny", "depend", "depth", "derive", "describe", "design", "desktop", "detail", "detect",
    "device", "diag", "dialog", "dict", "did", "diff", "different", "digit", "dir", "direct",
    "direction", "dirty", "disable", "discard", "disk", "dispatch", "display", "dist",
    "distance", "divide", "do", "doc", "docs", "document", "does", "dom", "domain", "done",
    "double", "down", "draft", "drag", "drain", "draw", "drive", "drop", "due", "dump",
    "during", "each", "early", "earth", "east", "easy", "edge", "edit", "editor", "effect",
    "effort", "eight", "either", "element", "else", "embed", "emit", "empty", "enable",
    "encode", "end", "engine", "english", "enough", "ensure", "enter", "entire", "entries",
    "entry", "enum", "env", "equal", "err", "error", "esc", "escape", "eval", "even",
    "event", "ever", "every", "exact", "example", "except", "exec", "execute", "exist",
    "exists", "exit", "expand", "expect", "explain", "export", "expr", "extend", "extra",
    "extract", "face", "fact", "fail", "failed", "fall", "fallback", "false", "family",
    "far", "fast", "fatal", "feature", "feed", "feel", "fetch", "few", "field", "file",
    "fill", "filler", "filter", "final", "find", "fine", "finish", "first", "fit", "five",
    "fix", "fixme", "flag", "flat", "float", "flow", "flush", "fn", "focus", "fold",
    "follow", "font", "food", "foot", "for", "force", "form", "format", "forward", "found",
    "four", "frame", "free", "fresh", "from", "front", "fs", "full", "fun", "func",
    "function", "future", "fuzzy", "gain", "game", "gap", "gather", "gb", "ge", "general",
    "generate", "generic", "get", "git", "give", "given", "global", "glyph", "go", "goal",
    "good", "got", "grammar", "graph", "gray", "great", "green", "grep", "grid", "ground",
    "group", "grow", "gt", "guard", "guess", "guide", "gutter", "had", "half", "hand",
    "handle", "handler", "happen", "hard", "has", "hash", "have", "he", "head", "header",
    "health", "hear", "heart", "heavy", "height", "held", "hello", "help", "her", "here",
    "hex", "hidden", "hide", "high", "highlight", "hint", "his", "history", "hit", "hl",
    "hold", "home", "hook", "hope", "host", "hot", "hour", "house", "how", "html", "http",
    "https", "hunk", "icon", "id", "idea", "ident", "identifier", "idle", "idx", "if",
    "ignore", "image", "ime", "impl", "import", "in", "include", "index", "info", "init",
    "inner", "input", "insert", "inside", "instance", "instead", "int", "intent", "interact",
    "interest", "into", "invalid", "invoke", "io", "is", "issue", "it", "item", "iter",
    "its", "itself", "job", "join", "json", "jump", "just", "kb", "keep", "kept", "key",
    "keyboard", "keymap", "keyword", "kill", "kind", "know", "known", "label", "land",
    "lang", "language", "large", "last", "late", "later", "launch", "layer", "layout",
    "lazy", "le", "lead", "leaf", "learn", "least", "leave", "left", "len", "length",
    "less", "let", "letter", "level", "lib", "life", "light", "like", "limit", "line",
    "linear", "link", "lint", "list", "listen", "literal", "little", "live", "load", "local",
    "locate", "location", "lock", "loclist", "log", "logic", "long", "look", "loop", "lose",
    "loss", "lost", "lot", "low", "lower", "lsp", "lt", "made", "main", "major", "make",
    "man", "manage", "many", "map", "margin", "mark", "marker", "match", "max", "may",
    "maybe", "mb", "mcp", "me", "mean", "measure", "meet", "mem", "member", "memory",
    "menu", "merge", "message", "meta", "method", "metric", "mid", "middle", "might", "min",
    "mind", "minor", "minus", "miss", "missing", "mix", "mod", "modal", "mode", "model",
    "modify", "module", "moment", "money", "month", "more", "most", "motion", "mount",
    "mouse", "move", "ms", "msg", "much", "multi", "must", "mut", "mute", "my", "name",
    "namespace", "native", "nav", "near", "need", "needs", "net", "network", "never",
    "new", "next", "nice", "night", "nine", "no", "node", "noise", "none", "noop", "nor",
    "normal", "north", "not", "note", "nothing", "notice", "notify", "now", "ns", "null",
    "num", "number", "object", "obtain", "occur", "of", "off", "offer", "offset", "often",
    "ok", "old", "on", "once", "one", "only", "onto", "open", "operate", "operator",
    "option", "or", "order", "origin", "other", "our", "out", "outcome", "outer", "output",
    "outside", "over", "overlay", "own", "owner", "pack", "pad", "page", "pair", "panel",
    "panic", "paper", "parent", "parse", "parser", "part", "pass", "past", "paste", "patch",
    "path", "pattern", "pause", "payload", "peek", "pending", "people", "per", "percent",
    "perform", "period", "persist", "person", "phase", "phone", "pick", "picker", "piece",
    "pin", "pipe", "pixel", "place", "plain", "plan", "plane", "play", "please", "plugin",
    "plus", "point", "policy", "poll", "pool", "pop", "popup", "port", "pos", "position",
    "possible", "post", "power", "prefix", "prepare", "present", "press", "prev", "preview",
    "previous", "price", "primary", "print", "prior", "private", "probe", "process",
    "profile", "program", "project", "prompt", "proof", "proper", "proto", "protocol",
    "provide", "proxy", "pty", "pub", "public", "pull", "push", "put", "px", "query",
    "queue", "quick", "quickfix", "quit", "quote", "race", "range", "rank", "rate", "ratio",
    "raw", "re", "reach", "read", "ready", "real", "reason", "rebuild", "recall", "receipt",
    "receive", "recent", "record", "recover", "rect", "red", "redo", "reduce", "ref",
    "refresh", "reg", "regex", "region", "register", "reject", "rel", "relate", "relative",
    "release", "reload", "remain", "remote", "remove", "rename", "render", "repeat",
    "replace", "replay", "reply", "report", "req", "request", "require", "res", "reset",
    "resolve", "resource", "resp", "respond", "response", "rest", "restore", "result",
    "retain", "retry", "return", "rev", "reverse", "review", "revision", "rgb", "rgba",
    "rich", "right", "ring", "risk", "road", "root", "rope", "round", "route", "router",
    "row", "rows", "rule", "run", "rust", "rx", "safe", "said", "same", "sample", "save",
    "saw", "say", "scale", "scan", "scene", "schedule", "schema", "scheme", "scope",
    "score", "scratch", "screen", "script", "scroll", "search", "second", "section",
    "security", "see", "seed", "seek", "seem", "seen", "segment", "select", "selection",
    "self", "semantic", "send", "sender", "sense", "sent", "separate", "seq", "sequence",
    "serde", "serial", "serve", "server", "service", "session", "set", "setting", "settings",
    "seven", "several", "severity", "sha", "shape", "share", "shared", "she", "shell",
    "shift", "short", "should", "show", "shown", "shrink", "side", "sign", "signal",
    "simple", "since", "single", "sink", "site", "six", "size", "skip", "sleep", "slice",
    "slide", "slimvim", "slot", "slow", "small", "smart", "smooth", "snap", "snapshot",
    "so", "socket", "soft", "solid", "solve", "some", "soon", "sort", "sound", "source",
    "south", "sp", "space", "span", "spec", "special", "speed", "spell", "spellcheck",
    "split", "src", "stack", "stage", "stale", "stamp", "stand", "standard", "start",
    "stat", "state", "static", "status", "stay", "std", "step", "steps", "still", "stop",
    "store", "str", "stream", "strict", "string", "strip", "strong", "struct", "style",
    "sub", "submit", "suffix", "suggest", "sum", "summary", "super", "support", "sure",
    "surface", "swap", "switch", "symbol", "sync", "syntax", "sys", "system", "tab",
    "table", "tag", "tail", "take", "taken", "target", "task", "tell", "temp", "ten",
    "term", "test", "text", "than", "thank", "that", "the", "their", "them", "theme",
    "then", "there", "these", "they", "thin", "thing", "think", "third", "this", "those",
    "though", "thought", "thousand", "three", "through", "throw", "tick", "till", "time",
    "timeout", "timer", "title", "tmp", "to", "today", "todo", "together", "toggle",
    "token", "told", "toml", "too", "took", "tool", "top", "topic", "total", "touch",
    "toward", "trace", "track", "trade", "trait", "trans", "transfer", "tree", "trigger",
    "trim", "true", "truncate", "try", "tty", "turn", "two", "tx", "type", "ui", "ul",
    "under", "undo", "unit", "unknown", "unless", "unlike", "until", "up", "update",
    "upon", "upper", "uri", "url", "us", "use", "used", "user", "using", "usual", "utf",
    "valid", "validate", "value", "var", "variable", "vec", "verdict", "verify", "version",
    "vertical", "very", "via", "view", "views", "vim", "virtual", "visible", "visit",
    "visual", "void", "wait", "wal", "walk", "want", "warn", "warning", "was", "wasm",
    "watch", "water", "way", "we", "weak", "web", "week", "weight", "well", "went",
    "were", "west", "what", "when", "where", "which", "while", "white", "who", "whole",
    "whom", "whose", "why", "wide", "width", "will", "win", "window", "wipe", "wire",
    "with", "within", "without", "word", "words", "work", "worker", "workspace", "world",
    "would", "wrap", "write", "written", "wrong", "wrote", "xml", "yank", "year", "yellow",
    "yes", "yet", "yield", "you", "young", "your", "zero", "zone",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_dictionary_is_strictly_sorted() {
        for pair in BUILTIN_WORDS.windows(2) {
            let a = pair.first().copied().unwrap_or("");
            let b = pair.get(1).copied().unwrap_or("");
            assert!(a < b, "dictionary out of order: '{a}' >= '{b}'");
        }
    }
}
