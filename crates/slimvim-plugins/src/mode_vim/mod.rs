pub mod block;
pub mod diff;
pub mod edit;
pub mod ex;
pub mod ex_exec;
pub mod expr;
pub mod macro_rec;
pub mod motion;
pub mod nav;
pub mod quickfix;
pub mod regex;
pub mod register;
pub mod repeat;
pub mod search;
pub mod spell;
pub mod text_object;

use block::{
    BlockAnchor, BlockInsertSession, BlockRect, block_rect_from_repeat, compute_block_case,
    compute_block_delete, compute_block_indent, compute_block_insert_repeat, compute_block_put,
    compute_block_replace, extract_block_text, finish_block_insert, project_block_selections,
    start_block_change_insert, start_block_insert, swap_block_corners, top_left_cursor,
};
pub use ex::{ExCommand, VimOptions};
pub use macro_rec::MacroRecorder;
pub use motion::Motion;
pub use nav::{ChangeStepOutcome, GlobalMark, JumpEntry, MarkTarget, NavState};
pub use quickfix::QF_OVERLAY_ID;
pub use register::{RegisterEntry, RegisterKind, RegisterStore};
pub use search::SearchDirection;
pub use spell::SPELL_OVERLAY_ID;
pub use text_object::TextObject;

use crate::context::{OverlayKind, OverlaySpec, PluginContext, ViewAction};
use crate::host::FocusTarget;
use crate::keymap::PendingOperatorSpec;
use crate::plugin::{
    CommandDescriptor, DisplayOptions, Plugin, PluginDispatch, TimeoutEvent,
    build_text_intent_outcome, infer_language_id, queue_text_intent_outcome, wrap_index_delta,
};
use edit::{
    CaseTransform, IndentAction, PlannedEdit, char_range_to_indent_lines,
    plan_adjust_number_normal, plan_adjust_number_visual, plan_case_range, plan_indent_lines,
    plan_join_lines, plan_replace_char_step, plan_replace_fixed_chars, plan_replace_range_step,
    plan_replace_text_step, plan_toggle_chars,
};
use ex::{ExRange, SubstituteFlags, build_filter_shell_cmd, resolve_ex_range, resolve_path_to_uri};
use ex_exec::{
    build_atomic_edit_tx, collect_yank_lines, compute_delete_lines, compute_substitute,
    execute_normal_on_lines, line_jump_cursor, matching_lines_in_range, post_commit_line_cursor,
};
use expr::{ExprContext, eval_expression};
use motion::{
    byte_at_line_char_col, char_col_on_line, clamp_insert_cursor, clamp_normal_cursor,
    ensure_cursor_visible, first_non_blank_byte, line_bounds, linewise_span, resolve_motion,
    resolve_motion_with_scrolloff, visual_charwise_range, visual_line_range,
};
use regex::Regex;
use repeat::{
    ActiveInsertSession, BlockInsertKind, InsertEntryKind, RepeatState, RepeatableEdit,
    VisualBlockOp,
};
use ropey::Rope;
use search::{
    SearchQuery, effective_line_count, find_all_regex_matches, find_next_regex_match,
    word_under_or_after_cursor,
};
use slimvim_core::{
    Buffer, BufferId, BufferRevision, Decoration, DecorationId, DecorationKind, DecorationOp,
    DeleteDirection, EditIntent, EditOrigin, FoldRange, KeyChord, KeyCode, MappingBias, Selection,
    SelectionSet, SplitDirection, SplitNode, TabPage, TextChange, TextIntent, Transaction,
    TransactionReceipt, ViewId, Viewport, Workspace, clamp_byte_to_char_boundary, next_char_byte,
    prev_char_byte,
};
use slimvim_protocol::{ErrorCode, RequestId, SystemRequest, SystemResponse, Uri};
use text_object::{resolve_paragraph_lines, resolve_text_object};

const CMDLINE_OVERLAY_ID: &str = "mode_vim.cmdline";
const SEARCH_DECORATION_NS: &str = "mode_vim.search";
const MAX_SEARCH_HIGHLIGHTS: usize = 2000;
const MACRO_EXIT_CMD: &str = "mode_vim.macro_exit";
const SYNC_ACTIVE_BUFFER_CMD: &str = "mode_vim.sync_active_buffer";

/// Active modal state of `ModeVimPlugin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VimMode {
    #[default]
    Normal,
    Insert,
    Replace,
    Visual,
    VisualLine,
    VisualBlock,
    Command,
    Search,
}

impl VimMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Insert => "insert",
            Self::Replace => "replace",
            Self::Visual => "visual",
            Self::VisualLine => "visual_line",
            Self::VisualBlock => "visual_block",
            Self::Command => "command",
            Self::Search => "search",
        }
    }
}

/// Pending Vim operators awaiting a motion, doubled line, or text object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    Delete,
    Change,
    Yank,
    Lowercase,
    Uppercase,
    ToggleCase,
    Indent,
    Outdent,
    AutoIndent,
    Fold,
}

impl Operator {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Delete => "d",
            Self::Change => "c",
            Self::Yank => "y",
            Self::Lowercase => "gu",
            Self::Uppercase => "gU",
            Self::ToggleCase => "g~",
            Self::Indent => ">",
            Self::Outdent => "<",
            Self::AutoIndent => "=",
            Self::Fold => "zf",
        }
    }

    #[must_use]
    pub const fn key_char(self) -> char {
        match self {
            Self::Delete => 'd',
            Self::Change => 'c',
            Self::Yank => 'y',
            Self::Lowercase => 'u',
            Self::Uppercase => 'U',
            Self::ToggleCase => '~',
            Self::Indent => '>',
            Self::Outdent => '<',
            Self::AutoIndent => '=',
            Self::Fold => 'f',
        }
    }

    #[must_use]
    pub const fn case_transform(self) -> Option<CaseTransform> {
        match self {
            Self::Lowercase => Some(CaseTransform::Lower),
            Self::Uppercase => Some(CaseTransform::Upper),
            Self::ToggleCase => Some(CaseTransform::Toggle),
            _ => None,
        }
    }

    #[must_use]
    pub const fn indent_action(self) -> Option<IndentAction> {
        match self {
            Self::Indent => Some(IndentAction::Indent),
            Self::Outdent => Some(IndentAction::Outdent),
            Self::AutoIndent => Some(IndentAction::AutoIndent),
            _ => None,
        }
    }

    #[must_use]
    pub const fn is_repeatable(self) -> bool {
        !matches!(self, Self::Yank | Self::Fold)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingPrefix {
    Register,
    G,
    Z,
    Find { backward: bool, till: bool },
    TextObj { inner: bool },
    Window,
    RightBracket,
    LeftBracket,
    ReplaceChar,
    BlockReplace,
    MarkSet,
    MarkJump { linewise: bool },
    MacroRecord,
    MacroPlay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CmdlineKind {
    Ex,
    Expression {
        return_mode: VimMode,
        insert_directly: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CharFind {
    ch: char,
    backward: bool,
    till: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollAlign {
    Center,
    Top,
    Bottom,
}

#[derive(Debug, Default, Clone)]
struct PendingState {
    count: Option<usize>,
    motion_count: Option<usize>,
    register: Option<char>,
    operator: Option<Operator>,
    prefix: Option<PendingPrefix>,
}

impl PendingState {
    const fn is_active(&self) -> bool {
        self.count.is_some()
            || self.motion_count.is_some()
            || self.register.is_some()
            || self.operator.is_some()
            || self.prefix.is_some()
    }

    fn effective_count(&self) -> usize {
        self.count
            .unwrap_or(1)
            .saturating_mul(self.motion_count.unwrap_or(1))
    }

    const fn raw_count(&self) -> Option<usize> {
        self.count
    }

    fn push_digit(&mut self, digit: usize) {
        let target = if self.operator.is_some() {
            &mut self.motion_count
        } else {
            &mut self.count
        };
        let next = target.unwrap_or(0).saturating_mul(10).saturating_add(digit);
        *target = Some(next.min(100_000));
    }

    const fn has_active_count_digit_target(&self) -> bool {
        if self.operator.is_some() {
            self.motion_count.is_some()
        } else {
            self.count.is_some()
        }
    }

    fn to_spec(&self) -> Option<PendingOperatorSpec> {
        if !self.is_active() {
            return None;
        }
        let op_name = match (self.operator, self.prefix) {
            (Some(op), Some(PendingPrefix::TextObj { inner: true })) => format!("{}i", op.as_str()),
            (Some(op), Some(PendingPrefix::TextObj { inner: false })) => {
                format!("{}a", op.as_str())
            }
            (Some(op), Some(PendingPrefix::G)) => format!("{}g", op.as_str()),
            (Some(op), Some(PendingPrefix::Find { backward, till })) => {
                format!("{}{}", op.as_str(), find_char_code(backward, till))
            }
            (Some(op), Some(PendingPrefix::MarkJump { linewise })) => {
                format!("{}{}", op.as_str(), if linewise { '\'' } else { '`' })
            }
            (Some(op), _) => op.as_str().to_owned(),
            (None, Some(PendingPrefix::G)) => "g".to_owned(),
            (None, Some(PendingPrefix::Z)) => "z".to_owned(),
            (None, Some(PendingPrefix::Register)) => "\"".to_owned(),
            (None, Some(PendingPrefix::Find { backward, till })) => {
                find_char_code(backward, till).to_string()
            }
            (None, Some(PendingPrefix::TextObj { inner: true })) => "i".to_owned(),
            (None, Some(PendingPrefix::TextObj { inner: false })) => "a".to_owned(),
            (None, Some(PendingPrefix::Window)) => "^W".to_owned(),
            (None, Some(PendingPrefix::RightBracket)) => "]".to_owned(),
            (None, Some(PendingPrefix::LeftBracket)) => "[".to_owned(),
            (None, Some(PendingPrefix::ReplaceChar)) => "r".to_owned(),
            (None, Some(PendingPrefix::BlockReplace)) => "r".to_owned(),
            (None, Some(PendingPrefix::MarkSet)) => "m".to_owned(),
            (None, Some(PendingPrefix::MarkJump { linewise })) => {
                if linewise { "'" } else { "`" }.to_owned()
            }
            (None, Some(PendingPrefix::MacroRecord)) => "q".to_owned(),
            (None, Some(PendingPrefix::MacroPlay)) => "@".to_owned(),
            (None, None) => "count".to_owned(),
        };
        let count_u32 = self
            .count
            .or(self.motion_count)
            .and_then(|c| u32::try_from(c).ok());
        Some(PendingOperatorSpec {
            operator: op_name,
            count: count_u32,
            register: self.register,
        })
    }
}

const fn find_char_code(backward: bool, till: bool) -> char {
    match (backward, till) {
        (false, false) => 'f',
        (false, true) => 't',
        (true, false) => 'F',
        (true, true) => 'T',
    }
}

#[derive(Debug, Clone, Copy)]
struct PendingJumpTarget {
    byte_offset: usize,
    linewise: bool,
}

#[derive(Debug, Clone)]
struct PendingRead {
    request_id: RequestId,
    uri: Uri,
    jump_after: Option<PendingJumpTarget>,
    record_jump_from: Option<(ViewId, Uri, usize)>,
}

#[derive(Debug, Clone)]
struct PendingWrite {
    request_id: RequestId,
    buffer_id: BufferId,
    view_id: Option<ViewId>,
    target_uri: Uri,
    close_on_ok: bool,
}

#[derive(Debug, Clone)]
struct FilterRange {
    buf_id: BufferId,
    view_id: ViewId,
    base_rev: BufferRevision,
    orig_start: usize,
    orig_end: usize,
    start_byte: usize,
    end_byte: usize,
    had_trailing_nl: bool,
    stale: bool,
}

#[derive(Debug, Clone)]
struct PendingExec {
    request_id: RequestId,
    filter_range: Option<FilterRange>,
    stdout: String,
    stderr: String,
}

#[derive(Debug, Clone)]
struct LastSubstitute {
    pattern: String,
    replacement: String,
    flags: SubstituteFlags,
}

#[derive(Clone)]
struct ActiveSnapshot {
    buf_id: BufferId,
    view_id: ViewId,
    rope: Rope,
    selection: Selection,
    viewport: Viewport,
}

impl ActiveSnapshot {
    fn capture(ctx: &PluginContext<'_>) -> Option<Self> {
        let view = ctx.active_view()?;
        let buf = ctx.workspace().buffer(view.buffer_id)?;
        Some(Self {
            buf_id: buf.id(),
            view_id: view.id,
            rope: buf.rope().clone(),
            selection: view.selections().primary(),
            viewport: view.viewport,
        })
    }
}

/// Default Vim modal editing plugin operating solely through `PluginContext`.
pub struct ModeVimPlugin {
    mode: VimMode,
    pending: PendingState,
    pub(crate) registers: RegisterStore,
    pub(crate) options: VimOptions,
    repeat: RepeatState,
    nav: NavState,
    macros: MacroRecorder,
    cmdline_input: String,
    cmdline_kind: CmdlineKind,
    last_expr: Option<String>,
    insert_pending_register: bool,
    current_insert_text: String,
    search_direction: SearchDirection,
    pre_search_mode: VimMode,
    last_search: Option<SearchQuery>,
    last_char_find: Option<CharFind>,
    hlsearch_active: bool,
    next_search_dec_id: u64,
    last_substitute: Option<LastSubstitute>,
    workspace_root: Option<Uri>,
    pending_reads: Vec<PendingRead>,
    pending_writes: Vec<PendingWrite>,
    pending_execs: Vec<PendingExec>,
    quickfix: quickfix::QuickfixState,
    diff: diff::DiffState,
    spell: spell::SpellState,
    block_anchor: Option<BlockAnchor>,
    block_dollar: bool,
    block_insert: Option<BlockInsertSession>,
    last_active_view_buffer: Option<(ViewId, BufferId)>,
    untitled_counter: u64,
}

impl Default for ModeVimPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl ModeVimPlugin {
    #[must_use]
    pub fn new() -> Self {
        Self {
            mode: VimMode::Normal,
            pending: PendingState::default(),
            registers: RegisterStore::new(),
            options: VimOptions::default(),
            repeat: RepeatState::default(),
            nav: NavState::new(),
            macros: MacroRecorder::new(),
            cmdline_input: String::new(),
            cmdline_kind: CmdlineKind::Ex,
            last_expr: None,
            insert_pending_register: false,
            current_insert_text: String::new(),
            search_direction: SearchDirection::Forward,
            pre_search_mode: VimMode::Normal,
            last_search: None,
            last_char_find: None,
            hlsearch_active: false,
            next_search_dec_id: 1,
            last_substitute: None,
            workspace_root: None,
            pending_reads: Vec::new(),
            pending_writes: Vec::new(),
            pending_execs: Vec::new(),
            quickfix: quickfix::QuickfixState::new(),
            diff: diff::DiffState::new(),
            spell: spell::SpellState::new(),
            block_anchor: None,
            block_dollar: false,
            block_insert: None,
            last_active_view_buffer: None,
            untitled_counter: 1,
        }
    }

    #[must_use]
    pub const fn mode(&self) -> VimMode {
        self.mode
    }

    #[must_use]
    pub const fn registers(&self) -> &RegisterStore {
        &self.registers
    }

    #[must_use]
    pub const fn options(&self) -> &VimOptions {
        &self.options
    }

    fn origin(&self) -> EditOrigin {
        EditOrigin::Plugin(self.id().to_owned())
    }

    fn ensure_visible(
        &self,
        rope: &Rope,
        viewport: Viewport,
        cursor_byte: usize,
    ) -> Option<Viewport> {
        ensure_cursor_visible(rope, viewport, cursor_byte, self.options.scrolloff)
    }

    fn sync_active_view_buffer(&mut self, ctx: &mut PluginContext<'_>) {
        let current = ctx.active_view().map(|v| (v.id, v.buffer_id));
        if current == self.last_active_view_buffer {
            return;
        }
        self.last_active_view_buffer = current;
        if let Some((_, buf_id)) = current {
            self.spell.refresh_buffer_id(buf_id, self.origin(), ctx);
            self.refresh_search_highlights_for_buffer(buf_id, ctx);
        }
    }

    fn clear_pending(&mut self, ctx: &mut PluginContext<'_>) {
        self.pending = PendingState::default();
        ctx.set_pending_operator(None);
    }

    fn sync_pending_spec(&self, ctx: &mut PluginContext<'_>) {
        ctx.set_pending_operator(self.pending.to_spec());
    }

    fn transition_mode(&mut self, next: VimMode, ctx: &mut PluginContext<'_>) {
        if next != VimMode::VisualBlock {
            self.block_anchor = None;
            self.block_dollar = false;
        }
        if next != VimMode::Insert {
            self.block_insert = None;
        }
        if next == VimMode::Insert || self.mode == VimMode::Insert {
            self.nav.reset_insert_change();
        }
        self.mode = next;
        ctx.set_mode(next.as_str());
    }

    fn open_cmdline_overlay(&self, prompt: &str, title: &str, ctx: &mut PluginContext<'_>) {
        ctx.set_overlay(OverlaySpec {
            id: CMDLINE_OVERLAY_ID.to_owned(),
            kind: OverlayKind::CommandLine,
            title: title.to_owned(),
            prompt: prompt.to_owned(),
            input: self.cmdline_input.clone(),
            items: Vec::new(),
            selected_index: 0,
            captures_focus: true,
        });
    }

    fn owns_cmdline(&self, ctx: &PluginContext<'_>) -> bool {
        matches!(self.mode, VimMode::Command | VimMode::Search)
            && ctx
                .active_overlay()
                .is_some_and(|overlay| overlay.id == CMDLINE_OVERLAY_ID)
    }

    fn handle_cmdline_intent(
        &mut self,
        intent: &EditIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match intent {
            EditIntent::KeyChord(chord) => {
                if !self.macros.is_replaying() {
                    self.macros.record_chord(chord.clone());
                }
                self.handle_cmdline_chord(chord, ctx)
            }
            EditIntent::Text(TextIntent::Insert { text })
            | EditIntent::Text(TextIntent::CompositionCommit { text, .. }) => {
                self.cmdline_input.push_str(text);
                self.refresh_cmdline_overlay(ctx);
                PluginDispatch::Handled
            }
            EditIntent::Text(TextIntent::Delete {
                direction: DeleteDirection::Backward,
                ..
            }) => {
                if self.cmdline_input.pop().is_none() {
                    self.cancel_cmdline(ctx);
                } else {
                    self.refresh_cmdline_overlay(ctx);
                }
                PluginDispatch::Handled
            }
            _ => PluginDispatch::Pass,
        }
    }

    fn refresh_cmdline_overlay(&mut self, ctx: &mut PluginContext<'_>) {
        match self.mode {
            VimMode::Command => match self.cmdline_kind {
                CmdlineKind::Ex => self.open_cmdline_overlay(":", "Command", ctx),
                CmdlineKind::Expression { .. } => {
                    self.open_cmdline_overlay("=", "Expression", ctx);
                }
            },
            VimMode::Search => {
                self.open_cmdline_overlay(self.search_direction.prompt(), "Search", ctx);
                if self.options.incsearch {
                    self.preview_incsearch(ctx);
                }
            }
            _ => {}
        }
    }

    fn preview_incsearch(&mut self, ctx: &mut PluginContext<'_>) {
        let Some(buf) = ctx.active_buffer() else {
            return;
        };
        let buf_id = buf.id();
        let ops = if self.cmdline_input.is_empty() {
            clear_search_decoration_ops(buf)
        } else if let Ok(regex) = Regex::compile_with_smartcase(
            &self.cmdline_input,
            self.options.ignorecase,
            self.options.smartcase,
        ) {
            sync_search_decoration_ops(buf, &regex, true, &mut self.next_search_dec_id)
        } else {
            Vec::new()
        };
        if !ops.is_empty() {
            self.queue_decoration_tx(buf_id, ops, ctx);
        }
    }

    fn cancel_cmdline(&mut self, ctx: &mut PluginContext<'_>) {
        let was_search = self.mode == VimMode::Search;
        self.cmdline_input.clear();
        ctx.clear_overlay();
        let target = match self.mode {
            VimMode::Search => self.pre_search_mode,
            VimMode::Command => match self.cmdline_kind {
                CmdlineKind::Ex => VimMode::Normal,
                CmdlineKind::Expression { return_mode, .. } => {
                    if return_mode != VimMode::Insert {
                        self.clear_pending(ctx);
                    }
                    return_mode
                }
            },
            _ => VimMode::Normal,
        };
        self.cmdline_kind = CmdlineKind::Ex;
        self.transition_mode(target, ctx);
        if was_search && !self.hlsearch_active {
            self.clear_search_highlights(ctx);
        }
    }

    fn handle_cmdline_chord(
        &mut self,
        chord: &KeyChord,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        if is_escape_chord(chord) {
            self.cancel_cmdline(ctx);
            return PluginDispatch::Handled;
        }
        match chord.key {
            KeyCode::Backspace => {
                if self.cmdline_input.pop().is_none() {
                    self.cancel_cmdline(ctx);
                } else {
                    self.refresh_cmdline_overlay(ctx);
                }
                PluginDispatch::Handled
            }
            KeyCode::Enter => {
                let submitted = std::mem::take(&mut self.cmdline_input);
                ctx.clear_overlay();
                if self.mode == VimMode::Command {
                    match self.cmdline_kind {
                        CmdlineKind::Ex => {
                            self.cmdline_kind = CmdlineKind::Ex;
                            self.transition_mode(VimMode::Normal, ctx);
                            if !submitted.is_empty() {
                                self.registers.set_last_command(submitted.clone());
                            }
                            let parsed = ExCommand::parse(&submitted);
                            self.execute_ex_command(&parsed, ctx);
                        }
                        CmdlineKind::Expression {
                            return_mode,
                            insert_directly,
                        } => {
                            self.cmdline_kind = CmdlineKind::Ex;
                            self.transition_mode(return_mode, ctx);
                            self.submit_expression(&submitted, return_mode, insert_directly, ctx);
                        }
                    }
                } else {
                    let target_mode = self.pre_search_mode;
                    self.transition_mode(target_mode, ctx);
                    self.submit_search(&submitted, ctx);
                }
                PluginDispatch::Handled
            }
            KeyCode::Char(c)
                if !chord.modifiers.ctrl && !chord.modifiers.alt && !chord.modifiers.meta =>
            {
                self.cmdline_input.push(c);
                self.refresh_cmdline_overlay(ctx);
                PluginDispatch::Handled
            }
            _ => PluginDispatch::Handled,
        }
    }

    fn submit_search(&mut self, pattern: &str, ctx: &mut PluginContext<'_>) {
        if !pattern.is_empty() {
            self.registers.set_last_search(pattern.to_owned());
            self.last_search = Some(SearchQuery {
                pattern: pattern.to_owned(),
                direction: self.search_direction,
            });
        }
        self.run_search(self.search_direction, 1, ctx);
    }

    fn submit_expression(
        &mut self,
        raw_expr: &str,
        return_mode: VimMode,
        insert_directly: bool,
        ctx: &mut PluginContext<'_>,
    ) {
        let expr_source = if raw_expr.trim().is_empty() {
            match self.last_expr.as_deref() {
                Some(prev) => prev.to_owned(),
                None => {
                    if return_mode != VimMode::Insert {
                        self.clear_pending(ctx);
                    }
                    return;
                }
            }
        } else {
            raw_expr.to_owned()
        };

        let Some(snap) = ActiveSnapshot::capture(ctx) else {
            return;
        };
        match self.eval_vim_expr(&expr_source, &snap, ctx) {
            Ok(result) => {
                self.last_expr = Some(expr_source);
                self.registers.set_expression(result.clone());
                if insert_directly {
                    if !result.is_empty() {
                        let pos = clamp_insert_cursor(&snap.rope, snap.selection.head);
                        let next_pos = pos.saturating_add(result.len());
                        self.current_insert_text.push_str(&result);
                        self.queue_edit_tx(
                            snap.buf_id,
                            snap.view_id,
                            pos,
                            pos,
                            result,
                            Selection::cursor(next_pos),
                            self.ensure_visible(&snap.rope, snap.viewport, pos),
                            ctx,
                        );
                    }
                } else {
                    self.pending.register = Some('=');
                    self.sync_pending_spec(ctx);
                }
            }
            Err(err) => {
                if return_mode != VimMode::Insert {
                    self.clear_pending(ctx);
                }
                ctx.set_status_message(Some(format!("E15: {err}")));
            }
        }
    }

    fn eval_vim_expr(
        &self,
        raw: &str,
        snap: &ActiveSnapshot,
        ctx: &PluginContext<'_>,
    ) -> Result<String, String> {
        let cursor = clamp_byte_to_char_boundary(&snap.rope, snap.selection.head);
        let line_0 = snap.rope.byte_to_line(cursor);
        let (line_start, content_end, _) = line_bounds(&snap.rope, line_0);
        let active_path = ctx.active_buffer().map(|b| b.uri().path());
        let expr_ctx = ExprContext {
            registers: &self.registers,
            clipboard_text: ctx.clipboard_text(),
            active_path,
            cursor_line_1based: line_0.saturating_add(1),
            cursor_col_1based: cursor.saturating_sub(line_start).saturating_add(1),
            total_lines: snap.rope.len_lines().max(1),
            line_len_plus_1: content_end.saturating_sub(line_start).saturating_add(1),
        };
        eval_expression(raw, &expr_ctx)
    }

    fn run_search(
        &mut self,
        direction: SearchDirection,
        count: usize,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(snap) = ActiveSnapshot::capture(ctx) else {
            return;
        };
        self.run_search_from(snap.selection.head, direction, count, &snap, ctx);
    }

    fn run_search_from(
        &mut self,
        from_byte: usize,
        direction: SearchDirection,
        count: usize,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(query) = self.last_search.clone() else {
            ctx.set_status_message(Some("No previous search pattern".to_owned()));
            return;
        };
        let regex = match Regex::compile_with_smartcase(
            &query.pattern,
            self.options.ignorecase,
            self.options.smartcase,
        ) {
            Ok(r) => r,
            Err(err) => {
                ctx.set_status_message(Some(format!("Invalid pattern '{}': {err}", query.pattern)));
                return;
            }
        };

        let Some(m) = find_next_regex_match(&snap.rope, &regex, from_byte, direction, count)
        else {
            ctx.set_status_message(Some(format!("Pattern not found: {}", query.pattern)));
            return;
        };

        self.hlsearch_active = true;
        let prev_head = clamp_normal_cursor(&snap.rope, snap.selection.head);
        let target = clamp_normal_cursor(&snap.rope, m.start);
        if target != prev_head
            && let Some(buf) = ctx.workspace().buffer(snap.buf_id)
        {
            self.nav
                .record_jump(snap.view_id, buf.uri().clone(), prev_head);
        }
        let line = snap.rope.byte_to_line(target);
        let col = char_col_on_line(&snap.rope, line, target);
        let vp = self.ensure_visible(&snap.rope, snap.viewport, target);
        if self.mode == VimMode::VisualBlock
            && let Some(anchor) = self.block_anchor
        {
            let sel_set = project_block_selections(
                &snap.rope,
                anchor,
                target,
                Some(col),
                self.block_dollar,
            );
            self.queue_selections_tx(snap.buf_id, snap.view_id, sel_set, vp, ctx);
            return;
        }
        let new_sel = match self.mode {
            VimMode::Visual | VimMode::VisualLine => Selection {
                anchor: snap.selection.anchor,
                head: target,
                goal_column: Some(col),
            },
            _ => Selection {
                anchor: target,
                head: target,
                goal_column: Some(col),
            },
        };
        let dec_ops = ctx
            .workspace()
            .buffer(snap.buf_id)
            .map(|buf| {
                sync_search_decoration_ops(
                    buf,
                    &regex,
                    self.options.hlsearch,
                    &mut self.next_search_dec_id,
                )
            })
            .unwrap_or_default();

        let mut builder = Transaction::builder(snap.buf_id)
            .target_view(snap.view_id)
            .origin(self.origin())
            .record_undo(false)
            .set_selections(SelectionSet::single(new_sel));
        if let Some(vp) = vp {
            builder = builder.viewport(vp);
        }
        for op in dec_ops {
            builder = builder.decoration_op(op);
        }
        ctx.queue_transaction(builder.build());
    }

    fn search_word_under_cursor(
        &mut self,
        direction: SearchDirection,
        count: usize,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let head = clamp_normal_cursor(&snap.rope, snap.selection.head);
        let Some((word, word_start, _)) = word_under_or_after_cursor(&snap.rope, head) else {
            ctx.set_status_message(Some("E348: No string under cursor".to_owned()));
            return;
        };
        self.last_search = Some(SearchQuery {
            pattern: format!(r"\<{word}\>"),
            direction,
        });
        let from_byte = if head >= word_start { word_start } else { head };
        self.run_search_from(from_byte, direction, count, snap, ctx);
    }

    fn clear_search_highlights(&self, ctx: &mut PluginContext<'_>) {
        for buf_id in ctx.workspace().buffer_ids() {
            let Some(buf) = ctx.workspace().buffer(buf_id) else {
                continue;
            };
            let ops = clear_search_decoration_ops(buf);
            if !ops.is_empty() {
                self.queue_decoration_tx(buf_id, ops, ctx);
            }
        }
    }

    fn queue_decoration_tx(
        &self,
        buf_id: BufferId,
        ops: Vec<DecorationOp>,
        ctx: &mut PluginContext<'_>,
    ) {
        let mut builder = Transaction::builder(buf_id)
            .origin(self.origin())
            .record_undo(false);
        for op in ops {
            builder = builder.decoration_op(op);
        }
        ctx.queue_transaction(builder.build());
    }

    fn refresh_search_highlights_for_buffer(
        &mut self,
        buf_id: BufferId,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(query) = &self.last_search else {
            return;
        };
        let Ok(regex) = Regex::compile_with_smartcase(
            &query.pattern,
            self.options.ignorecase,
            self.options.smartcase,
        ) else {
            return;
        };
        let Some(buf) = ctx.workspace().buffer(buf_id) else {
            return;
        };
        let ops = sync_search_decoration_ops(
            buf,
            &regex,
            self.options.hlsearch && self.hlsearch_active,
            &mut self.next_search_dec_id,
        );
        if !ops.is_empty() {
            self.queue_decoration_tx(buf_id, ops, ctx);
        }
    }

    fn refresh_active_search_highlights(&mut self, ctx: &mut PluginContext<'_>) {
        let Some(buf_id) = ctx.active_buffer().map(Buffer::id) else {
            return;
        };
        self.refresh_search_highlights_for_buffer(buf_id, ctx);
    }

    fn execute_ex_command(&mut self, cmd: &ExCommand, ctx: &mut PluginContext<'_>) {
        match cmd {
            ExCommand::Noop => {}
            ExCommand::Write { path } => self.start_write_cas(path.as_deref(), false, ctx),
            ExCommand::WriteQuit { path } => self.start_write_cas(path.as_deref(), true, ctx),
            ExCommand::SaveAs { path } => self.start_write_cas(Some(path), false, ctx),
            ExCommand::Quit { force } => self.handle_quit(*force, ctx),
            ExCommand::Edit { path } => self.start_read_path(path, ctx),
            ExCommand::Enew { force } => self.handle_enew(*force, ctx),
            ExCommand::New { path } => {
                self.handle_split_new(SplitDirection::Horizontal, path.as_deref(), ctx);
            }
            ExCommand::Vnew { path } => {
                self.handle_split_new(SplitDirection::Vertical, path.as_deref(), ctx);
            }
            ExCommand::Split { direction, path } => {
                ctx.queue_view_action(ViewAction::Split {
                    target_view: None,
                    direction: *direction,
                    buffer_id: None,
                });
                if let Some(target_path) = path {
                    self.start_read_path(target_path, ctx);
                }
            }
            ExCommand::BufferNext { count } => {
                ctx.queue_view_action(ViewAction::CycleBuffer {
                    target_view: None,
                    delta: *count,
                });
                ctx.queue_replay_intents(vec![EditIntent::Command {
                    name: SYNC_ACTIVE_BUFFER_CMD.to_owned(),
                    args: Vec::new(),
                }]);
            }
            ExCommand::BufferPrev { count } => {
                ctx.queue_view_action(ViewAction::CycleBuffer {
                    target_view: None,
                    delta: -*count,
                });
                ctx.queue_replay_intents(vec![EditIntent::Command {
                    name: SYNC_ACTIVE_BUFFER_CMD.to_owned(),
                    args: Vec::new(),
                }]);
            }
            ExCommand::TabNew { path } => {
                ctx.queue_view_action(ViewAction::TabNew { buffer_id: None });
                if let Some(target_path) = path {
                    self.start_read_path(target_path, ctx);
                }
            }
            ExCommand::TabClose { force } => {
                self.handle_tab_close(*force, ctx);
            }
            ExCommand::TabNext { count } => {
                ctx.queue_view_action(ViewAction::TabNext { count: *count });
            }
            ExCommand::TabPrev { count } => {
                ctx.queue_view_action(ViewAction::TabPrev { count: *count });
            }
            ExCommand::TabOnly => {
                self.diff.on_tab_only(self.origin(), ctx);
                ctx.queue_view_action(ViewAction::TabOnly);
            }
            ExCommand::SetWrap(state) => {
                self.set_soft_wrap(*state, ctx);
            }
            ExCommand::SetSpell(state) => {
                self.spell.set_spell(*state, self.origin(), ctx);
                self.options.spell = self.spell.is_enabled();
            }
            ExCommand::QuickfixOpen => self.quickfix.open_list(false, ctx),
            ExCommand::QuickfixClose => self.quickfix.close_list(false, ctx),
            ExCommand::QuickfixNext { count } => {
                let delta = isize::try_from(*count).unwrap_or(1);
                self.quickfix.step(false, delta, ctx);
            }
            ExCommand::QuickfixPrev { count } => {
                let delta = isize::try_from(*count).unwrap_or(1);
                self.quickfix.step(false, -delta, ctx);
            }
            ExCommand::QuickfixList => self.quickfix.print_list(false, ctx),
            ExCommand::QuickfixJump { index } => self.quickfix.jump_one_based(false, *index, ctx),
            ExCommand::LoclistOpen => self.quickfix.open_list(true, ctx),
            ExCommand::LoclistClose => self.quickfix.close_list(true, ctx),
            ExCommand::LoclistNext { count } => {
                let delta = isize::try_from(*count).unwrap_or(1);
                self.quickfix.step(true, delta, ctx);
            }
            ExCommand::LoclistPrev { count } => {
                let delta = isize::try_from(*count).unwrap_or(1);
                self.quickfix.step(true, -delta, ctx);
            }
            ExCommand::LoclistList => self.quickfix.print_list(true, ctx),
            ExCommand::LoclistJump { index } => self.quickfix.jump_one_based(true, *index, ctx),
            ExCommand::Grep { pattern, local } => {
                self.quickfix
                    .run_grep(pattern, *local, self.workspace_root.as_ref(), ctx);
            }
            ExCommand::QuickfixExpr { expr, local } => {
                self.quickfix.run_expr(
                    expr.as_deref(),
                    *local,
                    self.workspace_root.as_ref(),
                    ctx,
                );
            }
            ExCommand::DiffThis => self.diff.diff_this(self.origin(), ctx),
            ExCommand::DiffOff { all } => self.diff.diff_off(*all, self.origin(), ctx),
            ExCommand::DiffSplit { path, direction } => {
                self.diff.diff_split(
                    path.as_deref(),
                    *direction,
                    self.workspace_root.as_ref(),
                    self.origin(),
                    ctx,
                );
            }
            ExCommand::DiffGet => self.diff.apply_hunk(true, self.origin(), ctx),
            ExCommand::DiffPut => self.diff.apply_hunk(false, self.origin(), ctx),
            ExCommand::DiffUpdate => self.diff.refresh_diff(self.origin(), ctx),
            ExCommand::SetOptions(ops) => {
                let prev_wrap = self.options.wrap;
                let prev_hls = self.options.hlsearch;
                let prev_spell = self.options.spell;
                let prev_scrolloff = self.options.scrolloff;
                let prev_relativenumber = self.options.relativenumber;
                match self.options.apply_set_ops(ops) {
                    Ok(msg) => {
                        if self.options.wrap != prev_wrap {
                            self.set_soft_wrap(Some(self.options.wrap), ctx);
                        }
                        if self.options.hlsearch != prev_hls {
                            if self.options.hlsearch {
                                self.refresh_active_search_highlights(ctx);
                            } else {
                                self.clear_search_highlights(ctx);
                            }
                        }
                        if self.options.spell != prev_spell {
                            self.spell.set_spell(Some(self.options.spell), self.origin(), ctx);
                            self.options.spell = self.spell.is_enabled();
                        }
                        let scrolloff_changed = self.options.scrolloff != prev_scrolloff;
                        let rnu_changed = self.options.relativenumber != prev_relativenumber;
                        if scrolloff_changed || rnu_changed {
                            ctx.queue_view_action(ViewAction::UpdateViewportOptions {
                                target_view: None,
                                soft_wrap: None,
                                scrolloff: scrolloff_changed.then_some(self.options.scrolloff),
                                relativenumber: rnu_changed.then_some(self.options.relativenumber),
                            });
                        }
                        if scrolloff_changed
                            && let Some(snap) = ActiveSnapshot::capture(ctx)
                            && let Some(vp) =
                                self.ensure_visible(&snap.rope, snap.viewport, snap.selection.head)
                        {
                            let tx = Transaction::builder(snap.buf_id)
                                .target_view(snap.view_id)
                                .origin(self.origin())
                                .record_undo(false)
                                .viewport(vp)
                                .build();
                            ctx.queue_transaction(tx);
                        }
                        ctx.set_status_message(Some(msg));
                    }
                    Err(err) => ctx.set_status_message(Some(err)),
                }
            }
            ExCommand::NoHlSearch => {
                self.hlsearch_active = false;
                self.clear_search_highlights(ctx);
            }
            ExCommand::GotoLine(range) => self.exec_goto_line(range, ctx),
            ExCommand::Substitute {
                range,
                pattern,
                replacement,
                flags,
            } => self.exec_substitute(range.as_ref(), pattern, replacement, *flags, ctx),
            ExCommand::RepeatSubstitute { range } => {
                if let Some(prev) = self.last_substitute.clone() {
                    self.exec_substitute(
                        range.as_ref(),
                        &prev.pattern,
                        &prev.replacement,
                        prev.flags,
                        ctx,
                    );
                } else {
                    ctx.set_status_message(Some("E33: No previous substitute regular expression".to_owned()));
                }
            }
            ExCommand::Global {
                range,
                invert,
                pattern,
                command,
            } => self.exec_global(range.as_ref(), *invert, pattern, command, ctx),
            ExCommand::Normal { range, keys } => {
                self.exec_normal(range.as_ref(), keys, ctx);
            }
            ExCommand::Exec { range, command } => {
                self.start_exec_command(range.as_ref(), command, ctx);
            }
            ExCommand::DeleteLines { range, register } => {
                self.exec_delete_lines(range.as_ref(), *register, ctx);
            }
            ExCommand::YankLines { range, register } => {
                self.exec_yank_lines(range.as_ref(), *register, ctx);
            }
            ExCommand::Fold { range } => {
                self.exec_ex_fold(range.as_ref(), ctx);
            }
            ExCommand::FoldOpen => {
                if let Some(snap) = ActiveSnapshot::capture(ctx) {
                    self.open_fold_at_cursor(&snap, ctx);
                }
            }
            ExCommand::FoldClose => {
                if let Some(snap) = ActiveSnapshot::capture(ctx) {
                    self.close_fold_at_cursor(&snap, ctx);
                }
            }
            ExCommand::Explore => {
                ctx.queue_command("file_browser.open", Vec::new());
            }
            ExCommand::Settings => {
                ctx.queue_command("settings.open", Vec::new());
            }
            ExCommand::Commands => {
                ctx.queue_command("palette.open", Vec::new());
            }
            ExCommand::Colorscheme(Some(name)) => {
                ctx.queue_command("colorscheme.set", vec![name.clone()]);
            }
            ExCommand::Colorscheme(None) => {
                ctx.queue_command("colorscheme.list", Vec::new());
            }
            ExCommand::ParseError(err) => {
                ctx.set_status_message(Some(err.clone()));
            }
            ExCommand::Unknown(raw) => {
                ctx.set_status_message(Some(format!("E492: Not an editor command: {raw}")));
            }
        }
    }

    fn resolve_range_for_snap(
        &self,
        range: Option<&ExRange>,
        default_whole_file: bool,
        snap: &ActiveSnapshot,
        ctx: &PluginContext<'_>,
    ) -> Result<(usize, usize), String> {
        let cur_line = snap.rope.byte_to_line(clamp_normal_cursor(&snap.rope, snap.selection.head));
        let visual_lines = self.nav.visual_bounds(snap.buf_id).map(|(s, e)| {
            let l1 = snap.rope.byte_to_line(s.min(snap.rope.len_bytes()));
            let l2 = snap.rope.byte_to_line(e.min(snap.rope.len_bytes()));
            (l1.min(l2), l1.max(l2))
        });
        let active_uri = ctx.workspace().buffer(snap.buf_id).map(|b| b.uri().clone());
        let last_pat = self.last_search.as_ref().map(|q| q.pattern.as_str());

        if let Some(r) = range {
            resolve_ex_range(
                r,
                &snap.rope,
                cur_line,
                visual_lines,
                |ch| {
                    active_uri
                        .as_ref()
                        .and_then(|uri| self.nav.mark_byte_in_buffer(snap.buf_id, uri, snap.view_id, ch))
                },
                last_pat,
                self.options.ignorecase,
                self.options.smartcase,
            )
        } else if default_whole_file {
            let last = effective_line_count(&snap.rope).saturating_sub(1);
            Ok((0, last))
        } else {
            let safe_cur = cur_line.min(effective_line_count(&snap.rope).saturating_sub(1));
            Ok((safe_cur, safe_cur))
        }
    }

    fn exec_goto_line(&mut self, range: &ExRange, ctx: &mut PluginContext<'_>) {
        let Some(snap) = ActiveSnapshot::capture(ctx) else {
            return;
        };
        let (_, end_line) = match self.resolve_range_for_snap(Some(range), false, &snap, ctx) {
            Ok(bounds) => bounds,
            Err(err) => {
                ctx.set_status_message(Some(err));
                return;
            }
        };
        let prev_head = clamp_normal_cursor(&snap.rope, snap.selection.head);
        let cursor = line_jump_cursor(&snap.rope, end_line);
        if cursor != prev_head
            && let Some(buf) = ctx.workspace().buffer(snap.buf_id)
        {
            self.nav
                .record_jump(snap.view_id, buf.uri().clone(), prev_head);
        }
        let vp = self.ensure_visible(&snap.rope, snap.viewport, cursor);
        self.queue_cursor_tx(snap.buf_id, snap.view_id, Selection::cursor(cursor), vp, ctx);
    }

    fn exec_delete_lines(
        &mut self,
        range: Option<&ExRange>,
        reg: Option<char>,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(snap) = ActiveSnapshot::capture(ctx) else {
            return;
        };
        let (lo, hi) = match self.resolve_range_for_snap(range, false, &snap, ctx) {
            Ok(bounds) => bounds,
            Err(err) => {
                ctx.set_status_message(Some(err));
                return;
            }
        };
        self.apply_line_range_operator(Operator::Delete, lo, hi, reg, 1, &snap, ctx);
    }

    fn exec_yank_lines(
        &mut self,
        range: Option<&ExRange>,
        reg: Option<char>,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(snap) = ActiveSnapshot::capture(ctx) else {
            return;
        };
        let (lo, hi) = match self.resolve_range_for_snap(range, false, &snap, ctx) {
            Ok(bounds) => bounds,
            Err(err) => {
                ctx.set_status_message(Some(err));
                return;
            }
        };
        self.apply_line_range_operator(Operator::Yank, lo, hi, reg, 1, &snap, ctx);
    }

    fn exec_substitute(
        &mut self,
        range: Option<&ExRange>,
        pattern: &str,
        replacement: &str,
        flags: SubstituteFlags,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(snap) = ActiveSnapshot::capture(ctx) else {
            return;
        };
        let (lo, hi) = match self.resolve_range_for_snap(range, false, &snap, ctx) {
            Ok(bounds) => bounds,
            Err(err) => {
                ctx.set_status_message(Some(err));
                return;
            }
        };
        let effective_pat = if pattern.is_empty() {
            match &self.last_search {
                Some(q) => q.pattern.clone(),
                None => {
                    ctx.set_status_message(Some("E35: No previous regular expression".to_owned()));
                    return;
                }
            }
        } else {
            pattern.to_owned()
        };

        let (ic, scs) = match flags.ignore_case {
            Some(true) => (true, false),
            Some(false) => (false, false),
            None => (self.options.ignorecase, self.options.smartcase),
        };
        let regex = match Regex::compile_with_smartcase(&effective_pat, ic, scs) {
            Ok(r) => r,
            Err(err) => {
                ctx.set_status_message(Some(format!("Invalid pattern '{effective_pat}': {err}")));
                return;
            }
        };

        self.last_substitute = Some(LastSubstitute {
            pattern: effective_pat.clone(),
            replacement: replacement.to_owned(),
            flags,
        });
        if !pattern.is_empty() {
            self.last_search = Some(SearchQuery {
                pattern: effective_pat.clone(),
                direction: SearchDirection::Forward,
            });
        }

        let lines: Vec<usize> = (lo..=hi).collect();
        let outcome = compute_substitute(&snap.rope, &lines, &regex, replacement, flags);
        if outcome.num_subs == 0 {
            ctx.set_status_message(Some(format!("E486: Pattern not found: {effective_pat}")));
            return;
        }
        if flags.count_only {
            ctx.set_status_message(Some(format!(
                "{} matches on {} lines",
                outcome.num_subs, outcome.num_lines
            )));
            return;
        }

        let cursor_pos = post_commit_line_cursor(&snap.rope, &outcome.changes, hi);
        let tx = build_atomic_edit_tx(
            snap.buf_id,
            snap.view_id,
            self.origin(),
            outcome.changes,
            cursor_pos,
        );
        ctx.queue_transaction(tx);
        ctx.set_status_message(Some(format!(
            "{} substitution(s) on {} line(s)",
            outcome.num_subs, outcome.num_lines
        )));
    }

    fn exec_global(
        &mut self,
        range: Option<&ExRange>,
        invert: bool,
        pattern: &str,
        command: &str,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(snap) = ActiveSnapshot::capture(ctx) else {
            return;
        };
        let (lo, hi) = match self.resolve_range_for_snap(range, true, &snap, ctx) {
            Ok(bounds) => bounds,
            Err(err) => {
                ctx.set_status_message(Some(err));
                return;
            }
        };
        let effective_pat = if pattern.is_empty() {
            match &self.last_search {
                Some(q) => q.pattern.clone(),
                None => {
                    ctx.set_status_message(Some("E35: No previous regular expression".to_owned()));
                    return;
                }
            }
        } else {
            pattern.to_owned()
        };

        let regex = match Regex::compile_with_smartcase(
            &effective_pat,
            self.options.ignorecase,
            self.options.smartcase,
        ) {
            Ok(r) => r,
            Err(err) => {
                ctx.set_status_message(Some(format!("Invalid pattern '{effective_pat}': {err}")));
                return;
            }
        };

        let matched = matching_lines_in_range(&snap.rope, lo, hi, &regex, invert);
        if matched.is_empty() {
            ctx.set_status_message(Some(format!("Pattern not found: {effective_pat}")));
            return;
        }

        let sub_cmd = ExCommand::parse(command);
        match sub_cmd {
            ExCommand::DeleteLines { register, .. } => {
                let del = compute_delete_lines(&snap.rope, &matched);
                self.record_yank_or_delete(false, register, del.yanked, RegisterKind::Linewise, ctx);
                if !del.changes.is_empty() {
                    let tx = build_atomic_edit_tx(
                        snap.buf_id,
                        snap.view_id,
                        self.origin(),
                        del.changes,
                        del.cursor_hint,
                    );
                    ctx.queue_transaction(tx);
                }
            }
            ExCommand::YankLines { register, .. } => {
                let yanked = collect_yank_lines(&snap.rope, &matched);
                self.record_yank_or_delete(true, register, yanked, RegisterKind::Linewise, ctx);
                ctx.set_status_message(Some(format!("Yanked {} line(s)", matched.len())));
            }
            ExCommand::Substitute {
                pattern: sp,
                replacement,
                flags,
                ..
            } => {
                let sp_eff = if sp.is_empty() {
                    effective_pat
                } else {
                    sp
                };
                let (ic, scs) = match flags.ignore_case {
                    Some(true) => (true, false),
                    Some(false) => (false, false),
                    None => (self.options.ignorecase, self.options.smartcase),
                };
                let sub_re = match Regex::compile_with_smartcase(&sp_eff, ic, scs) {
                    Ok(r) => r,
                    Err(err) => {
                        ctx.set_status_message(Some(format!("Invalid pattern '{sp_eff}': {err}")));
                        return;
                    }
                };
                let out = compute_substitute(&snap.rope, &matched, &sub_re, &replacement, flags);
                if !out.changes.is_empty() {
                    let last_l = matched.last().copied().unwrap_or(lo);
                    let cursor = post_commit_line_cursor(&snap.rope, &out.changes, last_l);
                    let tx = build_atomic_edit_tx(
                        snap.buf_id,
                        snap.view_id,
                        self.origin(),
                        out.changes,
                        cursor,
                    );
                    ctx.queue_transaction(tx);
                }
            }
            ExCommand::Normal { keys, range: _ } => {
                let out = execute_normal_on_lines(
                    &snap.rope,
                    &matched,
                    &keys,
                    &self.options,
                    &self.registers,
                );
                if let Some(change) = out.change {
                    let tx = build_atomic_edit_tx(
                        snap.buf_id,
                        snap.view_id,
                        self.origin(),
                        vec![change],
                        out.cursor,
                    );
                    ctx.queue_transaction(tx);
                }
            }
            _ => {
                ctx.set_status_message(Some(format!("{} line(s) matched", matched.len())));
            }
        }
    }

    fn exec_normal(&self, range: Option<&ExRange>, keys: &str, ctx: &mut PluginContext<'_>) {
        let Some(snap) = ActiveSnapshot::capture(ctx) else {
            return;
        };
        let (lo, hi) = match self.resolve_range_for_snap(range, false, &snap, ctx) {
            Ok(bounds) => bounds,
            Err(err) => {
                ctx.set_status_message(Some(err));
                return;
            }
        };
        let lines: Vec<usize> = (lo..=hi).collect();
        let out = execute_normal_on_lines(
            &snap.rope,
            &lines,
            keys,
            &self.options,
            &self.registers,
        );
        if let Some(change) = out.change {
            let tx = build_atomic_edit_tx(
                snap.buf_id,
                snap.view_id,
                self.origin(),
                vec![change],
                out.cursor,
            );
            ctx.queue_transaction(tx);
        } else {
            self.queue_cursor_tx(
                snap.buf_id,
                snap.view_id,
                Selection::cursor(out.cursor),
                None,
                ctx,
            );
        }
    }

    fn start_exec_command(
        &mut self,
        range: Option<&ExRange>,
        command: &str,
        ctx: &mut PluginContext<'_>,
    ) {
        let cwd = self.workspace_root.clone().filter(Uri::is_file);
        if let Some(r) = range {
            let Some(snap) = ActiveSnapshot::capture(ctx) else {
                return;
            };
            let (lo, hi) = match self.resolve_range_for_snap(Some(r), false, &snap, ctx) {
                Ok(bounds) => bounds,
                Err(err) => {
                    ctx.set_status_message(Some(err));
                    return;
                }
            };
            let span_start = line_bounds(&snap.rope, lo).0;
            let (_, hi_content_end, hi_full_end) = line_bounds(&snap.rope, hi);
            let span_end = hi_full_end;
            let had_trailing_nl = hi_full_end > hi_content_end;
            let input = snap
                .rope
                .get_byte_slice(span_start..span_end)
                .map_or_else(String::new, |s| s.to_string());
            if input.contains('\0') {
                ctx.set_status_message(Some("Cannot filter range containing NUL bytes".to_owned()));
                return;
            }
            let Some(base_rev) = ctx
                .workspace()
                .buffer(snap.buf_id)
                .map(Buffer::revision)
            else {
                return;
            };
            let shell_cmd = build_filter_shell_cmd(&input, command);
            let request_id = ctx.send_system_request(SystemRequest::Exec {
                command: "sh".to_owned(),
                args: vec!["-c".to_owned(), shell_cmd],
                cwd,
            });
            self.pending_execs.push(PendingExec {
                request_id,
                filter_range: Some(FilterRange {
                    buf_id: snap.buf_id,
                    view_id: snap.view_id,
                    base_rev,
                    orig_start: span_start,
                    orig_end: span_end,
                    start_byte: span_start,
                    end_byte: span_end,
                    had_trailing_nl,
                    stale: false,
                }),
                stdout: String::new(),
                stderr: String::new(),
            });
        } else {
            let request_id = ctx.send_system_request(SystemRequest::Exec {
                command: "sh".to_owned(),
                args: vec!["-c".to_owned(), command.to_owned()],
                cwd,
            });
            self.pending_execs.push(PendingExec {
                request_id,
                filter_range: None,
                stdout: String::new(),
                stderr: String::new(),
            });
        }
    }

    fn next_untitled_uri(&mut self, ws: &Workspace) -> Option<Uri> {
        loop {
            let n = self.untitled_counter;
            self.untitled_counter = self.untitled_counter.saturating_add(1);
            let uri = Uri::mem(&format!("untitled-{n}")).ok()?;
            if ws.buffer_id_for_uri(&uri).is_none() {
                return Some(uri);
            }
        }
    }

    fn handle_enew(&mut self, force: bool, ctx: &mut PluginContext<'_>) {
        if !force
            && let Some(view) = ctx.active_view()
            && let Some(buf) = ctx.workspace().buffer(view.buffer_id)
            && buf.is_dirty()
            && !another_view_displays_buffer(ctx.workspace(), view.id, buf.id())
        {
            ctx.set_status_message(Some(
                "E37: No write since last change (add ! to override)".to_owned(),
            ));
            return;
        }
        let Some(uri) = self.next_untitled_uri(ctx.workspace()) else {
            return;
        };
        ctx.queue_view_action(ViewAction::Open {
            uri,
            text: String::new(),
            base_revision: None,
            language_id: None,
        });
        ctx.set_status_message(Some("New buffer".to_owned()));
    }

    fn handle_split_new(
        &mut self,
        direction: SplitDirection,
        path: Option<&str>,
        ctx: &mut PluginContext<'_>,
    ) {
        if let Some(target_path) = path {
            ctx.queue_view_action(ViewAction::Split {
                target_view: None,
                direction,
                buffer_id: None,
            });
            self.start_read_path(target_path, ctx);
        } else {
            let Some(uri) = self.next_untitled_uri(ctx.workspace()) else {
                return;
            };
            ctx.queue_view_action(ViewAction::OpenInSplit {
                direction,
                uri,
                text: String::new(),
                base_revision: None,
                language_id: None,
            });
            ctx.set_status_message(Some("New buffer".to_owned()));
        }
    }

    fn start_write_cas(
        &mut self,
        target_path: Option<&str>,
        close_on_ok: bool,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(view) = ctx.active_view() else {
            return;
        };
        let Some(buf) = ctx.workspace().buffer(view.buffer_id) else {
            return;
        };
        let (target_uri, expected_base) = match target_path {
            None => {
                if buf.uri().is_mem() {
                    ctx.set_status_message(Some("E32: No file name (use :w <path>)".to_owned()));
                    return;
                }
                (buf.uri().clone(), buf.base_revision().cloned())
            }
            Some(raw) => {
                let resolved = match resolve_path_to_uri(
                    raw,
                    Some(buf.uri()),
                    self.workspace_root.as_ref(),
                ) {
                    Ok(uri) => uri,
                    Err(err) => {
                        ctx.set_status_message(Some(format!("Invalid path '{raw}': {err}")));
                        return;
                    }
                };
                if resolved.is_mem() {
                    ctx.set_status_message(Some("E32: No file name (use :w <path>)".to_owned()));
                    return;
                }
                if resolved != *buf.uri()
                    && ctx.workspace().buffer_id_for_uri(&resolved).is_some()
                {
                    ctx.set_status_message(Some(format!(
                        "E139: File is loaded in another buffer: {}",
                        resolved.path()
                    )));
                    return;
                }
                let base = if resolved == *buf.uri() {
                    buf.base_revision().cloned()
                } else {
                    None
                };
                (resolved, base)
            }
        };
        let buffer_id = buf.id();
        let view_id = view.id;
        let content = buf.text();
        let request_id = ctx.send_system_request(SystemRequest::WriteCas {
            uri: target_uri.clone(),
            expected_base,
            content,
        });
        self.pending_writes.push(PendingWrite {
            request_id,
            buffer_id,
            view_id: Some(view_id),
            target_uri,
            close_on_ok,
        });
    }

    fn handle_quit(&self, force: bool, ctx: &mut PluginContext<'_>) {
        let Some(view) = ctx.active_view() else {
            return;
        };
        let Some(buf) = ctx.workspace().buffer(view.buffer_id) else {
            return;
        };
        let view_id = view.id;
        let buf_id = buf.id();
        if !force
            && buf.is_dirty()
            && !another_view_displays_buffer(ctx.workspace(), view_id, buf_id)
        {
            ctx.set_status_message(Some(
                "E37: No write since last change (add ! to override)".to_owned(),
            ));
            return;
        }
        if workspace_view_count(ctx.workspace()) <= 1 {
            ctx.set_status_message(Some("Already at last view".to_owned()));
            return;
        }
        ctx.queue_view_action(ViewAction::Close(view_id));
    }

    fn handle_tab_close(&self, force: bool, ctx: &mut PluginContext<'_>) {
        let ws = ctx.workspace();
        if ws.tabs().len() <= 1 {
            ctx.set_status_message(Some("Already at last tab".to_owned()));
            return;
        }
        if !force && active_tab_has_exclusive_dirty_buffer(ws) {
            ctx.set_status_message(Some(
                "E37: No write since last change (add ! to override)".to_owned(),
            ));
            return;
        }
        ctx.queue_view_action(ViewAction::TabClose { tab_id: None });
    }

    fn start_read_path(&mut self, raw_path: &str, ctx: &mut PluginContext<'_>) {
        let active_uri = ctx.active_buffer().map(Buffer::uri);
        let uri = match resolve_path_to_uri(raw_path, active_uri, self.workspace_root.as_ref()) {
            Ok(uri) => uri,
            Err(err) => {
                ctx.set_status_message(Some(format!("Invalid path '{raw_path}': {err}")));
                return;
            }
        };
        let record_jump_from = ActiveSnapshot::capture(ctx).and_then(|snap| {
            ctx.workspace().buffer(snap.buf_id).map(|buf| {
                (
                    snap.view_id,
                    buf.uri().clone(),
                    clamp_normal_cursor(&snap.rope, snap.selection.head),
                )
            })
        });
        let request_id = ctx.send_system_request(SystemRequest::Read { uri: uri.clone() });
        self.pending_reads.push(PendingRead {
            request_id,
            uri,
            jump_after: None,
            record_jump_from,
        });
    }

    fn begin_insert_session(&mut self) {
        self.current_insert_text.clear();
        self.insert_pending_register = false;
    }

    fn finish_insert_session(&mut self) {
        self.insert_pending_register = false;
        if !self.current_insert_text.is_empty() {
            let text = std::mem::take(&mut self.current_insert_text);
            self.registers.set_last_insert(text);
        }
    }

    fn finish_insert_or_replace_on_escape(
        &mut self,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let rope = &snap.rope;
        let head = clamp_insert_cursor(rope, snap.selection.head);
        if self.mode == VimMode::Insert {
            self.nav.set_last_insert(snap.buf_id, head);
            self.nav.reset_insert_change();
        }
        let session = self.repeat.take_session();
        self.finish_insert_session();
        self.transition_mode(VimMode::Normal, ctx);

        if let Some(session) = session {
            let extra = session.initial_count.saturating_sub(1);
            let mut extra_change: Option<(TextChange, usize)> = None;

            if extra > 0 {
                if session.is_replace && !session.typed.is_empty() {
                    let payload = session.typed.repeat(extra);
                    let (change, next_pos, _) = plan_replace_text_step(rope, head, &payload);
                    let last_len = payload.chars().next_back().map_or(0, char::len_utf8);
                    let cursor_after = if payload.ends_with('\n') {
                        next_pos
                    } else {
                        next_pos.saturating_sub(last_len)
                    };
                    extra_change = Some((change, cursor_after));
                } else if matches!(
                    session.entry,
                    InsertEntryKind::Insert
                        | InsertEntryKind::InsertFirstNonBlank
                        | InsertEntryKind::Append
                        | InsertEntryKind::AppendEnd
                        | InsertEntryKind::OpenBelow
                        | InsertEntryKind::OpenAbove
                ) {
                    let unit = if matches!(
                        session.entry,
                        InsertEntryKind::OpenBelow | InsertEntryKind::OpenAbove
                    ) {
                        format!("\n{}", session.typed)
                    } else {
                        session.typed.clone()
                    };
                    if !unit.is_empty() {
                        let payload = unit.repeat(extra);
                        let next_pos = head.saturating_add(payload.len());
                        let last_len = payload.chars().next_back().map_or(0, char::len_utf8);
                        let cursor_after = if payload.ends_with('\n') {
                            next_pos
                        } else {
                            next_pos.saturating_sub(last_len)
                        };
                        extra_change = Some((TextChange::new(head, head, payload), cursor_after));
                    }
                }
            }

            if session.is_replace {
                self.repeat.record(RepeatableEdit::Replace {
                    count: session.initial_count,
                    text: session.typed,
                });
            } else {
                self.repeat.record(RepeatableEdit::Insert {
                    entry: session.entry,
                    count: session.initial_count,
                    text: session.typed,
                });
            }

            if let Some((change, target)) = extra_change {
                self.queue_changes_tx(
                    snap.buf_id,
                    snap.view_id,
                    vec![change],
                    Selection::cursor(target),
                    None,
                    ctx,
                );
                return;
            }
        }

        self.queue_step_back_normal_cursor(rope, head, snap, ctx);
    }

    fn queue_step_back_normal_cursor(
        &self,
        rope: &Rope,
        head: usize,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let line = rope.byte_to_line(head);
        let (line_start, _, _) = line_bounds(rope, line);
        let stepped = if head > line_start {
            prev_char_byte(rope, head)
        } else {
            head
        };
        let target = clamp_normal_cursor(rope, stepped);
        self.queue_cursor_tx(
            snap.buf_id,
            snap.view_id,
            Selection::cursor(target),
            self.ensure_visible(rope, snap.viewport, target),
            ctx,
        );
    }

    fn handle_insert_or_replace_intent(
        &mut self,
        intent: &EditIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        let Some(snap) = ActiveSnapshot::capture(ctx) else {
            return PluginDispatch::Pass;
        };
        let is_replace = self.mode == VimMode::Replace;
        let rope = &snap.rope;
        let sel = snap.selection;

        match intent {
            EditIntent::KeyChord(chord) => {
                if !self.macros.is_replaying() {
                    self.macros.record_chord(chord.clone());
                }
                if self.insert_pending_register {
                    self.insert_pending_register = false;
                    if is_escape_chord(chord) {
                        return PluginDispatch::Handled;
                    }
                    if let KeyCode::Char(c) = chord.key
                        && !chord.modifiers.ctrl
                        && !chord.modifiers.alt
                        && !chord.modifiers.meta
                    {
                        if c == '=' {
                            self.cmdline_input.clear();
                            self.cmdline_kind = CmdlineKind::Expression {
                                return_mode: VimMode::Insert,
                                insert_directly: true,
                            };
                            self.transition_mode(VimMode::Command, ctx);
                            self.open_cmdline_overlay("=", "Expression", ctx);
                            return PluginDispatch::Handled;
                        }
                        if RegisterStore::is_valid_register(c)
                            && let Some(entry) = self.resolve_register(Some(c), ctx)
                            && !entry.text.is_empty()
                        {
                            let pos = clamp_insert_cursor(rope, sel.head);
                            let next_pos = pos.saturating_add(entry.text.len());
                            self.current_insert_text.push_str(&entry.text);
                            self.queue_edit_tx(
                                snap.buf_id,
                                snap.view_id,
                                pos,
                                pos,
                                entry.text,
                                Selection::cursor(next_pos),
                                self.ensure_visible(rope, snap.viewport, pos),
                                ctx,
                            );
                        }
                    }
                    return PluginDispatch::Handled;
                }
                if is_escape_chord(chord) {
                    if !is_replace
                        && let Some(session) = self.block_insert.take()
                    {
                        self.repeat.clear_session();
                        self.finish_insert_session();
                        self.complete_block_insert(&session, &snap, ctx);
                        return PluginDispatch::Handled;
                    }
                    self.finish_insert_or_replace_on_escape(&snap, ctx);
                    return PluginDispatch::Handled;
                }
                if chord.modifiers.ctrl
                    && !chord.modifiers.alt
                    && !chord.modifiers.meta
                    && !chord.modifiers.shift
                    && matches!(chord.key, KeyCode::Char('r' | 'R'))
                {
                    self.insert_pending_register = true;
                    return PluginDispatch::Pending;
                }
                if chord.modifiers.ctrl || chord.modifiers.alt || chord.modifiers.meta {
                    return PluginDispatch::Pass;
                }
                match chord.key {
                    KeyCode::Char(c) => {
                        if is_replace {
                            let (change, next_pos, overwritten) =
                                plan_replace_char_step(rope, sel.head, c);
                            if let Some(session) = &mut self.repeat.active_session {
                                session.push_replace_char(c, overwritten);
                            }
                            self.queue_changes_tx(
                                snap.buf_id,
                                snap.view_id,
                                vec![change],
                                Selection::cursor(next_pos),
                                self.ensure_visible(rope, snap.viewport, sel.head),
                                ctx,
                            );
                        } else {
                            let pos = clamp_insert_cursor(rope, sel.head);
                            let s = c.to_string();
                            let next_pos = pos.saturating_add(s.len());
                            self.current_insert_text.push(c);
                            if let Some(session) = &mut self.repeat.active_session {
                                session.push_insert_char(c);
                            }
                            self.queue_edit_tx(
                                snap.buf_id,
                                snap.view_id,
                                pos,
                                pos,
                                s,
                                Selection::cursor(next_pos),
                                self.ensure_visible(rope, snap.viewport, pos),
                                ctx,
                            );
                        }
                        PluginDispatch::Handled
                    }
                    KeyCode::Enter => {
                        let pos = clamp_insert_cursor(rope, sel.head);
                        if let Some(session) = &mut self.repeat.active_session {
                            if is_replace {
                                session.push_replace_char('\n', None);
                            } else {
                                session.push_insert_char('\n');
                            }
                        }
                        if !is_replace {
                            self.current_insert_text.push('\n');
                        }
                        self.queue_edit_tx(
                            snap.buf_id,
                            snap.view_id,
                            pos,
                            pos,
                            "\n".to_owned(),
                            Selection::cursor(pos.saturating_add(1)),
                            None,
                            ctx,
                        );
                        PluginDispatch::Handled
                    }
                    KeyCode::Tab => {
                        if is_replace {
                            let (change, next_pos, overwritten) =
                                plan_replace_char_step(rope, sel.head, '\t');
                            if let Some(session) = &mut self.repeat.active_session {
                                session.push_replace_char('\t', overwritten);
                            }
                            self.queue_changes_tx(
                                snap.buf_id,
                                snap.view_id,
                                vec![change],
                                Selection::cursor(next_pos),
                                None,
                                ctx,
                            );
                        } else {
                            let pos = clamp_insert_cursor(rope, sel.head);
                            let inserted = if self.options.expandtab {
                                " ".repeat(self.options.tabstop)
                            } else {
                                "\t".to_owned()
                            };
                            self.current_insert_text.push_str(&inserted);
                            if let Some(session) = &mut self.repeat.active_session {
                                session.push_insert_str(&inserted);
                            }
                            let next_pos = pos.saturating_add(inserted.len());
                            self.queue_edit_tx(
                                snap.buf_id,
                                snap.view_id,
                                pos,
                                pos,
                                inserted,
                                Selection::cursor(next_pos),
                                None,
                                ctx,
                            );
                        }
                        PluginDispatch::Handled
                    }
                    KeyCode::Backspace => {
                        let pos = clamp_byte_to_char_boundary(rope, sel.head);
                        if is_replace {
                            let step = self
                                .repeat
                                .active_session
                                .as_mut()
                                .and_then(ActiveInsertSession::pop_replace_step);
                            if pos > 0 {
                                let prev = prev_char_byte(rope, pos);
                                match step {
                                    Some(Some(old_ch)) => {
                                        self.queue_edit_tx(
                                            snap.buf_id,
                                            snap.view_id,
                                            prev,
                                            pos,
                                            old_ch.to_string(),
                                            Selection::cursor(prev),
                                            None,
                                            ctx,
                                        );
                                    }
                                    Some(None) => {
                                        self.queue_edit_tx(
                                            snap.buf_id,
                                            snap.view_id,
                                            prev,
                                            pos,
                                            String::new(),
                                            Selection::cursor(prev),
                                            None,
                                            ctx,
                                        );
                                    }
                                    None => {
                                        self.queue_cursor_tx(
                                            snap.buf_id,
                                            snap.view_id,
                                            Selection::cursor(prev),
                                            None,
                                            ctx,
                                        );
                                    }
                                }
                            }
                        } else if pos > 0 {
                            self.current_insert_text.pop();
                            if let Some(session) = &mut self.repeat.active_session {
                                session.pop_insert_char();
                            }
                            let prev = prev_char_byte(rope, pos);
                            self.queue_edit_tx(
                                snap.buf_id,
                                snap.view_id,
                                prev,
                                pos,
                                String::new(),
                                Selection::cursor(prev),
                                None,
                                ctx,
                            );
                        }
                        PluginDispatch::Handled
                    }
                    KeyCode::Delete => {
                        if let Some(session) = &mut self.repeat.active_session {
                            session.reset_on_cursor_move();
                        }
                        let pos = clamp_byte_to_char_boundary(rope, sel.head);
                        if pos < rope.len_bytes() {
                            let next = next_char_byte(rope, pos);
                            self.queue_edit_tx(
                                snap.buf_id,
                                snap.view_id,
                                pos,
                                next,
                                String::new(),
                                Selection::cursor(pos),
                                None,
                                ctx,
                            );
                        }
                        PluginDispatch::Handled
                    }
                    KeyCode::Left => {
                        if let Some(session) = &mut self.repeat.active_session {
                            session.reset_on_cursor_move();
                        }
                        self.nav.reset_insert_change();
                        let pos = prev_char_byte(rope, sel.head);
                        let line = rope.byte_to_line(pos);
                        let col = char_col_on_line(rope, line, pos);
                        self.queue_cursor_tx(
                            snap.buf_id,
                            snap.view_id,
                            Selection {
                                anchor: pos,
                                head: pos,
                                goal_column: Some(col),
                            },
                            None,
                            ctx,
                        );
                        PluginDispatch::Handled
                    }
                    KeyCode::Right => {
                        if let Some(session) = &mut self.repeat.active_session {
                            session.reset_on_cursor_move();
                        }
                        self.nav.reset_insert_change();
                        let pos = next_char_byte(rope, sel.head);
                        let line = rope.byte_to_line(pos);
                        let col = char_col_on_line(rope, line, pos);
                        self.queue_cursor_tx(
                            snap.buf_id,
                            snap.view_id,
                            Selection {
                                anchor: pos,
                                head: pos,
                                goal_column: Some(col),
                            },
                            None,
                            ctx,
                        );
                        PluginDispatch::Handled
                    }
                    KeyCode::Up | KeyCode::Down => {
                        if let Some(session) = &mut self.repeat.active_session {
                            session.reset_on_cursor_move();
                        }
                        self.nav.reset_insert_change();
                        let cur_line = rope.byte_to_line(clamp_insert_cursor(rope, sel.head));
                        let desired_col = sel
                            .goal_column
                            .unwrap_or_else(|| char_col_on_line(rope, cur_line, sel.head));
                        let target_line = if chord.key == KeyCode::Up {
                            cur_line.saturating_sub(1)
                        } else {
                            cur_line
                                .saturating_add(1)
                                .min(rope.len_lines().saturating_sub(1))
                        };
                        let pos = byte_at_line_char_col(rope, target_line, desired_col, true);
                        self.queue_cursor_tx(
                            snap.buf_id,
                            snap.view_id,
                            Selection {
                                anchor: pos,
                                head: pos,
                                goal_column: Some(desired_col),
                            },
                            self.ensure_visible(rope, snap.viewport, pos),
                            ctx,
                        );
                        PluginDispatch::Handled
                    }
                    KeyCode::Home => {
                        if let Some(session) = &mut self.repeat.active_session {
                            session.reset_on_cursor_move();
                        }
                        self.nav.reset_insert_change();
                        let cur_line = rope.byte_to_line(clamp_insert_cursor(rope, sel.head));
                        let (line_start, _, _) = line_bounds(rope, cur_line);
                        self.queue_cursor_tx(
                            snap.buf_id,
                            snap.view_id,
                            Selection {
                                anchor: line_start,
                                head: line_start,
                                goal_column: Some(0),
                            },
                            None,
                            ctx,
                        );
                        PluginDispatch::Handled
                    }
                    KeyCode::End => {
                        if let Some(session) = &mut self.repeat.active_session {
                            session.reset_on_cursor_move();
                        }
                        self.nav.reset_insert_change();
                        let cur_line = rope.byte_to_line(clamp_insert_cursor(rope, sel.head));
                        let (_, content_end, _) = line_bounds(rope, cur_line);
                        self.queue_cursor_tx(
                            snap.buf_id,
                            snap.view_id,
                            Selection {
                                anchor: content_end,
                                head: content_end,
                                goal_column: Some(usize::MAX),
                            },
                            None,
                            ctx,
                        );
                        PluginDispatch::Handled
                    }
                    _ => PluginDispatch::Pass,
                }
            }
            EditIntent::Text(text_intent) => {
                if is_replace {
                    match text_intent {
                        TextIntent::Insert { text } => {
                            let (change, next_pos, stack) =
                                plan_replace_text_step(rope, sel.head, text);
                            if let Some(session) = &mut self.repeat.active_session {
                                session.push_replace_batch(text, stack);
                            }
                            self.queue_changes_tx(
                                snap.buf_id,
                                snap.view_id,
                                vec![change],
                                Selection::cursor(next_pos),
                                None,
                                ctx,
                            );
                            return PluginDispatch::Handled;
                        }
                        TextIntent::CompositionCommit {
                            start_byte,
                            end_byte,
                            text,
                        } => {
                            let (change, next_pos, stack) =
                                plan_replace_range_step(rope, *start_byte, *end_byte, text);
                            if let Some(session) = &mut self.repeat.active_session {
                                session.push_replace_batch(text, stack);
                            }
                            self.queue_changes_tx(
                                snap.buf_id,
                                snap.view_id,
                                vec![change],
                                Selection::cursor(next_pos),
                                None,
                                ctx,
                            );
                            return PluginDispatch::Handled;
                        }
                        _ => {}
                    }
                } else if let TextIntent::Insert { text }
                | TextIntent::CompositionCommit { text, .. } = text_intent
                {
                    self.current_insert_text.push_str(text);
                    if let Some(session) = &mut self.repeat.active_session {
                        session.push_insert_str(text);
                    }
                }
                self.handle_text_intent(&snap, text_intent, ctx)
            }
            EditIntent::Command { .. } => PluginDispatch::Pass,
        }
    }

    fn handle_text_intent(
        &self,
        snap: &ActiveSnapshot,
        text_intent: &TextIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        let outcome = build_text_intent_outcome(
            snap.buf_id,
            snap.view_id,
            &snap.rope,
            &SelectionSet::single(snap.selection),
            self.origin(),
            text_intent,
        );
        queue_text_intent_outcome(outcome, ctx)
    }

    fn handle_modal_chord(
        &mut self,
        chord: &KeyChord,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        let Some(snap) = ActiveSnapshot::capture(ctx) else {
            return PluginDispatch::Pass;
        };

        if self.mode == VimMode::Normal
            && self.macros.is_recording()
            && !self.macros.is_replaying()
            && self.pending.prefix.is_none()
            && self.pending.operator.is_none()
            && self.pending.register.is_none()
            && !chord.modifiers.ctrl
            && !chord.modifiers.alt
            && !chord.modifiers.meta
            && chord.key == KeyCode::Char('q')
        {
            self.clear_pending(ctx);
            self.macros.stop_recording();
            ctx.set_status_message(None);
            return PluginDispatch::Handled;
        }
        if !self.macros.is_replaying() {
            self.macros.record_chord(chord.clone());
        }

        if is_escape_chord(chord) {
            self.clear_pending(ctx);
            if matches!(
                self.mode,
                VimMode::Visual | VimMode::VisualLine | VimMode::VisualBlock
            ) {
                self.record_visual_marks(&snap);
                let head = clamp_normal_cursor(&snap.rope, snap.selection.head);
                self.transition_mode(VimMode::Normal, ctx);
                self.queue_cursor_tx(
                    snap.buf_id,
                    snap.view_id,
                    Selection::cursor(head),
                    None,
                    ctx,
                );
            }
            return PluginDispatch::Handled;
        }

        if let Some(prefix) = self.pending.prefix {
            self.pending.prefix = None;
            if prefix == PendingPrefix::Window {
                return self.handle_window_followup(chord, &snap, ctx);
            }
            if prefix == PendingPrefix::ReplaceChar {
                return self.handle_replace_char_followup(chord, &snap, ctx);
            }
            if prefix == PendingPrefix::BlockReplace
                && (chord.modifiers.ctrl || chord.modifiers.alt || chord.modifiers.meta)
            {
                self.clear_pending(ctx);
                return PluginDispatch::Handled;
            }
            let KeyCode::Char(c) = chord.key else {
                self.clear_pending(ctx);
                return PluginDispatch::Handled;
            };
            return self.handle_prefix_followup(prefix, c, &snap, ctx);
        }

        if chord.modifiers.ctrl && !chord.modifiers.alt && !chord.modifiers.meta {
            return self.handle_ctrl_chord(chord, &snap, ctx);
        }
        if chord.modifiers.alt || chord.modifiers.meta {
            return PluginDispatch::Pass;
        }

        let KeyCode::Char(c) = chord.key else {
            return self.handle_non_char_nav(chord, &snap, ctx);
        };

        if let Some(digit) = c.to_digit(10).map(|d| d as usize)
            && (digit != 0 || self.pending.has_active_count_digit_target())
        {
            self.pending.push_digit(digit);
            self.sync_pending_spec(ctx);
            return PluginDispatch::Pending;
        }

        if c == '"' {
            self.pending.prefix = Some(PendingPrefix::Register);
            self.sync_pending_spec(ctx);
            return PluginDispatch::Pending;
        }

        if c == 'm' && self.pending.operator.is_none() {
            self.pending.prefix = Some(PendingPrefix::MarkSet);
            self.sync_pending_spec(ctx);
            return PluginDispatch::Pending;
        }
        if matches!(c, '\'' | '`') {
            self.pending.prefix = Some(PendingPrefix::MarkJump { linewise: c == '\'' });
            self.sync_pending_spec(ctx);
            return PluginDispatch::Pending;
        }

        if c == 'g' {
            self.pending.prefix = Some(PendingPrefix::G);
            self.sync_pending_spec(ctx);
            return PluginDispatch::Pending;
        }
        if matches!(c, ']' | '[' | 'z') && self.pending.operator.is_none() {
            self.pending.prefix = Some(match c {
                ']' => PendingPrefix::RightBracket,
                '[' => PendingPrefix::LeftBracket,
                _ => PendingPrefix::Z,
            });
            self.sync_pending_spec(ctx);
            return PluginDispatch::Pending;
        }
        if matches!(c, 'f' | 'F' | 't' | 'T') {
            self.pending.prefix = Some(PendingPrefix::Find {
                backward: matches!(c, 'F' | 'T'),
                till: matches!(c, 't' | 'T'),
            });
            self.sync_pending_spec(ctx);
            return PluginDispatch::Pending;
        }
        if matches!(c, 'i' | 'a')
            && (self.pending.operator.is_some()
                || matches!(self.mode, VimMode::Visual | VimMode::VisualLine))
        {
            self.pending.prefix = Some(PendingPrefix::TextObj { inner: c == 'i' });
            self.sync_pending_spec(ctx);
            return PluginDispatch::Pending;
        }

        if matches!(
            self.mode,
            VimMode::Visual | VimMode::VisualLine | VimMode::VisualBlock
        ) {
            return self.handle_visual_char(c, &snap, ctx);
        }

        if let Some(op) = self.pending.operator {
            if op == Operator::Delete && c == 'o' {
                self.clear_pending(ctx);
                self.diff.apply_hunk(true, self.origin(), ctx);
                return PluginDispatch::Handled;
            }
            if op == Operator::Delete && c == 'p' {
                self.clear_pending(ctx);
                self.diff.apply_hunk(false, self.origin(), ctx);
                return PluginDispatch::Handled;
            }
            if op != Operator::Fold && c == op.key_char() {
                let count = self.pending.effective_count();
                let reg = self.pending.register;
                self.clear_pending(ctx);
                self.apply_linewise_operator(op, count, reg, &snap, ctx);
                return PluginDispatch::Handled;
            }
            if let Some(motion) = self.resolve_char_motion(c, self.pending.motion_count) {
                let count = self.pending.effective_count();
                let reg = self.pending.register;
                self.clear_pending(ctx);
                self.apply_motion_operator(op, motion, count, reg, &snap, ctx);
                return PluginDispatch::Handled;
            }
            self.clear_pending(ctx);
            return PluginDispatch::Handled;
        }

        self.handle_normal_char(c, &snap, ctx)
    }

    fn handle_ctrl_chord(
        &mut self,
        chord: &KeyChord,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        let KeyCode::Char(c) = chord.key else {
            return PluginDispatch::Pass;
        };
        if chord.modifiers.shift {
            return PluginDispatch::Pass;
        }
        match c.to_ascii_lowercase() {
            'd' => {
                let count = self.pending.effective_count();
                let op = self.pending.operator;
                let reg = self.pending.register;
                self.clear_pending(ctx);
                if let Some(op) = op {
                    self.apply_motion_operator(op, Motion::HalfPageDown, count, reg, snap, ctx);
                } else {
                    self.apply_motion(Motion::HalfPageDown, count, snap, ctx);
                }
                PluginDispatch::Handled
            }
            'u' => {
                let count = self.pending.effective_count();
                let op = self.pending.operator;
                let reg = self.pending.register;
                self.clear_pending(ctx);
                if let Some(op) = op {
                    self.apply_motion_operator(op, Motion::HalfPageUp, count, reg, snap, ctx);
                } else {
                    self.apply_motion(Motion::HalfPageUp, count, snap, ctx);
                }
                PluginDispatch::Handled
            }
            'r' if self.mode == VimMode::Normal => {
                let count = self.pending.effective_count();
                self.clear_pending(ctx);
                for _ in 0..count {
                    ctx.queue_view_action(ViewAction::Redo(Some(snap.view_id)));
                }
                PluginDispatch::Handled
            }
            'a' | 'x' if self.pending.operator.is_none() => {
                let increment = c.eq_ignore_ascii_case(&'a');
                let count = self.pending.effective_count();
                self.clear_pending(ctx);
                match self.mode {
                    VimMode::Normal => self.apply_adjust_number_normal(increment, count, snap, ctx),
                    VimMode::Visual | VimMode::VisualLine => {
                        self.apply_adjust_number_visual(increment, count, snap, ctx);
                    }
                    _ => {}
                }
                PluginDispatch::Handled
            }
            'v' if matches!(
                self.mode,
                VimMode::Normal | VimMode::Visual | VimMode::VisualLine | VimMode::VisualBlock
            ) =>
            {
                self.clear_pending(ctx);
                if self.mode == VimMode::VisualBlock {
                    let target = clamp_normal_cursor(&snap.rope, snap.selection.head);
                    self.transition_mode(VimMode::Normal, ctx);
                    self.queue_cursor_tx(
                        snap.buf_id,
                        snap.view_id,
                        Selection::cursor(target),
                        None,
                        ctx,
                    );
                } else {
                    self.enter_visual_block(snap, ctx);
                }
                PluginDispatch::Handled
            }
            'o' if self.mode == VimMode::Normal => {
                let count = self.pending.effective_count();
                self.clear_pending(ctx);
                self.step_jumplist(true, count, snap, ctx);
                PluginDispatch::Handled
            }
            'i' if self.mode == VimMode::Normal => {
                let count = self.pending.effective_count();
                self.clear_pending(ctx);
                self.step_jumplist(false, count, snap, ctx);
                PluginDispatch::Handled
            }
            'w' => {
                self.pending.prefix = Some(PendingPrefix::Window);
                self.sync_pending_spec(ctx);
                PluginDispatch::Pending
            }
            _ => PluginDispatch::Pass,
        }
    }

    fn handle_non_char_nav(
        &mut self,
        chord: &KeyChord,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        let motion = match chord.key {
            KeyCode::Left => Motion::Left,
            KeyCode::Right => Motion::Right,
            KeyCode::Down => Motion::Down,
            KeyCode::Up => Motion::Up,
            KeyCode::Home => Motion::LineStart,
            KeyCode::End => Motion::LineEnd,
            _ => {
                self.clear_pending(ctx);
                return PluginDispatch::Pass;
            }
        };
        let count = self.pending.effective_count();
        self.clear_pending(ctx);
        self.apply_motion(motion, count, snap, ctx);
        PluginDispatch::Handled
    }

    fn handle_prefix_followup(
        &mut self,
        prefix: PendingPrefix,
        c: char,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match prefix {
            PendingPrefix::Register => {
                if c == '=' {
                    self.cmdline_input.clear();
                    self.cmdline_kind = CmdlineKind::Expression {
                        return_mode: self.mode,
                        insert_directly: false,
                    };
                    self.transition_mode(VimMode::Command, ctx);
                    self.open_cmdline_overlay("=", "Expression", ctx);
                    PluginDispatch::Handled
                } else if RegisterStore::is_valid_register(c) {
                    self.pending.register = Some(c);
                    self.sync_pending_spec(ctx);
                    PluginDispatch::Pending
                } else {
                    self.clear_pending(ctx);
                    PluginDispatch::Handled
                }
            }
            PendingPrefix::MacroRecord => {
                self.clear_pending(ctx);
                if let Some(reg) = self.macros.start_recording(c) {
                    ctx.set_status_message(Some(format!("recording @{reg}")));
                }
                PluginDispatch::Handled
            }
            PendingPrefix::MacroPlay => {
                let count = self.pending.effective_count();
                self.clear_pending(ctx);
                let target_reg = if c == '@' {
                    let Some(last) = self.macros.last_played() else {
                        ctx.set_status_message(Some("E748: No previously used register".to_owned()));
                        return PluginDispatch::Handled;
                    };
                    last
                } else if c.is_ascii_alphabetic() {
                    c.to_ascii_lowercase()
                } else {
                    return PluginDispatch::Handled;
                };
                self.replay_macro(target_reg, count, ctx);
                PluginDispatch::Handled
            }
            PendingPrefix::G => {
                if matches!(c, 't' | 'T')
                    && self.pending.operator.is_none()
                    && self.mode == VimMode::Normal
                {
                    if c == 't' {
                        let raw = self.pending.raw_count();
                        self.clear_pending(ctx);
                        if let Some(n) = raw {
                            if let Some(idx) = n.checked_sub(1)
                                && idx < ctx.workspace().tabs().len()
                            {
                                ctx.queue_view_action(ViewAction::TabFocus(idx));
                            }
                        } else {
                            ctx.queue_view_action(ViewAction::TabNext { count: 1 });
                        }
                    } else {
                        let count = self.pending.effective_count();
                        self.clear_pending(ctx);
                        ctx.queue_view_action(ViewAction::TabPrev { count });
                    }
                    return PluginDispatch::Handled;
                }
                if c == 'J' && self.pending.operator.is_none() {
                    let count = self.pending.effective_count();
                    self.clear_pending(ctx);
                    if matches!(self.mode, VimMode::Visual | VimMode::VisualLine) {
                        self.apply_visual_join(true, snap, ctx);
                    } else {
                        self.apply_normal_join(true, count, snap, ctx);
                    }
                    return PluginDispatch::Handled;
                }
                if let Some(case_op) = match c {
                    'u' => Some(Operator::Lowercase),
                    'U' => Some(Operator::Uppercase),
                    '~' => Some(Operator::ToggleCase),
                    _ => None,
                } {
                    return if matches!(self.mode, VimMode::Visual | VimMode::VisualLine) {
                        self.clear_pending(ctx);
                        self.apply_visual_operator(case_op, None, 1, false, snap, ctx);
                        PluginDispatch::Handled
                    } else if self.pending.operator.is_none() {
                        self.pending.operator = Some(case_op);
                        self.sync_pending_spec(ctx);
                        PluginDispatch::Pending
                    } else if self.pending.operator == Some(case_op) {
                        let count = self.pending.effective_count();
                        self.clear_pending(ctx);
                        self.apply_linewise_operator(case_op, count, None, snap, ctx);
                        PluginDispatch::Handled
                    } else {
                        self.clear_pending(ctx);
                        PluginDispatch::Handled
                    };
                }
                if matches!(c, ';' | ',')
                    && self.pending.operator.is_none()
                    && self.mode == VimMode::Normal
                {
                    let count = self.pending.effective_count();
                    self.clear_pending(ctx);
                    self.step_changelist(c == ';', count, snap, ctx);
                    return PluginDispatch::Handled;
                }
                let op = self.pending.operator;
                let reg = self.pending.register;
                let motion = match c {
                    'g' => {
                        let line = if op.is_some() {
                            self.pending.motion_count.or(self.pending.count)
                        } else {
                            self.pending.raw_count()
                        };
                        Some((Motion::FileStart { line }, 1))
                    }
                    'e' => Some((Motion::WordEndBackward, self.pending.effective_count())),
                    'E' => Some((Motion::BigWordEndBackward, self.pending.effective_count())),
                    _ => None,
                };
                self.clear_pending(ctx);
                if let Some((motion, count)) = motion {
                    if let Some(op) = op {
                        self.apply_motion_operator(op, motion, count, reg, snap, ctx);
                    } else {
                        self.apply_motion(motion, count, snap, ctx);
                    }
                }
                PluginDispatch::Handled
            }
            PendingPrefix::Z => {
                if c == 'f' {
                    if matches!(self.mode, VimMode::Visual | VimMode::VisualLine) {
                        self.clear_pending(ctx);
                        self.record_visual_marks(snap);
                        let (l1, l2) =
                            visual_line_range(&snap.rope, snap.selection.anchor, snap.selection.head);
                        self.transition_mode(VimMode::Normal, ctx);
                        self.create_fold_range(l1, l2, snap, ctx);
                        return PluginDispatch::Handled;
                    }
                    self.pending.operator = Some(Operator::Fold);
                    self.sync_pending_spec(ctx);
                    return PluginDispatch::Pending;
                }
                let raw_count = self.pending.raw_count();
                self.clear_pending(ctx);
                match c {
                    'z' => self.apply_scroll_align(ScrollAlign::Center, raw_count, snap, ctx),
                    't' => self.apply_scroll_align(ScrollAlign::Top, raw_count, snap, ctx),
                    'b' => self.apply_scroll_align(ScrollAlign::Bottom, raw_count, snap, ctx),
                    'g' => self.spell.mark_good(self.origin(), ctx),
                    'w' => self.spell.mark_bad(self.origin(), ctx),
                    '=' => self.spell.open_suggestions(ctx),
                    'a' => self.toggle_fold_at_cursor(snap, ctx),
                    'c' => self.close_fold_at_cursor(snap, ctx),
                    'o' => self.open_fold_at_cursor(snap, ctx),
                    'M' => self.close_all_folds(snap, ctx),
                    'R' => self.open_all_folds(snap, ctx),
                    _ => {}
                }
                PluginDispatch::Handled
            }
            PendingPrefix::MarkSet => {
                self.clear_pending(ctx);
                let head = clamp_normal_cursor(&snap.rope, snap.selection.head);
                if let Some(buf) = ctx.workspace().buffer(snap.buf_id)
                    && !self.nav.set_mark(snap.buf_id, buf.uri(), c, head)
                {
                    ctx.set_status_message(Some(format!("E78: Unknown mark: {c}")));
                }
                PluginDispatch::Handled
            }
            PendingPrefix::MarkJump { linewise } => {
                let op = self.pending.operator;
                let reg = self.pending.register;
                self.clear_pending(ctx);
                if let Some(op) = op {
                    self.apply_mark_operator(op, c, linewise, reg, snap, ctx);
                } else {
                    self.jump_to_mark(c, linewise, snap, ctx);
                }
                PluginDispatch::Handled
            }
            PendingPrefix::Find { backward, till } => {
                self.last_char_find = Some(CharFind {
                    ch: c,
                    backward,
                    till,
                });
                let motion = if backward {
                    Motion::FindCharBackward { ch: c, till }
                } else {
                    Motion::FindCharForward { ch: c, till }
                };
                let count = self.pending.effective_count();
                let op = self.pending.operator;
                let reg = self.pending.register;
                self.clear_pending(ctx);
                if let Some(op) = op {
                    self.apply_motion_operator(op, motion, count, reg, snap, ctx);
                } else {
                    self.apply_motion(motion, count, snap, ctx);
                }
                PluginDispatch::Handled
            }
            PendingPrefix::TextObj { inner } => {
                let Some(obj) = TextObject::from_spec(inner, c) else {
                    self.clear_pending(ctx);
                    return PluginDispatch::Handled;
                };
                let count = self.pending.effective_count();
                let op = self.pending.operator;
                let reg = self.pending.register;
                self.clear_pending(ctx);
                if let Some(op) = op {
                    self.apply_text_object_operator(op, obj, count, reg, snap, ctx);
                } else if matches!(self.mode, VimMode::Visual | VimMode::VisualLine) {
                    let rope = &snap.rope;
                    let head = snap.selection.head;
                    if let Some((start, end)) = resolve_text_object(rope, head, obj, count)
                        && end > start
                    {
                        let last_char = prev_char_byte(rope, end);
                        let line = rope.byte_to_line(last_char);
                        let col = char_col_on_line(rope, line, last_char);
                        self.queue_cursor_tx(
                            snap.buf_id,
                            snap.view_id,
                            Selection {
                                anchor: start,
                                head: last_char,
                                goal_column: Some(col),
                            },
                            self.ensure_visible(rope, snap.viewport, last_char),
                            ctx,
                        );
                    }
                }
                PluginDispatch::Handled
            }
            PendingPrefix::Window | PendingPrefix::ReplaceChar => PluginDispatch::Handled,
            PendingPrefix::RightBracket => {
                let count = self.pending.effective_count();
                self.clear_pending(ctx);
                match c {
                    'c' => self
                        .diff
                        .jump_hunk(true, count, self.options.scrolloff, self.origin(), ctx),
                    's' => self
                        .spell
                        .jump_misspelling(true, count, self.options.scrolloff, self.origin(), ctx),
                    _ => {}
                }
                PluginDispatch::Handled
            }
            PendingPrefix::LeftBracket => {
                let count = self.pending.effective_count();
                self.clear_pending(ctx);
                match c {
                    'c' => self
                        .diff
                        .jump_hunk(false, count, self.options.scrolloff, self.origin(), ctx),
                    's' => self
                        .spell
                        .jump_misspelling(false, count, self.options.scrolloff, self.origin(), ctx),
                    _ => {}
                }
                PluginDispatch::Handled
            }
            PendingPrefix::BlockReplace => {
                self.clear_pending(ctx);
                if self.mode == VimMode::VisualBlock {
                    self.apply_visual_block_replace(c, snap, ctx);
                }
                PluginDispatch::Handled
            }
        }
    }

    fn handle_replace_char_followup(
        &mut self,
        chord: &KeyChord,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        let count = self.pending.effective_count();
        self.clear_pending(ctx);
        if chord.modifiers.ctrl || chord.modifiers.alt || chord.modifiers.meta {
            return PluginDispatch::Handled;
        }
        let ch = match chord.key {
            KeyCode::Char(c) => c,
            KeyCode::Enter => '\n',
            KeyCode::Tab => '\t',
            _ => return PluginDispatch::Handled,
        };
        if let Some(plan) = plan_replace_fixed_chars(&snap.rope, snap.selection.head, count, ch) {
            self.repeat.record(RepeatableEdit::ReplaceChar { count, ch });
            self.queue_planned_edit(snap, plan, ctx);
        }
        PluginDispatch::Handled
    }

    fn set_soft_wrap(&mut self, target_wrap: Option<bool>, ctx: &mut PluginContext<'_>) {
        let Some(view) = ctx.active_view() else {
            return;
        };
        let mut vp = view.viewport;
        let next = target_wrap.unwrap_or(!vp.soft_wrap);
        self.options.wrap = next;
        if vp.soft_wrap != next {
            vp.soft_wrap = next;
            if next {
                vp.scroll_col = 0;
            }
            let tx = Transaction::builder(view.buffer_id)
                .target_view(view.id)
                .origin(self.origin())
                .record_undo(false)
                .viewport(vp)
                .build();
            ctx.queue_transaction(tx);
        }
        ctx.set_status_message(Some(if next {
            "wrap enabled".to_owned()
        } else {
            "wrap disabled".to_owned()
        }));
    }

    fn handle_window_followup(
        &mut self,
        chord: &KeyChord,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        self.clear_pending(ctx);
        if chord.modifiers.alt || chord.modifiers.meta {
            return PluginDispatch::Handled;
        }
        match chord.key {
            KeyCode::Char('v') => {
                ctx.queue_view_action(ViewAction::Split {
                    target_view: Some(snap.view_id),
                    direction: SplitDirection::Vertical,
                    buffer_id: None,
                });
            }
            KeyCode::Char('s') => {
                ctx.queue_view_action(ViewAction::Split {
                    target_view: Some(snap.view_id),
                    direction: SplitDirection::Horizontal,
                    buffer_id: None,
                });
            }
            KeyCode::Char('c' | 'q') => {
                if workspace_view_count(ctx.workspace()) > 1 {
                    ctx.queue_view_action(ViewAction::Close(snap.view_id));
                } else {
                    ctx.set_status_message(Some("Already at last view".to_owned()));
                }
            }
            KeyCode::Char('w') => {
                if let Some(next_id) = cycle_split_leaf(ctx.workspace(), snap.view_id, 1) {
                    ctx.queue_view_action(ViewAction::Focus(next_id));
                }
            }
            KeyCode::Char('W') => {
                if let Some(prev_id) = cycle_split_leaf(ctx.workspace(), snap.view_id, -1) {
                    ctx.queue_view_action(ViewAction::Focus(prev_id));
                }
            }
            KeyCode::Char('h') | KeyCode::Left => {
                if let Some(target) =
                    neighbor_split_leaf(ctx.workspace(), snap.view_id, WindowDir::Left)
                {
                    ctx.queue_view_action(ViewAction::Focus(target));
                }
            }
            KeyCode::Char('l') | KeyCode::Right => {
                if let Some(target) =
                    neighbor_split_leaf(ctx.workspace(), snap.view_id, WindowDir::Right)
                {
                    ctx.queue_view_action(ViewAction::Focus(target));
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(target) =
                    neighbor_split_leaf(ctx.workspace(), snap.view_id, WindowDir::Up)
                {
                    ctx.queue_view_action(ViewAction::Focus(target));
                }
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(target) =
                    neighbor_split_leaf(ctx.workspace(), snap.view_id, WindowDir::Down)
                {
                    ctx.queue_view_action(ViewAction::Focus(target));
                }
            }
            _ => {}
        }
        PluginDispatch::Handled
    }

    fn handle_normal_char(
        &mut self,
        c: char,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        let rope = &snap.rope;
        let sel = snap.selection;
        let head = clamp_normal_cursor(rope, sel.head);

        if let Some(op) = char_to_operator(c) {
            self.pending.operator = Some(op);
            self.sync_pending_spec(ctx);
            return PluginDispatch::Pending;
        }

        if let Some(motion) = self.resolve_char_motion(c, self.pending.raw_count()) {
            let count = self.pending.effective_count();
            self.clear_pending(ctx);
            self.apply_motion(motion, count, snap, ctx);
            return PluginDispatch::Handled;
        }
        if matches!(c, ';' | ',') {
            self.clear_pending(ctx);
            return PluginDispatch::Handled;
        }
        if c == '@' {
            self.pending.prefix = Some(PendingPrefix::MacroPlay);
            self.sync_pending_spec(ctx);
            return PluginDispatch::Pending;
        }
        if c == 'q' {
            self.clear_pending(ctx);
            self.pending.prefix = Some(PendingPrefix::MacroRecord);
            self.sync_pending_spec(ctx);
            return PluginDispatch::Pending;
        }

        let count = self.pending.effective_count();
        let raw_count = self.pending.raw_count();
        let reg = self.pending.register;
        self.clear_pending(ctx);

        match c {
            'i' => {
                self.begin_insert_session();
                self.repeat
                    .begin_session(false, InsertEntryKind::Insert, count);
                self.transition_mode(VimMode::Insert, ctx);
                PluginDispatch::Handled
            }
            'I' => {
                let line = rope.byte_to_line(head);
                let target = first_non_blank_byte(rope, line, true);
                self.begin_insert_session();
                self.repeat
                    .begin_session(false, InsertEntryKind::InsertFirstNonBlank, count);
                self.transition_mode(VimMode::Insert, ctx);
                self.queue_cursor_tx(snap.buf_id, snap.view_id, Selection::cursor(target), None, ctx);
                PluginDispatch::Handled
            }
            'a' => {
                let line = rope.byte_to_line(head);
                let (line_start, content_end, _) = line_bounds(rope, line);
                let target = if content_end > line_start {
                    next_char_byte(rope, head)
                } else {
                    head
                };
                self.begin_insert_session();
                self.repeat
                    .begin_session(false, InsertEntryKind::Append, count);
                self.transition_mode(VimMode::Insert, ctx);
                self.queue_cursor_tx(snap.buf_id, snap.view_id, Selection::cursor(target), None, ctx);
                PluginDispatch::Handled
            }
            'A' => {
                let line = rope.byte_to_line(head);
                let (_, content_end, _) = line_bounds(rope, line);
                self.begin_insert_session();
                self.repeat
                    .begin_session(false, InsertEntryKind::AppendEnd, count);
                self.transition_mode(VimMode::Insert, ctx);
                self.queue_cursor_tx(
                    snap.buf_id,
                    snap.view_id,
                    Selection::cursor(content_end),
                    None,
                    ctx,
                );
                PluginDispatch::Handled
            }
            'o' => {
                let line = rope.byte_to_line(head);
                let (_, content_end, _) = line_bounds(rope, line);
                let target = content_end.saturating_add(1);
                self.begin_insert_session();
                self.repeat
                    .begin_session(false, InsertEntryKind::OpenBelow, count);
                self.transition_mode(VimMode::Insert, ctx);
                self.queue_edit_tx(
                    snap.buf_id,
                    snap.view_id,
                    content_end,
                    content_end,
                    "\n".to_owned(),
                    Selection::cursor(target),
                    self.ensure_visible(rope, snap.viewport, content_end),
                    ctx,
                );
                PluginDispatch::Handled
            }
            'O' => {
                let line = rope.byte_to_line(head);
                let (line_start, _, _) = line_bounds(rope, line);
                self.begin_insert_session();
                self.repeat
                    .begin_session(false, InsertEntryKind::OpenAbove, count);
                self.transition_mode(VimMode::Insert, ctx);
                self.queue_edit_tx(
                    snap.buf_id,
                    snap.view_id,
                    line_start,
                    line_start,
                    "\n".to_owned(),
                    Selection::cursor(line_start),
                    self.ensure_visible(rope, snap.viewport, line_start),
                    ctx,
                );
                PluginDispatch::Handled
            }
            'r' => {
                self.pending.count = raw_count;
                self.pending.prefix = Some(PendingPrefix::ReplaceChar);
                self.sync_pending_spec(ctx);
                PluginDispatch::Pending
            }
            'R' => {
                self.repeat
                    .begin_session(true, InsertEntryKind::Insert, count);
                self.transition_mode(VimMode::Replace, ctx);
                PluginDispatch::Handled
            }
            'D' => {
                self.apply_motion_operator(Operator::Delete, Motion::LineEnd, count, reg, snap, ctx);
                PluginDispatch::Handled
            }
            'C' => {
                self.apply_motion_operator(Operator::Change, Motion::LineEnd, count, reg, snap, ctx);
                PluginDispatch::Handled
            }
            'Y' => {
                self.apply_linewise_operator(Operator::Yank, count, reg, snap, ctx);
                PluginDispatch::Handled
            }
            'S' => {
                self.apply_linewise_operator(Operator::Change, count, reg, snap, ctx);
                PluginDispatch::Handled
            }
            's' => {
                self.apply_motion_operator(Operator::Change, Motion::Right, count, reg, snap, ctx);
                PluginDispatch::Handled
            }
            'J' => {
                self.apply_normal_join(false, count, snap, ctx);
                PluginDispatch::Handled
            }
            '~' => {
                self.apply_toggle_char_case(count, snap, ctx);
                PluginDispatch::Handled
            }
            '.' => {
                self.apply_dot_repeat(raw_count, snap, ctx);
                PluginDispatch::Handled
            }
            'v' => {
                self.transition_mode(VimMode::Visual, ctx);
                self.queue_cursor_tx(
                    snap.buf_id,
                    snap.view_id,
                    Selection {
                        anchor: head,
                        head,
                        goal_column: sel.goal_column,
                    },
                    None,
                    ctx,
                );
                PluginDispatch::Handled
            }
            'V' => {
                self.transition_mode(VimMode::VisualLine, ctx);
                self.queue_cursor_tx(
                    snap.buf_id,
                    snap.view_id,
                    Selection {
                        anchor: head,
                        head,
                        goal_column: sel.goal_column,
                    },
                    None,
                    ctx,
                );
                PluginDispatch::Handled
            }
            'x' => {
                self.delete_chars_under_cursor(count, reg, snap, ctx);
                PluginDispatch::Handled
            }
            'p' => {
                self.put_register(true, count, reg, snap, ctx);
                PluginDispatch::Handled
            }
            'P' => {
                self.put_register(false, count, reg, snap, ctx);
                PluginDispatch::Handled
            }
            'u' => {
                for _ in 0..count {
                    ctx.queue_view_action(ViewAction::Undo(Some(snap.view_id)));
                }
                PluginDispatch::Handled
            }
            ':' => {
                self.cmdline_input.clear();
                self.cmdline_kind = CmdlineKind::Ex;
                self.transition_mode(VimMode::Command, ctx);
                self.open_cmdline_overlay(":", "Command", ctx);
                PluginDispatch::Handled
            }
            '/' | '?' | '*' | '#' | 'n' | 'N' => {
                self.try_handle_search_key(c, count, true, true, snap, ctx)
                    .unwrap_or(PluginDispatch::Pass)
            }
            _ => PluginDispatch::Pass,
        }
    }

    fn handle_visual_char(
        &mut self,
        c: char,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        let rope = &snap.rope;
        let sel = snap.selection;

        if let Some(motion) = self.resolve_char_motion(c, self.pending.raw_count()) {
            let count = self.pending.effective_count();
            self.clear_pending(ctx);
            self.apply_motion(motion, count, snap, ctx);
            return PluginDispatch::Handled;
        }
        if matches!(c, ';' | ',') {
            self.clear_pending(ctx);
            return PluginDispatch::Handled;
        }

        let count = self.pending.effective_count();
        let raw_count = self.pending.raw_count();
        let reg = self.pending.register;
        self.clear_pending(ctx);

        match c {
            'v' => {
                if self.mode == VimMode::Visual {
                    self.record_visual_marks(snap);
                    let target = clamp_normal_cursor(rope, sel.head);
                    self.transition_mode(VimMode::Normal, ctx);
                    self.queue_cursor_tx(
                        snap.buf_id,
                        snap.view_id,
                        Selection::cursor(target),
                        None,
                        ctx,
                    );
                } else if self.mode == VimMode::VisualBlock {
                    self.switch_visual_block_to_linear(VimMode::Visual, snap, ctx);
                } else {
                    self.transition_mode(VimMode::Visual, ctx);
                }
                PluginDispatch::Handled
            }
            'V' => {
                if self.mode == VimMode::VisualLine {
                    self.record_visual_marks(snap);
                    let target = clamp_normal_cursor(rope, sel.head);
                    self.transition_mode(VimMode::Normal, ctx);
                    self.queue_cursor_tx(
                        snap.buf_id,
                        snap.view_id,
                        Selection::cursor(target),
                        None,
                        ctx,
                    );
                } else if self.mode == VimMode::VisualBlock {
                    self.switch_visual_block_to_linear(VimMode::VisualLine, snap, ctx);
                } else {
                    self.transition_mode(VimMode::VisualLine, ctx);
                }
                PluginDispatch::Handled
            }
            ':' => {
                self.record_visual_marks(snap);
                self.cmdline_input = "'<,'>".to_owned();
                self.transition_mode(VimMode::Command, ctx);
                self.open_cmdline_overlay(":", "Command", ctx);
                PluginDispatch::Handled
            }
            _ if self.mode == VimMode::VisualBlock => {
                self.handle_visual_block_char(c, count, reg, snap, ctx)
            }
            'd' | 'x' => {
                self.apply_visual_operator(Operator::Delete, reg, 1, false, snap, ctx);
                PluginDispatch::Handled
            }
            'D' | 'X' => {
                self.apply_visual_operator(Operator::Delete, reg, 1, true, snap, ctx);
                PluginDispatch::Handled
            }
            'c' | 's' => {
                self.apply_visual_operator(Operator::Change, reg, 1, false, snap, ctx);
                PluginDispatch::Handled
            }
            'C' | 'S' => {
                self.apply_visual_operator(Operator::Change, reg, 1, true, snap, ctx);
                PluginDispatch::Handled
            }
            'y' => {
                self.apply_visual_operator(Operator::Yank, reg, 1, false, snap, ctx);
                PluginDispatch::Handled
            }
            'Y' => {
                self.apply_visual_operator(Operator::Yank, reg, 1, true, snap, ctx);
                PluginDispatch::Handled
            }
            'u' => {
                self.apply_visual_operator(Operator::Lowercase, None, 1, false, snap, ctx);
                PluginDispatch::Handled
            }
            'U' => {
                self.apply_visual_operator(Operator::Uppercase, None, 1, false, snap, ctx);
                PluginDispatch::Handled
            }
            '~' => {
                self.apply_visual_operator(Operator::ToggleCase, None, 1, false, snap, ctx);
                PluginDispatch::Handled
            }
            '>' => {
                self.apply_visual_operator(
                    Operator::Indent,
                    None,
                    raw_count.unwrap_or(1),
                    true,
                    snap,
                    ctx,
                );
                PluginDispatch::Handled
            }
            '<' => {
                self.apply_visual_operator(
                    Operator::Outdent,
                    None,
                    raw_count.unwrap_or(1),
                    true,
                    snap,
                    ctx,
                );
                PluginDispatch::Handled
            }
            '=' => {
                self.apply_visual_operator(Operator::AutoIndent, None, 1, true, snap, ctx);
                PluginDispatch::Handled
            }
            'J' => {
                self.apply_visual_join(false, snap, ctx);
                PluginDispatch::Handled
            }
            'p' | 'P' => {
                self.put_visual_register(reg, snap, ctx);
                PluginDispatch::Handled
            }
            '/' | '?' | '*' | '#' | 'n' | 'N' => {
                self.try_handle_search_key(c, count, true, false, snap, ctx)
                    .unwrap_or(PluginDispatch::Handled)
            }
            _ => PluginDispatch::Handled,
        }
    }

    fn try_handle_search_key(
        &mut self,
        c: char,
        count: usize,
        allow_word_search: bool,
        warn_if_missing: bool,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) -> Option<PluginDispatch> {
        match c {
            '/' | '?' => {
                self.cmdline_input.clear();
                self.search_direction = if c == '/' {
                    SearchDirection::Forward
                } else {
                    SearchDirection::Backward
                };
                self.pre_search_mode = self.mode;
                self.transition_mode(VimMode::Search, ctx);
                self.open_cmdline_overlay(self.search_direction.prompt(), "Search", ctx);
                Some(PluginDispatch::Handled)
            }
            '*' if allow_word_search => {
                self.search_word_under_cursor(SearchDirection::Forward, count, snap, ctx);
                Some(PluginDispatch::Handled)
            }
            '#' if allow_word_search => {
                self.search_word_under_cursor(SearchDirection::Backward, count, snap, ctx);
                Some(PluginDispatch::Handled)
            }
            'n' | 'N' => {
                if let Some(q) = self.last_search.as_ref() {
                    let dir = if c == 'N' {
                        q.direction.opposite()
                    } else {
                        q.direction
                    };
                    self.run_search(dir, count, ctx);
                } else if warn_if_missing {
                    ctx.set_status_message(Some("No previous search pattern".to_owned()));
                }
                Some(PluginDispatch::Handled)
            }
            _ => None,
        }
    }

    fn apply_motion(
        &mut self,
        motion: Motion,
        count: usize,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let sel = snap.selection;
        let outcome = resolve_motion_with_scrolloff(
            &snap.rope,
            sel.head,
            sel.goal_column,
            snap.viewport,
            motion,
            count,
            false,
            self.options.scrolloff,
        );

        if self.mode == VimMode::VisualBlock
            && let Some(anchor) = self.block_anchor
        {
            self.block_dollar = match motion {
                Motion::LineEnd => true,
                Motion::Down
                | Motion::Up
                | Motion::FileStart { .. }
                | Motion::FileEnd { .. }
                | Motion::HalfPageDown
                | Motion::HalfPageUp
                | Motion::ParagraphBackward
                | Motion::ParagraphForward
                | Motion::ViewportTop
                | Motion::ViewportMiddle
                | Motion::ViewportBottom => self.block_dollar,
                _ => false,
            };
            let (head, goal_col) =
                if self.block_dollar && outcome.goal_column != Some(usize::MAX) {
                    let line = snap.rope.byte_to_line(outcome.cursor);
                    (
                        byte_at_line_char_col(&snap.rope, line, usize::MAX, false),
                        Some(usize::MAX),
                    )
                } else {
                    (outcome.cursor, outcome.goal_column)
                };
            let sel_set = project_block_selections(
                &snap.rope,
                anchor,
                head,
                goal_col,
                self.block_dollar,
            );
            let vp = self
                .ensure_visible(&snap.rope, snap.viewport, head)
                .or(outcome.viewport);
            self.queue_selections_tx(snap.buf_id, snap.view_id, sel_set, vp, ctx);
            return;
        }

        let prev_head = clamp_normal_cursor(&snap.rope, sel.head);
        if NavState::is_jump_motion(motion)
            && outcome.cursor != prev_head
            && let Some(buf) = ctx.workspace().buffer(snap.buf_id)
        {
            self.nav
                .record_jump(snap.view_id, buf.uri().clone(), prev_head);
        }

        let next_sel = match self.mode {
            VimMode::Visual | VimMode::VisualLine => Selection {
                anchor: sel.anchor,
                head: outcome.cursor,
                goal_column: outcome.goal_column,
            },
            _ => Selection {
                anchor: outcome.cursor,
                head: outcome.cursor,
                goal_column: outcome.goal_column,
            },
        };
        self.queue_cursor_tx(snap.buf_id, snap.view_id, next_sel, outcome.viewport, ctx);
    }

    fn apply_motion_operator(
        &mut self,
        op: Operator,
        motion: Motion,
        count: usize,
        reg: Option<char>,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let rope = &snap.rope;
        let head = clamp_normal_cursor(rope, snap.selection.head);
        let outcome = resolve_motion(
            rope,
            head,
            snap.selection.goal_column,
            snap.viewport,
            motion,
            count,
            op == Operator::Change,
        );
        let Some((start, end, linewise)) = outcome.op_range else {
            if op == Operator::Change && matches!(motion, Motion::LineEnd | Motion::Right) {
                self.repeat.begin_session(
                    false,
                    InsertEntryKind::ChangeMotion { motion, count },
                    1,
                );
                self.apply_char_range_operator(op, head, head, reg, snap, ctx);
            }
            return;
        };

        if op == Operator::Change {
            self.repeat.begin_session(
                false,
                InsertEntryKind::ChangeMotion { motion, count },
                1,
            );
        } else if op.is_repeatable() {
            self.repeat.record(RepeatableEdit::OperatorMotion {
                op,
                motion,
                count,
                register: reg,
            });
        }

        if linewise {
            let start_line = rope.byte_to_line(head);
            let end_line = rope.byte_to_line(outcome.cursor);
            let lo = start_line.min(end_line);
            let hi = start_line.max(end_line);
            self.apply_line_range_operator(op, lo, hi, reg, 1, snap, ctx);
        } else {
            self.apply_char_range_operator(op, start, end, reg, snap, ctx);
        }
    }

    fn apply_text_object_operator(
        &mut self,
        op: Operator,
        obj: TextObject,
        count: usize,
        reg: Option<char>,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let line_range = resolve_paragraph_lines(&snap.rope, snap.selection.head, obj, count);
        let char_range = if line_range.is_none() {
            let Some(range) = resolve_text_object(&snap.rope, snap.selection.head, obj, count)
            else {
                return;
            };
            Some(range)
        } else {
            None
        };
        if op == Operator::Change {
            self.repeat.begin_session(
                false,
                InsertEntryKind::ChangeTextObj { obj, count },
                1,
            );
        } else if op.is_repeatable() {
            self.repeat.record(RepeatableEdit::OperatorTextObj {
                op,
                obj,
                count,
                register: reg,
            });
        }
        if let Some((start_line, end_line)) = line_range {
            self.apply_line_range_operator(op, start_line, end_line, reg, 1, snap, ctx);
        } else if let Some((start, end)) = char_range {
            self.apply_char_range_operator(op, start, end, reg, snap, ctx);
        }
    }

    fn resolve_char_motion(&self, c: char, count: Option<usize>) -> Option<Motion> {
        if let Some(m) = single_char_motion(c, count) {
            return Some(m);
        }
        if matches!(c, ';' | ',')
            && let Some(cf) = self.last_char_find
        {
            let backward = if c == ',' { !cf.backward } else { cf.backward };
            return Some(Motion::RepeatFindChar {
                ch: cf.ch,
                backward,
                till: cf.till,
            });
        }
        None
    }

    fn apply_scroll_align(
        &self,
        align: ScrollAlign,
        raw_count: Option<usize>,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let rope = &snap.rope;
        let total_lines = rope.len_lines().max(1);
        let max_line = total_lines.saturating_sub(1);
        let (target_cursor, target_line) = if let Some(one_based) = raw_count {
            let line = one_based.saturating_sub(1).min(max_line);
            let cursor = first_non_blank_byte(rope, line, false);
            (Some(cursor), line)
        } else {
            let head = clamp_normal_cursor(rope, snap.selection.head);
            (None, rope.byte_to_line(head))
        };

        let height = snap.viewport.height_rows;
        let mut vp = snap.viewport;
        if height > 0 {
            vp.scroll_line = match align {
                ScrollAlign::Top => target_line.min(max_line),
                ScrollAlign::Center => target_line.saturating_sub(height / 2),
                ScrollAlign::Bottom => target_line.saturating_sub(height.saturating_sub(1)),
            };
        }

        if let Some(cursor) = target_cursor {
            let col = char_col_on_line(rope, target_line, cursor);
            let vp_opt = (vp != snap.viewport).then_some(vp);
            if self.mode == VimMode::VisualBlock
                && let Some(anchor) = self.block_anchor
            {
                let sel_set = project_block_selections(
                    rope,
                    anchor,
                    cursor,
                    Some(col),
                    self.block_dollar,
                );
                self.queue_selections_tx(snap.buf_id, snap.view_id, sel_set, vp_opt, ctx);
                return;
            }
            let next_sel = match self.mode {
                VimMode::Visual | VimMode::VisualLine => Selection {
                    anchor: snap.selection.anchor,
                    head: cursor,
                    goal_column: Some(col),
                },
                _ => Selection {
                    anchor: cursor,
                    head: cursor,
                    goal_column: Some(col),
                },
            };
            self.queue_cursor_tx(snap.buf_id, snap.view_id, next_sel, vp_opt, ctx);
        } else if vp != snap.viewport {
            let tx = Transaction::builder(snap.buf_id)
                .target_view(snap.view_id)
                .origin(self.origin())
                .record_undo(false)
                .viewport(vp)
                .build();
            ctx.queue_transaction(tx);
        }
    }

    fn apply_linewise_operator(
        &mut self,
        op: Operator,
        count: usize,
        reg: Option<char>,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let rope = &snap.rope;
        let head = clamp_normal_cursor(rope, snap.selection.head);
        let start_line = rope.byte_to_line(head);
        let end_line = start_line
            .saturating_add(count.saturating_sub(1))
            .min(rope.len_lines().saturating_sub(1));
        if op == Operator::Change {
            self.repeat
                .begin_session(false, InsertEntryKind::ChangeLines { count }, 1);
        } else if op.is_repeatable() {
            self.repeat.record(RepeatableEdit::OperatorLinewise {
                op,
                count,
                register: reg,
            });
        }
        self.apply_line_range_operator(op, start_line, end_line, reg, 1, snap, ctx);
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_line_range_operator(
        &mut self,
        op: Operator,
        start_line: usize,
        end_line: usize,
        reg: Option<char>,
        indent_levels: usize,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let rope = &snap.rope;
        let (del_start, del_end, yanked) = linewise_span(rope, start_line, end_line);

        match op {
            Operator::Yank => {
                self.record_yank_or_delete(true, reg, yanked, RegisterKind::Linewise, ctx);
                let (first_start, _, _) = line_bounds(rope, start_line);
                let cursor = clamp_normal_cursor(rope, first_start);
                self.transition_mode(VimMode::Normal, ctx);
                self.queue_cursor_tx(snap.buf_id, snap.view_id, Selection::cursor(cursor), None, ctx);
            }
            Operator::Delete => {
                self.record_yank_or_delete(false, reg, yanked, RegisterKind::Linewise, ctx);
                let remaining_lines = rope
                    .len_lines()
                    .saturating_sub(end_line.saturating_sub(start_line).saturating_add(1))
                    .max(1);
                let target_line = start_line.min(remaining_lines.saturating_sub(1));
                let cursor_hint = if del_start == 0 && del_end == rope.len_bytes() {
                    0
                } else {
                    let (line_start, _, _) = line_bounds(rope, start_line);
                    if del_start < line_start {
                        let (prev_start, _, _) = line_bounds(rope, target_line);
                        prev_start
                    } else {
                        del_start
                    }
                };
                self.transition_mode(VimMode::Normal, ctx);
                self.queue_edit_tx(
                    snap.buf_id,
                    snap.view_id,
                    del_start,
                    del_end,
                    String::new(),
                    Selection::cursor(cursor_hint),
                    None,
                    ctx,
                );
            }
            Operator::Change => {
                let (first_start, _, _) = line_bounds(rope, start_line);
                let (_, last_content_end, _) = line_bounds(rope, end_line);
                let mut change_yank = rope
                    .get_byte_slice(first_start..last_content_end)
                    .map_or_else(String::new, |s| s.to_string());
                if !change_yank.ends_with('\n') {
                    change_yank.push('\n');
                }
                self.record_yank_or_delete(false, reg, change_yank, RegisterKind::Linewise, ctx);
                self.begin_insert_session();
                self.transition_mode(VimMode::Insert, ctx);
                self.queue_edit_tx(
                    snap.buf_id,
                    snap.view_id,
                    first_start,
                    last_content_end,
                    String::new(),
                    Selection::cursor(first_start),
                    None,
                    ctx,
                );
            }
            Operator::Lowercase | Operator::Uppercase | Operator::ToggleCase => {
                let Some(case_mode) = op.case_transform() else {
                    return;
                };
                let (first_start, _, _) = line_bounds(rope, start_line);
                let (_, last_content_end, _) = line_bounds(rope, end_line);
                let cursor = first_non_blank_byte(rope, start_line, false);
                self.transition_mode(VimMode::Normal, ctx);
                if let Some(plan) =
                    plan_case_range(rope, first_start, last_content_end, case_mode, cursor)
                {
                    self.queue_planned_edit(snap, plan, ctx);
                } else {
                    self.queue_cursor_tx(
                        snap.buf_id,
                        snap.view_id,
                        Selection::cursor(cursor),
                        None,
                        ctx,
                    );
                }
            }
            Operator::Indent | Operator::Outdent | Operator::AutoIndent => {
                let Some(action) = op.indent_action() else {
                    return;
                };
                let plan = plan_indent_lines(
                    rope,
                    start_line,
                    end_line,
                    action,
                    indent_levels,
                    self.options.indent_config(),
                );
                self.transition_mode(VimMode::Normal, ctx);
                self.queue_planned_edit(snap, plan, ctx);
            }
            Operator::Fold => {
                self.transition_mode(VimMode::Normal, ctx);
                self.create_fold_range(start_line, end_line, snap, ctx);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_char_range_operator(
        &mut self,
        op: Operator,
        start: usize,
        end: usize,
        reg: Option<char>,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let rope = &snap.rope;
        let s = clamp_byte_to_char_boundary(rope, start);
        let e = clamp_byte_to_char_boundary(rope, end).max(s);
        let text = rope
            .get_byte_slice(s..e)
            .map_or_else(String::new, |slice| slice.to_string());

        match op {
            Operator::Yank => {
                self.record_yank_or_delete(true, reg, text, RegisterKind::Charwise, ctx);
                let cursor = clamp_normal_cursor(rope, s);
                self.transition_mode(VimMode::Normal, ctx);
                self.queue_cursor_tx(snap.buf_id, snap.view_id, Selection::cursor(cursor), None, ctx);
            }
            Operator::Delete => {
                self.record_yank_or_delete(false, reg, text, RegisterKind::Charwise, ctx);
                let cursor_after = clamp_post_delete_normal(rope, s, e);
                self.transition_mode(VimMode::Normal, ctx);
                self.queue_edit_tx(
                    snap.buf_id,
                    snap.view_id,
                    s,
                    e,
                    String::new(),
                    Selection::cursor(cursor_after),
                    None,
                    ctx,
                );
            }
            Operator::Change => {
                self.record_yank_or_delete(false, reg, text, RegisterKind::Charwise, ctx);
                self.begin_insert_session();
                self.transition_mode(VimMode::Insert, ctx);
                self.queue_edit_tx(
                    snap.buf_id,
                    snap.view_id,
                    s,
                    e,
                    String::new(),
                    Selection::cursor(s),
                    None,
                    ctx,
                );
            }
            Operator::Lowercase | Operator::Uppercase | Operator::ToggleCase => {
                let Some(case_mode) = op.case_transform() else {
                    return;
                };
                let cursor = clamp_normal_cursor(rope, s);
                self.transition_mode(VimMode::Normal, ctx);
                if let Some(plan) = plan_case_range(rope, s, e, case_mode, cursor) {
                    self.queue_planned_edit(snap, plan, ctx);
                } else {
                    self.queue_cursor_tx(
                        snap.buf_id,
                        snap.view_id,
                        Selection::cursor(cursor),
                        None,
                        ctx,
                    );
                }
            }
            Operator::Indent | Operator::Outdent | Operator::AutoIndent => {
                let (start_line, end_line) = char_range_to_indent_lines(rope, s, e);
                self.apply_line_range_operator(op, start_line, end_line, reg, 1, snap, ctx);
            }
            Operator::Fold => {
                let start_line = rope.byte_to_line(s);
                let end_line = if e > s {
                    rope.byte_to_line(prev_char_byte(rope, e))
                } else {
                    start_line
                };
                self.transition_mode(VimMode::Normal, ctx);
                self.create_fold_range(start_line, end_line, snap, ctx);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_visual_operator(
        &mut self,
        op: Operator,
        reg: Option<char>,
        indent_levels: usize,
        force_linewise: bool,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        self.record_visual_marks(snap);
        let rope = &snap.rope;
        let sel = snap.selection;
        let is_linewise = self.mode == VimMode::VisualLine
            || force_linewise
            || op.indent_action().is_some()
            || op == Operator::Fold;

        if is_linewise {
            let (lo, hi) = visual_line_range(rope, sel.anchor, sel.head);
            let line_count = hi.saturating_sub(lo).saturating_add(1);
            if op == Operator::Change {
                self.repeat.begin_session(
                    false,
                    InsertEntryKind::ChangeVisual {
                        linewise: true,
                        char_len: 0,
                        line_count,
                    },
                    1,
                );
            } else if op.is_repeatable() {
                self.repeat.record(RepeatableEdit::VisualOperator {
                    op,
                    linewise: true,
                    char_len: 0,
                    line_count,
                    indent_levels: if op.indent_action().is_some() {
                        indent_levels.max(1)
                    } else {
                        1
                    },
                    register: reg,
                });
            }
            self.apply_line_range_operator(op, lo, hi, reg, indent_levels, snap, ctx);
            return;
        }

        let (lo, end) = visual_charwise_range(rope, sel);
        let char_len = rope
            .get_byte_slice(lo..end)
            .map_or(1, |s| s.chars().count().max(1));
        if op == Operator::Change {
            self.repeat.begin_session(
                false,
                InsertEntryKind::ChangeVisual {
                    linewise: false,
                    char_len,
                    line_count: 1,
                },
                1,
            );
        } else if op.is_repeatable() {
            self.repeat.record(RepeatableEdit::VisualOperator {
                op,
                linewise: false,
                char_len,
                line_count: 1,
                indent_levels: 1,
                register: reg,
            });
        }
        self.apply_char_range_operator(op, lo, end, reg, snap, ctx);
    }

    fn delete_chars_under_cursor(
        &mut self,
        count: usize,
        reg: Option<char>,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let rope = &snap.rope;
        let head = clamp_normal_cursor(rope, snap.selection.head);
        let line = rope.byte_to_line(head);
        let (_, content_end, _) = line_bounds(rope, line);
        if head >= content_end {
            return;
        }

        let mut end = head;
        for _ in 0..count {
            if end >= content_end {
                break;
            }
            end = next_char_byte(rope, end);
        }
        if end > head {
            self.repeat.record(RepeatableEdit::DeleteChars {
                count,
                register: reg,
            });
            self.apply_char_range_operator(Operator::Delete, head, end, reg, snap, ctx);
        }
    }

    fn record_yank_or_delete(
        &mut self,
        is_yank: bool,
        reg: Option<char>,
        text: String,
        kind: RegisterKind,
        ctx: &mut PluginContext<'_>,
    ) {
        if reg.is_some_and(RegisterStore::is_read_only_register) {
            if let Some(r) = reg {
                ctx.set_status_message(Some(format!("E354: Invalid register name: '{r}'")));
            }
            return;
        }
        if is_yank {
            self.registers.set_yank(reg, text.clone(), kind);
        } else {
            self.registers.set_delete(reg, text.clone(), kind);
        }
        if let Some(r) = reg {
            if r.is_ascii_alphabetic() {
                self.macros.clear_slot(r);
            } else if matches!(r, '+' | '*') {
                ctx.queue_view_action(ViewAction::SetClipboard(text));
            }
        }
    }

    fn resolve_register(
        &self,
        reg: Option<char>,
        ctx: &PluginContext<'_>,
    ) -> Option<RegisterEntry> {
        match reg {
            Some('+' | '*') => {
                let clip = ctx.clipboard_text();
                if clip.is_empty() {
                    return None;
                }
                if let Some(cached) = self.registers.get(Some('+'))
                    && cached.text == clip
                {
                    return Some(cached.clone());
                }
                Some(RegisterEntry {
                    text: clip.to_owned(),
                    kind: RegisterKind::Charwise,
                })
            }
            Some('%') => ctx
                .active_buffer()
                .map(|b| RegisterEntry {
                    text: b.uri().path().to_owned(),
                    kind: RegisterKind::Charwise,
                })
                .or_else(|| self.registers.get(Some('%')).cloned()),
            _ => self.registers.get(reg).cloned(),
        }
    }

    fn replay_macro(&mut self, reg: char, count: usize, ctx: &mut PluginContext<'_>) {
        match self.macros.prepare_replay(reg, count, &self.registers) {
            Ok(chords) => {
                if chords.is_empty() {
                    return;
                }
                self.macros.enter_replay();
                let mut intents = Vec::with_capacity(chords.len().saturating_add(1));
                for chord in chords {
                    intents.push(EditIntent::KeyChord(chord));
                }
                intents.push(EditIntent::Command {
                    name: MACRO_EXIT_CMD.to_owned(),
                    args: Vec::new(),
                });
                ctx.queue_replay_intents(intents);
            }
            Err(err) => {
                ctx.set_status_message(Some(err));
            }
        }
    }

    fn put_visual_register(
        &mut self,
        reg: Option<char>,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(entry) = self.resolve_register(reg, ctx) else {
            self.transition_mode(VimMode::Normal, ctx);
            ctx.set_status_message(Some("Nothing in register".to_owned()));
            return;
        };
        let rope = &snap.rope;
        let sel = snap.selection;

        let (s, e, replaced_kind) = if self.mode == VimMode::VisualLine {
            let (lo, hi) = visual_line_range(rope, sel.anchor, sel.head);
            let (first_start, _, _) = line_bounds(rope, lo);
            let (_, last_content_end, _) = line_bounds(rope, hi);
            (first_start, last_content_end, RegisterKind::Linewise)
        } else {
            let (lo, end) = visual_charwise_range(rope, sel);
            (lo, end, RegisterKind::Charwise)
        };

        let mut replaced_text = rope
            .get_byte_slice(s..e)
            .map_or_else(String::new, |slice| slice.to_string());
        if replaced_kind == RegisterKind::Linewise && !replaced_text.ends_with('\n') {
            replaced_text.push('\n');
        }
        if reg != Some('_') {
            self.registers
                .set_delete(None, replaced_text, replaced_kind);
        }

        let inserted = if replaced_kind == RegisterKind::Linewise {
            strip_line_ending(&entry.text).to_owned()
        } else {
            entry.text
        };
        let cursor_after = if replaced_kind == RegisterKind::Linewise || inserted.is_empty() {
            s
        } else {
            let last_len = inserted.chars().next_back().map_or(0, char::len_utf8);
            s.saturating_add(inserted.len()).saturating_sub(last_len)
        };
        self.transition_mode(VimMode::Normal, ctx);
        self.queue_edit_tx(
            snap.buf_id,
            snap.view_id,
            s,
            e,
            inserted,
            Selection::cursor(cursor_after),
            None,
            ctx,
        );
    }

    fn put_register(
        &mut self,
        after: bool,
        count: usize,
        reg: Option<char>,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(entry) = self.resolve_register(reg, ctx) else {
            ctx.set_status_message(Some("Nothing in register".to_owned()));
            return;
        };
        if entry.text.is_empty() {
            return;
        }
        let kind = entry.kind;
        let entry_text = entry.text.clone();
        self.repeat.record(RepeatableEdit::Put {
            after,
            count,
            register: reg,
        });

        let rope = &snap.rope;
        let head = clamp_normal_cursor(rope, snap.selection.head);
        let cur_line = rope.byte_to_line(head);
        let (line_start, content_end, _) = line_bounds(rope, cur_line);
        let count = count.max(1);

        match kind {
            RegisterKind::Charwise => {
                let mut payload = String::with_capacity(entry_text.len().saturating_mul(count));
                for _ in 0..count {
                    payload.push_str(&entry_text);
                }
                let insert_at = if after && content_end > line_start {
                    next_char_byte(rope, head)
                } else {
                    head
                };
                let last_len = payload.chars().next_back().map_or(0, char::len_utf8);
                let cursor_after = insert_at
                    .saturating_add(payload.len())
                    .saturating_sub(last_len);
                self.queue_edit_tx(
                    snap.buf_id,
                    snap.view_id,
                    insert_at,
                    insert_at,
                    payload,
                    Selection::cursor(cursor_after),
                    None,
                    ctx,
                );
            }
            RegisterKind::Linewise => {
                let line_body = strip_line_ending(&entry_text);
                let mut block = String::with_capacity(
                    line_body.len().saturating_mul(count).saturating_add(count),
                );
                for i in 0..count {
                    if i > 0 {
                        block.push('\n');
                    }
                    block.push_str(line_body);
                }
                let first_line = block.split('\n').next().unwrap_or("");
                let first_non_ws = first_line
                    .char_indices()
                    .find(|(_, c)| !c.is_whitespace())
                    .map_or(0, |(idx, _)| idx);

                if rope.len_bytes() == 0 {
                    self.queue_edit_tx(
                        snap.buf_id,
                        snap.view_id,
                        0,
                        0,
                        block,
                        Selection::cursor(first_non_ws),
                        None,
                        ctx,
                    );
                } else if after {
                    let insert_at = content_end;
                    let inserted = format!("\n{block}");
                    let cursor_after = insert_at.saturating_add(1).saturating_add(first_non_ws);
                    self.queue_edit_tx(
                        snap.buf_id,
                        snap.view_id,
                        insert_at,
                        insert_at,
                        inserted,
                        Selection::cursor(cursor_after),
                        None,
                        ctx,
                    );
                } else {
                    let insert_at = line_start;
                    let inserted = format!("{block}\n");
                    let cursor_after = insert_at.saturating_add(first_non_ws);
                    self.queue_edit_tx(
                        snap.buf_id,
                        snap.view_id,
                        insert_at,
                        insert_at,
                        inserted,
                        Selection::cursor(cursor_after),
                        None,
                        ctx,
                    );
                }
            }
            RegisterKind::Blockwise => {
                if let Some((changes, cursor_after)) =
                    compute_block_put(rope, head, &entry.text, after, count)
                {
                    self.queue_multi_edit_tx(
                        snap.buf_id,
                        snap.view_id,
                        changes,
                        Selection::cursor(cursor_after),
                        self.ensure_visible(rope, snap.viewport, cursor_after),
                        ctx,
                    );
                }
            }
        }
    }

    fn apply_normal_join(
        &mut self,
        raw: bool,
        count: usize,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let rope = &snap.rope;
        let head = clamp_normal_cursor(rope, snap.selection.head);
        let start_line = rope.byte_to_line(head);
        let lines_to_join = count.max(2);
        let end_line = start_line
            .saturating_add(lines_to_join.saturating_sub(1))
            .min(rope.len_lines().saturating_sub(1));
        if let Some(plan) = plan_join_lines(rope, start_line, end_line, raw) {
            self.repeat.record(RepeatableEdit::Join { count, raw });
            self.queue_planned_edit(snap, plan, ctx);
        }
    }

    fn apply_visual_join(&mut self, raw: bool, snap: &ActiveSnapshot, ctx: &mut PluginContext<'_>) {
        let rope = &snap.rope;
        let (lo, mut hi) = visual_line_range(rope, snap.selection.anchor, snap.selection.head);
        if hi == lo {
            hi = lo.saturating_add(1).min(rope.len_lines().saturating_sub(1));
        }
        self.transition_mode(VimMode::Normal, ctx);
        if let Some(plan) = plan_join_lines(rope, lo, hi, raw) {
            let line_count = hi.saturating_sub(lo).saturating_add(1);
            self.repeat.record(RepeatableEdit::Join {
                count: line_count,
                raw,
            });
            self.queue_planned_edit(snap, plan, ctx);
        } else {
            let cursor = clamp_normal_cursor(rope, snap.selection.head);
            self.queue_cursor_tx(snap.buf_id, snap.view_id, Selection::cursor(cursor), None, ctx);
        }
    }

    fn apply_toggle_char_case(
        &mut self,
        count: usize,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        if let Some(plan) = plan_toggle_chars(&snap.rope, snap.selection.head, count) {
            self.repeat
                .record(RepeatableEdit::ToggleCharCase { count });
            self.queue_planned_edit(snap, plan, ctx);
        }
    }

    fn apply_adjust_number_normal(
        &mut self,
        increment: bool,
        count: usize,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        if let Some(plan) = plan_adjust_number_normal(&snap.rope, snap.selection.head, increment, count)
        {
            self.repeat
                .record(RepeatableEdit::AdjustNumber { increment, count });
            self.queue_planned_edit(snap, plan, ctx);
        }
    }

    fn apply_adjust_number_visual(
        &mut self,
        increment: bool,
        count: usize,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let linewise = self.mode == VimMode::VisualLine;
        self.transition_mode(VimMode::Normal, ctx);
        if let Some(plan) = plan_adjust_number_visual(
            &snap.rope,
            snap.selection.anchor,
            snap.selection.head,
            linewise,
            increment,
            count,
        ) {
            self.repeat
                .record(RepeatableEdit::AdjustNumber { increment, count });
            self.queue_planned_edit(snap, plan, ctx);
        } else {
            let cursor = clamp_normal_cursor(&snap.rope, snap.selection.head);
            self.queue_cursor_tx(snap.buf_id, snap.view_id, Selection::cursor(cursor), None, ctx);
        }
    }

    fn apply_dot_repeat(
        &mut self,
        count_override: Option<usize>,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(edit) = self.repeat.last_edit().cloned() else {
            return;
        };
        match edit {
            RepeatableEdit::Insert { entry, count, text } => {
                self.replay_insert_repeat(entry, count, count_override, &text, snap, ctx);
            }
            RepeatableEdit::Replace { count, text } => {
                let effective = count_override.unwrap_or(count).max(1);
                let payload = text.repeat(effective);
                if payload.is_empty() {
                    return;
                }
                let head = clamp_normal_cursor(&snap.rope, snap.selection.head);
                let (change, next_pos, _) = plan_replace_text_step(&snap.rope, head, &payload);
                let last_len = payload.chars().next_back().map_or(0, char::len_utf8);
                let cursor = if payload.ends_with('\n') {
                    next_pos
                } else {
                    next_pos.saturating_sub(last_len)
                };
                self.repeat.record(RepeatableEdit::Replace {
                    count: effective,
                    text,
                });
                self.queue_changes_tx(
                    snap.buf_id,
                    snap.view_id,
                    vec![change],
                    Selection::cursor(cursor),
                    None,
                    ctx,
                );
            }
            RepeatableEdit::OperatorMotion {
                op,
                motion,
                count,
                register,
            } => {
                self.apply_motion_operator(
                    op,
                    motion,
                    count_override.unwrap_or(count),
                    register,
                    snap,
                    ctx,
                );
            }
            RepeatableEdit::OperatorTextObj {
                op,
                obj,
                count,
                register,
            } => {
                self.apply_text_object_operator(
                    op,
                    obj,
                    count_override.unwrap_or(count),
                    register,
                    snap,
                    ctx,
                );
            }
            RepeatableEdit::OperatorLinewise {
                op,
                count,
                register,
            } => {
                self.apply_linewise_operator(
                    op,
                    count_override.unwrap_or(count),
                    register,
                    snap,
                    ctx,
                );
            }
            RepeatableEdit::VisualOperator {
                op,
                linewise,
                char_len,
                line_count,
                indent_levels,
                register,
            } => {
                let rope = &snap.rope;
                let head = clamp_normal_cursor(rope, snap.selection.head);
                if linewise || op.indent_action().is_some() {
                    let start_line = rope.byte_to_line(head);
                    let target_lines = count_override.unwrap_or(line_count).max(1);
                    let end_line = start_line
                        .saturating_add(target_lines.saturating_sub(1))
                        .min(rope.len_lines().saturating_sub(1));
                    let levels = indent_levels.max(1);
                    self.repeat.record(RepeatableEdit::VisualOperator {
                        op,
                        linewise: true,
                        char_len: 0,
                        line_count: target_lines,
                        indent_levels: levels,
                        register,
                    });
                    self.apply_line_range_operator(
                        op,
                        start_line,
                        end_line,
                        register,
                        levels,
                        snap,
                        ctx,
                    );
                } else {
                    let effective = count_override.unwrap_or(char_len).max(1);
                    let line = rope.byte_to_line(head);
                    let (_, content_end, _) = line_bounds(rope, line);
                    let mut end = head;
                    for _ in 0..effective {
                        if end >= content_end {
                            break;
                        }
                        end = next_char_byte(rope, end);
                    }
                    self.repeat.record(RepeatableEdit::VisualOperator {
                        op,
                        linewise: false,
                        char_len: effective,
                        line_count: 1,
                        indent_levels: 1,
                        register,
                    });
                    self.apply_char_range_operator(op, head, end, register, snap, ctx);
                }
            }
            RepeatableEdit::DeleteChars { count, register } => {
                self.delete_chars_under_cursor(
                    count_override.unwrap_or(count),
                    register,
                    snap,
                    ctx,
                );
            }
            RepeatableEdit::Put {
                after,
                count,
                register,
            } => {
                self.put_register(after, count_override.unwrap_or(count), register, snap, ctx);
            }
            RepeatableEdit::ReplaceChar { count, ch } => {
                let effective = count_override.unwrap_or(count);
                if let Some(plan) =
                    plan_replace_fixed_chars(&snap.rope, snap.selection.head, effective, ch)
                {
                    self.repeat
                        .record(RepeatableEdit::ReplaceChar { count: effective, ch });
                    self.queue_planned_edit(snap, plan, ctx);
                }
            }
            RepeatableEdit::Join { count, raw } => {
                self.apply_normal_join(raw, count_override.unwrap_or(count), snap, ctx);
            }
            RepeatableEdit::ToggleCharCase { count } => {
                self.apply_toggle_char_case(count_override.unwrap_or(count), snap, ctx);
            }
            RepeatableEdit::AdjustNumber { increment, count } => {
                self.apply_adjust_number_normal(
                    increment,
                    count_override.unwrap_or(count),
                    snap,
                    ctx,
                );
            }
            RepeatableEdit::VisualBlock {
                op,
                line_count,
                col_count,
                dollar,
            } => {
                let rope = &snap.rope;
                let head = clamp_normal_cursor(rope, snap.selection.head);
                let rect = block_rect_from_repeat(rope, head, line_count, col_count, dollar);
                match op {
                    VisualBlockOp::Delete { register } => {
                        let (changes, cursor_after, yanked) = compute_block_delete(rope, rect, false);
                        self.record_yank_or_delete(
                            false,
                            register,
                            yanked,
                            RegisterKind::Blockwise,
                            ctx,
                        );
                        self.repeat.record(RepeatableEdit::VisualBlock {
                            op,
                            line_count,
                            col_count,
                            dollar,
                        });
                        self.queue_multi_edit_tx(
                            snap.buf_id,
                            snap.view_id,
                            changes,
                            Selection::cursor(cursor_after),
                            None,
                            ctx,
                        );
                    }
                    VisualBlockOp::Replace { ch } => {
                        let (changes, cursor_after) = compute_block_replace(rope, rect, ch);
                        self.repeat.record(RepeatableEdit::VisualBlock {
                            op,
                            line_count,
                            col_count,
                            dollar,
                        });
                        self.queue_multi_edit_tx(
                            snap.buf_id,
                            snap.view_id,
                            changes,
                            Selection::cursor(cursor_after),
                            None,
                            ctx,
                        );
                    }
                    VisualBlockOp::ToggleCase
                    | VisualBlockOp::Lowercase
                    | VisualBlockOp::Uppercase => {
                        let case_op = match op {
                            VisualBlockOp::ToggleCase => CaseTransform::Toggle,
                            VisualBlockOp::Lowercase => CaseTransform::Lower,
                            _ => CaseTransform::Upper,
                        };
                        let (changes, cursor_after) = compute_block_case(rope, rect, case_op);
                        self.repeat.record(RepeatableEdit::VisualBlock {
                            op,
                            line_count,
                            col_count,
                            dollar,
                        });
                        self.queue_multi_edit_tx(
                            snap.buf_id,
                            snap.view_id,
                            changes,
                            Selection::cursor(cursor_after),
                            None,
                            ctx,
                        );
                    }
                    VisualBlockOp::Indent { count } | VisualBlockOp::Outdent { count } => {
                        let shift_right = matches!(op, VisualBlockOp::Indent { .. });
                        let effective = count_override.unwrap_or(count).max(1);
                        let (changes, cursor_after) =
                            compute_block_indent(rope, rect, shift_right, effective);
                        let updated_op = if shift_right {
                            VisualBlockOp::Indent { count: effective }
                        } else {
                            VisualBlockOp::Outdent { count: effective }
                        };
                        self.repeat.record(RepeatableEdit::VisualBlock {
                            op: updated_op,
                            line_count,
                            col_count,
                            dollar,
                        });
                        self.queue_multi_edit_tx(
                            snap.buf_id,
                            snap.view_id,
                            changes,
                            Selection::cursor(cursor_after),
                            None,
                            ctx,
                        );
                    }
                }
            }
            RepeatableEdit::VisualBlockInsert {
                kind,
                line_count,
                col_count,
                dollar,
                text,
            } => {
                let rope = &snap.rope;
                let head = clamp_normal_cursor(rope, snap.selection.head);
                let rect = block_rect_from_repeat(rope, head, line_count, col_count, dollar);
                let (changes, cursor_after, deleted) =
                    compute_block_insert_repeat(rope, rect, kind, &text);
                if let (BlockInsertKind::Change { register }, Some(yanked)) = (kind, deleted) {
                    self.record_yank_or_delete(
                        false,
                        register,
                        yanked,
                        RegisterKind::Blockwise,
                        ctx,
                    );
                }
                self.repeat.record(RepeatableEdit::VisualBlockInsert {
                    kind,
                    line_count,
                    col_count,
                    dollar,
                    text,
                });
                self.queue_multi_edit_tx(
                    snap.buf_id,
                    snap.view_id,
                    changes,
                    Selection::cursor(cursor_after),
                    self.ensure_visible(rope, snap.viewport, cursor_after),
                    ctx,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn replay_insert_repeat(
        &mut self,
        entry: InsertEntryKind,
        recorded_count: usize,
        count_override: Option<usize>,
        text: &str,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let rope = &snap.rope;
        let head = clamp_normal_cursor(rope, snap.selection.head);
        let cur_line = rope.byte_to_line(head);
        let (line_start, content_end, _) = line_bounds(rope, cur_line);
        let effective = count_override.unwrap_or(recorded_count).max(1);

        let (del_start, del_end, payload, is_linewise_change) = match entry.clone() {
            InsertEntryKind::Insert => (head, head, text.repeat(effective), false),
            InsertEntryKind::InsertFirstNonBlank => {
                let pos = first_non_blank_byte(rope, cur_line, true);
                (pos, pos, text.repeat(effective), false)
            }
            InsertEntryKind::Append => {
                let pos = if content_end > line_start {
                    next_char_byte(rope, head)
                } else {
                    head
                };
                (pos, pos, text.repeat(effective), false)
            }
            InsertEntryKind::AppendEnd => (content_end, content_end, text.repeat(effective), false),
            InsertEntryKind::OpenBelow => {
                let unit = format!("\n{text}");
                (content_end, content_end, unit.repeat(effective), false)
            }
            InsertEntryKind::OpenAbove => {
                let unit = format!("{text}\n");
                let payload = unit.repeat(effective);
                let cursor_after = if text.is_empty() {
                    line_start
                } else {
                    let last_len = text.chars().next_back().map_or(0, char::len_utf8);
                    line_start.saturating_add(text.len()).saturating_sub(last_len)
                };
                self.repeat.record(RepeatableEdit::Insert {
                    entry,
                    count: effective,
                    text: text.to_owned(),
                });
                self.queue_edit_tx(
                    snap.buf_id,
                    snap.view_id,
                    line_start,
                    line_start,
                    payload,
                    Selection::cursor(cursor_after),
                    None,
                    ctx,
                );
                return;
            }
            InsertEntryKind::ChangeMotion { motion, count } => {
                let c = count_override.unwrap_or(count);
                let outcome = resolve_motion(
                    rope,
                    head,
                    snap.selection.goal_column,
                    snap.viewport,
                    motion,
                    c,
                    true,
                );
                if let Some((s, e, linewise)) = outcome.op_range {
                    if linewise {
                        let end_line = rope.byte_to_line(outcome.cursor);
                        let lo = cur_line.min(end_line);
                        let hi = cur_line.max(end_line);
                        let (ls, _, _) = line_bounds(rope, lo);
                        let (_, lc, _) = line_bounds(rope, hi);
                        (ls, lc, text.to_owned(), true)
                    } else {
                        (s, e, text.to_owned(), false)
                    }
                } else if matches!(motion, Motion::LineEnd | Motion::Right) {
                    (head, head, text.to_owned(), false)
                } else {
                    return;
                }
            }
            InsertEntryKind::ChangeTextObj { obj, count } => {
                let c = count_override.unwrap_or(count);
                if let Some((lo, hi)) = resolve_paragraph_lines(rope, head, obj, c) {
                    let (ls, _, _) = line_bounds(rope, lo);
                    let (_, lc, _) = line_bounds(rope, hi);
                    (ls, lc, text.to_owned(), true)
                } else {
                    let Some((s, e)) = resolve_text_object(rope, head, obj, c) else {
                        return;
                    };
                    (s, e, text.to_owned(), false)
                }
            }
            InsertEntryKind::ChangeLines { count } => {
                let c = count_override.unwrap_or(count).max(1);
                let end_line = cur_line
                    .saturating_add(c.saturating_sub(1))
                    .min(rope.len_lines().saturating_sub(1));
                let (ls, _, _) = line_bounds(rope, cur_line);
                let (_, lc, _) = line_bounds(rope, end_line);
                (ls, lc, text.to_owned(), true)
            }
            InsertEntryKind::ChangeVisual {
                linewise,
                char_len,
                line_count,
            } => {
                if linewise {
                    let c = count_override.unwrap_or(line_count).max(1);
                    let end_line = cur_line
                        .saturating_add(c.saturating_sub(1))
                        .min(rope.len_lines().saturating_sub(1));
                    let (ls, _, _) = line_bounds(rope, cur_line);
                    let (_, lc, _) = line_bounds(rope, end_line);
                    (ls, lc, text.to_owned(), true)
                } else {
                    let c = count_override.unwrap_or(char_len).max(1);
                    let mut end = head;
                    for _ in 0..c {
                        if end >= content_end {
                            break;
                        }
                        end = next_char_byte(rope, end);
                    }
                    (head, end, text.to_owned(), false)
                }
            }
        };

        if del_start == del_end && payload.is_empty() {
            return;
        }
        if del_end > del_start {
            let mut deleted = rope
                .get_byte_slice(del_start..del_end)
                .map_or_else(String::new, |s| s.to_string());
            let kind = if is_linewise_change {
                if !deleted.ends_with('\n') {
                    deleted.push('\n');
                }
                RegisterKind::Linewise
            } else {
                RegisterKind::Charwise
            };
            self.registers.set_delete(None, deleted, kind);
        }

        let cursor_after = if payload.is_empty() {
            clamp_post_delete_normal(rope, del_start, del_end)
        } else if payload.ends_with('\n') {
            del_start.saturating_add(payload.len())
        } else {
            let last_len = payload.chars().next_back().map_or(0, char::len_utf8);
            del_start
                .saturating_add(payload.len())
                .saturating_sub(last_len)
        };

        self.repeat.record(RepeatableEdit::Insert {
            entry,
            count: effective,
            text: text.to_owned(),
        });
        self.queue_edit_tx(
            snap.buf_id,
            snap.view_id,
            del_start,
            del_end,
            payload,
            Selection::cursor(cursor_after),
            None,
            ctx,
        );
    }

    fn switch_visual_block_to_linear(
        &mut self,
        target_mode: VimMode,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let rope = &snap.rope;
        let sel = snap.selection;
        let anchor_byte = self.block_anchor.map_or(sel.anchor, |a| {
            byte_at_line_char_col(rope, a.line, a.col, false)
        });
        let head = clamp_normal_cursor(rope, sel.head);
        self.transition_mode(target_mode, ctx);
        self.queue_cursor_tx(
            snap.buf_id,
            snap.view_id,
            Selection {
                anchor: anchor_byte,
                head,
                goal_column: sel.goal_column,
            },
            None,
            ctx,
        );
    }

    fn enter_visual_block(&mut self, snap: &ActiveSnapshot, ctx: &mut PluginContext<'_>) {
        let rope = &snap.rope;
        let head = clamp_normal_cursor(rope, snap.selection.head);
        let anchor_byte = if matches!(self.mode, VimMode::Visual | VimMode::VisualLine) {
            clamp_normal_cursor(rope, snap.selection.anchor)
        } else {
            head
        };
        let anchor_line = rope.byte_to_line(anchor_byte);
        let anchor_col = char_col_on_line(rope, anchor_line, anchor_byte);
        let anchor = BlockAnchor {
            line: anchor_line,
            col: anchor_col,
        };
        self.transition_mode(VimMode::VisualBlock, ctx);
        self.block_anchor = Some(anchor);
        self.block_dollar = false;
        let sel_set = project_block_selections(rope, anchor, head, snap.selection.goal_column, false);
        self.queue_selections_tx(snap.buf_id, snap.view_id, sel_set, None, ctx);
    }

    fn handle_visual_block_char(
        &mut self,
        c: char,
        count: usize,
        reg: Option<char>,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        let rope = &snap.rope;
        let Some(anchor) = self.block_anchor else {
            self.transition_mode(VimMode::Normal, ctx);
            return PluginDispatch::Handled;
        };
        let rect = BlockRect::from_anchor_and_head(rope, anchor, snap.selection.head, self.block_dollar);

        match c {
            'o' | 'O' => {
                let (new_anchor, new_head, new_goal, new_dollar) = swap_block_corners(
                    rope,
                    anchor,
                    snap.selection.head,
                    self.block_dollar,
                    c == 'O',
                );
                self.block_anchor = Some(new_anchor);
                self.block_dollar = new_dollar;
                let sel_set =
                    project_block_selections(rope, new_anchor, new_head, new_goal, new_dollar);
                self.queue_selections_tx(
                    snap.buf_id,
                    snap.view_id,
                    sel_set,
                    self.ensure_visible(rope, snap.viewport, new_head),
                    ctx,
                );
                PluginDispatch::Handled
            }
            'y' => {
                self.record_visual_marks(snap);
                let yanked = extract_block_text(rope, rect);
                self.record_yank_or_delete(true, reg, yanked, RegisterKind::Blockwise, ctx);
                let cursor = top_left_cursor(rope, rect);
                self.transition_mode(VimMode::Normal, ctx);
                self.queue_cursor_tx(snap.buf_id, snap.view_id, Selection::cursor(cursor), None, ctx);
                PluginDispatch::Handled
            }
            'd' | 'x' => {
                self.record_visual_marks(snap);
                let (line_count, col_count) = rect.dimensions();
                self.repeat.record(RepeatableEdit::VisualBlock {
                    op: VisualBlockOp::Delete { register: reg },
                    line_count,
                    col_count,
                    dollar: rect.dollar,
                });
                let (changes, cursor_after, yanked) = compute_block_delete(rope, rect, false);
                self.record_yank_or_delete(false, reg, yanked, RegisterKind::Blockwise, ctx);
                self.transition_mode(VimMode::Normal, ctx);
                self.queue_multi_edit_tx(
                    snap.buf_id,
                    snap.view_id,
                    changes,
                    Selection::cursor(cursor_after),
                    None,
                    ctx,
                );
                PluginDispatch::Handled
            }
            'c' | 's' => {
                self.record_visual_marks(snap);
                let (changes, cursor_after, yanked) = compute_block_delete(rope, rect, true);
                self.record_yank_or_delete(false, reg, yanked, RegisterKind::Blockwise, ctx);
                let session = start_block_change_insert(rect, cursor_after, reg);
                self.begin_insert_session();
                self.transition_mode(VimMode::Insert, ctx);
                self.block_insert = Some(session);
                self.queue_multi_edit_tx(
                    snap.buf_id,
                    snap.view_id,
                    changes,
                    Selection::cursor(cursor_after),
                    None,
                    ctx,
                );
                PluginDispatch::Handled
            }
            'I' | 'A' => {
                self.record_visual_marks(snap);
                let (session, insert_pos) = start_block_insert(rope, rect, c == 'A');
                self.begin_insert_session();
                self.transition_mode(VimMode::Insert, ctx);
                self.block_insert = Some(session);
                self.queue_cursor_tx(
                    snap.buf_id,
                    snap.view_id,
                    Selection::cursor(insert_pos),
                    self.ensure_visible(rope, snap.viewport, insert_pos),
                    ctx,
                );
                PluginDispatch::Handled
            }
            'r' => {
                self.pending.prefix = Some(PendingPrefix::BlockReplace);
                self.sync_pending_spec(ctx);
                PluginDispatch::Pending
            }
            '~' | 'u' | 'U' => {
                self.record_visual_marks(snap);
                let (op, repeat_op) = match c {
                    '~' => (CaseTransform::Toggle, VisualBlockOp::ToggleCase),
                    'u' => (CaseTransform::Lower, VisualBlockOp::Lowercase),
                    _ => (CaseTransform::Upper, VisualBlockOp::Uppercase),
                };
                let (line_count, col_count) = rect.dimensions();
                self.repeat.record(RepeatableEdit::VisualBlock {
                    op: repeat_op,
                    line_count,
                    col_count,
                    dollar: rect.dollar,
                });
                let (changes, cursor_after) = compute_block_case(rope, rect, op);
                self.transition_mode(VimMode::Normal, ctx);
                self.queue_multi_edit_tx(
                    snap.buf_id,
                    snap.view_id,
                    changes,
                    Selection::cursor(cursor_after),
                    None,
                    ctx,
                );
                PluginDispatch::Handled
            }
            '>' | '<' => {
                self.record_visual_marks(snap);
                let shift_right = c == '>';
                let effective_count = count.max(1);
                let (line_count, col_count) = rect.dimensions();
                let repeat_op = if shift_right {
                    VisualBlockOp::Indent {
                        count: effective_count,
                    }
                } else {
                    VisualBlockOp::Outdent {
                        count: effective_count,
                    }
                };
                self.repeat.record(RepeatableEdit::VisualBlock {
                    op: repeat_op,
                    line_count,
                    col_count,
                    dollar: rect.dollar,
                });
                let (changes, cursor_after) =
                    compute_block_indent(rope, rect, shift_right, effective_count);
                self.transition_mode(VimMode::Normal, ctx);
                self.queue_multi_edit_tx(
                    snap.buf_id,
                    snap.view_id,
                    changes,
                    Selection::cursor(cursor_after),
                    None,
                    ctx,
                );
                PluginDispatch::Handled
            }
            '/' | '?' | 'n' | 'N' => {
                self.try_handle_search_key(c, count, false, false, snap, ctx)
                    .unwrap_or(PluginDispatch::Handled)
            }
            _ => PluginDispatch::Handled,
        }
    }

    fn apply_visual_block_replace(
        &mut self,
        fill_char: char,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(anchor) = self.block_anchor else {
            self.transition_mode(VimMode::Normal, ctx);
            return;
        };
        let rect = BlockRect::from_anchor_and_head(
            &snap.rope,
            anchor,
            snap.selection.head,
            self.block_dollar,
        );
        self.record_visual_marks(snap);
        let (line_count, col_count) = rect.dimensions();
        self.repeat.record(RepeatableEdit::VisualBlock {
            op: VisualBlockOp::Replace { ch: fill_char },
            line_count,
            col_count,
            dollar: rect.dollar,
        });
        let (changes, cursor_after) = compute_block_replace(&snap.rope, rect, fill_char);
        self.transition_mode(VimMode::Normal, ctx);
        self.queue_multi_edit_tx(
            snap.buf_id,
            snap.view_id,
            changes,
            Selection::cursor(cursor_after),
            None,
            ctx,
        );
    }

    fn queue_planned_edit(
        &self,
        snap: &ActiveSnapshot,
        plan: PlannedEdit,
        ctx: &mut PluginContext<'_>,
    ) {
        if plan.changes.is_empty() {
            self.queue_cursor_tx(
                snap.buf_id,
                snap.view_id,
                Selection::cursor(plan.cursor),
                None,
                ctx,
            );
        } else {
            self.queue_changes_tx(
                snap.buf_id,
                snap.view_id,
                plan.changes,
                Selection::cursor(plan.cursor),
                None,
                ctx,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn queue_changes_tx(
        &self,
        buf_id: BufferId,
        view_id: ViewId,
        changes: Vec<TextChange>,
        selection: Selection,
        viewport: Option<Viewport>,
        ctx: &mut PluginContext<'_>,
    ) {
        let mut builder = Transaction::builder(buf_id)
            .target_view(view_id)
            .origin(self.origin())
            .changes(changes)
            .set_selections(SelectionSet::single(selection));
        if let Some(vp) = viewport {
            builder = builder.viewport(vp);
        }
        ctx.queue_transaction(builder.build());
    }

    fn complete_block_insert(
        &mut self,
        session: &BlockInsertSession,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let rope = &snap.rope;
        let head = clamp_insert_cursor(rope, snap.selection.head);
        if let Some((changes, cursor_after, inserted)) = finish_block_insert(rope, head, session) {
            self.repeat.record(RepeatableEdit::VisualBlockInsert {
                kind: session.kind,
                line_count: session.line_count,
                col_count: session.col_count,
                dollar: session.dollar,
                text: inserted,
            });
            self.transition_mode(VimMode::Normal, ctx);
            self.queue_multi_edit_tx(
                snap.buf_id,
                snap.view_id,
                changes,
                Selection::cursor(cursor_after),
                self.ensure_visible(rope, snap.viewport, cursor_after),
                ctx,
            );
            return;
        }
        if matches!(session.kind, BlockInsertKind::Change { .. }) {
            self.repeat.record(RepeatableEdit::VisualBlockInsert {
                kind: session.kind,
                line_count: session.line_count,
                col_count: session.col_count,
                dollar: session.dollar,
                text: String::new(),
            });
        }
        self.transition_mode(VimMode::Normal, ctx);
        self.queue_step_back_normal_cursor(rope, head, snap, ctx);
    }

    #[allow(clippy::too_many_arguments)]
    fn queue_edit_tx(
        &self,
        buf_id: BufferId,
        view_id: ViewId,
        start_byte: usize,
        old_end_byte: usize,
        inserted_text: String,
        selection: Selection,
        viewport: Option<Viewport>,
        ctx: &mut PluginContext<'_>,
    ) {
        let mut builder = Transaction::builder(buf_id)
            .target_view(view_id)
            .origin(self.origin())
            .replace(start_byte, old_end_byte, inserted_text)
            .set_selections(SelectionSet::single(selection));
        if let Some(vp) = viewport {
            builder = builder.viewport(vp);
        }
        ctx.queue_transaction(builder.build());
    }

    fn queue_selections_tx(
        &self,
        buf_id: BufferId,
        view_id: ViewId,
        selections: SelectionSet,
        viewport: Option<Viewport>,
        ctx: &mut PluginContext<'_>,
    ) {
        let mut builder = Transaction::builder(buf_id)
            .target_view(view_id)
            .origin(self.origin())
            .record_undo(false)
            .set_selections(selections);
        if let Some(vp) = viewport {
            builder = builder.viewport(vp);
        }
        ctx.queue_transaction(builder.build());
    }

    fn queue_multi_edit_tx(
        &self,
        buf_id: BufferId,
        view_id: ViewId,
        changes: Vec<TextChange>,
        selection: Selection,
        viewport: Option<Viewport>,
        ctx: &mut PluginContext<'_>,
    ) {
        let mut builder = Transaction::builder(buf_id)
            .target_view(view_id)
            .origin(self.origin())
            .set_selections(SelectionSet::single(selection));
        if changes.is_empty() {
            builder = builder.record_undo(false);
        } else {
            builder = builder.changes(changes);
        }
        if let Some(vp) = viewport {
            builder = builder.viewport(vp);
        }
        ctx.queue_transaction(builder.build());
    }

    fn queue_cursor_tx(
        &self,
        buf_id: BufferId,
        view_id: ViewId,
        selection: Selection,
        viewport: Option<Viewport>,
        ctx: &mut PluginContext<'_>,
    ) {
        let mut builder = Transaction::builder(buf_id)
            .target_view(view_id)
            .origin(self.origin())
            .record_undo(false)
            .set_selections(SelectionSet::single(selection));
        if let Some(vp) = viewport {
            builder = builder.viewport(vp);
        }
        ctx.queue_transaction(builder.build());
    }

    fn handle_vim_command(
        &mut self,
        name: &str,
        args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match name {
            "vim.escape" | "escape" => {
                self.clear_pending(ctx);
                if self.mode == VimMode::Insert {
                    self.finish_insert_session();
                }
                if self.owns_cmdline(ctx) {
                    ctx.clear_overlay();
                    self.cmdline_input.clear();
                }
                self.cmdline_kind = CmdlineKind::Ex;
                if let Some(snap) = ActiveSnapshot::capture(ctx) {
                    if self.mode == VimMode::Insert
                        && let Some(session) = self.block_insert.take()
                    {
                        self.repeat.clear_session();
                        self.complete_block_insert(&session, &snap, ctx);
                    } else if matches!(self.mode, VimMode::Insert | VimMode::Replace) {
                        self.finish_insert_or_replace_on_escape(&snap, ctx);
                    } else {
                        if matches!(
                            self.mode,
                            VimMode::Visual | VimMode::VisualLine | VimMode::VisualBlock
                        ) {
                            self.record_visual_marks(&snap);
                        }
                        let target = clamp_normal_cursor(&snap.rope, snap.selection.head);
                        self.transition_mode(VimMode::Normal, ctx);
                        self.queue_cursor_tx(
                            snap.buf_id,
                            snap.view_id,
                            Selection::cursor(target),
                            None,
                            ctx,
                        );
                    }
                } else {
                    self.repeat.clear_session();
                    self.transition_mode(VimMode::Normal, ctx);
                }
                PluginDispatch::Handled
            }
            MACRO_EXIT_CMD => {
                self.macros.exit_replay();
                PluginDispatch::Handled
            }
            SYNC_ACTIVE_BUFFER_CMD => {
                self.sync_active_view_buffer(ctx);
                PluginDispatch::Handled
            }
            "vim.ex" => {
                if let Some(cmd_str) = args.first() {
                    if !cmd_str.is_empty() {
                        self.registers.set_last_command(cmd_str.clone());
                    }
                    self.execute_ex_command(&ExCommand::parse(cmd_str), ctx);
                    return PluginDispatch::Handled;
                }
                PluginDispatch::Pass
            }
            "vim.ex_prefill" => {
                self.clear_pending(ctx);
                if self.mode == VimMode::Insert {
                    self.finish_insert_session();
                    self.repeat.clear_session();
                }
                self.cmdline_input = args.first().cloned().unwrap_or_default();
                self.cmdline_kind = CmdlineKind::Ex;
                self.transition_mode(VimMode::Command, ctx);
                self.open_cmdline_overlay(":", "Command", ctx);
                PluginDispatch::Handled
            }
            "vim.write" | "w" => {
                self.execute_ex_command(
                    &ExCommand::Write {
                        path: args.first().cloned(),
                    },
                    ctx,
                );
                PluginDispatch::Handled
            }
            "vim.quit" | "q" => {
                self.execute_ex_command(&ExCommand::Quit { force: false }, ctx);
                PluginDispatch::Handled
            }
            "vim.write_quit" | "wq" => {
                self.execute_ex_command(
                    &ExCommand::WriteQuit {
                        path: args.first().cloned(),
                    },
                    ctx,
                );
                PluginDispatch::Handled
            }
            "vim.saveas" | "saveas" => {
                let Some(path) = args.first() else {
                    return PluginDispatch::Pass;
                };
                self.execute_ex_command(
                    &ExCommand::SaveAs { path: path.clone() },
                    ctx,
                );
                PluginDispatch::Handled
            }
            "vim.enew" | "enew" => {
                let force = args.first().is_some_and(|a| a == "!" || a == "force");
                self.execute_ex_command(&ExCommand::Enew { force }, ctx);
                PluginDispatch::Handled
            }
            "vim.new" | "new" => {
                self.execute_ex_command(
                    &ExCommand::New {
                        path: args.first().cloned(),
                    },
                    ctx,
                );
                PluginDispatch::Handled
            }
            "vim.vnew" | "vnew" => {
                self.execute_ex_command(
                    &ExCommand::Vnew {
                        path: args.first().cloned(),
                    },
                    ctx,
                );
                PluginDispatch::Handled
            }
            "vim.edit" | "e" => {
                let Some(path) = args.first() else {
                    return PluginDispatch::Pass;
                };
                self.execute_ex_command(&ExCommand::Edit { path: path.clone() }, ctx);
                PluginDispatch::Handled
            }
            "vim.split" | "vim.split_horizontal" | "sp" => {
                self.execute_ex_command(
                    &ExCommand::Split {
                        direction: SplitDirection::Horizontal,
                        path: args.first().cloned(),
                    },
                    ctx,
                );
                PluginDispatch::Handled
            }
            "vim.vsplit" | "vim.split_vertical" | "vsp" => {
                self.execute_ex_command(
                    &ExCommand::Split {
                        direction: SplitDirection::Vertical,
                        path: args.first().cloned(),
                    },
                    ctx,
                );
                PluginDispatch::Handled
            }
            "vim.bnext" | "bn" => {
                self.execute_ex_command(&ExCommand::BufferNext { count: 1 }, ctx);
                PluginDispatch::Handled
            }
            "vim.bprev" | "bp" => {
                self.execute_ex_command(&ExCommand::BufferPrev { count: 1 }, ctx);
                PluginDispatch::Handled
            }
            "vim.tabnew" | "vim.tab_new" | "tabnew" => {
                self.execute_ex_command(
                    &ExCommand::TabNew {
                        path: args.first().cloned(),
                    },
                    ctx,
                );
                PluginDispatch::Handled
            }
            "vim.tabclose" | "tabclose" | "tabc" => {
                self.execute_ex_command(&ExCommand::TabClose { force: false }, ctx);
                PluginDispatch::Handled
            }
            "vim.tabnext" | "vim.tab_next" | "tabnext" | "tabn" => {
                self.execute_ex_command(&ExCommand::TabNext { count: 1 }, ctx);
                PluginDispatch::Handled
            }
            "vim.tabprev" | "vim.tab_prev" | "tabprev" | "tabp" => {
                self.execute_ex_command(&ExCommand::TabPrev { count: 1 }, ctx);
                PluginDispatch::Handled
            }
            "vim.tabonly" | "tabonly" | "tabo" => {
                self.execute_ex_command(&ExCommand::TabOnly, ctx);
                PluginDispatch::Handled
            }
            "vim.undo" => {
                ctx.queue_view_action(ViewAction::Undo(None));
                PluginDispatch::Handled
            }
            "vim.redo" => {
                ctx.queue_view_action(ViewAction::Redo(None));
                PluginDispatch::Handled
            }
            "vim.search_next" => {
                if let Some(dir) = self.last_search.as_ref().map(|q| q.direction) {
                    self.run_search(dir, 1, ctx);
                }
                PluginDispatch::Handled
            }
            "vim.search_prev" => {
                if let Some(dir) = self.last_search.as_ref().map(|q| q.direction.opposite()) {
                    self.run_search(dir, 1, ctx);
                }
                PluginDispatch::Handled
            }
            "vim.toggle_wrap" => {
                self.set_soft_wrap(None, ctx);
                PluginDispatch::Handled
            }
            "mode_vim.quickfix.select_index" => {
                if let Some(idx) = args.first().and_then(|s| s.parse::<usize>().ok()) {
                    self.quickfix.select_index(idx, ctx);
                }
                PluginDispatch::Handled
            }
            "mode_vim.quickfix.scroll" => {
                if let Some(delta) = args.first().and_then(|s| s.parse::<isize>().ok()) {
                    self.quickfix.scroll_overlay(delta, ctx);
                }
                PluginDispatch::Handled
            }
            "mode_vim.quickfix.confirm" => {
                self.quickfix.confirm_overlay(ctx);
                PluginDispatch::Handled
            }
            "mode_vim.spell_suggest.select_index" => {
                if let Some(idx) = args.first().and_then(|s| s.parse::<usize>().ok()) {
                    self.spell.select_index(idx, ctx);
                }
                PluginDispatch::Handled
            }
            "mode_vim.spell_suggest.scroll" => {
                if let Some(delta) = args.first().and_then(|s| s.parse::<isize>().ok()) {
                    self.spell.scroll_overlay(delta, ctx);
                }
                PluginDispatch::Handled
            }
            "mode_vim.spell_suggest.confirm" => {
                self.spell.confirm_overlay(self.origin(), ctx);
                PluginDispatch::Handled
            }
            _ => PluginDispatch::Pass,
        }
    }

    fn record_visual_marks(&mut self, snap: &ActiveSnapshot) {
        let rope = &snap.rope;
        let sel = snap.selection;
        let (start, end) = if self.mode == VimMode::VisualLine {
            let (lo_line, hi_line) = visual_line_range(rope, sel.anchor, sel.head);
            let s = line_bounds(rope, lo_line).0;
            let e = clamp_normal_cursor(rope, line_bounds(rope, hi_line).1);
            (s, e)
        } else if self.mode == VimMode::VisualBlock
            && let Some(anchor) = self.block_anchor
        {
            let rect = BlockRect::from_anchor_and_head(rope, anchor, sel.head, self.block_dollar);
            let s = top_left_cursor(rope, rect);
            let e = byte_at_line_char_col(rope, rect.bottom_line, rect.right_col, false);
            (s.min(e), s.max(e))
        } else {
            let a = clamp_normal_cursor(rope, sel.anchor);
            let b = clamp_normal_cursor(rope, sel.head);
            (a.min(b), a.max(b))
        };
        self.nav.set_visual_bounds(snap.buf_id, start, end);
    }

    fn jump_to_mark(
        &mut self,
        mark: char,
        linewise: bool,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(cur_buf) = ctx.workspace().buffer(snap.buf_id) else {
            return;
        };
        let cur_uri = cur_buf.uri().clone();
        let Some(target) = self
            .nav
            .resolve_mark(snap.buf_id, &cur_uri, snap.view_id, mark)
        else {
            ctx.set_status_message(Some(format!("E20: Mark not set: {mark}")));
            return;
        };
        let prev_head = clamp_normal_cursor(&snap.rope, snap.selection.head);
        self.nav.record_jump(snap.view_id, cur_uri, prev_head);

        match target {
            MarkTarget::SameBuffer { byte_offset } => {
                let pos = resolve_byte_in_rope(&snap.rope, byte_offset, linewise);
                self.move_cursor_with_visual_mode(pos, snap, ctx);
            }
            MarkTarget::OtherBuffer { uri, byte_offset } => {
                self.jump_to_uri_byte(&uri, byte_offset, linewise, snap, ctx);
            }
        }
    }

    fn apply_mark_operator(
        &mut self,
        op: Operator,
        mark: char,
        linewise: bool,
        reg: Option<char>,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(cur_buf) = ctx.workspace().buffer(snap.buf_id) else {
            return;
        };
        let cur_uri = cur_buf.uri().clone();
        let Some(MarkTarget::SameBuffer { byte_offset }) =
            self.nav.resolve_mark(snap.buf_id, &cur_uri, snap.view_id, mark)
        else {
            ctx.set_status_message(Some(format!("E20: Mark not set: {mark}")));
            return;
        };
        let head = clamp_normal_cursor(&snap.rope, snap.selection.head);
        let target = resolve_byte_in_rope(&snap.rope, byte_offset, linewise);
        if linewise {
            let l1 = snap.rope.byte_to_line(head);
            let l2 = snap.rope.byte_to_line(target);
            self.apply_line_range_operator(op, l1.min(l2), l1.max(l2), reg, 1, snap, ctx);
        } else {
            let lo = head.min(target);
            let hi = head.max(target);
            if lo < hi {
                self.apply_char_range_operator(op, lo, hi, reg, snap, ctx);
            }
        }
    }

    fn step_jumplist(
        &mut self,
        backward: bool,
        count: usize,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(cur_buf) = ctx.workspace().buffer(snap.buf_id) else {
            return;
        };
        let cur_uri = cur_buf.uri().clone();
        let head = clamp_normal_cursor(&snap.rope, snap.selection.head);
        let Some(entry) = self
            .nav
            .step_jumplist(snap.view_id, &cur_uri, head, backward, count)
        else {
            return;
        };
        self.jump_to_uri_byte(&entry.uri, entry.byte_offset, false, snap, ctx);
    }

    fn step_changelist(
        &mut self,
        backward: bool,
        count: usize,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let head = clamp_normal_cursor(&snap.rope, snap.selection.head);
        let raw_pos = match self
            .nav
            .step_changelist(snap.buf_id, head, backward, count)
        {
            ChangeStepOutcome::Moved(pos) => pos,
            ChangeStepOutcome::Empty => {
                ctx.set_status_message(Some("E664: changelist is empty".to_owned()));
                return;
            }
            ChangeStepOutcome::AtStart => {
                ctx.set_status_message(Some("At start of changelist".to_owned()));
                return;
            }
            ChangeStepOutcome::AtEnd => {
                ctx.set_status_message(Some("At end of changelist".to_owned()));
                return;
            }
        };
        let pos = clamp_normal_cursor(&snap.rope, raw_pos);
        self.move_cursor_with_visual_mode(pos, snap, ctx);
    }

    fn jump_to_uri_byte(
        &mut self,
        uri: &Uri,
        byte_offset: usize,
        linewise: bool,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        if let Some(cur_buf) = ctx.workspace().buffer(snap.buf_id)
            && cur_buf.uri() == uri
        {
            let pos = resolve_byte_in_rope(&snap.rope, byte_offset, linewise);
            self.move_cursor_with_visual_mode(pos, snap, ctx);
            return;
        }
        if let Some(target_buf_id) = ctx.workspace().buffer_id_for_uri(uri)
            && let Some(target_buf) = ctx.workspace().buffer(target_buf_id)
        {
            let (line, col_byte) =
                resolve_line_col_in_rope(target_buf.rope(), byte_offset, linewise);
            ctx.queue_view_action(ViewAction::Open {
                uri: uri.clone(),
                text: String::new(),
                base_revision: None,
                language_id: None,
            });
            ctx.queue_view_action(ViewAction::JumpTo {
                target_view: None,
                line,
                column_byte: col_byte,
            });
            return;
        }
        let request_id = ctx.send_system_request(SystemRequest::Read { uri: uri.clone() });
        self.pending_reads.push(PendingRead {
            request_id,
            uri: uri.clone(),
            jump_after: Some(PendingJumpTarget {
                byte_offset,
                linewise,
            }),
            record_jump_from: None,
        });
    }

    fn move_cursor_with_visual_mode(
        &self,
        target: usize,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let line = snap.rope.byte_to_line(target);
        let col = char_col_on_line(&snap.rope, line, target);
        let next_sel = match self.mode {
            VimMode::Visual | VimMode::VisualLine => Selection {
                anchor: snap.selection.anchor,
                head: target,
                goal_column: Some(col),
            },
            _ => Selection {
                anchor: target,
                head: target,
                goal_column: Some(col),
            },
        };
        let vp = self.ensure_visible(&snap.rope, snap.viewport, target);
        self.queue_cursor_tx(snap.buf_id, snap.view_id, next_sel, vp, ctx);
    }

    fn create_fold_range(
        &mut self,
        start_line: usize,
        end_line: usize,
        snap: &ActiveSnapshot,
        ctx: &mut PluginContext<'_>,
    ) {
        let max_line = snap.rope.len_lines().max(1).saturating_sub(1);
        let lo = start_line.min(end_line).min(max_line);
        let hi = start_line.max(end_line).min(max_line);
        if hi <= lo {
            return;
        }
        let fold = FoldRange {
            start_line: lo,
            end_line: hi,
            placeholder: None,
        };
        self.nav.remember_fold(snap.view_id, snap.buf_id, fold.clone());
        ctx.queue_view_action(ViewAction::AddFold {
            target_view: Some(snap.view_id),
            fold,
        });
        let cur_line = snap.rope.byte_to_line(clamp_normal_cursor(&snap.rope, snap.selection.head));
        if cur_line > lo && cur_line <= hi {
            let target = first_non_blank_byte(&snap.rope, lo, false);
            self.queue_cursor_tx(
                snap.buf_id,
                snap.view_id,
                Selection::cursor(target),
                self.ensure_visible(&snap.rope, snap.viewport, target),
                ctx,
            );
        }
    }

    fn toggle_fold_at_cursor(&mut self, snap: &ActiveSnapshot, ctx: &mut PluginContext<'_>) {
        let Some(view) = ctx.active_view() else {
            return;
        };
        let cur_line = snap.rope.byte_to_line(clamp_normal_cursor(&snap.rope, snap.selection.head));
        if NavState::find_closed_fold_at(view.folds(), cur_line).is_some() {
            self.open_fold_at_cursor(snap, ctx);
        } else {
            self.close_fold_at_cursor(snap, ctx);
        }
    }

    fn open_fold_at_cursor(&mut self, snap: &ActiveSnapshot, ctx: &mut PluginContext<'_>) {
        let Some(view) = ctx.active_view() else {
            return;
        };
        let active_folds = view.folds();
        self.nav
            .sync_active_folds(snap.view_id, snap.buf_id, active_folds);
        let cur_line = snap.rope.byte_to_line(clamp_normal_cursor(&snap.rope, snap.selection.head));
        let Some(fold) = NavState::find_closed_fold_at(active_folds, cur_line) else {
            ctx.set_status_message(Some("E490: No fold found".to_owned()));
            return;
        };
        ctx.queue_view_action(ViewAction::RemoveFold {
            target_view: Some(snap.view_id),
            start_line: fold.start_line,
        });
    }

    fn close_fold_at_cursor(&mut self, snap: &ActiveSnapshot, ctx: &mut PluginContext<'_>) {
        let Some(view) = ctx.active_view() else {
            return;
        };
        let active_folds = view.folds();
        self.nav
            .sync_active_folds(snap.view_id, snap.buf_id, active_folds);
        let cur_line = snap.rope.byte_to_line(clamp_normal_cursor(&snap.rope, snap.selection.head));
        let Some(fold) = self.nav.find_open_fold_at(
            snap.view_id,
            snap.buf_id,
            active_folds,
            &snap.rope,
            cur_line,
        ) else {
            ctx.set_status_message(Some("E490: No fold found".to_owned()));
            return;
        };
        let fold_start = fold.start_line;
        self.nav
            .remember_fold(snap.view_id, snap.buf_id, fold.clone());
        ctx.queue_view_action(ViewAction::AddFold {
            target_view: Some(snap.view_id),
            fold,
        });
        if cur_line > fold_start {
            let target = first_non_blank_byte(&snap.rope, fold_start, false);
            self.queue_cursor_tx(
                snap.buf_id,
                snap.view_id,
                Selection::cursor(target),
                self.ensure_visible(&snap.rope, snap.viewport, target),
                ctx,
            );
        }
    }

    fn close_all_folds(&mut self, snap: &ActiveSnapshot, ctx: &mut PluginContext<'_>) {
        let active_folds = ctx.active_view().map_or(&[][..], |v| v.folds());
        let all_folds = self.nav.collect_all_folds_for_close(
            snap.view_id,
            snap.buf_id,
            active_folds,
            &snap.rope,
        );
        let cur_line = snap.rope.byte_to_line(clamp_normal_cursor(&snap.rope, snap.selection.head));
        let enclosing_start = all_folds
            .iter()
            .filter(|f| f.start_line < cur_line && cur_line <= f.end_line)
            .map(|f| f.start_line)
            .min();
        for fold in all_folds {
            ctx.queue_view_action(ViewAction::AddFold {
                target_view: Some(snap.view_id),
                fold,
            });
        }
        if let Some(start_line) = enclosing_start {
            let target = first_non_blank_byte(&snap.rope, start_line, false);
            self.queue_cursor_tx(
                snap.buf_id,
                snap.view_id,
                Selection::cursor(target),
                self.ensure_visible(&snap.rope, snap.viewport, target),
                ctx,
            );
        }
    }

    fn open_all_folds(&mut self, snap: &ActiveSnapshot, ctx: &mut PluginContext<'_>) {
        if let Some(view) = ctx.active_view() {
            self.nav
                .sync_active_folds(snap.view_id, snap.buf_id, view.folds());
        }
        ctx.queue_view_action(ViewAction::ClearFolds {
            target_view: Some(snap.view_id),
        });
    }

    fn exec_ex_fold(&mut self, range: Option<&ExRange>, ctx: &mut PluginContext<'_>) {
        let Some(snap) = ActiveSnapshot::capture(ctx) else {
            return;
        };
        if let Some(r) = range {
            match self.resolve_range_for_snap(Some(r), false, &snap, ctx) {
                Ok((lo, hi)) => self.create_fold_range(lo, hi, &snap, ctx),
                Err(err) => ctx.set_status_message(Some(err)),
            }
        } else {
            self.close_fold_at_cursor(&snap, ctx);
        }
    }
}

impl Plugin for ModeVimPlugin {
    fn id(&self) -> &'static str {
        "mode_vim"
    }

    fn default_enabled(&self) -> bool {
        true
    }

    fn display_options(&self) -> Option<DisplayOptions> {
        Some(DisplayOptions {
            number: self.options.number,
            relativenumber: self.options.relativenumber,
            cursorline: self.options.cursorline,
        })
    }

    fn on_enable(&mut self, ctx: &mut PluginContext<'_>) {
        self.clear_pending(ctx);
        self.repeat.clear_session();
        self.cmdline_input.clear();
        self.cmdline_kind = CmdlineKind::Ex;
        self.current_insert_text.clear();
        self.insert_pending_register = false;
        self.macros.reset_runtime();
        self.last_active_view_buffer = ctx.active_view().map(|v| (v.id, v.buffer_id));
        self.transition_mode(VimMode::Normal, ctx);
    }

    fn on_disable(&mut self, ctx: &mut PluginContext<'_>) {
        self.clear_pending(ctx);
        self.repeat.clear_session();
        if self.owns_cmdline(ctx) {
            ctx.clear_overlay();
        }
        self.quickfix.force_close_overlay(ctx);
        self.spell.close_overlay(ctx);
        self.cmdline_input.clear();
        self.cmdline_kind = CmdlineKind::Ex;
        self.current_insert_text.clear();
        self.insert_pending_register = false;
        self.macros.reset_runtime();
        self.transition_mode(VimMode::Normal, ctx);
    }

    fn on_config_change(
        &mut self,
        settings: Option<&serde_json::Value>,
        ctx: &mut PluginContext<'_>,
    ) {
        self.workspace_root = settings
            .and_then(|s| s.get("workspace_root"))
            .and_then(serde_json::Value::as_str)
            .and_then(|raw| Uri::parse(raw).or_else(|_| Uri::file(raw)).ok());
        self.spell.apply_settings(settings, self.origin(), ctx);
        self.options.apply_settings_json(settings);
        self.options.spell = self.spell.is_enabled();
    }

    fn handle_intent(
        &mut self,
        intent: &EditIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match ctx.focus_target() {
            FocusTarget::Overlay(id) => {
                if id == quickfix::QF_OVERLAY_ID {
                    self.quickfix.handle_overlay_intent(intent, ctx)
                } else if id == spell::SPELL_OVERLAY_ID {
                    self.spell.handle_overlay_intent(intent, self.origin(), ctx)
                } else {
                    PluginDispatch::Pass
                }
            }
            FocusTarget::CommandLine => {
                if self.owns_cmdline(ctx) {
                    self.handle_cmdline_intent(intent, ctx)
                } else {
                    PluginDispatch::Pass
                }
            }
            FocusTarget::BufferView(_) => {
                self.sync_active_view_buffer(ctx);
                match self.mode {
                VimMode::Insert | VimMode::Replace => {
                    self.handle_insert_or_replace_intent(intent, ctx)
                }
                VimMode::Normal | VimMode::Visual | VimMode::VisualLine | VimMode::VisualBlock => {
                    match intent {
                    EditIntent::KeyChord(chord) => self.handle_modal_chord(chord, ctx),
                    EditIntent::Text(
                        ti @ (TextIntent::Undo
                        | TextIntent::Redo
                        | TextIntent::SetSelections { .. }),
                    ) => ActiveSnapshot::capture(ctx)
                        .map_or(PluginDispatch::Pass, |snap| {
                            self.handle_text_intent(&snap, ti, ctx)
                        }),
                    _ => PluginDispatch::Pass,
                }
                }
                VimMode::Command | VimMode::Search => PluginDispatch::Pass,
                }
            }
            FocusTarget::None => PluginDispatch::Pass,
        }
    }

    fn handle_command(
        &mut self,
        name: &str,
        args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        self.handle_vim_command(name, args, ctx)
    }

    fn commands(&self) -> Vec<CommandDescriptor> {
        vec![
            CommandDescriptor {
                id: "vim.enew".to_owned(),
                title: "New Buffer".to_owned(),
                category: "File".to_owned(),
            },
            CommandDescriptor {
                id: "vim.write".to_owned(),
                title: "Save File".to_owned(),
                category: "File".to_owned(),
            },
            CommandDescriptor {
                id: "vim.quit".to_owned(),
                title: "Close Window".to_owned(),
                category: "Window".to_owned(),
            },
            CommandDescriptor {
                id: "vim.write_quit".to_owned(),
                title: "Save and Close".to_owned(),
                category: "File".to_owned(),
            },
            CommandDescriptor {
                id: "vim.undo".to_owned(),
                title: "Undo".to_owned(),
                category: "Edit".to_owned(),
            },
            CommandDescriptor {
                id: "vim.redo".to_owned(),
                title: "Redo".to_owned(),
                category: "Edit".to_owned(),
            },
            CommandDescriptor {
                id: "vim.split".to_owned(),
                title: "Split Horizontal".to_owned(),
                category: "Window".to_owned(),
            },
            CommandDescriptor {
                id: "vim.vsplit".to_owned(),
                title: "Split Vertical".to_owned(),
                category: "Window".to_owned(),
            },
            CommandDescriptor {
                id: "vim.bnext".to_owned(),
                title: "Next Buffer".to_owned(),
                category: "Buffer".to_owned(),
            },
            CommandDescriptor {
                id: "vim.bprev".to_owned(),
                title: "Previous Buffer".to_owned(),
                category: "Buffer".to_owned(),
            },
            CommandDescriptor {
                id: "vim.tabnew".to_owned(),
                title: "New Tab".to_owned(),
                category: "Tab".to_owned(),
            },
            CommandDescriptor {
                id: "vim.tabclose".to_owned(),
                title: "Close Tab".to_owned(),
                category: "Tab".to_owned(),
            },
            CommandDescriptor {
                id: "vim.tabnext".to_owned(),
                title: "Next Tab".to_owned(),
                category: "Tab".to_owned(),
            },
            CommandDescriptor {
                id: "vim.tabprev".to_owned(),
                title: "Previous Tab".to_owned(),
                category: "Tab".to_owned(),
            },
            CommandDescriptor {
                id: "vim.tabonly".to_owned(),
                title: "Close Other Tabs".to_owned(),
                category: "Tab".to_owned(),
            },
            CommandDescriptor {
                id: "vim.toggle_wrap".to_owned(),
                title: "Toggle Soft Wrap".to_owned(),
                category: "View".to_owned(),
            },
        ]
    }

    fn on_transaction(&mut self, receipt: &TransactionReceipt, ctx: &mut PluginContext<'_>) {
        if receipt.text_changed {
            self.diff
                .on_transaction_text_changed(receipt.buffer_id, self.origin(), ctx);
            self.spell
                .refresh_buffer_id(receipt.buffer_id, self.origin(), ctx);
            if let Some(buf) = ctx.workspace().buffer(receipt.buffer_id) {
                self.nav.on_transaction(
                    receipt,
                    buf.rope(),
                    buf.uri(),
                    self.mode == VimMode::Insert,
                );
            }
            for exec in &mut self.pending_execs {
                if let Some(fr) = &mut exec.filter_range
                    && fr.buf_id == receipt.buffer_id
                {
                    let overlaps = receipt.delta.spans.iter().any(|s| {
                        s.old_end_byte > fr.start_byte && s.old_start_byte < fr.end_byte
                    });
                    if overlaps {
                        fr.stale = true;
                    }
                    fr.start_byte = receipt.delta.map_byte(fr.start_byte, MappingBias::Left);
                    fr.end_byte = receipt.delta.map_byte(fr.end_byte, MappingBias::Right);
                }
            }
            if self.options.hlsearch && self.hlsearch_active {
                self.refresh_search_highlights_for_buffer(receipt.buffer_id, ctx);
            }
        }
        if self.mode != VimMode::Normal || !receipt.text_changed {
            return;
        }
        let Some(snap) = ActiveSnapshot::capture(ctx) else {
            return;
        };
        let clamped = clamp_normal_cursor(&snap.rope, snap.selection.head);
        if clamped != snap.selection.head {
            self.queue_cursor_tx(
                snap.buf_id,
                snap.view_id,
                Selection::cursor(clamped),
                None,
                ctx,
            );
        }
    }

    fn on_buffer_open(&mut self, buffer_id: BufferId, ctx: &mut PluginContext<'_>) {
        self.diff.on_buffer_or_focus_event(self.origin(), ctx);
        self.spell.refresh_buffer_id(buffer_id, self.origin(), ctx);
        self.refresh_search_highlights_for_buffer(buffer_id, ctx);
        self.last_active_view_buffer = ctx.active_view().map(|v| (v.id, v.buffer_id));
    }

    fn on_buffer_close(&mut self, buffer_id: BufferId, _uri: &Uri, _ctx: &mut PluginContext<'_>) {
        self.nav.on_buffer_close(buffer_id);
        self.diff.on_buffer_close(buffer_id);
    }

    fn on_system_response(
        &mut self,
        id: Option<&RequestId>,
        response: &SystemResponse,
        ctx: &mut PluginContext<'_>,
    ) {
        if self.quickfix.on_system_response(id, response, ctx) {
            return;
        }
        if self.diff.on_system_response(id, response, ctx) {
            return;
        }
        match response {
            SystemResponse::Read {
                uri,
                content,
                base_revision,
                ..
            } => {
                let matched_idx = self.pending_reads.iter().position(|r| {
                    id.is_some_and(|rid| &r.request_id == rid) || &r.uri == uri
                });
                let Some(idx) = matched_idx else {
                    return;
                };
                let pending = self.pending_reads.remove(idx);
                if let Some((vid, from_uri, from_byte)) = pending.record_jump_from {
                    self.nav.record_jump(vid, from_uri, from_byte);
                }
                let language_id = infer_language_id(uri.path()).map(str::to_owned);
                ctx.queue_view_action(ViewAction::Open {
                    uri: uri.clone(),
                    text: content.clone(),
                    base_revision: Some(base_revision.clone()),
                    language_id,
                });
                if let Some(target) = pending.jump_after {
                    let rope = Rope::from_str(content);
                    let (line, col_byte) =
                        resolve_line_col_in_rope(&rope, target.byte_offset, target.linewise);
                    ctx.queue_view_action(ViewAction::JumpTo {
                        target_view: None,
                        line,
                        column_byte: col_byte,
                    });
                }
                ctx.set_status_message(Some(format!("Opened {}", uri.path())));
            }
            SystemResponse::WriteCasOk {
                uri,
                base_revision,
                ..
            } => {
                let Some(idx) = self.pending_writes.iter().position(|w| {
                    id.is_some_and(|rid| &w.request_id == rid)
                        || (id.is_none() && &w.target_uri == uri)
                }) else {
                    return;
                };
                let pending = self.pending_writes.remove(idx);
                let target_buf = if ctx.workspace().buffer(pending.buffer_id).is_some() {
                    pending.buffer_id
                } else if let Some(by_uri) = ctx.workspace().buffer_id_for_uri(uri) {
                    by_uri
                } else {
                    return;
                };
                if let Some(buf) = ctx.workspace().buffer(target_buf) {
                    if buf.uri() != uri {
                        if ctx
                            .workspace()
                            .buffer_id_for_uri(uri)
                            .is_some_and(|existing| existing != target_buf)
                        {
                            ctx.set_status_message(Some(format!(
                                "E139: File is loaded in another buffer: {}",
                                uri.path()
                            )));
                            return;
                        }
                        let language_id = infer_language_id(uri.path()).map(str::to_owned);
                        ctx.queue_view_action(ViewAction::RenameBufferUri {
                            buffer_id: target_buf,
                            new_uri: uri.clone(),
                            language_id,
                        });
                    }
                    let tx = Transaction::builder(target_buf)
                        .origin(self.origin())
                        .record_undo(false)
                        .mark_dirty(false)
                        .base_revision(Some(base_revision.clone()))
                        .build();
                    ctx.queue_transaction(tx);
                }
                if pending.close_on_ok {
                    let view_count = workspace_view_count(ctx.workspace());
                    if view_count > 1
                        && let Some(vid) = pending.view_id.or_else(|| ctx.active_view().map(|v| v.id))
                    {
                        ctx.queue_view_action(ViewAction::Close(vid));
                        ctx.set_status_message(Some(format!("Written {}", uri.path())));
                    } else {
                        ctx.set_status_message(Some(format!("Written {} (last view)", uri.path())));
                    }
                } else {
                    ctx.set_status_message(Some(format!("Written {}", uri.path())));
                }
            }
            SystemResponse::WriteCasConflict(conflict) => {
                let Some(idx) = self.pending_writes.iter().position(|w| {
                    id.is_some_and(|rid| &w.request_id == rid)
                        || (id.is_none() && w.target_uri == conflict.uri)
                }) else {
                    return;
                };
                self.pending_writes.remove(idx);
                ctx.set_status_message(Some(format!(
                    "Write conflict on {}: {}",
                    conflict.uri.path(),
                    conflict.message
                )));
            }
            SystemResponse::ExecOutput { stdout, stderr } => {
                if let Some(exec) = self
                    .pending_execs
                    .iter_mut()
                    .find(|e| id.is_some_and(|rid| &e.request_id == rid))
                {
                    exec.stdout.push_str(stdout);
                    exec.stderr.push_str(stderr);
                }
            }
            SystemResponse::ExecDone { exit_code } => {
                let Some(idx) = self
                    .pending_execs
                    .iter()
                    .position(|e| id.is_some_and(|rid| &e.request_id == rid))
                else {
                    return;
                };
                let pending = self.pending_execs.remove(idx);
                if let Some(fr) = pending.filter_range {
                    if *exit_code == Some(0) {
                        let Some(buf) = ctx.workspace().buffer(fr.buf_id) else {
                            ctx.set_status_message(Some("Filter aborted: buffer closed".to_owned()));
                            return;
                        };
                        if fr.stale {
                            ctx.set_status_message(Some(
                                "Filter aborted: buffer modified in range while command ran"
                                    .to_owned(),
                            ));
                            return;
                        }
                        let (mapped_start, mapped_end) = if buf.revision() == fr.base_rev {
                            (fr.start_byte, fr.end_byte)
                        } else if let Ok(mapped) = buf.map_range_from_revision(
                            fr.base_rev,
                            fr.orig_start,
                            fr.orig_end,
                            MappingBias::Left,
                            MappingBias::Right,
                        ) {
                            mapped
                        } else {
                            ctx.set_status_message(Some(
                                "Filter aborted: buffer revision changed too far to map range"
                                    .to_owned(),
                            ));
                            return;
                        };
                        let rope = buf.rope();
                        let safe_start = clamp_byte_to_char_boundary(rope, mapped_start);
                        let safe_end = clamp_byte_to_char_boundary(rope, mapped_end).max(safe_start);
                        let mut replacement = pending.stdout;
                        if !fr.had_trailing_nl {
                            if let Some(stripped) = replacement.strip_suffix('\n') {
                                replacement = stripped.to_owned();
                            }
                        } else if !replacement.is_empty() && !replacement.ends_with('\n') {
                            replacement.push('\n');
                        }
                        let cursor = clamp_normal_cursor(rope, safe_start);
                        let tx = Transaction::builder(fr.buf_id)
                            .target_view(fr.view_id)
                            .origin(self.origin())
                            .replace(safe_start, safe_end, replacement)
                            .set_selections(SelectionSet::single(Selection::cursor(cursor)))
                            .build();
                        ctx.queue_transaction(tx);
                        ctx.set_status_message(Some("Filtered lines".to_owned()));
                    } else {
                        let err_detail = pending.stderr.trim();
                        let msg = if err_detail.is_empty() {
                            format!(
                                "Command failed (exit {})",
                                exit_code.map_or_else(|| "?".to_owned(), |c| c.to_string())
                            )
                        } else {
                            format!(
                                "Command failed (exit {}): {err_detail}",
                                exit_code.map_or_else(|| "?".to_owned(), |c| c.to_string())
                            )
                        };
                        ctx.set_status_message(Some(msg));
                    }
                } else {
                    let out = pending.stdout.trim();
                    let err = pending.stderr.trim();
                    let msg = match (out.is_empty(), err.is_empty()) {
                        (false, true) => out.to_owned(),
                        (true, false) => err.to_owned(),
                        (false, false) => format!("{out}\n{err}"),
                        (true, true) => format!(
                            "Command exited ({})",
                            exit_code.map_or_else(|| "?".to_owned(), |c| c.to_string())
                        ),
                    };
                    ctx.set_status_message(Some(msg));
                }
            }
            SystemResponse::Error(err) => {
                let mut matched = false;
                if let Some(rid) = id {
                    if let Some(idx) = self
                        .pending_reads
                        .iter()
                        .position(|r| &r.request_id == rid)
                    {
                        let pending = self.pending_reads.remove(idx);
                        if err.code == ErrorCode::NotFound {
                            if let Some((vid, from_uri, from_byte)) = pending.record_jump_from {
                                self.nav.record_jump(vid, from_uri, from_byte);
                            }
                            let language_id =
                                infer_language_id(pending.uri.path()).map(str::to_owned);
                            let status_path = pending.uri.path().to_owned();
                            ctx.queue_view_action(ViewAction::Open {
                                uri: pending.uri,
                                text: String::new(),
                                base_revision: None,
                                language_id,
                            });
                            ctx.set_status_message(Some(format!("\"{status_path}\" [New File]")));
                            return;
                        }
                        matched = true;
                    }
                    if let Some(idx) = self
                        .pending_writes
                        .iter()
                        .position(|w| &w.request_id == rid)
                    {
                        self.pending_writes.remove(idx);
                        matched = true;
                    }
                    if let Some(idx) = self
                        .pending_execs
                        .iter()
                        .position(|e| &e.request_id == rid)
                    {
                        self.pending_execs.remove(idx);
                        matched = true;
                    }
                }
                if matched {
                    ctx.set_status_message(Some(format!("System error: {}", err.message)));
                }
            }
            _ => {}
        }
    }

    fn on_focus_change(
        &mut self,
        previous: &FocusTarget,
        current: &FocusTarget,
        ctx: &mut PluginContext<'_>,
    ) {
        if !matches!(current, FocusTarget::Overlay(id) if id == quickfix::QF_OVERLAY_ID) {
            self.quickfix.clear_stale_overlay_state();
        }
        if !matches!(current, FocusTarget::Overlay(id) if id == spell::SPELL_OVERLAY_ID) {
            self.spell.clear_stale_overlay_state();
        }
        self.diff.on_buffer_or_focus_event(self.origin(), ctx);
        if matches!(current, FocusTarget::BufferView(_)) {
            self.spell.refresh_active_buffer(self.origin(), ctx);
            self.refresh_active_search_highlights(ctx);
            self.last_active_view_buffer = ctx.active_view().map(|v| (v.id, v.buffer_id));
        }
        if *current == FocusTarget::CommandLine
            && matches!(self.mode, VimMode::Command | VimMode::Search)
        {
            return;
        }
        if *previous == FocusTarget::CommandLine
            && matches!(current, FocusTarget::BufferView(_))
            && !matches!(self.mode, VimMode::Command | VimMode::Search)
        {
            return;
        }
        self.clear_pending(ctx);
        if let (FocusTarget::BufferView(prev_vid), FocusTarget::BufferView(new_vid)) =
            (previous, current)
            && prev_vid != new_vid
        {
            self.nav.inherit_view_if_new(*prev_vid, *new_vid);
            self.nav.reset_insert_change();
        }
        if matches!(self.mode, VimMode::Command | VimMode::Search) {
            self.cmdline_input.clear();
            self.cmdline_kind = CmdlineKind::Ex;
            self.transition_mode(VimMode::Normal, ctx);
        } else if matches!(previous, FocusTarget::BufferView(_))
            && matches!(current, FocusTarget::BufferView(_))
            && previous != current
            && self.mode != VimMode::Normal
        {
            self.repeat.clear_session();
            if self.mode == VimMode::Insert {
                self.finish_insert_session();
            }
            self.transition_mode(VimMode::Normal, ctx);
        }
    }

    fn on_timeout(&mut self, event: &TimeoutEvent, ctx: &mut PluginContext<'_>) {
        if event.expired_operator.is_some() || self.pending.is_active() {
            self.clear_pending(ctx);
        }
    }
}

fn workspace_view_count(workspace: &Workspace) -> usize {
    workspace.view_count()
}

fn collect_tab_leaves(tab: &TabPage, out: &mut Vec<ViewId>) {
    if let Some(root) = &tab.root_split {
        root.collect_leaves(out);
    } else if let Some(vid) = tab.active_view {
        out.push(vid);
    }
}

fn another_view_displays_buffer(
    workspace: &Workspace,
    closing_view_id: ViewId,
    buf_id: BufferId,
) -> bool {
    let mut leaves = Vec::new();
    for tab in workspace.tabs() {
        leaves.clear();
        collect_tab_leaves(tab, &mut leaves);
        if leaves.iter().any(|&vid| {
            vid != closing_view_id
                && workspace.view(vid).is_some_and(|v| v.buffer_id == buf_id)
        }) {
            return true;
        }
    }
    false
}

fn active_tab_has_exclusive_dirty_buffer(workspace: &Workspace) -> bool {
    let active_idx = workspace.active_tab_index();
    let Some(active_tab) = workspace.active_tab() else {
        return false;
    };
    let mut active_leaves = Vec::new();
    collect_tab_leaves(active_tab, &mut active_leaves);

    let mut other_buffers = Vec::new();
    let mut leaves = Vec::new();
    for (idx, tab) in workspace.tabs().iter().enumerate() {
        if idx == active_idx {
            continue;
        }
        leaves.clear();
        collect_tab_leaves(tab, &mut leaves);
        for &vid in &leaves {
            if let Some(view) = workspace.view(vid) {
                other_buffers.push(view.buffer_id);
            }
        }
    }

    active_leaves.into_iter().any(|vid| {
        workspace
            .view(vid)
            .and_then(|v| workspace.buffer(v.buffer_id))
            .is_some_and(|buf| buf.is_dirty() && !other_buffers.contains(&buf.id()))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowDir {
    Left,
    Right,
    Up,
    Down,
}

fn cycle_split_leaf(workspace: &Workspace, current: ViewId, delta: isize) -> Option<ViewId> {
    let root = workspace.root_split()?;
    let mut leaves = Vec::new();
    root.collect_leaves(&mut leaves);
    let len = leaves.len();
    if len <= 1 {
        return None;
    }
    let idx = leaves.iter().position(|&id| id == current)?;
    let next = wrap_index_delta(idx, len, delta);
    leaves.get(next).copied()
}

fn collect_normalized_rects(
    node: &SplitNode,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    out: &mut Vec<(ViewId, [f32; 4])>,
) {
    match node {
        SplitNode::Leaf { view_id } => out.push((*view_id, [x, y, w, h])),
        SplitNode::Split {
            direction,
            ratio_milli,
            first,
            second,
        } => {
            let r = (*ratio_milli as f32 / 1000.0).clamp(0.1, 0.9);
            match direction {
                SplitDirection::Vertical => {
                    let w1 = w * r;
                    collect_normalized_rects(first, x, y, w1, h, out);
                    collect_normalized_rects(second, x + w1, y, w - w1, h, out);
                }
                SplitDirection::Horizontal => {
                    let h1 = h * r;
                    collect_normalized_rects(first, x, y, w, h1, out);
                    collect_normalized_rects(second, x, y + h1, w, h - h1, out);
                }
            }
        }
    }
}

fn neighbor_split_leaf(workspace: &Workspace, current: ViewId, dir: WindowDir) -> Option<ViewId> {
    let root = workspace.root_split()?;
    let mut rects = Vec::new();
    collect_normalized_rects(root, 0.0, 0.0, 1.0, 1.0, &mut rects);
    let (_, [cx, cy, cw, ch]) = rects.iter().find(|(id, _)| *id == current).copied()?;
    let center_x = cx + cw * 0.5;
    let center_y = cy + ch * 0.5;

    let mut best: Option<(ViewId, (bool, f32))> = None;
    for (vid, [rx, ry, rw, rh]) in rects {
        if vid == current {
            continue;
        }
        let r_cx = rx + rw * 0.5;
        let r_cy = ry + rh * 0.5;
        let overlap_y = ry < cy + ch - 1e-4 && ry + rh > cy + 1e-4;
        let overlap_x = rx < cx + cw - 1e-4 && rx + rw > cx + 1e-4;
        let (in_dir, overlaps_perp, primary_dist, secondary_dist) = match dir {
            WindowDir::Left => (
                rx + rw <= cx + 1e-4 || r_cx < center_x - 1e-4,
                overlap_y,
                center_x - r_cx,
                (center_y - r_cy).abs(),
            ),
            WindowDir::Right => (
                rx >= cx + cw - 1e-4 || r_cx > center_x + 1e-4,
                overlap_y,
                r_cx - center_x,
                (center_y - r_cy).abs(),
            ),
            WindowDir::Up => (
                ry + rh <= cy + 1e-4 || r_cy < center_y - 1e-4,
                overlap_x,
                center_y - r_cy,
                (center_x - r_cx).abs(),
            ),
            WindowDir::Down => (
                ry >= cy + ch - 1e-4 || r_cy > center_y + 1e-4,
                overlap_x,
                r_cy - center_y,
                (center_x - r_cx).abs(),
            ),
        };
        if !in_dir {
            continue;
        }
        let dist = primary_dist + secondary_dist * 0.5;
        let candidate = (overlaps_perp, dist);
        let is_better = match best {
            None => true,
            Some((_, (best_overlap, best_dist))) => {
                (candidate.0 && !best_overlap)
                    || (candidate.0 == best_overlap && candidate.1 < best_dist)
            }
        };
        if is_better {
            best = Some((vid, candidate));
        }
    }
    best.map(|(vid, _)| vid)
}

fn is_escape_chord(chord: &KeyChord) -> bool {
    chord.key == KeyCode::Escape
        || (chord.modifiers.ctrl
            && !chord.modifiers.alt
            && !chord.modifiers.meta
            && chord.key == KeyCode::Char('['))
}

const fn char_to_operator(c: char) -> Option<Operator> {
    match c {
        'd' => Some(Operator::Delete),
        'c' => Some(Operator::Change),
        'y' => Some(Operator::Yank),
        '>' => Some(Operator::Indent),
        '<' => Some(Operator::Outdent),
        '=' => Some(Operator::AutoIndent),
        _ => None,
    }
}

const fn single_char_motion(c: char, count: Option<usize>) -> Option<Motion> {
    match c {
        'h' => Some(Motion::Left),
        'j' => Some(Motion::Down),
        'k' => Some(Motion::Up),
        'l' => Some(Motion::Right),
        'w' => Some(Motion::WordForward),
        'b' => Some(Motion::WordBackward),
        'e' => Some(Motion::WordEnd),
        'W' => Some(Motion::BigWordForward),
        'B' => Some(Motion::BigWordBackward),
        'E' => Some(Motion::BigWordEnd),
        '%' => Some(Motion::MatchingBracket),
        '{' => Some(Motion::ParagraphBackward),
        '}' => Some(Motion::ParagraphForward),
        'H' => Some(Motion::ViewportTop),
        'M' => Some(Motion::ViewportMiddle),
        'L' => Some(Motion::ViewportBottom),
        '0' => Some(Motion::LineStart),
        '^' => Some(Motion::LineFirstNonBlank),
        '$' => Some(Motion::LineEnd),
        'G' => Some(Motion::FileEnd { line: count }),
        _ => None,
    }
}

fn strip_line_ending(s: &str) -> &str {
    let no_lf = s.strip_suffix('\n').unwrap_or(s);
    no_lf.strip_suffix('\r').unwrap_or(no_lf)
}

fn clamp_post_delete_normal(rope: &Rope, del_start: usize, del_end: usize) -> usize {
    let start = clamp_byte_to_char_boundary(rope, del_start);
    let end = clamp_byte_to_char_boundary(rope, del_end).max(start);
    let start_line = rope.byte_to_line(start);
    let (line_start, _, _) = line_bounds(rope, start_line);
    let end_line = rope.byte_to_line(end);
    let (_, end_content_end, _) = line_bounds(rope, end_line);

    let prefix_len = start.saturating_sub(line_start);
    let suffix_len = end_content_end.saturating_sub(end);

    if prefix_len == 0 && suffix_len == 0 {
        line_start
    } else if suffix_len > 0 {
        start
    } else {
        prev_char_byte(rope, start)
    }
}

fn clear_search_decoration_ops(buf: &Buffer) -> Vec<DecorationOp> {
    let has_search_dec = buf
        .decorations()
        .iter()
        .any(|d| d.namespace == SEARCH_DECORATION_NS);
    if has_search_dec {
        vec![DecorationOp::ClearNamespace(
            SEARCH_DECORATION_NS.to_owned(),
        )]
    } else {
        Vec::new()
    }
}

fn sync_search_decoration_ops(
    buf: &Buffer,
    regex: &Regex,
    enabled: bool,
    next_dec_id: &mut u64,
) -> Vec<DecorationOp> {
    if !enabled {
        return clear_search_decoration_ops(buf);
    }

    let desired = find_all_regex_matches(buf.rope(), regex, MAX_SEARCH_HIGHLIGHTS);
    let existing: Vec<(usize, usize)> = buf
        .decorations()
        .iter()
        .filter(|d| d.namespace == SEARCH_DECORATION_NS && d.kind == DecorationKind::Search)
        .map(|d| (d.start_byte, d.end_byte))
        .collect();
    if existing == desired {
        return Vec::new();
    }

    let mut ops = Vec::with_capacity(desired.len().saturating_add(1));
    if !existing.is_empty() {
        ops.push(DecorationOp::ClearNamespace(
            SEARCH_DECORATION_NS.to_owned(),
        ));
    }
    for (start_byte, end_byte) in desired {
        let id = DecorationId(*next_dec_id);
        *next_dec_id = next_dec_id.saturating_add(1);
        ops.push(DecorationOp::Add(Decoration {
            id,
            namespace: SEARCH_DECORATION_NS.to_owned(),
            kind: DecorationKind::Search,
            start_byte,
            end_byte,
            start_bias: MappingBias::Left,
            end_bias: MappingBias::Right,
            label: None,
            style_token: None,
        }));
    }
    ops
}

fn resolve_byte_in_rope(rope: &Rope, byte_offset: usize, linewise: bool) -> usize {
    let aligned = clamp_byte_to_char_boundary(rope, byte_offset);
    if linewise {
        let line = rope.byte_to_line(aligned);
        first_non_blank_byte(rope, line, false)
    } else {
        clamp_normal_cursor(rope, aligned)
    }
}

fn resolve_line_col_in_rope(rope: &Rope, byte_offset: usize, linewise: bool) -> (usize, usize) {
    let target = resolve_byte_in_rope(rope, byte_offset, linewise);
    let line = rope.byte_to_line(target);
    let line_start = rope.line_to_byte(line);
    (line, target.saturating_sub(line_start))
}
