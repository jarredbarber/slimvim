use crate::context::{PluginContext, ViewAction};
use crate::host::FocusTarget;
use crate::plugin::{Plugin, PluginDispatch, apply_signed_shift};
use ropey::Rope;
use slimvim_core::{
    DeleteDirection, EditIntent, EditOrigin, Selection, SelectionSet, TextChange, TextIntent,
    Transaction, clamp_byte_to_char_boundary, utf16_offset_to_utf8_byte,
};

/// Toggleable modeless plugin translating `EditIntent::Text(TextIntent)` directly
/// into atomic `Transaction`s and `ViewAction`s for `DomTouchView` / IME input.
#[derive(Debug, Default)]
pub struct ModeTouchPlugin;

impl ModeTouchPlugin {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    fn handle_text_intent(
        &self,
        text_intent: &TextIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        let Some(view) = ctx.active_view() else {
            return PluginDispatch::Pass;
        };
        let Some(buf) = ctx.active_buffer() else {
            return PluginDispatch::Pass;
        };

        let view_id = view.id;
        let buf_id = buf.id();
        let rope = buf.rope();
        let sels = view.selections();
        let origin = EditOrigin::Plugin(self.id().to_owned());

        match text_intent {
            TextIntent::Insert { text } => {
                let mut changes = Vec::with_capacity(sels.selections().len());
                let mut next_sels = Vec::with_capacity(sels.selections().len());
                let mut shift: isize = 0;

                for sel in sels.selections() {
                    let start = clamp_byte_to_char_boundary(rope, sel.start());
                    let end = clamp_byte_to_char_boundary(rope, sel.end()).max(start);
                    changes.push(TextChange::new(start, end, text.as_str()));

                    let new_start = apply_signed_shift(start, shift);
                    next_sels.push(Selection::cursor(new_start.saturating_add(text.len())));

                    let old_len = isize::try_from(end.saturating_sub(start)).unwrap_or(isize::MAX);
                    let new_len = isize::try_from(text.len()).unwrap_or(isize::MAX);
                    shift = shift.saturating_add(new_len.saturating_sub(old_len));
                }

                let tx = Transaction::builder(buf_id)
                    .target_view(view_id)
                    .origin(origin)
                    .changes(changes)
                    .set_selections(SelectionSet::from_vec(next_sels, sels.primary_index()))
                    .build();
                ctx.queue_transaction(tx);
                PluginDispatch::Handled
            }
            TextIntent::Delete { range, direction } => {
                if let Some(explicit) = range {
                    let start = clamp_byte_to_char_boundary(rope, explicit.start);
                    let end = clamp_byte_to_char_boundary(rope, explicit.end).max(start);
                    if start < end {
                        let tx = Transaction::builder(buf_id)
                            .target_view(view_id)
                            .origin(origin)
                            .replace(start, end, "")
                            .set_selections(SelectionSet::single(Selection::cursor(start)))
                            .build();
                        ctx.queue_transaction(tx);
                    }
                    return PluginDispatch::Handled;
                }

                let mut raw_ranges: Vec<(usize, usize)> = Vec::with_capacity(sels.selections().len());
                for sel in sels.selections() {
                    let (start, end) = if !sel.is_collapsed() || *direction == DeleteDirection::Range
                    {
                        let s = clamp_byte_to_char_boundary(rope, sel.start());
                        let e = clamp_byte_to_char_boundary(rope, sel.end()).max(s);
                        (s, e)
                    } else {
                        let pos = clamp_byte_to_char_boundary(rope, sel.head);
                        match direction {
                            DeleteDirection::Backward => (prev_char_byte(rope, pos), pos),
                            DeleteDirection::Forward => (pos, next_char_byte(rope, pos)),
                            DeleteDirection::Range => (pos, pos),
                        }
                    };
                    raw_ranges.push((start, end));
                }

                let merged = merge_sorted_ranges(raw_ranges);
                let mut changes = Vec::new();
                let mut next_sels = Vec::with_capacity(merged.len());
                let mut shift: isize = 0;

                for (start, end) in merged {
                    let new_cursor = apply_signed_shift(start, shift);
                    next_sels.push(Selection::cursor(new_cursor));
                    if start < end {
                        changes.push(TextChange::new(start, end, ""));
                        let removed =
                            isize::try_from(end.saturating_sub(start)).unwrap_or(isize::MAX);
                        shift = shift.saturating_sub(removed);
                    }
                }

                if !changes.is_empty() {
                    let tx = Transaction::builder(buf_id)
                        .target_view(view_id)
                        .origin(origin)
                        .changes(changes)
                        .set_selections(SelectionSet::from_vec(next_sels, sels.primary_index()))
                        .build();
                    ctx.queue_transaction(tx);
                }
                PluginDispatch::Handled
            }
            TextIntent::ReplaceRange {
                start_byte,
                end_byte,
                text,
            }
            | TextIntent::CompositionCommit {
                start_byte,
                end_byte,
                text,
            } => {
                let start = clamp_byte_to_char_boundary(rope, *start_byte);
                let end = clamp_byte_to_char_boundary(rope, *end_byte).max(start);
                let next_pos = start.saturating_add(text.len());
                let tx = Transaction::builder(buf_id)
                    .target_view(view_id)
                    .origin(origin)
                    .replace(start, end, text.as_str())
                    .set_selections(SelectionSet::single(Selection::cursor(next_pos)))
                    .build();
                ctx.queue_transaction(tx);
                PluginDispatch::Handled
            }
            TextIntent::ReplaceRangeUtf16 {
                start_utf16,
                end_utf16,
                text,
            } => {
                let start = utf16_offset_to_utf8_byte(rope, *start_utf16);
                let end = utf16_offset_to_utf8_byte(rope, *end_utf16).max(start);
                let next_pos = start.saturating_add(text.len());
                let tx = Transaction::builder(buf_id)
                    .target_view(view_id)
                    .origin(origin)
                    .replace(start, end, text.as_str())
                    .set_selections(SelectionSet::single(Selection::cursor(next_pos)))
                    .build();
                ctx.queue_transaction(tx);
                PluginDispatch::Handled
            }
            TextIntent::SetSelections {
                selections,
                primary_index,
            } => {
                let tx = Transaction::builder(buf_id)
                    .target_view(view_id)
                    .origin(origin)
                    .record_undo(false)
                    .set_selections(SelectionSet::from_vec(selections.clone(), *primary_index))
                    .build();
                ctx.queue_transaction(tx);
                PluginDispatch::Handled
            }
            TextIntent::Undo => {
                ctx.queue_view_action(ViewAction::Undo(Some(view_id)));
                PluginDispatch::Handled
            }
            TextIntent::Redo => {
                ctx.queue_view_action(ViewAction::Redo(Some(view_id)));
                PluginDispatch::Handled
            }
        }
    }
}

impl Plugin for ModeTouchPlugin {
    fn id(&self) -> &'static str {
        "mode_touch"
    }

    fn handle_intent(
        &mut self,
        intent: &EditIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        if !matches!(ctx.focus_target(), FocusTarget::BufferView(_)) {
            return PluginDispatch::Pass;
        }
        match intent {
            EditIntent::Text(text_intent) => self.handle_text_intent(text_intent, ctx),
            EditIntent::KeyChord(_) | EditIntent::Command { .. } => PluginDispatch::Pass,
        }
    }

    fn handle_command(
        &mut self,
        name: &str,
        _args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match name {
            "mode_touch.activate" => {
                ctx.set_mode("touch");
                PluginDispatch::Handled
            }
            _ => PluginDispatch::Pass,
        }
    }
}

fn prev_char_byte(rope: &Rope, byte: usize) -> usize {
    let clamped = clamp_byte_to_char_boundary(rope, byte);
    let ch = rope.byte_to_char(clamped);
    if ch == 0 {
        0
    } else {
        rope.char_to_byte(ch.saturating_sub(1))
    }
}

fn next_char_byte(rope: &Rope, byte: usize) -> usize {
    let clamped = clamp_byte_to_char_boundary(rope, byte);
    let ch = rope.byte_to_char(clamped);
    if ch >= rope.len_chars() {
        rope.len_bytes()
    } else {
        rope.char_to_byte(ch.saturating_add(1))
    }
}

fn merge_sorted_ranges(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut()
            && start <= last.1
            && (last.0 < last.1 || start < end)
        {
            last.1 = last.1.max(end);
            continue;
        }
        merged.push((start, end));
    }
    merged
}
