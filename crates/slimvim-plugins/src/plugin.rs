use crate::context::{PluginContext, ViewAction};
use crate::host::FocusTarget;
use crate::keymap::PendingOperator;
use ropey::Rope;
use serde::{Deserialize, Serialize};
use slimvim_core::{
    BufferId, DeleteDirection, EditIntent, EditOrigin, KeyChord, KeyCode, Selection, SelectionSet,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandDescriptor {
    pub id: String,
    pub title: String,
    pub category: String,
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

    fn commands(&self) -> Vec<CommandDescriptor> {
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
    fn on_pending_keys(&mut self, _prefix: &[KeyChord], _ctx: &mut PluginContext<'_>) {}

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

/// Step `current` circularly by `delta` within `0..len` (returning `0` when `len == 0`).
pub(crate) fn wrap_index_delta(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    let cur = current % len;
    let step = delta.unsigned_abs() % len;
    if delta >= 0 {
        cur.saturating_add(step) % len
    } else {
        cur.saturating_add(len).saturating_sub(step) % len
    }
}

/// Step `current` linearly by `delta`, clamped to `0..len` (returning `0` when `len == 0`).
pub(crate) fn clamp_index_delta(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    let last = len.saturating_sub(1);
    if delta >= 0 {
        current.saturating_add(delta.unsigned_abs()).min(last)
    } else {
        current.saturating_sub(delta.unsigned_abs()).min(last)
    }
}

/// Parse an absolute directory path or `file://` URI into a directory `Uri`.
#[must_use]
pub(crate) fn parse_dir_uri(raw: &str) -> Option<Uri> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("file://") {
        Uri::parse(trimmed).ok().filter(Uri::is_file)
    } else if trimmed.starts_with('/') {
        Uri::file(trimmed).ok()
    } else {
        None
    }
}

/// Resolve the effective workspace directory from an explicit root, plugin settings, or open buffers.
#[must_use]
pub(crate) fn resolve_workspace_dir(
    root_uri: Option<&Uri>,
    ctx: &PluginContext<'_>,
) -> Option<Uri> {
    if let Some(root) = root_uri {
        return Some(root.clone());
    }
    for key in ["settings", "file_browser", "picker", "mode_vim"] {
        if let Some(obj) = ctx
            .config()
            .plugin_settings
            .get(key)
            .and_then(|v| v.as_object())
            && let Some(raw) = obj
                .get("workspace_root")
                .or_else(|| obj.get("root_uri"))
                .and_then(|v| v.as_str())
            && let Some(uri) = parse_dir_uri(raw)
        {
            return Some(uri);
        }
    }
    if let Some(buf) = ctx.active_buffer()
        && buf.uri().is_file()
    {
        return parent_dir_uri(buf.uri());
    }
    for buf_id in ctx.workspace().buffer_ids() {
        if let Some(buf) = ctx.workspace().buffer(buf_id)
            && buf.uri().is_file()
        {
            return parent_dir_uri(buf.uri());
        }
    }
    None
}

/// Return the normalized path component of a `file://` URI with trailing slashes trimmed.
#[must_use]
pub(crate) fn normalized_dir_path(uri: &Uri) -> &str {
    let trimmed = uri.path().trim_end_matches('/');
    if trimmed.is_empty() { "/" } else { trimmed }
}

/// Return the relative path of `uri` under `root` when both are `file://` URIs and `uri` is inside `root`.
#[must_use]
pub(crate) fn relative_path_from_root<'a>(uri: &'a Uri, root: &Uri) -> Option<&'a str> {
    if !uri.is_file() || !root.is_file() {
        return None;
    }
    let root_norm = normalized_dir_path(root);
    let uri_norm = normalized_dir_path(uri);
    if uri_norm == root_norm {
        return Some("");
    }
    if root_norm == "/" {
        return Some(uri_norm.trim_start_matches('/'));
    }
    uri_norm
        .strip_prefix(root_norm)
        .and_then(|rest| rest.strip_prefix('/'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PickerNavAction {
    Close,
    Move(isize),
    Confirm,
    Digit(usize),
    Ignore,
}

/// Classify standard modal picker overlay navigation intents (`q`/`Esc`, `j`/`k`/`Down`/`Up`/`<C-n>`/`<C-p>`, `1..=9`, `Enter`).
pub(crate) fn classify_picker_overlay_intent(intent: &EditIntent) -> Option<PickerNavAction> {
    match intent {
        EditIntent::KeyChord(chord) => {
            if chord.modifiers.alt || chord.modifiers.meta {
                return Some(PickerNavAction::Ignore);
            }
            let action = match chord.key {
                KeyCode::Escape => PickerNavAction::Close,
                KeyCode::Char('q') if !chord.modifiers.ctrl => PickerNavAction::Close,
                KeyCode::Down => PickerNavAction::Move(1),
                KeyCode::Up => PickerNavAction::Move(-1),
                KeyCode::Char('j') if !chord.modifiers.ctrl => PickerNavAction::Move(1),
                KeyCode::Char('k') if !chord.modifiers.ctrl => PickerNavAction::Move(-1),
                KeyCode::Char('n') if chord.modifiers.ctrl => PickerNavAction::Move(1),
                KeyCode::Char('p') if chord.modifiers.ctrl => PickerNavAction::Move(-1),
                KeyCode::Char(c @ '1'..='9') if !chord.modifiers.ctrl => {
                    PickerNavAction::Digit((c as usize).saturating_sub('1' as usize))
                }
                KeyCode::Enter => PickerNavAction::Confirm,
                _ => PickerNavAction::Ignore,
            };
            Some(action)
        }
        EditIntent::Text(TextIntent::Insert { .. }) => Some(PickerNavAction::Ignore),
        _ => None,
    }
}

/// Build a multi-selection `Transaction` from `(start, end, replacement)` byte spans,
/// tracking signed byte shifts for post-edit cursor placement.
pub(crate) fn build_multi_selection_transaction<'a, I>(
    buf_id: BufferId,
    view_id: ViewId,
    origin: EditOrigin,
    primary_index: usize,
    skip_noop_ranges: bool,
    items: I,
) -> Option<Transaction>
where
    I: IntoIterator<Item = (usize, usize, &'a str)>,
{
    let mut changes = Vec::new();
    let mut next_sels = Vec::new();
    let mut shift: isize = 0;

    for (start, end, replacement) in items {
        let new_start = apply_signed_shift(start, shift);
        next_sels.push(Selection::cursor(new_start.saturating_add(replacement.len())));
        if !skip_noop_ranges || start < end || !replacement.is_empty() {
            changes.push(TextChange::new(start, end, replacement));
            let old_len = isize::try_from(end.saturating_sub(start)).unwrap_or(isize::MAX);
            let new_len = isize::try_from(replacement.len()).unwrap_or(isize::MAX);
            shift = shift.saturating_add(new_len.saturating_sub(old_len));
        }
    }

    if skip_noop_ranges && changes.is_empty() {
        return None;
    }

    Some(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .origin(origin)
            .changes(changes)
            .set_selections(SelectionSet::from_vec(next_sels, primary_index))
            .build(),
    )
}

/// Clamp each selection in `current_selections` to char boundaries and build a multi-selection `Transaction`.
pub(crate) fn build_selection_replacement_tx<'a, F>(
    buf_id: BufferId,
    view_id: ViewId,
    rope: &Rope,
    current_selections: &SelectionSet,
    origin: EditOrigin,
    skip_noop_ranges: bool,
    mut replacement_for: F,
) -> Option<Transaction>
where
    F: FnMut(usize) -> &'a str,
{
    let items = current_selections
        .selections()
        .iter()
        .enumerate()
        .map(|(idx, sel)| {
            let start = clamp_byte_to_char_boundary(rope, sel.start());
            let end = clamp_byte_to_char_boundary(rope, sel.end()).max(start);
            (start, end, replacement_for(idx))
        });
    build_multi_selection_transaction(
        buf_id,
        view_id,
        origin,
        current_selections.primary_index(),
        skip_noop_ranges,
        items,
    )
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
        TextIntent::Insert { text } => build_selection_replacement_tx(
            buf_id,
            view_id,
            rope,
            current_selections,
            origin,
            false,
            |_| text.as_str(),
        )
        .map_or(TextIntentOutcome::Noop, TextIntentOutcome::Transaction),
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
            build_multi_selection_transaction(
                buf_id,
                view_id,
                origin,
                current_selections.primary_index(),
                true,
                merged.into_iter().map(|(s, e)| (s, e, "")),
            )
            .map_or(TextIntentOutcome::Noop, TextIntentOutcome::Transaction)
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
