use ropey::Rope;
use serde::Serialize;
use slimvim_core::wal::{
    WalError, WalRecord, WalReplayReport, WalSnapshot, WalTxEntry, WalTxKind, encode_wal_frame,
    replay_wal_bytes as core_replay_wal_bytes,
};
use slimvim_core::{
    Buffer, BufferId, BufferRevision, CoreError, Decoration, EditIntent, EditOrigin, KeyChord,
    KeyCode, Selection, SelectionSet, TextIntent, Transaction, ViewId, Workspace,
    diff_utf8_strings, line_content_col_utf16_to_utf8_byte, rope_line_content_byte_len,
};
use slimvim_plugins::{
    COMMAND_PALETTE_OVERLAY_ID, ClipboardPlugin, CommandDescriptor, CommandPalettePlugin,
    CommittedWalTx, ConflictHandle, ConflictPlugin, DispatchReport, ExCommand,
    FILE_BROWSER_OVERLAY_ID, FileBrowserPlugin, FocusTarget, HostBootstrap, HostError,
    LspClientPlugin, ModeTouchPlugin, ModeVimPlugin, OverlayKind, OverlaySpec, PICKER_OVERLAY_ID,
    PickerPlugin, PluginDispatch, QF_OVERLAY_ID, ResolvedTheme, SETTINGS_OVERLAY_ID,
    SPELL_OVERLAY_ID, SettingsPlugin, UiSettings, WHICH_KEY_OVERLAY_ID,
};
use slimvim_protocol::{
    BaseRevision, ConfigFile, SystemRequestEnvelope, SystemResponse, SystemResponseEnvelope,
    ThemeTokens, Uri, UriError, builtin_colorscheme,
};
use slimvim_render::RenderError;
use slimvim_render::atlas::{GlyphAtlas, clamp_dpr};
use slimvim_render::frame::{
    FrameContext, GLYPH_STRIDE_FLOATS, HitTarget, LayerKind, QUAD_STRIDE_FLOATS, RenderFrame,
    RenderLayer, ensure_view_cursor_visible, format_display_path,
    sync_workspace_viewports_with_gutter,
};
use slimvim_render::primitives::PRIMITIVE_STRIDE_FLOATS;
use std::collections::{BTreeSet, VecDeque};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error(transparent)]
    Render(#[from] RenderError),
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Host(#[from] HostError),
    #[error(transparent)]
    Wal(#[from] WalError),
    #[error(transparent)]
    Uri(#[from] UriError),
    #[error("invalid JSON payload: {0}")]
    Json(#[from] serde_json::Error),
    #[error("no active buffer or view")]
    NoActiveDocument,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WalOpMeta {
    pub kind: &'static str,
    pub uri: String,
}

struct PendingWalOp {
    meta: WalOpMeta,
    frame_bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DomTouchRow {
    pub line: usize,
    pub text: String,
    pub byte_start: usize,
    pub byte_end: usize,
    pub utf16_start: usize,
    pub utf16_end: usize,
    pub pinned: bool,
    pub has_selection: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DomTouchSelectionUtf16 {
    pub anchor_line: usize,
    pub anchor_col_utf16: usize,
    pub head_line: usize,
    pub head_col_utf16: usize,
    pub anchor_utf16: usize,
    pub head_utf16: usize,
    pub is_primary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DomTouchSnapshot {
    pub revision: u64,
    pub total_lines: usize,
    pub scroll_line: usize,
    pub height_rows: usize,
    pub dirty: bool,
    pub read_only: bool,
    pub undo_depth: usize,
    pub undo_node_count: usize,
    pub can_undo: bool,
    pub can_redo: bool,
    pub rows: Vec<DomTouchRow>,
    pub selections: Vec<DomTouchSelectionUtf16>,
}

struct PreBufferWalState {
    buffer_id: BufferId,
    uri: Uri,
    was_dirty: bool,
    base_revision: Option<BaseRevision>,
    language_id: Option<String>,
    base_buffer_revision: BufferRevision,
    base_rope: Option<Rope>,
    selections: SelectionSet,
    viewport: slimvim_core::Viewport,
}

/// Pure-Rust synchronous editor engine combining `HostBootstrap`, `GlyphAtlas`, and `RenderFrame`.
pub struct EditorEngine {
    host: HostBootstrap,
    conflict: ConflictHandle,
    atlas: GlyphAtlas,
    frame: RenderFrame,
    dpr: f32,
    width_px: u32,
    height_px: u32,
    touch_viewport_rows: Option<usize>,
    read_only: bool,
    next_wal_seq: u64,
    pending_wal_ops: VecDeque<PendingWalOp>,
    last_wal_frame: Vec<u8>,
    pending_clipboard_write: Option<String>,
    pointer_drag_view: Option<ViewId>,
    pointer_anchor_byte: Option<usize>,
    syntax_step_limit: Option<usize>,
    synthetic_clock_ms: u64,
    workspace_root: Option<String>,
}

impl EditorEngine {
    pub fn new(
        primary_font: &[u8],
        fallback_font: Option<&[u8]>,
        font_size_css: f32,
        line_height: f32,
        dpr: f32,
    ) -> Result<Self, EngineError> {
        let atlas = GlyphAtlas::new(primary_font, fallback_font, font_size_css, line_height, dpr)?;
        let mut host = HostBootstrap::new(Workspace::new());
        let conflict_plugin = ConflictPlugin::new();
        let conflict = conflict_plugin.handle();
        host.register_plugin(Box::new(conflict_plugin), 0)?;
        host.register_plugin(Box::new(LspClientPlugin::new()), 0)?;
        host.register_plugin(Box::new(PickerPlugin::new()), 0)?;
        host.register_plugin(Box::new(FileBrowserPlugin::new()), 0)?;
        host.register_plugin(Box::new(ModeTouchPlugin::new()), 10)?;
        let _ = host.set_plugin_enabled("mode_touch", false, 0);
        host.register_plugin(Box::new(ModeVimPlugin::new()), 20)?;
        host.register_plugin(Box::new(ClipboardPlugin::new()), 30)?;
        host.register_plugin(Box::new(SettingsPlugin::new()), 35)?;
        host.register_plugin(Box::new(CommandPalettePlugin::new()), 40)?;
        host.register_host_command(CommandDescriptor {
            id: "view.toggle_touch".to_owned(),
            title: "Toggle Touch / Desktop View".to_owned(),
            category: "View".to_owned(),
        });
        let mut engine = Self {
            host,
            conflict,
            atlas,
            frame: RenderFrame::default(),
            dpr: clamp_dpr(dpr),
            width_px: 800,
            height_px: 600,
            touch_viewport_rows: None,
            read_only: false,
            next_wal_seq: 1,
            pending_wal_ops: VecDeque::new(),
            last_wal_frame: Vec::new(),
            pending_clipboard_write: None,
            pointer_drag_view: None,
            pointer_anchor_byte: None,
            syntax_step_limit: None,
            synthetic_clock_ms: 1,
            workspace_root: None,
        };
        engine.rebuild_frame();
        Ok(engine)
    }

    #[must_use]
    pub const fn host(&self) -> &HostBootstrap {
        &self.host
    }

    pub fn register_plugin(
        &mut self,
        plugin: Box<dyn slimvim_plugins::Plugin>,
    ) -> Result<(), EngineError> {
        let now_ms = self.next_clock_ms();
        self.host.register_plugin(plugin, now_ms)?;
        Ok(())
    }

    pub fn set_syntax_step_limit(&mut self, limit: Option<usize>) {
        self.syntax_step_limit = limit;
    }

    pub fn set_styled_fonts(
        &mut self,
        bold_font: Option<&[u8]>,
        italic_font: Option<&[u8]>,
    ) -> Result<(), EngineError> {
        self.atlas.set_styled_fonts(bold_font, italic_font)?;
        self.rebuild_frame();
        Ok(())
    }

    pub fn set_workspace_root(&mut self, root_uri: &str) -> Result<(), EngineError> {
        let trimmed = root_uri.trim();
        self.workspace_root = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        let mut cfg = self.host.config().clone();
        inject_workspace_root_settings(&mut cfg, root_uri);
        let now_ms = self.next_clock_ms();
        self.host.apply_config(cfg, now_ms)?;
        self.sync_ui_settings_from_config();
        self.rebuild_frame();
        Ok(())
    }

    pub fn set_metrics(&mut self, font_size_css: f32, line_height: f32, dpr: f32) -> bool {
        self.dpr = clamp_dpr(dpr);
        let changed = self.atlas.set_metrics(font_size_css, line_height, self.dpr);
        if changed {
            self.sync_all_viewport_dimensions();
            if let Some(view_id) = self.host.workspace().active_view_id() {
                self.ensure_cursor_visible(view_id);
            }
            self.rebuild_frame();
        }
        changed
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32) {
        let w = width_px.max(1);
        let h = height_px.max(1);
        if self.width_px != w || self.height_px != h {
            self.width_px = w;
            self.height_px = h;
            self.sync_all_viewport_dimensions();
            if let Some(view_id) = self.host.workspace().active_view_id() {
                self.ensure_cursor_visible(view_id);
            }
            self.rebuild_frame();
        }
    }

    pub fn open_document(
        &mut self,
        uri_str: &str,
        text: &str,
        base_revision: Option<BaseRevision>,
        language_id: Option<&str>,
    ) -> Result<(), EngineError> {
        let uri = Uri::parse(uri_str)?;
        let inferred = language_id
            .filter(|s| !s.is_empty())
            .or_else(|| slimvim_plugins::infer_language_id(uri.path()));
        #[cfg(feature = "syntax")]
        let lang = inferred;
        #[cfg(not(feature = "syntax"))]
        let lang = {
            let _ = inferred;
            None
        };
        let now_ms = self.next_clock_ms();
        let (buf_id, _) = self.host.open_buffer(uri, text, base_revision, lang, now_ms)?;
        if let Some(limit) = self.syntax_step_limit
            && let Some(buf) = self.host.workspace_mut().buffer_mut(buf_id)
        {
            *buf = std::mem::replace(buf, Buffer::new(buf_id, buf.uri().clone(), ""))
                .with_syntax_step_limit(Some(limit));
        }
        if self.touch_viewport_rows.is_none() && self.host.active_mode() != "normal" {
            let esc_ms = self.next_clock_ms();
            let _ = self.host.dispatch_command("vim.escape", &[], esc_ms);
        }
        self.sync_all_viewport_dimensions();
        self.rebuild_frame();
        Ok(())
    }

    pub fn reload_document(
        &mut self,
        uri_str: &str,
        text: &str,
        base_revision: Option<BaseRevision>,
        language_id: Option<&str>,
    ) -> Result<(), EngineError> {
        let uri = Uri::parse(uri_str)?;
        let inferred = language_id
            .filter(|s| !s.is_empty())
            .or_else(|| slimvim_plugins::infer_language_id(uri.path()));
        #[cfg(feature = "syntax")]
        let lang = inferred;
        #[cfg(not(feature = "syntax"))]
        let lang = {
            let _ = inferred;
            None
        };
        self.host.replace_or_open_buffer(
            uri.clone(),
            text,
            base_revision,
            BufferRevision(0),
            lang,
            0,
        )?;
        let _ = self.host.dispatch_command(
            "conflict.dismiss_external",
            &[uri.as_str().to_owned()],
            0,
        );
        self.host.sync_focus_to_active_view();
        if self.touch_viewport_rows.is_none() && self.host.active_mode() != "normal" {
            let now_ms = self.next_clock_ms();
            let _ = self.host.dispatch_command("vim.escape", &[], now_ms);
        }
        if !self.read_only {
            self.pending_wal_ops.push_back(PendingWalOp {
                meta: WalOpMeta {
                    kind: "clear",
                    uri: uri.as_str().to_owned(),
                },
                frame_bytes: Vec::new(),
            });
        }
        self.sync_all_viewport_dimensions();
        self.rebuild_frame();
        Ok(())
    }

    pub fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
        self.rebuild_frame();
    }

    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn has_open_buffer(&self, uri_str: &str) -> Result<bool, EngineError> {
        let uri = Uri::parse(uri_str)?;
        Ok(self.host.workspace().buffer_id_for_uri(&uri).is_some())
    }

    pub fn is_buffer_dirty(&self, uri_str: &str) -> Result<bool, EngineError> {
        let uri = Uri::parse(uri_str)?;
        Ok(self
            .host
            .workspace()
            .buffer_id_for_uri(&uri)
            .and_then(|id| self.host.workspace().buffer(id))
            .is_some_and(Buffer::is_dirty))
    }

    #[must_use]
    pub fn pending_wal_op_count(&self) -> usize {
        self.pending_wal_ops.len()
    }

    pub fn pop_wal_op(&mut self) -> Option<WalOpMeta> {
        let op = self.pending_wal_ops.pop_front()?;
        self.last_wal_frame = op.frame_bytes;
        Some(op.meta)
    }

    pub fn take_wal_frame_bytes(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.last_wal_frame)
    }

    pub fn replay_wal_bytes(&mut self, bytes: &[u8]) -> Result<WalReplayReport, EngineError> {
        let report = core_replay_wal_bytes(self.host.workspace_mut(), bytes)?;
        self.host.sync_focus_to_active_view();
        self.next_wal_seq = self
            .next_wal_seq
            .max((report.applied_tx_count as u64).saturating_add(1));
        self.pending_wal_ops.clear();
        self.last_wal_frame.clear();
        self.sync_all_viewport_dimensions();
        if let Some(view_id) = self.host.workspace().active_view_id() {
            self.ensure_cursor_visible(view_id);
        }
        self.rebuild_frame();
        Ok(report)
    }

    pub fn active_overlay_json(&self) -> Result<Option<String>, EngineError> {
        match self.host.active_overlay() {
            Some(spec) => Ok(Some(serde_json::to_string(spec)?)),
            None => Ok(None),
        }
    }

    pub fn decorations_json(&self) -> Result<String, EngineError> {
        let decs = self
            .host
            .workspace()
            .active_view()
            .and_then(|v| self.host.workspace().buffer(v.buffer_id))
            .map(Buffer::decorations)
            .unwrap_or(&[]);
        Ok(serde_json::to_string(decs)?)
    }

    #[must_use]
    pub fn cursor_byte(&self) -> Option<usize> {
        let view = self.host.workspace().active_view()?;
        let buf = self.host.workspace().buffer(view.buffer_id)?;
        Some(view.selections().primary().head.min(buf.len_bytes()))
    }

    pub fn set_theme_json(&mut self, theme_json: &str) -> Result<(), EngineError> {
        let tokens: ThemeTokens = serde_json::from_str(theme_json)?;
        let mut cfg = self.host.config().clone();
        cfg.theme = tokens;
        let now_ms = self.next_clock_ms();
        self.host.apply_config(cfg, now_ms)?;
        self.rebuild_frame();
        Ok(())
    }

    pub fn set_config_json(&mut self, config_json: &str) -> Result<(), EngineError> {
        let mut cfg: ConfigFile = serde_json::from_str(config_json)?;
        if let Some(root_uri) = self.workspace_root.as_deref() {
            inject_workspace_root_settings(&mut cfg, root_uri);
        }
        let now_ms = self.next_clock_ms();
        self.host.apply_config(cfg, now_ms)?;
        self.sync_ui_settings_from_config();
        self.sync_all_viewport_dimensions();
        self.rebuild_frame();
        Ok(())
    }

    pub fn apply_local_ui_prefs_json(&mut self, prefs_json: &str) -> Result<(), EngineError> {
        let raw: serde_json::Value = serde_json::from_str(prefs_json)?;
        let Some(obj) = raw.as_object() else {
            return Ok(());
        };
        let mut cfg = self.host.config().clone();
        if let Some(theme_name) = obj.get("theme").and_then(serde_json::Value::as_str)
            && let Some(tokens) = builtin_colorscheme(theme_name)
        {
            cfg.theme = tokens;
        }
        let mut ui = UiSettings::from_config(&cfg);
        ui.merge_json_value(&raw);
        ui.apply_to_config(&mut cfg);
        let now_ms = self.next_clock_ms();
        self.host.apply_config(cfg, now_ms)?;
        self.sync_ui_settings_from_config();
        self.sync_all_viewport_dimensions();
        self.rebuild_frame();
        Ok(())
    }

    #[must_use]
    pub fn ui_settings(&self) -> UiSettings {
        let mut ui = UiSettings::from_config(self.host.config());
        if let Some(view) = self.host.workspace().active_view() {
            ui.soft_wrap = view.viewport.soft_wrap;
            ui.scrolloff = view.viewport.scrolloff;
            ui.relativenumber = view.viewport.relativenumber;
        }
        ui.clamped()
    }

    #[must_use]
    pub fn ui_settings_json(&self) -> String {
        #[derive(Serialize)]
        struct UiSettingsDto {
            theme: String,
            font_size: i32,
            line_height: f64,
            floating_opacity: f64,
            backdrop_blur: bool,
            soft_wrap: bool,
            scrolloff: usize,
            relativenumber: bool,
        }
        let ui = self.ui_settings();
        let dto = UiSettingsDto {
            theme: self.host.theme().name.clone(),
            font_size: ui.font_size_px(),
            line_height: f64::from(ui.line_height_hundredths()) / 100.0,
            floating_opacity: f64::from(ui.floating_opacity_hundredths()) / 100.0,
            backdrop_blur: ui.backdrop_blur,
            soft_wrap: ui.soft_wrap,
            scrolloff: ui.scrolloff,
            relativenumber: ui.relativenumber,
        };
        serde_json::to_string(&dto).unwrap_or_else(|_| "{}".to_owned())
    }

    pub fn set_decorations_json(
        &mut self,
        uri_str: &str,
        decorations_json: &str,
    ) -> Result<(), EngineError> {
        let uri = Uri::parse(uri_str)?;
        let Some(buf_id) = self.host.workspace().buffer_id_for_uri(&uri) else {
            return Err(EngineError::NoActiveDocument);
        };
        let decos: Vec<Decoration> = serde_json::from_str(decorations_json)?;
        let mut builder = Transaction::builder(buf_id)
            .origin(EditOrigin::System)
            .record_undo(false)
            .decoration_op(slimvim_core::DecorationOp::ClearAll);
        for d in decos {
            builder = builder.add_decoration(d);
        }
        let now_ms = self.next_clock_ms();
        self.host.apply_transaction(builder.build(), now_ms)?;
        self.rebuild_frame();
        Ok(())
    }

    pub fn handle_system_response_json(&mut self, envelope_json: &str) -> Result<bool, EngineError> {
        let envelope: SystemResponseEnvelope = serde_json::from_str(envelope_json)?;
        let theme_updated = matches!(envelope.response, SystemResponse::Config(_));
        let now_ms = self.next_clock_ms();
        let pre_states = self.capture_pre_wal_states();
        let prev_uri = self.active_uri();
        let prev_view = self.host.workspace().active_view_id();
        let prev_view_count = self.view_count();
        let prev_snapshot = self.conflict.snapshot();
        let prev_overlay = self.host.active_overlay().cloned();
        let prev_status = self.host.status_message().map(str::to_owned);

        let report = self.host.handle_system_response(envelope, now_ms)?;
        self.drain_host_clipboard_outbox();
        self.drain_conflict_wal_clears();
        self.record_wal_for_report(&pre_states, &report)?;

        let next_uri = self.active_uri();
        let next_snapshot = self.conflict.snapshot();
        let overlay_changed = self.host.active_overlay() != prev_overlay.as_ref();
        let status_changed = self.host.status_message() != prev_status.as_deref();
        let workspace_changed = !report.transactions.is_empty()
            || prev_uri != next_uri
            || prev_view != self.host.workspace().active_view_id()
            || prev_view_count != self.view_count();
        if workspace_changed || theme_updated || overlay_changed || status_changed {
            self.sync_ui_settings_from_config();
            self.sync_all_viewport_dimensions();
            if workspace_changed && let Some(view_id) = self.host.workspace().active_view_id() {
                self.ensure_cursor_visible(view_id);
            }
            self.rebuild_frame();
        }
        Ok(workspace_changed
            || theme_updated
            || prev_snapshot != next_snapshot
            || overlay_changed
            || status_changed)
    }

    pub fn take_outbound_requests_json(&mut self) -> Result<String, EngineError> {
        let reqs = self.host.drain_system_requests();
        Ok(serde_json::to_string(&reqs)?)
    }

    pub fn take_pending_clipboard_write(&mut self) -> Option<String> {
        self.pending_clipboard_write.take()
    }

    pub fn take_host_commands_json(&mut self) -> Result<String, EngineError> {
        let cmds = self.host.take_host_command_outbox();
        Ok(serde_json::to_string(&cmds)?)
    }

    fn drain_host_clipboard_outbox(&mut self) {
        if let Some(last) = self.host.take_clipboard_outbox().into_iter().last() {
            self.pending_clipboard_write = Some(last);
        }
    }

    pub fn dispatch_conflict_command(
        &mut self,
        command: &str,
        args: &[String],
    ) -> Result<bool, EngineError> {
        let now_ms = self.next_clock_ms();
        self.dispatch_command_internal(command, args, now_ms, true)
    }

    pub fn conflict_snapshot_json(&self) -> Result<String, EngineError> {
        Ok(serde_json::to_string(&self.conflict.snapshot())?)
    }

    fn drain_conflict_wal_clears(&mut self) {
        let uris = self.conflict.take_wal_clear_uris();
        if self.read_only {
            return;
        }
        for uri in uris {
            self.pending_wal_ops.push_back(PendingWalOp {
                meta: WalOpMeta {
                    kind: "clear",
                    uri: uri.as_str().to_owned(),
                },
                frame_bytes: Vec::new(),
            });
        }
    }

    pub fn apply_edit_intent_json(&mut self, intent_json: &str) -> Result<bool, EngineError> {
        let intent: EditIntent = serde_json::from_str(intent_json)?;
        let now_ms = self.next_clock_ms();
        self.apply_edit_intent_at(intent, now_ms)
    }

    pub fn apply_key_chord_json(
        &mut self,
        chord_or_intent_json: &str,
        now_ms: f64,
    ) -> Result<bool, EngineError> {
        let intent: EditIntent = match serde_json::from_str::<EditIntent>(chord_or_intent_json) {
            Ok(i) => i,
            Err(_) => EditIntent::KeyChord(serde_json::from_str::<KeyChord>(chord_or_intent_json)?),
        };
        self.apply_edit_intent_at(intent, clamp_now_ms(now_ms))
    }

    pub fn apply_text_intent_json(
        &mut self,
        intent_json: &str,
        now_ms: f64,
    ) -> Result<bool, EngineError> {
        let intent: EditIntent = match serde_json::from_str::<EditIntent>(intent_json) {
            Ok(i) => i,
            Err(_) => EditIntent::Text(serde_json::from_str::<TextIntent>(intent_json)?),
        };
        self.apply_edit_intent_at(intent, clamp_now_ms(now_ms))
    }

    pub fn dispatch_command(
        &mut self,
        name: &str,
        args: &[String],
        now_ms: f64,
    ) -> Result<bool, EngineError> {
        let ts = clamp_now_ms(now_ms);
        self.dispatch_command_internal(name, args, ts, false)
    }

    fn dispatch_command_internal(
        &mut self,
        name: &str,
        args: &[String],
        ts: u64,
        track_conflict_snapshot: bool,
    ) -> Result<bool, EngineError> {
        if self.read_only && self.is_command_mutating(name, args) {
            return Ok(false);
        }
        let pre_states = self.capture_pre_wal_states();
        let prev_uri = self.active_uri();
        let prev_snapshot = track_conflict_snapshot.then(|| self.conflict.snapshot());
        let report = self.host.dispatch_command(name, args, ts)?;
        self.drain_conflict_wal_clears();
        let next_uri = self.active_uri();
        let snapshot_changed = prev_snapshot
            .as_ref()
            .is_some_and(|prev| prev != &self.conflict.snapshot());
        let workspace_changed = !report.transactions.is_empty() || prev_uri != next_uri;
        self.finalize_host_dispatch(pre_states, &report, true)?;
        Ok(report.dispatch != PluginDispatch::Pass || workspace_changed || snapshot_changed)
    }

    pub fn tick_timeouts(&mut self, now_ms: f64) -> Result<bool, EngineError> {
        let ts = clamp_now_ms(now_ms);
        let pre_states = self.capture_pre_wal_states();
        let report = self.host.tick_timeouts_with_report(ts)?;
        if report.timed_out.is_none() && report.wal_txs.is_empty() && report.transactions.is_empty()
        {
            return Ok(false);
        }
        self.finalize_host_dispatch(pre_states, &report, true)
    }

    pub fn tick_idle_syntax(&mut self, max_steps: Option<usize>) -> Result<bool, EngineError> {
        let ids = self.host.workspace().buffer_ids();
        let mut progressed = false;
        for buf_id in ids {
            let needs_resume = self
                .host
                .workspace()
                .buffer(buf_id)
                .and_then(Buffer::syntax)
                .is_some_and(|s| !s.is_parse_complete());
            if !needs_resume {
                continue;
            }
            if let Some(buf) = self.host.workspace_mut().buffer_mut(buf_id)
                && buf.resume_syntax_parse(max_steps)?.is_some()
            {
                progressed = true;
            }
        }
        if progressed {
            self.rebuild_frame();
        }
        Ok(progressed)
    }

    pub fn drain_system_requests(&mut self) -> Vec<SystemRequestEnvelope> {
        self.host.drain_system_requests()
    }

    pub fn apply_edit_intent(&mut self, intent: EditIntent) -> Result<bool, EngineError> {
        let now_ms = self.next_clock_ms();
        self.apply_edit_intent_at(intent, now_ms)
    }

    pub fn apply_edit_intent_at(
        &mut self,
        intent: EditIntent,
        now_ms: u64,
    ) -> Result<bool, EngineError> {
        if self.read_only && self.intent_blocked_in_readonly(&intent) {
            return Ok(false);
        }

        if let EditIntent::Text(TextIntent::SetSelections {
            selections,
            primary_index,
        }) = &intent
            && let Some(view) = self.host.workspace().active_view()
            && let Some(buf) = self.host.workspace().buffer(view.buffer_id)
        {
            let mut sel_set = SelectionSet::from_vec(selections.clone(), *primary_index);
            sel_set.clamp_to_buffer(buf);
            if &sel_set == view.selections() {
                return Ok(false);
            }
        }

        let scroll_to_cursor = !matches!(
            intent,
            EditIntent::Text(TextIntent::SetSelections { .. })
        );
        let pre_states = self.capture_pre_wal_states();
        let prev_mode = self.host.active_mode().to_owned();
        let prev_overlay = self.host.active_overlay().cloned();
        let prev_view = self.host.workspace().active_view_id();
        let prev_views_count = self.view_count();
        let prev_pending_op = self
            .host
            .keymap_resolver()
            .pending_operator()
            .map(|p| p.operator.clone());
        let prev_pending_seq_len = self.host.keymap_resolver().pending_sequence().len();

        let report = self.host.dispatch_intent(intent.clone(), now_ms)?;

        if report.dispatch == PluginDispatch::Pass {
            if let Some(fallback) = self.host.apply_baseline_intent(&intent, now_ms)? {
                self.sync_all_viewport_dimensions();
                if fallback.scroll_to_cursor
                    && let Some(view_id) = self.host.workspace().active_view_id()
                {
                    self.ensure_cursor_visible(view_id);
                }
                self.record_wal_for_single_tx(&pre_states, (fallback.buffer_id, fallback.wal_tx))?;
                self.rebuild_frame();
                return Ok(true);
            }
            let pending_changed = self
                .host
                .keymap_resolver()
                .pending_operator()
                .map(|p| p.operator.clone())
                != prev_pending_op
                || self.host.keymap_resolver().pending_sequence().len() != prev_pending_seq_len;
            if pending_changed {
                self.rebuild_frame();
                return Ok(true);
            }
            return Ok(false);
        }

        let ui_changed = self.host.active_mode() != prev_mode
            || self.host.active_overlay() != prev_overlay.as_ref()
            || self.host.workspace().active_view_id() != prev_view
            || self.view_count() != prev_views_count
            || self
                .host
                .keymap_resolver()
                .pending_operator()
                .map(|p| p.operator.clone())
                != prev_pending_op
            || self.host.keymap_resolver().pending_sequence().len() != prev_pending_seq_len
            || !report.transactions.is_empty()
            || !report.wal_txs.is_empty()
            || report.timed_out.is_some();

        self.finalize_host_dispatch(pre_states, &report, scroll_to_cursor)?;
        Ok(ui_changed || report.dispatch != PluginDispatch::Pass)
    }

    fn finalize_host_dispatch(
        &mut self,
        pre_states: Vec<PreBufferWalState>,
        report: &DispatchReport,
        scroll_to_cursor: bool,
    ) -> Result<bool, EngineError> {
        self.drain_host_clipboard_outbox();
        self.sync_ui_settings_from_config();
        self.sync_all_viewport_dimensions();
        if !report.transactions.is_empty() || !report.wal_txs.is_empty() {
            if scroll_to_cursor && let Some(view_id) = self.host.workspace().active_view_id() {
                self.ensure_cursor_visible(view_id);
            }
            self.record_wal_for_report(&pre_states, report)?;
        }
        self.rebuild_frame();
        Ok(true)
    }

    pub fn set_touch_viewport_rows(&mut self, height_rows: Option<usize>, keep_cursor_visible: bool) {
        let next = height_rows.map(|r| r.max(1));
        self.touch_viewport_rows = next;
        let is_touch = next.is_some();
        let now_ms = self.next_clock_ms();
        let _ = self.host.set_plugin_enabled("mode_touch", is_touch, now_ms);
        let _ = self.host.set_plugin_enabled("mode_vim", !is_touch, now_ms);
        if is_touch {
            let _ = self.host.dispatch_command("mode_touch.activate", &[], now_ms);
        } else if self.host.active_mode() == "touch" {
            let _ = self.host.dispatch_command("vim.escape", &[], now_ms);
        }
        self.sync_all_viewport_dimensions();
        if keep_cursor_visible && let Some(view_id) = self.host.workspace().active_view_id() {
            self.ensure_cursor_visible(view_id);
        }
        self.rebuild_frame();
    }

    pub fn set_scroll_line(&mut self, scroll_line: usize) {
        let Some(view_id) = self.host.workspace().active_view_id() else {
            return;
        };
        let total_lines = self
            .host
            .workspace()
            .view(view_id)
            .and_then(|v| self.host.workspace().buffer(v.buffer_id))
            .map_or(1, Buffer::len_lines)
            .max(1);
        let clamped = scroll_line.min(total_lines.saturating_sub(1));
        if let Some(view) = self.host.workspace_mut().view_mut(view_id) {
            view.viewport.scroll_line = clamped;
        }
        self.rebuild_frame();
    }

    pub fn set_selections_utf16(
        &mut self,
        anchor_line: usize,
        anchor_col_utf16: usize,
        head_line: usize,
        head_col_utf16: usize,
    ) -> Result<bool, EngineError> {
        let Some(view) = self.host.workspace().active_view() else {
            return Ok(false);
        };
        let Some(buf) = self.host.workspace().buffer(view.buffer_id) else {
            return Ok(false);
        };
        let rope = buf.rope();
        let anchor = line_content_col_utf16_to_utf8_byte(rope, anchor_line, anchor_col_utf16);
        let head = line_content_col_utf16_to_utf8_byte(rope, head_line, head_col_utf16);
        self.apply_edit_intent(EditIntent::Text(TextIntent::SetSelections {
            selections: vec![Selection::new(anchor, head)],
            primary_index: 0,
        }))
    }

    pub fn reconcile_dom_block(
        &mut self,
        start_line: usize,
        end_line_inclusive: usize,
        new_block_text: &str,
        is_composition_commit: bool,
    ) -> Result<bool, EngineError> {
        let Some(view) = self.host.workspace().active_view() else {
            return Ok(false);
        };
        let Some(buf) = self.host.workspace().buffer(view.buffer_id) else {
            return Ok(false);
        };
        let total_lines = buf.len_lines();
        if total_lines == 0 || start_line >= total_lines {
            return Ok(false);
        }
        let end_line = end_line_inclusive.min(total_lines.saturating_sub(1));
        if start_line > end_line {
            return Ok(false);
        }

        let rope = buf.rope();
        let block_start_byte = rope.line_to_byte(start_line);
        let end_line_start = rope.line_to_byte(end_line);
        let end_line_content_len = buf.line_content_byte_len(end_line).unwrap_or(0);
        let block_end_byte = end_line_start.saturating_add(end_line_content_len);
        let old_block_len = block_end_byte.saturating_sub(block_start_byte);

        let orig_cursor_rel = view
            .selections()
            .primary()
            .head
            .checked_sub(block_start_byte)
            .filter(|&rel| rel <= old_block_len);

        let mut normalized_old = String::with_capacity(old_block_len);
        let mut norm_to_orig = Vec::with_capacity(old_block_len.saturating_add(1));
        let mut norm_cursor_hint = None;
        let mut orig_offset = 0usize;

        for line_idx in start_line..=end_line {
            let Some(line_slice) = rope.get_line(line_idx) else {
                return Ok(false);
            };
            let line_start_byte = rope.line_to_byte(line_idx);
            let content_bytes = rope_line_content_byte_len(line_slice);
            let line_start_char = rope.line_to_char(line_idx);
            let content_end_char = rope.byte_to_char(line_start_byte.saturating_add(content_bytes));
            let content_slice =
                line_slice.slice(..content_end_char.saturating_sub(line_start_char));
            for chunk in content_slice.chunks() {
                normalized_old.push_str(chunk);
            }
            for b in 0..content_bytes {
                let rel = orig_offset.saturating_add(b);
                if orig_cursor_rel == Some(rel) {
                    norm_cursor_hint = Some(norm_to_orig.len());
                }
                norm_to_orig.push(rel);
            }

            let content_end_rel = orig_offset.saturating_add(content_bytes);
            if line_idx < end_line {
                let eol_bytes = line_slice.len_bytes().saturating_sub(content_bytes);
                let next_rel = content_end_rel.saturating_add(eol_bytes);
                if orig_cursor_rel
                    .is_some_and(|rel| rel >= content_end_rel && rel < next_rel)
                {
                    norm_cursor_hint = Some(norm_to_orig.len());
                }
                norm_to_orig.push(content_end_rel);
                normalized_old.push('\n');
                orig_offset = next_rel;
            } else {
                if orig_cursor_rel == Some(content_end_rel) {
                    norm_cursor_hint = Some(norm_to_orig.len());
                }
                norm_to_orig.push(content_end_rel);
            }
        }

        let normalized_new: std::borrow::Cow<'_, str> = if new_block_text.contains("\r\n") {
            std::borrow::Cow::Owned(new_block_text.replace("\r\n", "\n"))
        } else {
            std::borrow::Cow::Borrowed(new_block_text)
        };

        let Some((norm_start, norm_end, text)) =
            diff_utf8_strings(&normalized_old, normalized_new.as_ref(), norm_cursor_hint)
        else {
            return Ok(false);
        };

        let rel_start = norm_to_orig.get(norm_start).copied().unwrap_or(0);
        let rel_end = norm_to_orig
            .get(norm_end)
            .copied()
            .unwrap_or(old_block_len);
        let abs_start = block_start_byte.saturating_add(rel_start);
        let abs_end = block_start_byte.saturating_add(rel_end);

        let text = if text.contains('\n')
            && block_edit_uses_crlf(buf, start_line, end_line, abs_start)
        {
            text.replace('\n', "\r\n")
        } else {
            text
        };

        let intent = if is_composition_commit {
            EditIntent::Text(TextIntent::CompositionCommit {
                start_byte: abs_start,
                end_byte: abs_end,
                text,
            })
        } else {
            let start_utf16 = buf.utf8_byte_to_utf16(abs_start);
            let end_utf16 = buf.utf8_byte_to_utf16(abs_end);
            EditIntent::Text(TextIntent::ReplaceRangeUtf16 {
                start_utf16,
                end_utf16,
                text,
            })
        };

        self.apply_edit_intent(intent)
    }

    #[must_use]
    pub fn dom_touch_snapshot(&self) -> Option<DomTouchSnapshot> {
        let view = self.host.workspace().active_view()?;
        let buf = self.host.workspace().buffer(view.buffer_id)?;
        let rope = buf.rope();

        let projection = view.project_viewport(buf);
        let mut visible_lines = BTreeSet::new();
        for row in &projection.rows {
            if row.virtual_line.is_none() {
                visible_lines.insert(row.logical_line);
            }
        }

        let mut selection_lines = BTreeSet::new();
        let primary_index = view.selections().primary_index();
        let mut selections = Vec::with_capacity(view.selections().selections().len());
        for (idx, sel) in view.selections().selections().iter().enumerate() {
            let (anchor_line, anchor_col_utf16) = buf.utf8_byte_to_line_col_utf16(sel.anchor);
            let (head_line, head_col_utf16) = buf.utf8_byte_to_line_col_utf16(sel.head);
            selection_lines.insert(anchor_line);
            selection_lines.insert(head_line);
            selections.push(DomTouchSelectionUtf16 {
                anchor_line,
                anchor_col_utf16,
                head_line,
                head_col_utf16,
                anchor_utf16: buf.utf8_byte_to_utf16(sel.anchor),
                head_utf16: buf.utf8_byte_to_utf16(sel.head),
                is_primary: idx == primary_index,
            });
        }

        let mut all_lines = BTreeSet::new();
        all_lines.extend(visible_lines.iter().copied());
        all_lines.extend(selection_lines.iter().copied());

        let mut rows = Vec::with_capacity(all_lines.len());
        for line in all_lines {
            let Some(line_slice) = rope.get_line(line) else {
                continue;
            };
            let byte_start = rope.line_to_byte(line);
            let content_len = rope_line_content_byte_len(line_slice);
            let byte_end = byte_start.saturating_add(content_len);
            let start_char = rope.line_to_char(line);
            let end_char = rope.byte_to_char(byte_end);
            let text = rope.slice(start_char..end_char).to_string();
            let utf16_start = buf.utf8_byte_to_utf16(byte_start);
            let utf16_end = buf.utf8_byte_to_utf16(byte_end);
            let pinned = !visible_lines.contains(&line);
            let has_selection = selection_lines.contains(&line);
            rows.push(DomTouchRow {
                line,
                text,
                byte_start,
                byte_end,
                utf16_start,
                utf16_end,
                pinned,
                has_selection,
            });
        }

        let undo_tree = buf.undo_tree();
        Some(DomTouchSnapshot {
            revision: buf.revision().0,
            total_lines: buf.len_lines().max(1),
            scroll_line: view.viewport.scroll_line,
            height_rows: view.viewport.height_rows,
            dirty: buf.is_dirty(),
            read_only: self.read_only,
            undo_depth: undo_tree.current_node_id(),
            undo_node_count: undo_tree.node_count(),
            can_undo: undo_tree.can_undo(),
            can_redo: undo_tree.can_redo(),
            rows,
            selections,
        })
    }

    #[must_use]
    pub fn dom_touch_snapshot_json(&self) -> String {
        self.dom_touch_snapshot()
            .and_then(|snap| serde_json::to_string(&snap).ok())
            .unwrap_or_else(|| "null".to_owned())
    }

    #[must_use]
    pub fn theme_css_vars_json(&self) -> String {
        serde_json::to_string(&self.host.theme().to_css_vars()).unwrap_or_else(|_| "{}".to_owned())
    }

    #[must_use]
    pub fn undo_node_count(&self) -> usize {
        self.host
            .workspace()
            .active_view()
            .and_then(|v| self.host.workspace().buffer(v.buffer_id))
            .map_or(0, |b| b.undo_tree().node_count())
    }

    pub fn mark_saved(&mut self, base_revision: Option<BaseRevision>) -> Result<(), EngineError> {
        let Some(view) = self.host.workspace().active_view() else {
            return Err(EngineError::NoActiveDocument);
        };
        let buffer_id = view.buffer_id;
        let view_id = view.id;
        let uri_str = self
            .host
            .workspace()
            .buffer(buffer_id)
            .map(|b| b.uri().as_str().to_owned());
        let tx = Transaction::builder(buffer_id)
            .target_view(view_id)
            .origin(EditOrigin::System)
            .record_undo(false)
            .mark_dirty(false)
            .base_revision(base_revision)
            .build();
        self.host.apply_transaction(tx, 0)?;
        self.host.notify_buffer_saved(buffer_id, 0)?;
        if let Some(ref uri) = uri_str {
            let _ = self
                .host
                .dispatch_command("conflict.dismiss_external", std::slice::from_ref(uri), 0);
        }
        if !self.read_only
            && let Some(uri) = uri_str
        {
            self.pending_wal_ops.push_back(PendingWalOp {
                meta: WalOpMeta { kind: "clear", uri },
                frame_bytes: Vec::new(),
            });
        }
        self.rebuild_frame();
        Ok(())
    }

    pub fn pointer_down(
        &mut self,
        x_px: f32,
        y_px: f32,
        button: u8,
        shift: bool,
        _ctrl: bool,
        _alt: bool,
    ) -> bool {
        if button != 0 {
            return false;
        }
        if let Some(overlay) = self.host.active_overlay().cloned() {
            if (overlay.captures_focus || overlay.id == WHICH_KEY_OVERLAY_ID)
                && overlay.kind != OverlayKind::CommandLine
            {
                return self.handle_overlay_pointer_down(&overlay, x_px, y_px);
            }
            return false;
        }
        let Some(hit) = self.hit_test(x_px, y_px) else {
            return false;
        };
        let Some((buf_id, target_byte, prev_anchor)) =
            self.resolve_hit_byte(&hit, self.host.active_mode() == "normal")
        else {
            return false;
        };

        if self.host.workspace().active_view_id() != Some(hit.view_id) {
            if self.host.workspace_mut().focus_view(hit.view_id).is_err() {
                return false;
            }
            self.host.sync_focus_to_active_view();
        }

        self.pointer_drag_view = Some(hit.view_id);
        let anchor = if shift { prev_anchor } else { target_byte };
        self.pointer_anchor_byte = Some(anchor);

        let sel = if anchor == target_byte {
            Selection::cursor(target_byte)
        } else {
            Selection::new(anchor, target_byte)
        };
        let tx = Transaction::builder(buf_id)
            .target_view(hit.view_id)
            .origin(EditOrigin::User)
            .record_undo(false)
            .set_selections(SelectionSet::single(sel))
            .build();
        let now_ms = self.next_clock_ms();
        if self.host.apply_transaction(tx, now_ms).is_err() {
            return false;
        }
        self.rebuild_frame();
        true
    }

    pub fn pointer_move(&mut self, x_px: f32, y_px: f32) -> bool {
        let Some(drag_view) = self.pointer_drag_view else {
            return false;
        };
        let Some(anchor) = self.pointer_anchor_byte else {
            return false;
        };
        let Some(hit) = self.frame.hit_test_view(
            self.host.workspace(),
            drag_view,
            x_px,
            y_px,
            self.atlas.cell_width,
            self.atlas.cell_height,
        ) else {
            return false;
        };
        let Some((buf_id, target_byte, _)) =
            self.resolve_hit_byte(&hit, self.host.active_mode() == "normal")
        else {
            return false;
        };
        let sel = if anchor == target_byte {
            Selection::cursor(target_byte)
        } else {
            Selection::new(anchor, target_byte)
        };
        let tx = Transaction::builder(buf_id)
            .target_view(drag_view)
            .origin(EditOrigin::User)
            .record_undo(false)
            .set_selections(SelectionSet::single(sel))
            .build();
        let now_ms = self.next_clock_ms();
        if self.host.apply_transaction(tx, now_ms).is_err() {
            return false;
        }
        self.rebuild_frame();
        true
    }

    pub fn pointer_up(&mut self, _x_px: f32, _y_px: f32) -> bool {
        let had = self.pointer_drag_view.is_some();
        self.pointer_drag_view = None;
        self.pointer_anchor_byte = None;
        had
    }

    pub fn wheel_scroll(
        &mut self,
        x_px: f32,
        y_px: f32,
        delta_rows: i32,
        delta_cols: i32,
    ) -> bool {
        if delta_rows == 0 && delta_cols == 0 {
            return false;
        }
        if let Some(overlay) = self.host.active_overlay().cloned() {
            if (overlay.captures_focus || overlay.id == WHICH_KEY_OVERLAY_ID)
                && overlay.kind != OverlayKind::CommandLine
            {
                return self.handle_overlay_wheel_scroll(&overlay, delta_rows);
            }
            return false;
        }
        let target_view_id = self
            .hit_test(x_px, y_px)
            .map(|h| h.view_id)
            .or_else(|| self.host.workspace().active_view_id());
        let Some(view_id) = target_view_id else {
            return false;
        };
        let Some(view) = self.host.workspace().view(view_id) else {
            return false;
        };
        let Some(buf) = self.host.workspace().buffer(view.buffer_id) else {
            return false;
        };
        let max_line = buf.len_lines().saturating_sub(1);
        let mut vp = view.viewport;
        let next_line = apply_signed_delta(vp.scroll_line, delta_rows).min(max_line);
        let next_col = if vp.soft_wrap {
            0
        } else {
            apply_signed_delta(vp.scroll_col, delta_cols)
        };
        if next_line == vp.scroll_line && next_col == vp.scroll_col {
            return false;
        }
        vp.scroll_line = next_line;
        vp.scroll_col = next_col;
        if let Some(view_mut) = self.host.workspace_mut().view_mut(view_id) {
            view_mut.viewport = vp;
        }
        self.rebuild_frame();
        true
    }

    fn handle_overlay_pointer_down(
        &mut self,
        overlay: &OverlaySpec,
        x_px: f32,
        y_px: f32,
    ) -> bool {
        if !self.frame.layers.iter().any(|l| l.kind == LayerKind::Overlay) {
            return false;
        }
        let cw = self.atlas.cell_width.max(1.0);
        let ch = self.atlas.cell_height.max(1.0);
        let geom = RenderFrame::overlay_box_geometry(
            self.frame.cols,
            self.frame.rows,
            cw,
            ch,
            self.width_px,
            self.height_px,
            overlay.items.len(),
            overlay.selected_index,
        );
        let inside = x_px >= geom.box_x
            && x_px < geom.box_x + geom.box_w
            && y_px >= geom.box_y
            && y_px < geom.box_y + geom.box_h;
        let now_ms = self.next_clock_ms();

        if !inside {
            let close_cmd = if overlay.id == FILE_BROWSER_OVERLAY_ID {
                Some("file_browser.close")
            } else if overlay.id == PICKER_OVERLAY_ID {
                Some("picker.close")
            } else if overlay.id == SETTINGS_OVERLAY_ID {
                Some("settings.close")
            } else if overlay.id == COMMAND_PALETTE_OVERLAY_ID {
                Some("palette.close")
            } else if overlay.id == WHICH_KEY_OVERLAY_ID {
                Some("which_key.close")
            } else if overlay.id.starts_with("lsp.") || overlay.id.starts_with("lsp_client.") {
                Some("lsp.dismiss")
            } else {
                None
            };
            if let Some(cmd) = close_cmd {
                return self
                    .dispatch_command_internal(cmd, &[], now_ms, false)
                    .unwrap_or(false);
            }
            return self
                .apply_edit_intent_at(
                    EditIntent::KeyChord(KeyChord {
                        key: KeyCode::Escape,
                        modifiers: slimvim_core::KeyModifiers::default(),
                    }),
                    now_ms,
                )
                .unwrap_or(false);
        }

        let row_rel = ((y_px - geom.box_y) / ch).floor() as isize;
        if row_rel < 2 || overlay.items.is_empty() {
            return true;
        }
        let row_offset = (row_rel - 2) as usize;
        if row_offset >= geom.max_items {
            return true;
        }
        let item_idx = geom.window_start + row_offset;
        if item_idx >= overlay.items.len() {
            return true;
        }

        let idx_arg = [item_idx.to_string()];
        if overlay.id == FILE_BROWSER_OVERLAY_ID {
            let _ = self.dispatch_command_internal(
                "file_browser.select_index",
                &idx_arg,
                now_ms,
                false,
            );
            let activate_ms = self.next_clock_ms();
            let _ = self.dispatch_command_internal(
                "file_browser.activate",
                &[],
                activate_ms,
                false,
            );
        } else if overlay.id == PICKER_OVERLAY_ID {
            let _ = self.dispatch_command_internal("picker.select_index", &idx_arg, now_ms, false);
            let confirm_ms = self.next_clock_ms();
            let _ = self.dispatch_command_internal("picker.confirm", &[], confirm_ms, false);
        } else if overlay.id == SETTINGS_OVERLAY_ID {
            let _ = self.dispatch_command_internal("settings.select_index", &idx_arg, now_ms, false);
            let activate_ms = self.next_clock_ms();
            let _ = self.dispatch_command_internal("settings.activate", &[], activate_ms, false);
        } else if overlay.id == COMMAND_PALETTE_OVERLAY_ID {
            let _ = self.dispatch_command_internal("palette.select_index", &idx_arg, now_ms, false);
            let confirm_ms = self.next_clock_ms();
            let _ = self.dispatch_command_internal("palette.confirm", &[], confirm_ms, false);
        } else if overlay.id == WHICH_KEY_OVERLAY_ID {
            let _ = self.dispatch_command_internal("which_key.select_index", &idx_arg, now_ms, false);
            let activate_ms = self.next_clock_ms();
            let _ = self.dispatch_command_internal("which_key.activate", &[], activate_ms, false);
        } else if overlay.id == QF_OVERLAY_ID {
            let _ = self.dispatch_command_internal(
                "mode_vim.quickfix.select_index",
                &idx_arg,
                now_ms,
                false,
            );
            let confirm_ms = self.next_clock_ms();
            let _ = self.dispatch_command_internal(
                "mode_vim.quickfix.confirm",
                &[],
                confirm_ms,
                false,
            );
        } else if overlay.id == SPELL_OVERLAY_ID {
            if self.read_only {
                return false;
            }
            let _ = self.dispatch_command_internal(
                "mode_vim.spell_suggest.select_index",
                &idx_arg,
                now_ms,
                false,
            );
            let confirm_ms = self.next_clock_ms();
            let _ = self.dispatch_command_internal(
                "mode_vim.spell_suggest.confirm",
                &[],
                confirm_ms,
                false,
            );
        } else if overlay.id.starts_with("lsp.") || overlay.id.starts_with("lsp_client.") {
            let _ = self.dispatch_command_internal(
                "lsp.completion_select",
                &idx_arg,
                now_ms,
                false,
            );
            let accept_ms = self.next_clock_ms();
            let _ = self.dispatch_command_internal(
                "lsp.completion_accept",
                &[],
                accept_ms,
                false,
            );
        }
        true
    }

    fn handle_overlay_wheel_scroll(&mut self, overlay: &OverlaySpec, delta_rows: i32) -> bool {
        if delta_rows == 0 || overlay.items.is_empty() {
            return false;
        }
        let now_ms = self.next_clock_ms();
        let delta_arg = [delta_rows.to_string()];
        if overlay.id == FILE_BROWSER_OVERLAY_ID {
            return self
                .dispatch_command_internal("file_browser.scroll", &delta_arg, now_ms, false)
                .unwrap_or(false);
        }
        if overlay.id == PICKER_OVERLAY_ID {
            return self
                .dispatch_command_internal("picker.scroll", &delta_arg, now_ms, false)
                .unwrap_or(false);
        }
        if overlay.id == SETTINGS_OVERLAY_ID {
            return self
                .dispatch_command_internal("settings.scroll", &delta_arg, now_ms, false)
                .unwrap_or(false);
        }
        if overlay.id == COMMAND_PALETTE_OVERLAY_ID {
            return self
                .dispatch_command_internal("palette.scroll", &delta_arg, now_ms, false)
                .unwrap_or(false);
        }
        if overlay.id == WHICH_KEY_OVERLAY_ID {
            return self
                .dispatch_command_internal("which_key.scroll", &delta_arg, now_ms, false)
                .unwrap_or(false);
        }
        if overlay.id == QF_OVERLAY_ID {
            return self
                .dispatch_command_internal("mode_vim.quickfix.scroll", &delta_arg, now_ms, false)
                .unwrap_or(false);
        }
        if overlay.id == SPELL_OVERLAY_ID {
            return self
                .dispatch_command_internal(
                    "mode_vim.spell_suggest.scroll",
                    &delta_arg,
                    now_ms,
                    false,
                )
                .unwrap_or(false);
        }
        if overlay.id.starts_with("lsp.") || overlay.id.starts_with("lsp_client.") {
            let len = overlay.items.len();
            let cur = overlay.selected_index.min(len.saturating_sub(1));
            let next = if delta_rows >= 0 {
                cur.saturating_add(delta_rows.unsigned_abs() as usize)
                    .min(len.saturating_sub(1))
            } else {
                cur.saturating_sub(delta_rows.unsigned_abs() as usize)
            };
            return self
                .dispatch_command_internal(
                    "lsp.completion_select",
                    &[next.to_string()],
                    now_ms,
                    false,
                )
                .unwrap_or(false);
        }
        false
    }

    #[must_use]
    pub fn hit_test(&self, x_px: f32, y_px: f32) -> Option<HitTarget> {
        self.frame.hit_test(
            self.host.workspace(),
            x_px,
            y_px,
            self.atlas.cell_width,
            self.atlas.cell_height,
        )
    }

    #[must_use]
    pub fn copy_selection_text(&self) -> Option<String> {
        self.host.workspace().active_selected_text()
    }

    pub fn paste_clipboard_text(&mut self, text: &str, now_ms: f64) -> Result<bool, EngineError> {
        if text.is_empty() {
            return Ok(false);
        }
        self.host.set_clipboard_text(text);
        self.apply_edit_intent_at(
            EditIntent::Text(TextIntent::Insert {
                text: text.to_owned(),
            }),
            clamp_now_ms(now_ms),
        )
    }

    pub fn rebuild_frame(&mut self) {
        let pending_op = self
            .host
            .keymap_resolver()
            .pending_operator()
            .map(|p| p.operator.as_str());
        let ctx = FrameContext {
            active_mode: self.host.active_mode(),
            pending_operator: pending_op,
            status_message: self.host.status_message(),
            active_overlay: self.host.active_overlay(),
            read_only: self.read_only,
            workspace_root: self.workspace_root.as_deref(),
            options: self.host.display_options(),
        };
        self.frame.rebuild_with_context(
            self.host.workspace(),
            self.host.theme(),
            &ctx,
            &mut self.atlas,
            self.width_px,
            self.height_px,
        );
    }

    #[must_use]
    pub fn layers(&self) -> &[RenderLayer] {
        &self.frame.layers
    }

    #[must_use]
    pub fn active_mode(&self) -> &str {
        self.host.active_mode()
    }

    #[must_use]
    pub fn active_view_id(&self) -> Option<ViewId> {
        self.host.workspace().active_view_id()
    }

    #[must_use]
    pub fn view_count(&self) -> usize {
        let Some(root) = self.host.workspace().root_split() else {
            return usize::from(self.host.workspace().active_view().is_some());
        };
        let mut leaves = Vec::new();
        root.collect_leaves(&mut leaves);
        leaves.len()
    }

    #[must_use]
    pub fn view_scroll_line(&self, view_id: ViewId) -> Option<usize> {
        self.host
            .workspace()
            .view(view_id)
            .map(|v| v.viewport.scroll_line)
    }

    #[must_use]
    pub fn view_cursor_byte(&self, view_id: ViewId) -> Option<usize> {
        self.host
            .workspace()
            .view(view_id)
            .map(|v| v.selections().primary().head)
    }

    #[must_use]
    pub fn status_message(&self) -> Option<&str> {
        self.host.status_message()
    }

    #[must_use]
    pub fn status_line_text(&self) -> &str {
        self.frame.status_text()
    }

    #[must_use]
    pub fn active_overlay(&self) -> Option<&OverlaySpec> {
        self.host.active_overlay()
    }

    #[must_use]
    pub fn cell_width(&self) -> f32 {
        self.atlas.cell_width
    }

    #[must_use]
    pub fn cell_height(&self) -> f32 {
        self.atlas.cell_height
    }

    #[must_use]
    pub fn cols(&self) -> usize {
        self.frame.cols
    }

    #[must_use]
    pub fn rows(&self) -> usize {
        self.frame.rows
    }

    #[must_use]
    pub fn gutter_cols(&self) -> usize {
        self.frame.gutter_cols
    }

    #[must_use]
    pub fn active_viewport(&self) -> Option<slimvim_core::Viewport> {
        self.host.workspace().active_view().map(|v| v.viewport)
    }

    #[must_use]
    pub fn default_bg_r(&self) -> f32 {
        self.frame.default_bg_rgba[0]
    }

    #[must_use]
    pub fn default_bg_g(&self) -> f32 {
        self.frame.default_bg_rgba[1]
    }

    #[must_use]
    pub fn default_bg_b(&self) -> f32 {
        self.frame.default_bg_rgba[2]
    }

    #[must_use]
    pub fn atlas_dirty(&self) -> bool {
        self.atlas.dirty
    }

    #[must_use]
    pub fn atlas_needs_full_upload(&self) -> bool {
        self.atlas.needs_full_upload
    }

    #[must_use]
    pub fn atlas_dirty_y_min(&self) -> u32 {
        self.atlas.dirty_y_min()
    }

    #[must_use]
    pub fn atlas_dirty_y_max(&self) -> u32 {
        self.atlas.dirty_y_max()
    }

    pub fn clear_atlas_dirty(&mut self) {
        self.atlas.clear_dirty();
    }

    #[must_use]
    pub fn atlas_width(&self) -> u32 {
        self.atlas.width
    }

    #[must_use]
    pub fn atlas_height(&self) -> u32 {
        self.atlas.height
    }

    #[must_use]
    pub fn atlas_bytes(&self) -> &[u8] {
        &self.atlas.pixels
    }

    #[must_use]
    pub fn bg_slice(&self) -> &[f32] {
        &self.frame.bg_instances
    }

    #[must_use]
    pub fn bg_count(&self) -> usize {
        self.frame.bg_instances.len() / QUAD_STRIDE_FLOATS
    }

    #[must_use]
    pub fn glyph_slice(&self) -> &[f32] {
        &self.frame.glyph_instances
    }

    #[must_use]
    pub fn glyph_count(&self) -> usize {
        self.frame.glyph_instances.len() / GLYPH_STRIDE_FLOATS
    }

    #[must_use]
    pub fn primitive_slice(&self) -> &[f32] {
        &self.frame.primitive_instances
    }

    #[must_use]
    pub fn primitive_count(&self) -> usize {
        self.frame.primitive_instances.len() / PRIMITIVE_STRIDE_FLOATS
    }

    #[must_use]
    pub fn overlay_slice(&self) -> &[f32] {
        &self.frame.overlay_instances
    }

    #[must_use]
    pub fn overlay_count(&self) -> usize {
        self.frame.overlay_instances.len() / QUAD_STRIDE_FLOATS
    }

    #[must_use]
    pub fn clip_x(&self) -> f32 {
        self.frame.clip_rect.x
    }

    #[must_use]
    pub fn clip_y(&self) -> f32 {
        self.frame.clip_rect.y
    }

    #[must_use]
    pub fn clip_w(&self) -> f32 {
        self.frame.clip_rect.w
    }

    #[must_use]
    pub fn clip_h(&self) -> f32 {
        self.frame.clip_rect.h
    }

    #[must_use]
    pub fn row_text(&self, row: usize) -> String {
        self.frame.row_texts.get(row).cloned().unwrap_or_default()
    }

    #[must_use]
    pub fn cursor_visual_row(&self) -> Option<usize> {
        self.frame.cursor_visual_row
    }

    #[must_use]
    pub fn cursor_visual_col(&self) -> Option<usize> {
        self.frame.cursor_visual_col
    }

    #[must_use]
    pub fn active_text(&self) -> String {
        let Some(view) = self.host.workspace().active_view() else {
            return String::new();
        };
        self.host
            .workspace()
            .buffer(view.buffer_id)
            .map(Buffer::text)
            .unwrap_or_default()
    }

    #[must_use]
    pub fn active_uri(&self) -> Option<String> {
        let view = self.host.workspace().active_view()?;
        let buf = self.host.workspace().buffer(view.buffer_id)?;
        Some(buf.uri().as_str().to_owned())
    }

    #[must_use]
    pub fn active_display_path(&self) -> Option<String> {
        self.active_uri()
            .map(|uri| format_display_path(&uri, self.workspace_root.as_deref()))
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.host
            .workspace()
            .active_view()
            .and_then(|v| self.host.workspace().buffer(v.buffer_id))
            .is_some_and(Buffer::is_dirty)
    }

    #[must_use]
    pub fn base_revision(&self) -> Option<BaseRevision> {
        self.host
            .workspace()
            .active_view()
            .and_then(|v| self.host.workspace().buffer(v.buffer_id))
            .and_then(|b| b.base_revision().cloned())
    }

    #[must_use]
    pub fn resolved_theme(&self) -> &ResolvedTheme {
        self.host.theme()
    }

    fn next_clock_ms(&mut self) -> u64 {
        let current = self.synthetic_clock_ms;
        self.synthetic_clock_ms = self.synthetic_clock_ms.saturating_add(10);
        current
    }

    fn resolve_hit_byte(&self, hit: &HitTarget, clamp_normal: bool) -> Option<(BufferId, usize, usize)> {
        let view = self.host.workspace().view(hit.view_id)?;
        let buf = self.host.workspace().buffer(view.buffer_id)?;
        let rope = buf.rope();
        let line = hit.logical_line.min(rope.len_lines().saturating_sub(1));
        let line_start = rope.line_to_byte(line);
        let content_len = buf.line_content_byte_len(line).unwrap_or(0);
        let mut target_byte = buf.clamp_byte_to_char_boundary(
            line_start.saturating_add(hit.byte_col.min(content_len)),
        );
        if clamp_normal && content_len > 0 && target_byte >= line_start.saturating_add(content_len) {
            let line_end_ch = rope.byte_to_char(line_start.saturating_add(content_len));
            if line_end_ch > 0 {
                target_byte = rope.char_to_byte(line_end_ch - 1).max(line_start);
            }
        }
        Some((view.buffer_id, target_byte, view.selections().primary().anchor))
    }

    fn intent_blocked_in_readonly(&self, intent: &EditIntent) -> bool {
        if !matches!(self.host.focus_target(), FocusTarget::BufferView(_)) {
            return match intent {
                EditIntent::Command { name, args } => self.is_command_mutating(name, args),
                EditIntent::KeyChord(chord) => {
                    if matches!(self.host.focus_target(), FocusTarget::CommandLine) {
                        return chord.key == KeyCode::Enter
                            && self.host.active_overlay().is_some_and(|overlay| {
                                overlay.kind == OverlayKind::CommandLine
                                    && overlay.prompt == ":"
                                    && is_ex_command_mutating(&overlay.input)
                            });
                    }
                    let Some(overlay) = self.host.active_overlay() else {
                        return false;
                    };
                    let no_mods =
                        !chord.modifiers.ctrl && !chord.modifiers.alt && !chord.modifiers.meta;
                    if overlay.id == FILE_BROWSER_OVERLAY_ID {
                        let is_browse = overlay.prompt == "browse> "
                            || overlay.prompt.starts_with("filter: ");
                        let is_create_or_rename =
                            overlay.prompt == "create> " || overlay.prompt == "rename> ";
                        let is_delete_confirm = overlay.prompt.starts_with("delete ");
                        return (is_browse
                            && no_mods
                            && matches!(chord.key, KeyCode::Char('a' | 'r' | 'd')))
                            || (is_create_or_rename && chord.key == KeyCode::Enter)
                            || (is_delete_confirm
                                && (chord.key == KeyCode::Enter
                                    || (no_mods && matches!(chord.key, KeyCode::Char('y' | 'Y')))));
                    }
                    if overlay.id == SETTINGS_OVERLAY_ID {
                        if no_mods && chord.key == KeyCode::Char('s') {
                            return true;
                        }
                        if no_mods
                            && matches!(chord.key, KeyCode::Enter | KeyCode::Char(' '))
                            && overlay
                                .items
                                .get(overlay.selected_index)
                                .is_some_and(|item| item.id == "save" || item.id == "action.save")
                        {
                            return true;
                        }
                    }
                    if overlay.id == SPELL_OVERLAY_ID {
                        return chord.key == KeyCode::Enter
                            || (no_mods && matches!(chord.key, KeyCode::Char('1'..='9')));
                    }
                    false
                }
                _ => false,
            };
        }
        match intent {
            EditIntent::Text(
                TextIntent::Insert { .. }
                | TextIntent::Delete { .. }
                | TextIntent::ReplaceRange { .. }
                | TextIntent::ReplaceRangeUtf16 { .. }
                | TextIntent::CompositionCommit { .. }
                | TextIntent::Undo
                | TextIntent::Redo,
            ) => true,
            EditIntent::Text(TextIntent::SetSelections { .. }) => false,
            EditIntent::Command { name, args } => self.is_command_mutating(name, args),
            EditIntent::KeyChord(chord) => {
                if self.host.active_mode() == "insert" {
                    return chord.key != KeyCode::Escape;
                }
                match chord.key {
                    KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Home
                    | KeyCode::End
                    | KeyCode::PageUp
                    | KeyCode::PageDown
                    | KeyCode::Escape => false,
                    KeyCode::Char(c) if chord.modifiers.ctrl => {
                        !matches!(c.to_ascii_lowercase(), 'd' | 'u' | 'w' | 'p')
                    }
                    KeyCode::Char(c) if !chord.modifiers.alt && !chord.modifiers.meta => {
                        !matches!(
                            c,
                            'h' | 'j'
                                | 'k'
                                | 'l'
                                | 'w'
                                | 'b'
                                | 'e'
                                | '0'
                                | '^'
                                | '$'
                                | 'g'
                                | 'G'
                                | 'f'
                                | 'F'
                                | 't'
                                | 'T'
                                | 'n'
                                | 'N'
                                | '/'
                                | '?'
                                | ':'
                                | 'v'
                                | 'V'
                        )
                    }
                    _ => true,
                }
            }
        }
    }

    fn capture_pre_wal_states(&self) -> Vec<PreBufferWalState> {
        let ws = self.host.workspace();
        let active_view = ws.active_view();
        ws.buffer_ids()
            .into_iter()
            .filter_map(|buf_id| {
                let buf = ws.buffer(buf_id)?;
                let (selections, viewport) = active_view
                    .filter(|v| v.buffer_id == buf_id)
                    .map_or_else(
                        || (SelectionSet::default(), slimvim_core::Viewport::default()),
                        |v| (v.selections().clone(), v.viewport),
                    );
                Some(PreBufferWalState {
                    buffer_id: buf_id,
                    uri: buf.uri().clone(),
                    was_dirty: buf.is_dirty(),
                    base_revision: buf.base_revision().cloned(),
                    language_id: buf.syntax().map(|s| s.language().id().to_owned()),
                    base_buffer_revision: buf.revision(),
                    base_rope: (!buf.is_dirty()).then(|| buf.rope().clone()),
                    selections,
                    viewport,
                })
            })
            .collect()
    }

    fn record_wal_for_single_tx(
        &mut self,
        pre_states: &[PreBufferWalState],
        committed: (BufferId, CommittedWalTx),
    ) -> Result<(), EngineError> {
        self.record_wal_entries(pre_states, &[committed.1])
    }

    fn record_wal_for_report(
        &mut self,
        pre_states: &[PreBufferWalState],
        report: &DispatchReport,
    ) -> Result<(), EngineError> {
        self.record_wal_entries(pre_states, &report.wal_txs)
    }

    fn record_wal_entries(
        &mut self,
        pre_states: &[PreBufferWalState],
        wal_txs: &[CommittedWalTx],
    ) -> Result<(), EngineError> {
        if self.read_only {
            return Ok(());
        }

        // Track clean -> dirty snapshots and dirty -> clean clears
        let mut emitted_snapshot: Vec<BufferId> = Vec::new();
        for pre in pre_states {
            let Some(buf) = self.host.workspace().buffer(pre.buffer_id) else {
                continue;
            };
            if pre.was_dirty && !buf.is_dirty() {
                self.pending_wal_ops.push_back(PendingWalOp {
                    meta: WalOpMeta {
                        kind: "clear",
                        uri: pre.uri.as_str().to_owned(),
                    },
                    frame_bytes: Vec::new(),
                });
            }
        }

        for tx in wal_txs {
            if let WalTxKind::Apply {
                changes,
                mark_dirty,
                base_revision_update,
                ..
            } = &tx.kind
                && changes.is_empty()
                && mark_dirty.is_none()
                && base_revision_update.is_none()
            {
                continue;
            }
            let Some(buf) = self.host.workspace().buffer(tx.buffer_id) else {
                continue;
            };
            if !buf.is_dirty() {
                continue;
            }
            if !emitted_snapshot.contains(&tx.buffer_id)
                && let Some(pre) = pre_states.iter().find(|p| p.buffer_id == tx.buffer_id)
                && !pre.was_dirty
                && let Some(base_rope) = &pre.base_rope
            {
                let snap = WalSnapshot {
                    uri: pre.uri.clone(),
                    base_revision: pre.base_revision.clone(),
                    language_id: pre.language_id.clone(),
                    base_text: base_rope.to_string(),
                    base_buffer_revision: pre.base_buffer_revision,
                    selections: pre.selections.clone(),
                    viewport: pre.viewport,
                };
                let frame_bytes = encode_wal_frame(&WalRecord::Snapshot(snap))?;
                self.pending_wal_ops.push_back(PendingWalOp {
                    meta: WalOpMeta {
                        kind: "snapshot",
                        uri: pre.uri.as_str().to_owned(),
                    },
                    frame_bytes,
                });
                emitted_snapshot.push(tx.buffer_id);
            }

            let seq = self.next_wal_seq;
            self.next_wal_seq = self.next_wal_seq.saturating_add(1);
            let uri = buf.uri().clone();
            let uri_str = uri.as_str().to_owned();
            let entry = WalTxEntry {
                uri,
                seq,
                from_rev: tx.from_rev,
                to_rev: tx.to_rev,
                kind: tx.kind.clone(),
            };
            let frame_bytes = encode_wal_frame(&WalRecord::Tx(entry))?;
            self.pending_wal_ops.push_back(PendingWalOp {
                meta: WalOpMeta {
                    kind: "tx",
                    uri: uri_str,
                },
                frame_bytes,
            });
        }

        Ok(())
    }

    fn sync_ui_settings_from_config(&mut self) {
        let ui = UiSettings::from_config(self.host.config());
        let metrics_changed = self
            .atlas
            .set_metrics(ui.font_size, ui.line_height, self.dpr);
        if metrics_changed {
            self.sync_all_viewport_dimensions();
            if let Some(view_id) = self.host.workspace().active_view_id() {
                self.ensure_cursor_visible(view_id);
            }
        }
    }

    fn sync_all_viewport_dimensions(&mut self) {
        let display = self.host.display_options();
        let show_gutter = display.number || display.relativenumber;
        sync_workspace_viewports_with_gutter(
            self.host.workspace_mut(),
            &self.atlas,
            self.width_px,
            self.height_px,
            self.touch_viewport_rows,
            show_gutter,
        );
    }

    fn ensure_cursor_visible(&mut self, view_id: ViewId) {
        ensure_view_cursor_visible(self.host.workspace_mut(), view_id);
    }

    fn is_command_mutating(&self, name: &str, args: &[String]) -> bool {
        if name == "vim.ex" {
            return args.first().is_some_and(|raw| is_ex_command_mutating(raw));
        }
        if name == "file_browser.action" {
            return args.first().is_some_and(|kind| {
                matches!(
                    kind.trim().to_ascii_lowercase().as_str(),
                    "create" | "rename" | "delete" | "confirm"
                )
            });
        }
        if name == "settings.activate" {
            return self.host.active_overlay().is_some_and(|ov| {
                ov.id == SETTINGS_OVERLAY_ID
                    && ov
                        .items
                        .get(ov.selected_index)
                        .is_some_and(|item| item.id == "save" || item.id == "action.save")
            });
        }
        matches!(
            name,
            "vim.write"
                | "w"
                | "vim.write_quit"
                | "wq"
                | "vim.saveas"
                | "saveas"
                | "vim.undo"
                | "vim.redo"
                | "conflict.save"
                | "conflict.keep_local"
                | "conflict.adopt_remote"
                | "conflict.save_as"
                | "clipboard.cut"
                | "clipboard.paste"
                | "lsp.completion_accept"
                | "lsp.confirm"
                | "settings.save"
                | "mode_vim.spell_suggest.confirm"
        )
    }
}

fn clamp_now_ms(raw: f64) -> u64 {
    if raw.is_finite() && raw >= 0.0 {
        raw.round() as u64
    } else {
        0
    }
}

fn apply_signed_delta(base: usize, delta: i32) -> usize {
    if delta >= 0 {
        base.saturating_add(delta as usize)
    } else {
        base.saturating_sub(delta.unsigned_abs() as usize)
    }
}

fn inject_workspace_root_settings(cfg: &mut ConfigFile, root_uri: &str) {
    let entries: &[(&str, &[&str])] = &[
        ("mode_vim", &["workspace_root"]),
        ("picker", &["root_uri"]),
        ("file_browser", &["workspace_root", "root_uri"]),
        ("settings", &["workspace_root", "root_uri"]),
    ];
    for &(plugin_id, keys) in entries {
        let entry = cfg
            .plugin_settings
            .entry(plugin_id.to_owned())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if !entry.is_object() {
            *entry = serde_json::Value::Object(serde_json::Map::new());
        }
        if let Some(map) = entry.as_object_mut() {
            for &key in keys {
                map.insert(
                    key.to_owned(),
                    serde_json::Value::String(root_uri.to_owned()),
                );
            }
        }
    }
}

fn is_ex_command_mutating(raw: &str) -> bool {
    matches!(
        ExCommand::parse(raw),
        ExCommand::Write { .. }
            | ExCommand::WriteQuit { .. }
            | ExCommand::SaveAs { .. }
            | ExCommand::Substitute { .. }
            | ExCommand::RepeatSubstitute { .. }
            | ExCommand::Global { .. }
            | ExCommand::Normal { .. }
            | ExCommand::Exec { .. }
            | ExCommand::DeleteLines { .. }
            | ExCommand::DiffGet
            | ExCommand::DiffPut
            | ExCommand::Fold { .. }
    )
}

fn line_ends_with_crlf(buf: &Buffer, line_idx: usize) -> Option<bool> {
    let line = buf.rope().get_line(line_idx)?;
    let content_bytes = rope_line_content_byte_len(line);
    let eol_bytes = line.len_bytes().saturating_sub(content_bytes);
    if eol_bytes == 0 {
        None
    } else {
        Some(eol_bytes == 2)
    }
}

fn block_edit_uses_crlf(
    buf: &Buffer,
    start_line: usize,
    end_line: usize,
    abs_start: usize,
) -> bool {
    let edit_line = buf.rope().byte_to_line(abs_start);
    if let Some(crlf) = line_ends_with_crlf(buf, edit_line) {
        return crlf;
    }
    if let Some(crlf) = (start_line..=end_line).find_map(|l| line_ends_with_crlf(buf, l)) {
        return crlf;
    }
    edit_line > 0 && line_ends_with_crlf(buf, edit_line.saturating_sub(1)).unwrap_or(false)
}
