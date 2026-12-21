use crate::context::{PluginContext, ViewAction};
use crate::host::FocusTarget;
use crate::keymap::PendingOperator;
use ropey::Rope;
use slimvim_core::{
    BufferId, DeleteDirection, EditIntent, EditOrigin, KeyChord, Selection, SelectionSet,
    TextChange, TextIntent, Transaction, TransactionReceipt, ViewId, apply_signed_shift,
    clamp_byte_to_char_boundary, next_char_byte, prev_char_byte, utf16_offset_to_utf8_byte,
};
use slimvim_protocol::{KeymapBinding, RequestId, SystemResponse, Uri};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginDispatch {
    Handled,
    Pending,
    Pass,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginDescriptor {
    pub id: String,
    pub default_enabled: bool,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginState {
    pub descriptor: PluginDescriptor,
    pub enabled: bool,
}

/// Display flags exported by an active mode plugin for frame rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayOptions {
    pub number: bool,
    pub relativenumber: bool,
    pub cursorline: bool,
}

impl Default for DisplayOptions {
    fn default() -> Self {
        Self {
            number: true,
            relativenumber: false,
            cursorline: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeoutEvent {
    pub expired_sequence: Vec<KeyChord>,
    pub expired_operator: Option<PendingOperator>,
}

pub trait Plugin {
    fn id(&self) -> &'static str;

    fn default_enabled(&self) -> bool {
        true
    }

    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: self.id().to_owned(),
            default_enabled: self.default_enabled(),
            description: String::new(),
        }
    }

    fn default_keymaps(&self) -> Vec<KeymapBinding> {
        Vec::new()
    }

    fn on_register(&mut self, _ctx: &mut PluginContext<'_>) {}
    fn on_enable(&mut self, _ctx: &mut PluginContext<'_>) {}
    fn on_disable(&mut self, _ctx: &mut PluginContext<'_>) {}
    fn on_config_change(
        &mut self,
        _settings: Option<&serde_json::Value>,
        _ctx: &mut PluginContext<'_>,
    ) {
    }
    fn handle_intent(&mut self, _intent: &EditIntent, _ctx: &mut PluginContext<'_>) -> PluginDispatch {
        PluginDispatch::Pass
    }
    fn handle_command(
        &mut self,
        _name: &str,
        _args: &[String],
        _ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        PluginDispatch::Pass
    }
    fn on_transaction(&mut self, _receipt: &TransactionReceipt, _ctx: &mut PluginContext<'_>) {}
    fn on_buffer_open(&mut self, _buffer_id: BufferId, _ctx: &mut PluginContext<'_>) {}
    fn on_buffer_save(&mut self, _buffer_id: BufferId, _ctx: &mut PluginContext<'_>) {}
    fn on_buffer_close(&mut self, _buffer_id: BufferId, _uri: &Uri, _ctx: &mut PluginContext<'_>) {}
    fn on_system_response(
        &mut self,
        _id: Option<&RequestId>,
        _response: &SystemResponse,
        _ctx: &mut PluginContext<'_>,
    ) {
    }
    fn on_focus_change(
        &mut self,
        _previous: &FocusTarget,
        _current: &FocusTarget,
        _ctx: &mut PluginContext<'_>,
    ) {
    }
    fn on_timeout(&mut self, _event: &TimeoutEvent, _ctx: &mut PluginContext<'_>) {}

    fn display_options(&self) -> Option<DisplayOptions> {
        None
    }
}

/// Infer a Tree-sitter `language_id` from the extension of `path`'s final segment.
#[must_use]
pub fn infer_language_id(path: &str) -> Option<&'static str> {
    let filename = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let (stem, ext) = filename.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    match ext.to_ascii_lowercase().as_str() {
        "rs" => Some("rust"),
        "ts" => Some("typescript"),
        "tsx" => Some("tsx"),
        "js" | "jsx" | "mjs" | "cjs" => Some("javascript"),
        "py" => Some("python"),
        "lua" => Some("lua"),
        "json" => Some("json"),
        "toml" => Some("toml"),
        "md" | "markdown" => Some("markdown"),
        "sh" | "bash" => Some("bash"),
        _ => None,
    }
}

/// Return the parent directory `file://` URI for a `file://` URI.
pub(crate) fn parent_dir_uri(uri: &Uri) -> Option<Uri> {
    if !uri.is_file() {
        return None;
    }
    let trimmed = uri.path().trim_end_matches('/');
    let parent = match trimmed.rfind('/') {
        Some(0) | None => "/",
        Some(idx) => trimmed.get(..idx)?,
    };
    Uri::file(parent).ok()
}

pub(crate) enum TextIntentOutcome {
    Transaction(Transaction),
    ViewAction(ViewAction),
    Noop,
}

pub(crate) fn build_text_intent_outcome(
    buf_id: BufferId,
    view_id: ViewId,
    rope: &Rope,
    current_selections: &SelectionSet,
    origin: EditOrigin,
    text_intent: &TextIntent,
) -> TextIntentOutcome {
    match text_intent {
        TextIntent::Insert { text } => {
            let mut changes = Vec::with_capacity(current_selections.selections().len());
            let mut next_sels = Vec::with_capacity(current_selections.selections().len());
            let mut shift: isize = 0;

            for sel in current_selections.selections() {
                let start = clamp_byte_to_char_boundary(rope, sel.start());
                let end = clamp_byte_to_char_boundary(rope, sel.end()).max(start);
                changes.push(TextChange::new(start, end, text.as_str()));

                let new_start = apply_signed_shift(start, shift);
                next_sels.push(Selection::cursor(new_start.saturating_add(text.len())));

                let old_len = isize::try_from(end.saturating_sub(start)).unwrap_or(isize::MAX);
                let new_len = isize::try_from(text.len()).unwrap_or(isize::MAX);
                shift = shift.saturating_add(new_len.saturating_sub(old_len));
            }

            TextIntentOutcome::Transaction(
                Transaction::builder(buf_id)
                    .target_view(view_id)
                    .origin(origin)
                    .changes(changes)
                    .set_selections(SelectionSet::from_vec(
                        next_sels,
                        current_selections.primary_index(),
                    ))
                    .build(),
            )
        }
        TextIntent::Delete { range, direction } => {
            if let Some(explicit) = range {
                let start = clamp_byte_to_char_boundary(rope, explicit.start);
                let end = clamp_byte_to_char_boundary(rope, explicit.end).max(start);
                return if start < end {
                    TextIntentOutcome::Transaction(
                        Transaction::builder(buf_id)
                            .target_view(view_id)
                            .origin(origin)
                            .replace(start, end, "")
                            .set_selections(SelectionSet::single(Selection::cursor(start)))
                            .build(),
                    )
                } else {
                    TextIntentOutcome::Noop
                };
            }

            let mut raw_ranges: Vec<(usize, usize)> =
                Vec::with_capacity(current_selections.selections().len());
            for sel in current_selections.selections() {
                let (start, end) = if !sel.is_collapsed() || *direction == DeleteDirection::Range {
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

            if changes.is_empty() {
                TextIntentOutcome::Noop
            } else {
                TextIntentOutcome::Transaction(
                    Transaction::builder(buf_id)
                        .target_view(view_id)
                        .origin(origin)
                        .changes(changes)
                        .set_selections(SelectionSet::from_vec(
                            next_sels,
                            current_selections.primary_index(),
                        ))
                        .build(),
                )
            }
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
            TextIntentOutcome::Transaction(
                Transaction::builder(buf_id)
                    .target_view(view_id)
                    .origin(origin)
                    .replace(start, end, text.as_str())
                    .set_selections(SelectionSet::single(Selection::cursor(next_pos)))
                    .build(),
            )
        }
        TextIntent::ReplaceRangeUtf16 {
            start_utf16,
            end_utf16,
            text,
        } => {
            let start = utf16_offset_to_utf8_byte(rope, *start_utf16);
            let end = utf16_offset_to_utf8_byte(rope, *end_utf16).max(start);
            let next_pos = start.saturating_add(text.len());
            TextIntentOutcome::Transaction(
                Transaction::builder(buf_id)
                    .target_view(view_id)
                    .origin(origin)
                    .replace(start, end, text.as_str())
                    .set_selections(SelectionSet::single(Selection::cursor(next_pos)))
                    .build(),
            )
        }
        TextIntent::SetSelections {
            selections,
            primary_index,
        } => {
            let mut sel_set = SelectionSet::from_vec(selections.clone(), *primary_index);
            sel_set.clamp_to_rope(rope);
            if &sel_set == current_selections {
                TextIntentOutcome::Noop
            } else {
                TextIntentOutcome::Transaction(
                    Transaction::builder(buf_id)
                        .target_view(view_id)
                        .origin(origin)
                        .record_undo(false)
                        .set_selections(sel_set)
                        .build(),
                )
            }
        }
        TextIntent::Undo => TextIntentOutcome::ViewAction(ViewAction::Undo(Some(view_id))),
        TextIntent::Redo => TextIntentOutcome::ViewAction(ViewAction::Redo(Some(view_id))),
    }
}

pub(crate) fn queue_text_intent_outcome(
    outcome: TextIntentOutcome,
    ctx: &mut PluginContext<'_>,
) -> PluginDispatch {
    match outcome {
        TextIntentOutcome::Transaction(tx) => ctx.queue_transaction(tx),
        TextIntentOutcome::ViewAction(va) => ctx.queue_view_action(va),
        TextIntentOutcome::Noop => {}
    }
    PluginDispatch::Handled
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
