use crate::host::HostBootstrap;
use crate::mode_vim::ex::{SubstituteFlags, VimOptions, parse_normal_keys};
use crate::mode_vim::motion::{clamp_normal_cursor, first_non_blank_byte, line_bounds, linewise_span};
use crate::mode_vim::regex::{Regex, expand_replacement};
use crate::mode_vim::register::RegisterStore;
use crate::mode_vim::{ModeVimPlugin, VimMode};
use ropey::Rope;
use slimvim_core::{
    BufferId, EditIntent, EditOrigin, KeyChord, KeyCode, KeyModifiers, MappingBias, Selection,
    SelectionSet, TextChange, Transaction, ViewId, Workspace,
};
use slimvim_protocol::Uri;
use std::borrow::Cow;

pub(crate) struct SubstituteOutcome {
    pub changes: Vec<TextChange>,
    pub num_subs: usize,
    pub num_lines: usize,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_substitute(
    rope: &Rope,
    target_lines: &[usize],
    regex: &Regex,
    replacement: &str,
    flags: SubstituteFlags,
) -> SubstituteOutcome {
    let mut changes = Vec::new();
    let mut num_subs = 0usize;
    let mut num_lines = 0usize;

    for &line_idx in target_lines {
        let (line_start, content_end, _) = line_bounds(rope, line_idx);
        let Some(slice) = rope.get_byte_slice(line_start..content_end) else {
            continue;
        };
        let line_cow: Cow<'_, str> = slice
            .as_str()
            .map_or_else(|| Cow::Owned(slice.to_string()), Cow::Borrowed);

        let matches: Vec<_> = if flags.global {
            regex.find_iter_from(&line_cow, 0).collect()
        } else {
            regex.find_at(&line_cow, 0).into_iter().collect()
        };

        if matches.is_empty() {
            continue;
        }
        num_lines = num_lines.saturating_add(1);
        num_subs = num_subs.saturating_add(matches.len());

        if flags.count_only {
            continue;
        }

        let mut new_line = String::with_capacity(line_cow.len());
        let mut copy_pos = 0usize;
        for m in &matches {
            if let Some(prefix) = line_cow.get(copy_pos..m.start) {
                new_line.push_str(prefix);
            }
            new_line.push_str(&expand_replacement(replacement, &line_cow, m));
            copy_pos = m.end;
        }
        if let Some(suffix) = line_cow.get(copy_pos..) {
            new_line.push_str(suffix);
        }

        changes.push(TextChange::new(line_start, content_end, new_line));
    }

    SubstituteOutcome {
        changes,
        num_subs,
        num_lines,
    }
}

pub(crate) struct DeleteLinesOutcome {
    pub changes: Vec<TextChange>,
    pub yanked: String,
    pub cursor_hint: usize,
}

pub(crate) fn compute_delete_lines(rope: &Rope, target_lines: &[usize]) -> DeleteLinesOutcome {
    if target_lines.is_empty() {
        return DeleteLinesOutcome {
            changes: Vec::new(),
            yanked: String::new(),
            cursor_hint: 0,
        };
    }

    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &line in target_lines {
        if let Some(last) = runs.last_mut()
            && line == last.1.saturating_add(1)
        {
            last.1 = line;
        } else {
            runs.push((line, line));
        }
    }

    let mut changes = Vec::with_capacity(runs.len());
    let mut yanked = String::new();
    let mut total_deleted = 0usize;
    let mut first_del_start: Option<usize> = None;
    for (start_l, end_l) in &runs {
        let (del_start, del_end, chunk) = linewise_span(rope, *start_l, *end_l);
        if !yanked.is_empty() && !yanked.ends_with('\n') {
            yanked.push('\n');
        }
        yanked.push_str(&chunk);
        if del_end > del_start {
            if first_del_start.is_none() {
                first_del_start = Some(del_start);
            }
            total_deleted = total_deleted.saturating_add(del_end.saturating_sub(del_start));
            changes.push(TextChange::new(del_start, del_end, ""));
        }
    }

    let post_len = rope.len_bytes().saturating_sub(total_deleted);
    let cursor_hint = if post_len == 0 {
        0
    } else {
        let raw_start = first_del_start.unwrap_or(0);
        if raw_start >= post_len {
            let first_run_start = runs.first().map_or(0, |(s, _)| *s);
            line_bounds(rope, first_run_start.saturating_sub(1))
                .0
                .min(post_len.saturating_sub(1))
        } else {
            raw_start
        }
    };
    DeleteLinesOutcome {
        changes,
        yanked,
        cursor_hint,
    }
}

pub(crate) fn collect_yank_lines(rope: &Rope, target_lines: &[usize]) -> String {
    let mut out = String::new();
    for &line_idx in target_lines {
        let (s, e, _) = line_bounds(rope, line_idx);
        if let Some(slice) = rope.get_byte_slice(s..e) {
            out.push_str(&slice.to_string());
            out.push('\n');
        }
    }
    out
}

pub(crate) struct NormOutcome {
    pub change: Option<TextChange>,
    pub cursor: usize,
}

pub(crate) fn execute_normal_on_lines(
    rope: &Rope,
    target_lines: &[usize],
    keys: &str,
    options: &VimOptions,
    registers: &RegisterStore,
) -> NormOutcome {
    let chords = parse_normal_keys(keys);
    let orig_text = rope.to_string();
    let Ok(uri) = Uri::mem("mode_vim/norm_scratch") else {
        return NormOutcome {
            change: None,
            cursor: 0,
        };
    };
    let mut ws = Workspace::new();
    let Ok((buf_id, view_id)) = ws.open_buffer(uri, &orig_text, None, None) else {
        return NormOutcome {
            change: None,
            cursor: 0,
        };
    };
    let mut host = HostBootstrap::new(ws);
    let mut plugin = ModeVimPlugin::new();
    plugin.options = options.clone();
    plugin.registers = registers.clone();
    if host.register_plugin(Box::new(plugin), 0).is_err() {
        return NormOutcome {
            change: None,
            cursor: 0,
        };
    }

    let mut anchors: Vec<Option<usize>> = target_lines
        .iter()
        .map(|&l| Some(rope.line_to_byte(l.min(rope.len_lines().saturating_sub(1)))))
        .collect();
    let mut ts: u64 = 10;

    for idx in 0..anchors.len() {
        let Some(anchor_byte) = anchors.get(idx).copied().flatten() else {
            continue;
        };
        let Some(cur_rope) = host.workspace().buffer(buf_id).map(|b| b.rope().clone()) else {
            break;
        };
        let start_pos = clamp_normal_cursor(&cur_rope, anchor_byte);
        let cursor_tx = Transaction::builder(buf_id)
            .target_view(view_id)
            .origin(EditOrigin::Plugin("mode_vim.norm".to_owned()))
            .record_undo(false)
            .set_selections(SelectionSet::single(Selection::cursor(start_pos)))
            .build();
        if host.apply_transaction(cursor_tx, ts).is_err() {
            break;
        }
        ts = ts.saturating_add(1);

        let mut line_receipts = Vec::new();
        for chord in &chords {
            if let Ok(rep) = host.dispatch_intent(EditIntent::KeyChord(chord.clone()), ts) {
                line_receipts.extend(rep.transactions);
            }
            ts = ts.saturating_add(1);
        }
        if host.active_mode() != VimMode::Normal.as_str() {
            let esc = KeyChord {
                key: KeyCode::Escape,
                modifiers: KeyModifiers::default(),
            };
            if let Ok(rep) = host.dispatch_intent(EditIntent::KeyChord(esc), ts) {
                line_receipts.extend(rep.transactions);
            }
            ts = ts.saturating_add(1);
        }

        // Map remaining line anchors forward across any edits made on this line.
        for receipt in &line_receipts {
            if !receipt.text_changed {
                continue;
            }
            for rem in anchors.iter_mut().skip(idx.saturating_add(1)) {
                let Some(pos) = *rem else {
                    continue;
                };
                let deleted = receipt.delta.spans.iter().any(|s| {
                    s.old_start_byte <= pos && pos < s.old_end_byte && s.new_len_bytes == 0
                });
                if deleted {
                    *rem = None;
                } else {
                    *rem = Some(receipt.delta.map_byte(pos, MappingBias::Left));
                }
            }
        }
    }

    let final_text = host
        .workspace()
        .buffer(buf_id)
        .map(|b| b.text())
        .unwrap_or_else(|| orig_text.clone());
    let final_cursor = host
        .workspace()
        .view(view_id)
        .map_or(0, |v| v.selections().primary().head);

    let change = minimal_text_change(&orig_text, &final_text);
    let final_rope = Rope::from_str(&final_text);
    NormOutcome {
        change,
        cursor: clamp_normal_cursor(&final_rope, final_cursor),
    }
}

fn minimal_text_change(orig: &str, updated: &str) -> Option<TextChange> {
    if orig == updated {
        return None;
    }
    let mut prefix = 0usize;
    for (a, b) in orig.chars().zip(updated.chars()) {
        if a != b {
            break;
        }
        prefix = prefix.saturating_add(a.len_utf8());
    }
    let orig_tail = orig.get(prefix..).unwrap_or("");
    let upd_tail = updated.get(prefix..).unwrap_or("");
    let mut suffix = 0usize;
    for (a, b) in orig_tail.chars().rev().zip(upd_tail.chars().rev()) {
        if a != b {
            break;
        }
        suffix = suffix.saturating_add(a.len_utf8());
    }
    let old_end = orig.len().saturating_sub(suffix);
    let new_end = updated.len().saturating_sub(suffix);
    let inserted = updated.get(prefix..new_end).unwrap_or("").to_owned();
    Some(TextChange::new(prefix, old_end, inserted))
}

#[must_use]
pub(crate) fn post_commit_line_cursor(
    orig_rope: &Rope,
    changes: &[TextChange],
    target_line: usize,
) -> usize {
    let mut delta: isize = 0;
    let orig_line_start = line_bounds(orig_rope, target_line).0;
    for c in changes {
        if c.old_end_byte <= orig_line_start {
            let old_len = isize::try_from(c.old_end_byte.saturating_sub(c.start_byte)).unwrap_or(0);
            let new_len = isize::try_from(c.inserted_text.len()).unwrap_or(0);
            delta = delta.saturating_add(new_len.saturating_sub(old_len));
        }
    }
    let shifted = isize::try_from(orig_line_start)
        .unwrap_or(0)
        .saturating_add(delta)
        .max(0);
    usize::try_from(shifted).unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_atomic_edit_tx(
    buf_id: BufferId,
    view_id: ViewId,
    origin: EditOrigin,
    changes: Vec<TextChange>,
    cursor_byte: usize,
) -> Transaction {
    Transaction::builder(buf_id)
        .target_view(view_id)
        .origin(origin)
        .changes(changes)
        .set_selections(SelectionSet::single(Selection::cursor(cursor_byte)))
        .build()
}

pub(crate) fn matching_lines_in_range(
    rope: &Rope,
    start_line: usize,
    end_line: usize,
    regex: &Regex,
    invert: bool,
) -> Vec<usize> {
    let mut matched = Vec::new();
    for line_idx in start_line..=end_line {
        let (line_start, content_end, _) = line_bounds(rope, line_idx);
        let Some(slice) = rope.get_byte_slice(line_start..content_end) else {
            continue;
        };
        let cow: Cow<'_, str> = slice
            .as_str()
            .map_or_else(|| Cow::Owned(slice.to_string()), Cow::Borrowed);
        let is_hit = regex.is_match(&cow);
        if is_hit != invert {
            matched.push(line_idx);
        }
    }
    matched
}

#[must_use]
pub(crate) fn line_jump_cursor(rope: &Rope, line: usize) -> usize {
    first_non_blank_byte(rope, line, false)
}
