use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use slimvim_core::{
    Buffer, BufferId, CoreError, DeleteDirection, EditIntent, EditOrigin, KeyChord, KeyCode,
    KeyModifiers, TextIntent, Transaction, ViewId, Workspace,
};
use slimvim_plugins::{
    COMMAND_PALETTE_OVERLAY_ID, ClipboardPlugin, CommandPalettePlugin, FILE_BROWSER_OVERLAY_ID,
    FileBrowserPlugin, HostBootstrap, HostError, ModeVimPlugin, OverlayKind, PICKER_OVERLAY_ID,
    PickerPlugin, PluginDispatch, QF_OVERLAY_ID, SETTINGS_OVERLAY_ID, SPELL_OVERLAY_ID,
    SettingsPlugin, UiSettings, WHICH_KEY_OVERLAY_ID,
};
use slimvim_protocol::{
    BaseRevision, ConflictInfo, ErrorCode, RequestId, SystemRequest, SystemRequestEnvelope,
    SystemResponse, Uri,
};
use slimvim_render::atlas::GlyphAtlas;
use slimvim_render::frame::{
    FrameContext, LayerKind, RenderFrame, ensure_view_cursor_visible, format_display_path,
    sync_workspace_viewports_with_gutter,
};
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
    dpr: f32,
    floating_opacity: f32,
    backdrop_blur: bool,
    status_override: Option<String>,
    workspace_root: Option<String>,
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
        let mut file_browser = FileBrowserPlugin::new();
        let mut settings = SettingsPlugin::new();
        if let Some(root) = workspace_root
            && let Ok(root_uri) = Uri::file(&root.to_string_lossy())
        {
            picker = picker.with_root_uri(root_uri.clone());
            file_browser = file_browser.with_root_uri(root_uri.clone());
            settings = settings.with_root_uri(root_uri);
        }
        host.register_plugin(Box::new(picker), 0)?;
        host.register_plugin(Box::new(file_browser), 0)?;
        host.register_plugin(Box::new(ClipboardPlugin::new()), 0)?;
        host.register_plugin(Box::new(settings), 0)?;
        host.register_plugin(Box::new(CommandPalettePlugin::new()), 0)?;

        let bridge = match (&runtime, &provider) {
            (Some(handle), Some(prov)) => {
                let _guard = handle.enter();
                Some(SystemBridge::new(Arc::clone(prov)))
            }
            _ => None,
        };

        let ws_root_str = workspace_root.map(|p| {
            std::fs::canonicalize(p)
                .unwrap_or_else(|_| p.to_path_buf())
                .to_string_lossy()
                .into_owned()
        });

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
            dpr: slimvim_render::atlas::clamp_dpr(dpr),
            floating_opacity: slimvim_plugins::settings::DEFAULT_FLOATING_OPACITY,
            backdrop_blur: slimvim_plugins::settings::DEFAULT_BACKDROP_BLUR,
            status_override: None,
            workspace_root: ws_root_str,
        };
        session.rebuild_frame();
        Ok(session)
    }

    pub fn set_styled_fonts(
        &mut self,
        bold_font: Option<&[u8]>,
        italic_font: Option<&[u8]>,
    ) -> Result<(), SessionError> {
        self.atlas.set_styled_fonts(bold_font, italic_font)?;
        self.rebuild_frame();
        Ok(())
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
    pub const fn workspace(&self) -> &Workspace {
        self.host.workspace()
    }

    pub const fn clipboard_mut(&mut self) -> &mut ClipboardAdapter {
        &mut self.clipboard
    }

    pub fn sync_clipboard_from_native(&mut self) {
        if let Ok(text) = self.clipboard.get_text()
            && text != self.host.clipboard_text()
        {
            self.host.set_clipboard_text(text);
        }
    }

    fn flush_clipboard_outbox(&mut self) -> Result<(), SessionError> {
        if let Some(text) = self.host.take_clipboard_outbox().into_iter().last() {
            self.clipboard.set_text(&text)?;
        }
        Ok(())
    }

    pub fn apply_config(
        &mut self,
        config: slimvim_protocol::ConfigFile,
        now_ms: u64,
    ) -> Result<(), SessionError> {
        let _ = self.host.apply_config(config, now_ms)?;
        self.flush_clipboard_outbox()?;
        self.sync_ui_settings_from_config();
        self.sync_active_viewport_dimensions();
        self.rebuild_frame();
        Ok(())
    }

    #[must_use]
    pub fn ui_settings(&self) -> UiSettings {
        UiSettings::from_config(self.host.config())
    }

    #[must_use]
    pub const fn floating_opacity(&self) -> f32 {
        self.floating_opacity
    }

    #[must_use]
    pub const fn backdrop_blur(&self) -> bool {
        self.backdrop_blur
    }

    #[must_use]
    pub const fn dpr(&self) -> f32 {
        self.dpr
    }

    #[must_use]
    pub fn has_active_overlay(&self) -> bool {
        self.host.active_overlay().is_some()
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
        let display_path = format_display_path(uri, self.workspace_root.as_deref());
        let dirty = if self.is_dirty() { " [+]" } else { "" };
        let mode = self.host.active_mode();
        if let Some(status) = self.status_text() {
            format!("slimvim — {display_path}{dirty} [{mode}] — {status}")
        } else {
            format!("slimvim — {display_path}{dirty} [{mode}]")
        }
    }

    pub fn load_initial_from_provider(
        &mut self,
        uri: &Uri,
        language_id: Option<&str>,
    ) -> Result<(), SessionError> {
        let (Some(rt), Some(provider)) = (self.runtime.clone(), self.provider.clone()) else {
            return self.open_document(uri.clone(), "", None, language_id);
        };

        if let Ok(cfg) = rt.block_on(provider.get_config()) {
            let _ = self.host.apply_config(cfg, 0);
            self.sync_ui_settings_from_config();
            self.sync_active_viewport_dimensions();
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
        self.host
            .open_buffer(uri, text, base_revision, language_id, 0)?;
        self.forward_host_system_requests();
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
        self.dpr = slimvim_render::atlas::clamp_dpr(dpr as f32);
        let changed = self
            .atlas
            .set_metrics(self.font_size_css, self.line_height, self.dpr);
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
        if self
            .host
            .active_overlay()
            .is_some_and(|ov| {
                (ov.captures_focus || ov.id == WHICH_KEY_OVERLAY_ID)
                    && ov.kind != OverlayKind::CommandLine
            })
        {
            let _ = self.wheel_scroll(delta_lines, 0);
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

    pub fn wheel_scroll(&mut self, delta_lines: isize, now_ms: u64) -> Result<bool, SessionError> {
        if delta_lines == 0 {
            return Ok(false);
        }
        if let Some(overlay) = self.host.active_overlay().cloned()
            && (overlay.captures_focus || overlay.id == WHICH_KEY_OVERLAY_ID)
            && overlay.kind != OverlayKind::CommandLine
        {
            if overlay.items.is_empty() {
                return Ok(false);
            }
            let delta_arg = [delta_lines.to_string()];
            let dispatched = if overlay.id == FILE_BROWSER_OVERLAY_ID {
                self.dispatch_host_command("file_browser.scroll", &delta_arg, now_ms)?
            } else if overlay.id == PICKER_OVERLAY_ID {
                self.dispatch_host_command("picker.scroll", &delta_arg, now_ms)?
            } else if overlay.id == SETTINGS_OVERLAY_ID {
                self.dispatch_host_command("settings.scroll", &delta_arg, now_ms)?
            } else if overlay.id == COMMAND_PALETTE_OVERLAY_ID {
                self.dispatch_host_command("palette.scroll", &delta_arg, now_ms)?
            } else if overlay.id == WHICH_KEY_OVERLAY_ID {
                self.dispatch_host_command("which_key.scroll", &delta_arg, now_ms)?
            } else if overlay.id == QF_OVERLAY_ID {
                self.dispatch_host_command("mode_vim.quickfix.scroll", &delta_arg, now_ms)?
            } else if overlay.id == SPELL_OVERLAY_ID {
                self.dispatch_host_command("mode_vim.spell_suggest.scroll", &delta_arg, now_ms)?
            } else if overlay.id.starts_with("lsp.") || overlay.id.starts_with("lsp_client.") {
                let len = overlay.items.len();
                let cur = overlay.selected_index.min(len.saturating_sub(1));
                let next = if delta_lines >= 0 {
                    cur.saturating_add(delta_lines.unsigned_abs())
                        .min(len.saturating_sub(1))
                } else {
                    cur.saturating_sub(delta_lines.unsigned_abs())
                };
                self.dispatch_host_command("lsp.completion_select", &[next.to_string()], now_ms)?
            } else {
                false
            };
            return Ok(dispatched);
        }

        let Some(view_id) = self.host.workspace().active_view_id() else {
            return Ok(false);
        };
        let total_lines = self
            .host
            .workspace()
            .view(view_id)
            .and_then(|v| self.host.workspace().buffer(v.buffer_id))
            .map_or(1, Buffer::len_lines)
            .max(1);
        let mut moved = false;
        if let Some(view) = self.host.workspace_mut().view_mut(view_id) {
            let cur = view.viewport.scroll_line;
            let next = if delta_lines > 0 {
                cur.saturating_add(delta_lines as usize)
            } else {
                cur.saturating_sub(delta_lines.unsigned_abs())
            }
            .min(total_lines.saturating_sub(1));
            if next != cur {
                view.viewport.scroll_line = next;
                moved = true;
            }
        }
        if moved {
            self.rebuild_frame();
        }
        Ok(moved)
    }

    pub fn handle_overlay_pointer_down(
        &mut self,
        x_px: f32,
        y_px: f32,
        now_ms: u64,
    ) -> Result<bool, SessionError> {
        let Some(overlay) = self.host.active_overlay().cloned() else {
            return Ok(false);
        };
        if (!overlay.captures_focus && overlay.id != WHICH_KEY_OVERLAY_ID)
            || overlay.kind == OverlayKind::CommandLine
        {
            return Ok(false);
        }
        if !self.frame.layers.iter().any(|l| l.kind == LayerKind::Overlay) {
            return Ok(true);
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
                let _ = self.dispatch_host_command(cmd, &[], now_ms)?;
            } else {
                let _ = self.dispatch_intent(
                    EditIntent::KeyChord(KeyChord {
                        key: KeyCode::Escape,
                        modifiers: KeyModifiers::default(),
                    }),
                    now_ms,
                )?;
            }
            return Ok(true);
        }

        let row_rel = ((y_px - geom.box_y) / ch).floor() as isize;
        if row_rel < 2 || overlay.items.is_empty() {
            return Ok(true);
        }
        let row_offset = (row_rel - 2) as usize;
        if row_offset >= geom.max_items {
            return Ok(true);
        }
        let item_idx = geom.window_start + row_offset;
        if item_idx >= overlay.items.len() {
            return Ok(true);
        }

        let idx_arg = [item_idx.to_string()];
        if overlay.id == FILE_BROWSER_OVERLAY_ID {
            let _ = self.dispatch_host_command("file_browser.select_index", &idx_arg, now_ms)?;
            let _ = self.dispatch_host_command("file_browser.activate", &[], now_ms)?;
        } else if overlay.id == PICKER_OVERLAY_ID {
            let _ = self.dispatch_host_command("picker.select_index", &idx_arg, now_ms)?;
            let _ = self.dispatch_host_command("picker.confirm", &[], now_ms)?;
        } else if overlay.id == SETTINGS_OVERLAY_ID {
            let _ = self.dispatch_host_command("settings.select_index", &idx_arg, now_ms)?;
            let _ = self.dispatch_host_command("settings.activate", &[], now_ms)?;
        } else if overlay.id == COMMAND_PALETTE_OVERLAY_ID {
            let _ = self.dispatch_host_command("palette.select_index", &idx_arg, now_ms)?;
            let _ = self.dispatch_host_command("palette.confirm", &[], now_ms)?;
        } else if overlay.id == WHICH_KEY_OVERLAY_ID {
            let _ = self.dispatch_host_command("which_key.select_index", &idx_arg, now_ms)?;
            let _ = self.dispatch_host_command("which_key.activate", &[], now_ms)?;
        } else if overlay.id == QF_OVERLAY_ID {
            let _ = self.dispatch_host_command("mode_vim.quickfix.select_index", &idx_arg, now_ms)?;
            let _ = self.dispatch_host_command("mode_vim.quickfix.confirm", &[], now_ms)?;
        } else if overlay.id == SPELL_OVERLAY_ID {
            let _ = self.dispatch_host_command(
                "mode_vim.spell_suggest.select_index",
                &idx_arg,
                now_ms,
            )?;
            let _ = self.dispatch_host_command("mode_vim.spell_suggest.confirm", &[], now_ms)?;
        } else if overlay.id.starts_with("lsp.") || overlay.id.starts_with("lsp_client.") {
            let _ = self.dispatch_host_command("lsp.completion_select", &idx_arg, now_ms)?;
            let _ = self.dispatch_host_command("lsp.completion_accept", &[], now_ms)?;
        }
        Ok(true)
    }

    fn dispatch_host_command(
        &mut self,
        name: &str,
        args: &[String],
        now_ms: u64,
    ) -> Result<bool, SessionError> {
        let report = self.host.dispatch_command(name, args, now_ms)?;
        self.forward_host_system_requests();
        self.flush_clipboard_outbox()?;
        let changed = report.dispatch != PluginDispatch::Pass || !report.transactions.is_empty();
        if changed {
            self.sync_ui_settings_from_config();
            self.sync_active_viewport_dimensions();
            self.rebuild_frame();
        }
        Ok(changed)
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

        self.sync_clipboard_from_native();
        let report = self.host.dispatch_intent(intent.clone(), now_ms)?;
        self.forward_host_system_requests();
        self.flush_clipboard_outbox()?;

        let mut changed = !report.transactions.is_empty()
            || report.dispatch != PluginDispatch::Pass
            || !report.resolved_commands.is_empty();
        let mut scroll_to_cursor = !matches!(intent, EditIntent::Text(TextIntent::SetSelections { .. }));

        if report.dispatch == PluginDispatch::Pass
            && let Some(outcome) = self.host.apply_baseline_intent(&intent, now_ms)?
        {
            self.forward_host_system_requests();
            self.flush_clipboard_outbox()?;
            changed = true;
            scroll_to_cursor = outcome.scroll_to_cursor;
        }

        if changed {
            self.sync_ui_settings_from_config();
            self.sync_active_viewport_dimensions();
            if scroll_to_cursor
                && let Some(view_id) = self.host.workspace().active_view_id()
            {
                self.ensure_cursor_visible(view_id);
            }
            self.rebuild_frame();
        }

        Ok(changed)
    }

    pub fn tick_timeouts(&mut self, now_ms: u64) -> Result<bool, SessionError> {
        let report = self.host.tick_timeouts_with_report(now_ms)?;
        self.forward_host_system_requests();
        self.flush_clipboard_outbox()?;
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
                            self.mark_buffer_saved(target_buf, base_revision.clone(), now_ms)?;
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
                    | SystemResponse::List { .. }
                    | SystemResponse::WriteCasOk { .. }
                    | SystemResponse::RenameOk { .. }
                    | SystemResponse::RemoveOk { .. }
            );
            let report = self.host.handle_system_response(env, now_ms)?;
            self.forward_host_system_requests();
            self.flush_clipboard_outbox()?;
            if is_config_or_read || !report.transactions.is_empty() {
                needs_rebuild = true;
            }
        }

        if needs_rebuild {
            self.sync_ui_settings_from_config();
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
                self.mark_buffer_saved(buf_id, base_revision.clone(), 0)?;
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
        let pending_op = self
            .host
            .keymap_resolver()
            .pending_operator()
            .map(|p| p.operator.as_str());
        let status_msg = self
            .status_override
            .as_deref()
            .or_else(|| self.host.status_message());
        let ctx = FrameContext {
            active_mode: self.host.active_mode(),
            pending_operator: pending_op,
            status_message: status_msg,
            active_overlay: self.host.active_overlay(),
            read_only: false,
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

    fn mark_buffer_saved(
        &mut self,
        buffer_id: BufferId,
        base_revision: BaseRevision,
        now_ms: u64,
    ) -> Result<(), SessionError> {
        let tx = Transaction::builder(buffer_id)
            .origin(EditOrigin::System)
            .record_undo(false)
            .mark_dirty(false)
            .base_revision(Some(base_revision))
            .build();
        self.host.apply_transaction(tx, now_ms)?;
        self.host.notify_buffer_saved(buffer_id, now_ms)?;
        self.forward_host_system_requests();
        Ok(())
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
        let selected = self.host.workspace().active_selected_text();
        let _ = self.host.dispatch_command("clipboard.copy", &[], now_ms)?;
        if let Some(outbox_text) = self.host.take_clipboard_outbox().into_iter().last() {
            self.clipboard.set_text(&outbox_text)?;
            self.status_override = Some(format!("Copied {} bytes", outbox_text.len()));
        } else if let Some(text) = selected {
            self.clipboard.set_text(&text)?;
            self.status_override = Some(format!("Copied {} bytes", text.len()));
        }
        Ok(())
    }

    fn cut_selection_to_native_clipboard(&mut self, now_ms: u64) -> Result<(), SessionError> {
        let selected = self.host.workspace().active_selected_text();
        let report = self.host.dispatch_command("clipboard.cut", &[], now_ms)?;
        if let Some(outbox_text) = self.host.take_clipboard_outbox().into_iter().last() {
            self.clipboard.set_text(&outbox_text)?;
            self.status_override = Some(format!("Cut {} bytes", outbox_text.len()));
        } else if let Some(text) = selected {
            self.clipboard.set_text(&text)?;
            self.status_override = Some(format!("Cut {} bytes", text.len()));
        }
        if report.dispatch == PluginDispatch::Pass {
            let _ = self.host.apply_baseline_intent(
                &EditIntent::Text(TextIntent::Delete {
                    range: None,
                    direction: DeleteDirection::Range,
                }),
                now_ms,
            )?;
            self.forward_host_system_requests();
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
            let _ = self.host.apply_baseline_intent(
                &EditIntent::Text(TextIntent::Insert { text }),
                now_ms,
            )?;
            self.forward_host_system_requests();
        }
        Ok(())
    }

    fn sync_ui_settings_from_config(&mut self) {
        let ui = UiSettings::from_config(self.host.config());
        self.font_size_css = ui.font_size;
        self.line_height = ui.line_height;
        self.floating_opacity = ui.floating_opacity;
        self.backdrop_blur = ui.backdrop_blur;
        let _ = self
            .atlas
            .set_metrics(self.font_size_css, self.line_height, self.dpr);
    }

    fn sync_active_viewport_dimensions(&mut self) {
        let display = self.host.display_options();
        let show_gutter = display.number || display.relativenumber;
        sync_workspace_viewports_with_gutter(
            self.host.workspace_mut(),
            &self.atlas,
            self.width_px,
            self.height_px,
            None,
            show_gutter,
        );
    }

    fn ensure_cursor_visible(&mut self, view_id: ViewId) {
        ensure_view_cursor_visible(self.host.workspace_mut(), view_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use crate::clipboard::MemoryClipboard;
    use crate::fonts::load_fonts;
    use slimvim_core::{KeyChord, KeyModifiers, TransactionReceipt};
    use slimvim_plugins::{Plugin, PluginContext};
    use slimvim_system::LocalSystem;
    use tempfile::tempdir;

    #[derive(Default)]
    struct LifecycleLog {
        opened: Vec<BufferId>,
        transactions: Vec<BufferId>,
        saved: Vec<BufferId>,
    }

    struct SpyPlugin {
        log: Arc<Mutex<LifecycleLog>>,
    }

    impl Plugin for SpyPlugin {
        fn id(&self) -> &'static str {
            "spy_lifecycle"
        }

        fn on_buffer_open(&mut self, buffer_id: BufferId, _ctx: &mut PluginContext<'_>) {
            if let Ok(mut guard) = self.log.lock() {
                guard.opened.push(buffer_id);
            }
        }

        fn on_transaction(&mut self, receipt: &TransactionReceipt, _ctx: &mut PluginContext<'_>) {
            if let Ok(mut guard) = self.log.lock() {
                guard.transactions.push(receipt.buffer_id);
            }
        }

        fn on_buffer_save(&mut self, buffer_id: BufferId, _ctx: &mut PluginContext<'_>) {
            if let Ok(mut guard) = self.log.lock() {
                guard.saved.push(buffer_id);
            }
        }
    }

    #[test]
    fn session_routes_open_baseline_edits_undo_redo_and_saves_through_host_hooks()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let file_path = dir.path().join("hooks.txt");
        std::fs::write(&file_path, "seed\n")?;

        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        let local = Arc::new(rt.block_on(async { LocalSystem::new(dir.path(), 1024 * 1024) })?);
        let canon = std::fs::canonicalize(&file_path)?;
        let uri = Uri::file(canon.to_string_lossy().as_ref())?;

        let fonts = load_fonts(None, None)?;
        let mut session = EditorSession::new_with_provider(
            &fonts.primary,
            fonts.fallback.as_deref(),
            14.0,
            1.25,
            1.0,
            ClipboardAdapter::new(Box::new(MemoryClipboard::default())),
            rt.handle().clone(),
            local,
            Some(dir.path()),
        )?;

        let log = Arc::new(Mutex::new(LifecycleLog::default()));
        session
            .host
            .register_plugin(Box::new(SpyPlugin { log: Arc::clone(&log) }), 0)?;

        session.load_initial_from_provider(&uri, None)?;
        session.apply_config(
            slimvim_protocol::ConfigFile {
                disabled_plugins: vec!["mode_vim".to_owned()],
                ..slimvim_protocol::ConfigFile::default()
            },
            0,
        )?;
        {
            let guard = log.lock().map_err(|_| "spy lock poisoned")?;
            assert_eq!(guard.opened.len(), 1, "open_document must fire on_buffer_open");
        }

        // Baseline Char insert + Undo + Redo must fire on_transaction
        session.dispatch_intent(
            EditIntent::KeyChord(KeyChord {
                key: KeyCode::Char('X'),
                modifiers: KeyModifiers::default(),
            }),
            10,
        )?;
        session.dispatch_intent(
            EditIntent::KeyChord(KeyChord {
                key: KeyCode::Char('z'),
                modifiers: KeyModifiers {
                    ctrl: true,
                    ..KeyModifiers::default()
                },
            }),
            20,
        )?;
        session.dispatch_intent(
            EditIntent::KeyChord(KeyChord {
                key: KeyCode::Char('y'),
                modifiers: KeyModifiers {
                    ctrl: true,
                    ..KeyModifiers::default()
                },
            }),
            30,
        )?;
        {
            let guard = log.lock().map_err(|_| "spy lock poisoned")?;
            assert_eq!(
                guard.transactions.len(),
                3,
                "baseline insert/undo/redo must each fire on_transaction"
            );
        }

        // Async WriteCasOk must fire on_transaction and on_buffer_save
        let outcome = rt.block_on(session.save_active_buffer_async())?;
        assert!(matches!(outcome, SaveOutcome::Saved(_)));
        {
            let guard = log.lock().map_err(|_| "spy lock poisoned")?;
            assert_eq!(guard.transactions.len(), 4);
            assert_eq!(guard.saved.len(), 1);
        }

        // Queued WriteCasOk via poll_system must also fire on_transaction and on_buffer_save
        session.dispatch_intent(
            EditIntent::Text(TextIntent::Insert {
                text: "Y".to_owned(),
            }),
            40,
        )?;
        session.queue_save_active_buffer()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while session.is_dirty() && std::time::Instant::now() < deadline {
            let _ = session.poll_system(50)?;
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!session.is_dirty());
        {
            let guard = log.lock().map_err(|_| "spy lock poisoned")?;
            assert_eq!(guard.transactions.len(), 6);
            assert_eq!(guard.saved.len(), 2);
        }
        Ok(())
    }
}
