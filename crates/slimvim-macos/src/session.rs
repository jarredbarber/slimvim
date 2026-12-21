use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use slimvim_core::{
    Buffer, BufferId, CoreError, DeleteDirection, EditIntent, EditOrigin, KeyCode, Selection,
    SelectionSet, TextIntent, Transaction, ViewId, Workspace, clamp_byte_to_char_boundary,
};
use slimvim_plugins::{
    ClipboardPlugin, HostBootstrap, HostError, ModeVimPlugin, PickerPlugin, PluginDispatch,
};
use slimvim_protocol::{
    BaseRevision, ConflictInfo, ErrorCode, RequestId, SystemRequest, SystemRequestEnvelope,
    SystemResponse, Uri,
};
use slimvim_render::atlas::GlyphAtlas;
use slimvim_render::frame::{RenderFrame, cursor_line_and_display_col};
use slimvim_system::{SystemBridge, SystemError, SystemProvider, WriteCasResult};
use thiserror::Error;

use crate::clipboard::{ClipboardAdapter, ClipboardError};

#[derive(Debug, Error)]
pub enum SessionError {
    #[error(transparent)]
    Render(#[from] slimvim_render::RenderError),
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Host(#[from] HostError),
    #[error(transparent)]
    System(#[from] SystemError),
    #[error(transparent)]
    Clipboard(#[from] ClipboardError),
    #[error("no active document to save")]
    NoActiveDocument,
    #[error("cannot write mem:// scratch buffer '{0}' without a file path")]
    ScratchBufferCannotSave(String),
    #[error("no system provider configured")]
    NoSystemProvider,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved(BaseRevision),
    Conflict(ConflictInfo),
}

pub struct EditorSession {
    host: HostBootstrap,
    atlas: GlyphAtlas,
    frame: RenderFrame,
    clipboard: ClipboardAdapter,
    runtime: Option<tokio::runtime::Handle>,
    provider: Option<Arc<dyn SystemProvider>>,
    bridge: Option<SystemBridge>,
    pending_direct_writes: HashMap<RequestId, BufferId>,
    next_direct_req_id: u64,
    width_px: u32,
    height_px: u32,
    font_size_css: f32,
    line_height: f32,
    status_override: Option<String>,
}

impl EditorSession {
    pub fn new_in_memory(
        primary_font: &[u8],
        fallback_font: Option<&[u8]>,
        font_size_css: f32,
        line_height: f32,
        dpr: f32,
        clipboard: ClipboardAdapter,
    ) -> Result<Self, SessionError> {
        Self::build(
            primary_font,
            fallback_font,
            font_size_css,
            line_height,
            dpr,
            clipboard,
            None,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_provider(
        primary_font: &[u8],
        fallback_font: Option<&[u8]>,
        font_size_css: f32,
        line_height: f32,
        dpr: f32,
        clipboard: ClipboardAdapter,
        runtime: tokio::runtime::Handle,
        provider: Arc<dyn SystemProvider>,
        workspace_root: Option<&Path>,
    ) -> Result<Self, SessionError> {
        Self::build(
            primary_font,
            fallback_font,
            font_size_css,
            line_height,
            dpr,
            clipboard,
            Some(runtime),
            Some(provider),
            workspace_root,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        primary_font: &[u8],
        fallback_font: Option<&[u8]>,
        font_size_css: f32,
        line_height: f32,
        dpr: f32,
        clipboard: ClipboardAdapter,
        runtime: Option<tokio::runtime::Handle>,
        provider: Option<Arc<dyn SystemProvider>>,
        workspace_root: Option<&Path>,
    ) -> Result<Self, SessionError> {
        let atlas = GlyphAtlas::new(primary_font, fallback_font, font_size_css, line_height, dpr)?;
        let mut host = HostBootstrap::new(Workspace::new());
        host.register_plugin(Box::new(ModeVimPlugin::new()), 0)?;
        let mut picker = PickerPlugin::new();
        if let Some(root) = workspace_root
            && let Ok(root_uri) = Uri::file(&root.to_string_lossy())
        {
            picker = picker.with_root_uri(root_uri);
        }
        host.register_plugin(Box::new(picker), 0)?;
        host.register_plugin(Box::new(ClipboardPlugin::new()), 0)?;

        let bridge = match (&runtime, &provider) {
            (Some(handle), Some(prov)) => {
                let _guard = handle.enter();
                Some(SystemBridge::new(Arc::clone(prov)))
            }
            _ => None,
        };

        let mut session = Self {
            host,
            atlas,
            frame: RenderFrame::default(),
            clipboard,
            runtime,
            provider,
            bridge,
            pending_direct_writes: HashMap::new(),
            next_direct_req_id: 1,
            width_px: 800,
            height_px: 600,
            font_size_css,
            line_height,
            status_override: None,
        };
        session.rebuild_frame();
        Ok(session)
    }

    #[must_use]
    pub const fn atlas(&self) -> &GlyphAtlas {
        &self.atlas
    }

    #[must_use]
    pub const fn atlas_mut(&mut self) -> &mut GlyphAtlas {
        &mut self.atlas
    }

    #[must_use]
    pub const fn frame(&self) -> &RenderFrame {
        &self.frame
    }

    #[must_use]
    pub const fn frame_and_atlas_mut(&mut self) -> (&RenderFrame, &mut GlyphAtlas) {
        (&self.frame, &mut self.atlas)
    }

    #[must_use]
    pub fn clone_render_frame(&self) -> RenderFrame {
        RenderFrame {
            bg_instances: self.frame.bg_instances.clone(),
            glyph_instances: self.frame.glyph_instances.clone(),
            primitive_instances: self.frame.primitive_instances.clone(),
            overlay_instances: self.frame.overlay_instances.clone(),
            clip_rect: self.frame.clip_rect,
            default_bg_rgba: self.frame.default_bg_rgba,
            default_fg_rgba: self.frame.default_fg_rgba,
            cols: self.frame.cols,
            rows: self.frame.rows,
            gutter_cols: self.frame.gutter_cols,
            row_texts: self.frame.row_texts.clone(),
            cursor_visual_row: self.frame.cursor_visual_row,
            cursor_visual_col: self.frame.cursor_visual_col,
        }
    }

    #[must_use]
    pub const fn workspace(&self) -> &Workspace {
        self.host.workspace()
    }

    #[must_use]
    pub const fn host(&self) -> &HostBootstrap {
        &self.host
    }

    pub fn apply_config(
        &mut self,
        config: slimvim_protocol::ConfigFile,
        now_ms: u64,
    ) -> Result<(), SessionError> {
        let _ = self.host.apply_config(config, now_ms)?;
        self.sync_active_viewport_dimensions();
        self.rebuild_frame();
        Ok(())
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
    pub fn status_text(&self) -> Option<&str> {
        self.status_override
            .as_deref()
            .or_else(|| self.host.status_message())
    }

    #[must_use]
    pub fn window_title(&self) -> String {
        let uri = self
            .host
            .workspace()
            .active_view()
            .and_then(|v| self.host.workspace().buffer(v.buffer_id))
            .map_or("mem://scratch", |b| b.uri().as_str());
        let dirty = if self.is_dirty() { " [+]" } else { "" };
        let mode = self.host.active_mode();
        if let Some(status) = self.status_text() {
            format!("slimvim — {uri}{dirty} [{mode}] — {status}")
        } else {
            format!("slimvim — {uri}{dirty} [{mode}]")
        }
    }

    pub fn load_initial_from_provider(
        &mut self,
        uri: &Uri,
        language_id: Option<&str>,
    ) -> Result<(), SessionError> {
        let (Some(rt), Some(provider)) = (&self.runtime, &self.provider) else {
            return self.open_document(uri.clone(), "", None, language_id);
        };

        if let Ok(cfg) = rt.block_on(provider.get_config()) {
            let _ = self.host.apply_config(cfg, 0);
        }

        if uri.is_mem() {
            return self.open_document(uri.clone(), "", None, language_id);
        }

        match rt.block_on(provider.read(uri)) {
            Ok(read_res) => self.open_document(
                read_res.uri,
                &read_res.content,
                Some(read_res.base_revision),
                language_id,
            ),
            Err(SystemError::Protocol {
                code: ErrorCode::NotFound,
                ..
            }) => {
                self.status_override = Some(format!("New file {}", uri.path()));
                self.open_document(uri.clone(), "", None, language_id)
            }
            Err(err) => Err(SessionError::System(err)),
        }
    }

    pub fn open_document(
        &mut self,
        uri: Uri,
        text: &str,
        base_revision: Option<BaseRevision>,
        language_id: Option<&str>,
    ) -> Result<(), SessionError> {
        self.host.workspace_mut().open_buffer_with_language_id(
            uri,
            text,
            base_revision,
            language_id,
        )?;
        self.host.sync_focus_to_active_view();
        self.sync_active_viewport_dimensions();
        self.rebuild_frame();
        Ok(())
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32) {
        let w = width_px.max(1);
        let h = height_px.max(1);
        if self.width_px != w || self.height_px != h {
            self.width_px = w;
            self.height_px = h;
            self.sync_active_viewport_dimensions();
            if let Some(view_id) = self.host.workspace().active_view_id() {
                self.ensure_cursor_visible(view_id);
            }
            self.rebuild_frame();
        }
    }

    pub fn set_scale_factor(&mut self, dpr: f64) -> bool {
        let changed = self
            .atlas
            .set_metrics(self.font_size_css, self.line_height, dpr as f32);
        if changed {
            self.sync_active_viewport_dimensions();
            if let Some(view_id) = self.host.workspace().active_view_id() {
                self.ensure_cursor_visible(view_id);
            }
            self.rebuild_frame();
        }
        changed
    }

    pub fn scroll_lines(&mut self, delta_lines: isize) {
        if delta_lines == 0 {
            return;
        }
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
        if let Some(view) = self.host.workspace_mut().view_mut(view_id) {
            let cur = view.viewport.scroll_line;
            let next = if delta_lines > 0 {
                cur.saturating_add(delta_lines as usize)
            } else {
                cur.saturating_sub(delta_lines.unsigned_abs())
            };
            view.viewport.scroll_line = next.min(total_lines.saturating_sub(1));
        }
        self.rebuild_frame();
    }

    #[must_use]
    pub fn ime_cursor_pixel_rect(&self) -> (f64, f64, f64, f64) {
        let cw = f64::from(self.atlas.cell_width.max(1.0));
        let ch = f64::from(self.atlas.cell_height.max(1.0));
        let row = self.frame.cursor_visual_row.unwrap_or(0) as f64;
        let col = self
            .frame
            .cursor_visual_col
            .unwrap_or(self.frame.gutter_cols) as f64;
        (col * cw, row * ch, cw, ch)
    }

    pub fn dispatch_intent(&mut self, intent: EditIntent, now_ms: u64) -> Result<bool, SessionError> {
        self.status_override = None;

        if let EditIntent::KeyChord(ref chord) = intent
            && chord.modifiers.meta
            && !chord.modifiers.ctrl
            && !chord.modifiers.alt
        {
            match chord.key {
                KeyCode::Char('s' | 'S') => {
                    self.queue_save_active_buffer()?;
                    self.rebuild_frame();
                    return Ok(true);
                }
                KeyCode::Char('c' | 'C') => {
                    self.copy_selection_to_native_clipboard(now_ms)?;
                    self.rebuild_frame();
                    return Ok(true);
                }
                KeyCode::Char('x' | 'X') => {
                    self.cut_selection_to_native_clipboard(now_ms)?;
                    self.sync_active_viewport_dimensions();
                    self.rebuild_frame();
                    return Ok(true);
                }
                KeyCode::Char('v' | 'V') => {
                    self.paste_from_native_clipboard(now_ms)?;
                    self.sync_active_viewport_dimensions();
                    if let Some(view_id) = self.host.workspace().active_view_id() {
                        self.ensure_cursor_visible(view_id);
                    }
                    self.rebuild_frame();
                    return Ok(true);
                }
                KeyCode::Char('z' | 'Z') => {
                    let text_intent = if chord.modifiers.shift {
                        TextIntent::Redo
                    } else {
                        TextIntent::Undo
                    };
                    return self.dispatch_intent(EditIntent::Text(text_intent), now_ms);
                }
                _ => {}
            }
        }

        let report = self.host.dispatch_intent(intent.clone(), now_ms)?;
        self.forward_host_system_requests();

        let mut changed = !report.transactions.is_empty()
            || report.dispatch != PluginDispatch::Pass
            || !report.resolved_commands.is_empty();

        if report.dispatch == PluginDispatch::Pass {
            let vim_active = self.host.is_plugin_enabled("mode_vim") == Some(true);
            let allow_baseline = !vim_active || !matches!(intent, EditIntent::KeyChord(_));
            if allow_baseline {
                let fallback_changed = apply_baseline_intent(self.host.workspace_mut(), intent)?;
                changed = changed || fallback_changed;
            }
        }

        if changed {
            self.sync_active_viewport_dimensions();
            if let Some(view_id) = self.host.workspace().active_view_id() {
                self.ensure_cursor_visible(view_id);
            }
            self.rebuild_frame();
        }

        Ok(changed)
    }

    pub fn tick_timeouts(&mut self, now_ms: u64) -> Result<bool, SessionError> {
        let report = self.host.tick_timeouts_with_report(now_ms)?;
        self.forward_host_system_requests();
        let changed = report.timed_out.is_some()
            || !report.transactions.is_empty()
            || report.dispatch != PluginDispatch::Pass;
        if changed {
            self.sync_active_viewport_dimensions();
            self.rebuild_frame();
        }
        Ok(changed)
    }

    pub fn poll_system(&mut self, now_ms: u64) -> Result<bool, SessionError> {
        let envelopes = match self.bridge.as_mut() {
            Some(bridge) => bridge.drain_responses(),
            None => return Ok(false),
        };
        if envelopes.is_empty() {
            return Ok(false);
        }

        let mut needs_rebuild = false;
        for env in envelopes {
            if let Some(ref req_id) = env.id
                && let Some(buf_id) = self.pending_direct_writes.remove(req_id)
            {
                match &env.response {
                    SystemResponse::WriteCasOk {
                        uri,
                        base_revision,
                        ..
                    } => {
                        let target_buf = self
                            .host
                            .workspace()
                            .buffer_id_for_uri(uri)
                            .unwrap_or(buf_id);
                        if self.host.workspace().buffer(target_buf).is_some() {
                            let tx = Transaction::builder(target_buf)
                                .origin(EditOrigin::System)
                                .record_undo(false)
                                .mark_dirty(false)
                                .base_revision(Some(base_revision.clone()))
                                .build();
                            self.host.workspace_mut().apply_transaction(tx)?;
                        }
                        self.status_override = Some(format!("Written {}", uri.path()));
                        needs_rebuild = true;
                    }
                    SystemResponse::WriteCasConflict(conflict) => {
                        self.status_override = Some(format!(
                            "Write conflict on {}: {}",
                            conflict.uri.path(),
                            conflict.message
                        ));
                        needs_rebuild = true;
                    }
                    SystemResponse::Error(err) => {
                        self.status_override = Some(format!("Save error: {}", err.message));
                        needs_rebuild = true;
                    }
                    _ => {}
                }
            }

            let is_config_or_read = matches!(
                env.response,
                SystemResponse::Config(_)
                    | SystemResponse::Read { .. }
                    | SystemResponse::WriteCasOk { .. }
            );
            let report = self.host.handle_system_response(env, now_ms)?;
            self.forward_host_system_requests();
            if is_config_or_read || !report.transactions.is_empty() {
                needs_rebuild = true;
            }
        }

        if needs_rebuild {
            self.sync_active_viewport_dimensions();
            self.rebuild_frame();
        }
        Ok(needs_rebuild)
    }

    pub fn queue_save_active_buffer(&mut self) -> Result<(), SessionError> {
        let Some(view) = self.host.workspace().active_view() else {
            return Err(SessionError::NoActiveDocument);
        };
        let Some(buf) = self.host.workspace().buffer(view.buffer_id) else {
            return Err(SessionError::NoActiveDocument);
        };
        if buf.uri().is_mem() {
            self.status_override = Some(format!("Cannot save mem:// buffer {}", buf.uri()));
            return Ok(());
        }
        let Some(bridge) = self.bridge.as_ref() else {
            return Err(SessionError::NoSystemProvider);
        };

        let req_id = RequestId::Text(format!("macos-save-{}", self.next_direct_req_id));
        self.next_direct_req_id = self.next_direct_req_id.saturating_add(1);
        let buf_id = buf.id();
        let envelope = SystemRequestEnvelope::new(
            req_id.clone(),
            SystemRequest::WriteCas {
                uri: buf.uri().clone(),
                expected_base: buf.base_revision().cloned(),
                content: buf.text(),
            },
        );
        let _guard = self.runtime.as_ref().map(tokio::runtime::Handle::enter);
        self.pending_direct_writes.insert(req_id, buf_id);
        bridge.dispatch_envelope(envelope);
        self.status_override = Some("Saving...".to_owned());
        Ok(())
    }

    pub async fn save_active_buffer_async(&mut self) -> Result<SaveOutcome, SessionError> {
        let Some(provider) = self.provider.as_ref() else {
            return Err(SessionError::NoSystemProvider);
        };
        let (buf_id, uri, expected_base, content) = {
            let view = self
                .host
                .workspace()
                .active_view()
                .ok_or(SessionError::NoActiveDocument)?;
            let buf = self
                .host
                .workspace()
                .buffer(view.buffer_id)
                .ok_or(SessionError::NoActiveDocument)?;
            if buf.uri().is_mem() {
                return Err(SessionError::ScratchBufferCannotSave(
                    buf.uri().as_str().to_owned(),
                ));
            }
            (
                buf.id(),
                buf.uri().clone(),
                buf.base_revision().cloned(),
                buf.text(),
            )
        };

        match provider
            .write_cas(&uri, expected_base, &content)
            .await?
        {
            WriteCasResult::Ok { base_revision, .. } => {
                let tx = Transaction::builder(buf_id)
                    .origin(EditOrigin::System)
                    .record_undo(false)
                    .mark_dirty(false)
                    .base_revision(Some(base_revision.clone()))
                    .build();
                self.host.workspace_mut().apply_transaction(tx)?;
                self.status_override = Some(format!("Written {}", uri.path()));
                self.rebuild_frame();
                Ok(SaveOutcome::Saved(base_revision))
            }
            WriteCasResult::Conflict(conflict) => {
                self.status_override = Some(format!(
                    "Write conflict on {}: {}",
                    conflict.uri.path(),
                    conflict.message
                ));
                self.rebuild_frame();
                Ok(SaveOutcome::Conflict(conflict))
            }
        }
    }

    pub fn rebuild_frame(&mut self) {
        let tokens = self.host.theme().tokens().clone();
        self.frame.rebuild(
            self.host.workspace(),
            &tokens,
            &mut self.atlas,
            self.width_px,
            self.height_px,
        );
    }

    fn forward_host_system_requests(&mut self) {
        let reqs = self.host.drain_system_requests();
        if reqs.is_empty() {
            return;
        }
        if let Some(bridge) = self.bridge.as_ref() {
            let _guard = self.runtime.as_ref().map(tokio::runtime::Handle::enter);
            bridge.dispatch_all(reqs);
        }
    }

    fn copy_selection_to_native_clipboard(&mut self, now_ms: u64) -> Result<(), SessionError> {
        let selected = extract_selected_text(self.host.workspace());
        let _ = self.host.dispatch_command("clipboard.copy", &[], now_ms)?;
        if let Some(text) = selected {
            self.clipboard.set_text(&text)?;
            self.status_override = Some(format!("Copied {} bytes", text.len()));
        }
        Ok(())
    }

    fn cut_selection_to_native_clipboard(&mut self, now_ms: u64) -> Result<(), SessionError> {
        let selected = extract_selected_text(self.host.workspace());
        let report = self.host.dispatch_command("clipboard.cut", &[], now_ms)?;
        if let Some(text) = selected {
            self.clipboard.set_text(&text)?;
            self.status_override = Some(format!("Cut {} bytes", text.len()));
        }
        if report.dispatch == PluginDispatch::Pass {
            let _ = apply_baseline_intent(
                self.host.workspace_mut(),
                EditIntent::Text(TextIntent::Delete {
                    range: None,
                    direction: DeleteDirection::Range,
                }),
            )?;
        }
        Ok(())
    }

    fn paste_from_native_clipboard(&mut self, now_ms: u64) -> Result<(), SessionError> {
        let text = self.clipboard.get_text()?;
        if text.is_empty() {
            return Ok(());
        }
        let report = self
            .host
            .dispatch_command("clipboard.paste", std::slice::from_ref(&text), now_ms)?;
        if report.dispatch == PluginDispatch::Pass {
            let _ = apply_baseline_intent(
                self.host.workspace_mut(),
                EditIntent::Text(TextIntent::Insert { text }),
            )?;
        }
        Ok(())
    }

    fn sync_active_viewport_dimensions(&mut self) {
        let (total_cols, total_rows) = RenderFrame::grid_dimensions(
            self.width_px,
            self.height_px,
            self.atlas.cell_width,
            self.atlas.cell_height,
        );
        let text_rows = RenderFrame::text_rows_for_total_rows(total_rows);
        if let Some(view_id) = self.host.workspace().active_view_id() {
            let line_count = self
                .host
                .workspace()
                .view(view_id)
                .and_then(|v| self.host.workspace().buffer(v.buffer_id))
                .map_or(1, Buffer::len_lines);
            let text_cols = RenderFrame::text_cols_for_line_count(total_cols, line_count);
            if let Some(view) = self.host.workspace_mut().view_mut(view_id) {
                view.viewport.width_cols = text_cols;
                view.viewport.height_rows = text_rows;
            }
        }
    }

    fn ensure_cursor_visible(&mut self, view_id: ViewId) {
        let Some(view) = self.host.workspace().view(view_id) else {
            return;
        };
        let Some(buf) = self.host.workspace().buffer(view.buffer_id) else {
            return;
        };
        let head = view.selections().primary().head.min(buf.len_bytes());
        let (cursor_line, cursor_col) = cursor_line_and_display_col(buf, head);
        let height = view.viewport.height_rows.max(1);
        let width = view.viewport.width_cols.max(1);
        let mut scroll_line = view.viewport.scroll_line;
        let mut scroll_col = view.viewport.scroll_col;

        if cursor_line < scroll_line {
            scroll_line = cursor_line;
        } else if cursor_line >= scroll_line.saturating_add(height) {
            scroll_line = cursor_line.saturating_add(1).saturating_sub(height);
        }

        if view.viewport.soft_wrap {
            scroll_col = 0;
        } else if cursor_col < scroll_col {
            scroll_col = cursor_col;
        } else if cursor_col >= scroll_col.saturating_add(width) {
            scroll_col = cursor_col.saturating_add(1).saturating_sub(width);
        }

        if let Some(v) = self.host.workspace_mut().view_mut(view_id) {
            v.viewport.scroll_line = scroll_line;
            v.viewport.scroll_col = scroll_col;
        }
    }
}

fn extract_selected_text(workspace: &Workspace) -> Option<String> {
    let view = workspace.active_view()?;
    let buf = workspace.buffer(view.buffer_id)?;
    let rope = buf.rope();
    let mut parts = Vec::new();
    for sel in view.selections().selections() {
        let start = buf.clamp_byte_to_char_boundary(sel.start());
        let end = buf.clamp_byte_to_char_boundary(sel.end()).max(start);
        if start < end {
            let s_char = rope.byte_to_char(start);
            let e_char = rope.byte_to_char(end);
            parts.push(rope.slice(s_char..e_char).to_string());
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

fn apply_baseline_intent(workspace: &mut Workspace, intent: EditIntent) -> Result<bool, CoreError> {
    let Some(view_id) = workspace.active_view_id() else {
        return Ok(false);
    };
    let Some(view) = workspace.view(view_id) else {
        return Ok(false);
    };
    let buffer_id = view.buffer_id;

    match intent {
        EditIntent::Text(text_intent) => apply_baseline_text(workspace, buffer_id, view_id, text_intent),
        EditIntent::KeyChord(chord) => match chord.key {
            KeyCode::Char('z' | 'Z') if chord.modifiers.ctrl || chord.modifiers.meta => {
                if chord.modifiers.shift {
                    Ok(workspace.redo(view_id)?.is_some())
                } else {
                    Ok(workspace.undo(view_id)?.is_some())
                }
            }
            KeyCode::Char('y') if chord.modifiers.ctrl => Ok(workspace.redo(view_id)?.is_some()),
            KeyCode::Char(ch)
                if !chord.modifiers.ctrl && !chord.modifiers.meta && !chord.modifiers.alt =>
            {
                let mut buf = [0u8; 4];
                let s = ch.encode_utf8(&mut buf);
                apply_baseline_text(
                    workspace,
                    buffer_id,
                    view_id,
                    TextIntent::Insert { text: s.to_owned() },
                )
            }
            KeyCode::Enter => apply_baseline_text(
                workspace,
                buffer_id,
                view_id,
                TextIntent::Insert {
                    text: "\n".to_owned(),
                },
            ),
            KeyCode::Tab => apply_baseline_text(
                workspace,
                buffer_id,
                view_id,
                TextIntent::Insert {
                    text: "\t".to_owned(),
                },
            ),
            KeyCode::Backspace => apply_baseline_text(
                workspace,
                buffer_id,
                view_id,
                TextIntent::Delete {
                    range: None,
                    direction: DeleteDirection::Backward,
                },
            ),
            KeyCode::Delete => apply_baseline_text(
                workspace,
                buffer_id,
                view_id,
                TextIntent::Delete {
                    range: None,
                    direction: DeleteDirection::Forward,
                },
            ),
            KeyCode::Left => move_cursor_baseline(workspace, buffer_id, view_id, BaselineMove::Left),
            KeyCode::Right => {
                move_cursor_baseline(workspace, buffer_id, view_id, BaselineMove::Right)
            }
            KeyCode::Up => move_cursor_baseline(workspace, buffer_id, view_id, BaselineMove::Up),
            KeyCode::Down => move_cursor_baseline(workspace, buffer_id, view_id, BaselineMove::Down),
            KeyCode::Home => move_cursor_baseline(workspace, buffer_id, view_id, BaselineMove::Home),
            KeyCode::End => move_cursor_baseline(workspace, buffer_id, view_id, BaselineMove::End),
            _ => Ok(false),
        },
        EditIntent::Command { .. } => Ok(false),
    }
}

fn apply_baseline_text(
    workspace: &mut Workspace,
    buffer_id: BufferId,
    view_id: ViewId,
    text_intent: TextIntent,
) -> Result<bool, CoreError> {
    let Some(buf) = workspace.buffer(buffer_id) else {
        return Ok(false);
    };
    let Some(view) = workspace.view(view_id) else {
        return Ok(false);
    };
    let primary = view.selections().primary();

    match text_intent {
        TextIntent::Insert { text } => {
            let start = clamp_byte_to_char_boundary(buf.rope(), primary.start());
            let end = clamp_byte_to_char_boundary(buf.rope(), primary.end()).max(start);
            let next_cursor = start.saturating_add(text.len());
            let tx = Transaction::builder(buffer_id)
                .target_view(view_id)
                .replace(start, end, text)
                .set_selections(SelectionSet::single(Selection::cursor(next_cursor)))
                .build();
            workspace.apply_transaction(tx)?;
            Ok(true)
        }
        TextIntent::Delete { range, direction } => {
            let (start, end) = if let Some(r) = range {
                let s = clamp_byte_to_char_boundary(buf.rope(), r.start);
                let e = clamp_byte_to_char_boundary(buf.rope(), r.end).max(s);
                (s, e)
            } else if !primary.is_collapsed() {
                let s = clamp_byte_to_char_boundary(buf.rope(), primary.start());
                let e = clamp_byte_to_char_boundary(buf.rope(), primary.end()).max(s);
                (s, e)
            } else {
                let head = clamp_byte_to_char_boundary(buf.rope(), primary.head);
                let rope = buf.rope();
                match direction {
                    DeleteDirection::Backward => {
                        let ch_idx = rope.byte_to_char(head);
                        if ch_idx == 0 {
                            return Ok(false);
                        }
                        (rope.char_to_byte(ch_idx - 1), head)
                    }
                    DeleteDirection::Forward => {
                        let ch_idx = rope.byte_to_char(head);
                        if ch_idx >= rope.len_chars() {
                            return Ok(false);
                        }
                        (head, rope.char_to_byte(ch_idx + 1))
                    }
                    DeleteDirection::Range => return Ok(false),
                }
            };
            if start >= end {
                return Ok(false);
            }
            let tx = Transaction::builder(buffer_id)
                .target_view(view_id)
                .replace(start, end, "")
                .set_selections(SelectionSet::single(Selection::cursor(start)))
                .build();
            workspace.apply_transaction(tx)?;
            Ok(true)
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
            let s = clamp_byte_to_char_boundary(buf.rope(), start_byte);
            let e = clamp_byte_to_char_boundary(buf.rope(), end_byte).max(s);
            let next_cursor = s.saturating_add(text.len());
            let tx = Transaction::builder(buffer_id)
                .target_view(view_id)
                .replace(s, e, text)
                .set_selections(SelectionSet::single(Selection::cursor(next_cursor)))
                .build();
            workspace.apply_transaction(tx)?;
            Ok(true)
        }
        TextIntent::ReplaceRangeUtf16 {
            start_utf16,
            end_utf16,
            text,
        } => {
            let s = buf.utf16_to_utf8_byte(start_utf16);
            let e = buf.utf16_to_utf8_byte(end_utf16).max(s);
            let next_cursor = s.saturating_add(text.len());
            let tx = Transaction::builder(buffer_id)
                .target_view(view_id)
                .replace(s, e, text)
                .set_selections(SelectionSet::single(Selection::cursor(next_cursor)))
                .build();
            workspace.apply_transaction(tx)?;
            Ok(true)
        }
        TextIntent::SetSelections {
            selections,
            primary_index,
        } => {
            let mut sel_set = SelectionSet::from_vec(selections, primary_index);
            sel_set.clamp_to_buffer(buf);
            if &sel_set == view.selections() {
                return Ok(false);
            }
            let tx = Transaction::builder(buffer_id)
                .target_view(view_id)
                .record_undo(false)
                .set_selections(sel_set)
                .build();
            workspace.apply_transaction(tx)?;
            Ok(true)
        }
        TextIntent::Undo => Ok(workspace.undo(view_id)?.is_some()),
        TextIntent::Redo => Ok(workspace.redo(view_id)?.is_some()),
    }
}

enum BaselineMove {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
}

fn move_cursor_baseline(
    workspace: &mut Workspace,
    buffer_id: BufferId,
    view_id: ViewId,
    movement: BaselineMove,
) -> Result<bool, CoreError> {
    let Some(buf) = workspace.buffer(buffer_id) else {
        return Ok(false);
    };
    let Some(view) = workspace.view(view_id) else {
        return Ok(false);
    };
    let rope = buf.rope();
    let head = clamp_byte_to_char_boundary(rope, view.selections().primary().head);
    let ch_idx = rope.byte_to_char(head);
    let line_idx = rope.char_to_line(ch_idx);
    let line_start_char = rope.line_to_char(line_idx);
    let col_chars = ch_idx.saturating_sub(line_start_char);

    let next_byte = match movement {
        BaselineMove::Left => {
            if ch_idx == 0 {
                head
            } else {
                rope.char_to_byte(ch_idx - 1)
            }
        }
        BaselineMove::Right => {
            if ch_idx >= rope.len_chars() {
                head
            } else {
                rope.char_to_byte(ch_idx + 1)
            }
        }
        BaselineMove::Home => rope.char_to_byte(line_start_char),
        BaselineMove::End => {
            let len = buf.line_content_char_len(line_idx).unwrap_or(0);
            rope.char_to_byte(line_start_char.saturating_add(len))
        }
        BaselineMove::Up => {
            if line_idx == 0 {
                head
            } else {
                let prev_line = line_idx - 1;
                let target_col = col_chars.min(buf.line_content_char_len(prev_line).unwrap_or(0));
                rope.char_to_byte(rope.line_to_char(prev_line).saturating_add(target_col))
            }
        }
        BaselineMove::Down => {
            if line_idx.saturating_add(1) >= rope.len_lines() {
                head
            } else {
                let next_line = line_idx + 1;
                let target_col = col_chars.min(buf.line_content_char_len(next_line).unwrap_or(0));
                rope.char_to_byte(rope.line_to_char(next_line).saturating_add(target_col))
            }
        }
    };

    if next_byte == head {
        return Ok(false);
    }

    let tx = Transaction::builder(buffer_id)
        .target_view(view_id)
        .record_undo(false)
        .set_selections(SelectionSet::single(Selection::cursor(next_byte)))
        .build();
    workspace.apply_transaction(tx)?;
    Ok(true)
}
