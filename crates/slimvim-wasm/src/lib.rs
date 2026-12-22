#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

pub mod engine;

use serde::Serialize;
use slimvim_core::ViewId;
use slimvim_protocol::BaseRevision;
use wasm_bindgen::prelude::*;

use crate::engine::EditorEngine;

#[cfg(feature = "syntax")]
use slimvim_syntax::{InputEdit, ParseReport, Point, SyntaxLanguage, SyntaxSession, sample_source};

/// Thin WebAssembly binding around `EditorEngine` (`Workspace`, `GlyphAtlas`, `RenderFrame`).
#[wasm_bindgen]
pub struct SlimVimEditor {
    inner: EditorEngine,
}

#[wasm_bindgen]
impl SlimVimEditor {
    #[wasm_bindgen(constructor)]
    pub fn new(
        primary_font: &[u8],
        fallback_font: Option<Vec<u8>>,
        font_size_css: f32,
        line_height: f32,
        dpr: f32,
    ) -> Result<Self, JsValue> {
        let inner = EditorEngine::new(
            primary_font,
            fallback_font.as_deref(),
            font_size_css,
            line_height,
            dpr,
        )
        .map_err(|err| JsValue::from_str(&err.to_string()))?;
        Ok(Self { inner })
    }

    pub fn set_styled_fonts(
        &mut self,
        bold_font: Option<Vec<u8>>,
        italic_font: Option<Vec<u8>>,
    ) -> Result<(), JsValue> {
        self.inner
            .set_styled_fonts(bold_font.as_deref(), italic_font.as_deref())
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn set_metrics(&mut self, font_size_css: f32, line_height: f32, dpr: f32) -> bool {
        self.inner.set_metrics(font_size_css, line_height, dpr)
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32) {
        self.inner.resize(width_px, height_px);
    }

    pub fn open_document(
        &mut self,
        uri: &str,
        text: &str,
        base_revision_json: Option<String>,
        language_id: Option<String>,
    ) -> Result<(), JsValue> {
        let base_rev = parse_optional_base_revision(base_revision_json)?;
        self.inner
            .open_document(uri, text, base_rev, language_id.as_deref())
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn reload_document(
        &mut self,
        uri: &str,
        text: &str,
        base_revision_json: Option<String>,
        language_id: Option<String>,
    ) -> Result<(), JsValue> {
        let base_rev = parse_optional_base_revision(base_revision_json)?;
        self.inner
            .reload_document(uri, text, base_rev, language_id.as_deref())
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn set_read_only(&mut self, read_only: bool) {
        self.inner.set_read_only(read_only);
    }

    pub fn is_read_only(&self) -> bool {
        self.inner.is_read_only()
    }

    pub fn has_open_buffer(&self, uri: &str) -> Result<bool, JsValue> {
        self.inner
            .has_open_buffer(uri)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn is_buffer_dirty(&self, uri: &str) -> Result<bool, JsValue> {
        self.inner
            .is_buffer_dirty(uri)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn pending_wal_op_count(&self) -> usize {
        self.inner.pending_wal_op_count()
    }

    pub fn pop_wal_op_json(&mut self) -> Result<Option<String>, JsValue> {
        let Some(meta) = self.inner.pop_wal_op() else {
            return Ok(None);
        };
        let json = serde_json::to_string(&meta)
            .map_err(|err| JsValue::from_str(&format!("wal op encode error: {err}")))?;
        Ok(Some(json))
    }

    pub fn take_wal_frame_bytes(&mut self) -> Vec<u8> {
        self.inner.take_wal_frame_bytes()
    }

    pub fn replay_wal_bytes(&mut self, bytes: &[u8]) -> Result<String, JsValue> {
        let report = self
            .inner
            .replay_wal_bytes(bytes)
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        serde_json::to_string(&report)
            .map_err(|err| JsValue::from_str(&format!("wal replay report error: {err}")))
    }

    pub fn set_theme_json(&mut self, theme_json: &str) -> Result<(), JsValue> {
        self.inner
            .set_theme_json(theme_json)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn handle_system_response_json(&mut self, envelope_json: &str) -> Result<bool, JsValue> {
        self.inner
            .handle_system_response_json(envelope_json)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn take_outbound_requests_json(&mut self) -> Result<String, JsValue> {
        self.inner
            .take_outbound_requests_json()
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn take_pending_clipboard_write(&mut self) -> Option<String> {
        self.inner.take_pending_clipboard_write()
    }

    pub fn take_host_commands_json(&mut self) -> Result<String, JsValue> {
        self.inner
            .take_host_commands_json()
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn dispatch_conflict_command(
        &mut self,
        command: &str,
        args_json: Option<String>,
    ) -> Result<bool, JsValue> {
        let args: Vec<String> = match args_json {
            Some(raw) if !raw.is_empty() => serde_json::from_str(&raw)
                .map_err(|err| JsValue::from_str(&format!("invalid conflict command args: {err}")))?,
            _ => Vec::new(),
        };
        self.inner
            .dispatch_conflict_command(command, &args)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn conflict_snapshot_json(&self) -> Result<String, JsValue> {
        self.inner
            .conflict_snapshot_json()
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn set_config_json(&mut self, config_json: &str) -> Result<(), JsValue> {
        self.inner
            .set_config_json(config_json)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn apply_local_ui_prefs_json(&mut self, prefs_json: &str) -> Result<(), JsValue> {
        self.inner
            .apply_local_ui_prefs_json(prefs_json)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn ui_settings_json(&self) -> String {
        self.inner.ui_settings_json()
    }

    pub fn set_workspace_root(&mut self, root_uri: &str) -> Result<(), JsValue> {
        self.inner
            .set_workspace_root(root_uri)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn set_decorations_json(
        &mut self,
        uri: &str,
        decorations_json: &str,
    ) -> Result<(), JsValue> {
        self.inner
            .set_decorations_json(uri, decorations_json)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn apply_edit_intent(&mut self, intent_json: &str) -> Result<bool, JsValue> {
        self.inner
            .apply_edit_intent_json(intent_json)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn apply_key_chord(&mut self, chord_json: &str, now_ms: f64) -> Result<bool, JsValue> {
        self.inner
            .apply_key_chord_json(chord_json, now_ms)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn apply_text_intent(&mut self, intent_json: &str, now_ms: f64) -> Result<bool, JsValue> {
        self.inner
            .apply_text_intent_json(intent_json, now_ms)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn dispatch_command(
        &mut self,
        name: &str,
        args_json: Option<String>,
        now_ms: f64,
    ) -> Result<bool, JsValue> {
        let args: Vec<String> = match args_json {
            Some(raw) if !raw.trim().is_empty() => serde_json::from_str(&raw)
                .map_err(|err| JsValue::from_str(&format!("invalid args JSON: {err}")))?,
            _ => Vec::new(),
        };
        self.inner
            .dispatch_command(name, &args, now_ms)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn tick_timeouts(&mut self, now_ms: f64) -> Result<bool, JsValue> {
        self.inner
            .tick_timeouts(now_ms)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn tick_idle_syntax(&mut self, max_steps: Option<u32>) -> Result<bool, JsValue> {
        self.inner
            .tick_idle_syntax(max_steps.map(|v| v as usize))
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn pointer_down(
        &mut self,
        x_px: f32,
        y_px: f32,
        button: u8,
        shift: bool,
        ctrl: bool,
        alt: bool,
    ) -> bool {
        self.inner.pointer_down(x_px, y_px, button, shift, ctrl, alt)
    }

    pub fn pointer_move(&mut self, x_px: f32, y_px: f32) -> bool {
        self.inner.pointer_move(x_px, y_px)
    }

    pub fn pointer_up(&mut self, x_px: f32, y_px: f32) -> bool {
        self.inner.pointer_up(x_px, y_px)
    }

    pub fn wheel_scroll(
        &mut self,
        x_px: f32,
        y_px: f32,
        delta_rows: i32,
        delta_cols: i32,
    ) -> bool {
        self.inner.wheel_scroll(x_px, y_px, delta_rows, delta_cols)
    }

    pub fn hit_test_json(&self, x_px: f32, y_px: f32) -> Option<String> {
        #[derive(Serialize)]
        struct HitDto {
            view_id: u64,
            logical_line: usize,
            byte_col: usize,
            char_col: usize,
            visual_row: usize,
            in_gutter: bool,
        }
        let hit = self.inner.hit_test(x_px, y_px)?;
        serde_json::to_string(&HitDto {
            view_id: hit.view_id.0,
            logical_line: hit.logical_line,
            byte_col: hit.byte_col,
            char_col: hit.char_col,
            visual_row: hit.visual_row,
            in_gutter: hit.in_gutter,
        })
        .ok()
    }

    pub fn copy_selection_text(&self) -> Option<String> {
        self.inner.copy_selection_text()
    }

    pub fn paste_clipboard_text(&mut self, text: &str, now_ms: f64) -> Result<bool, JsValue> {
        self.inner
            .paste_clipboard_text(text, now_ms)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn mark_saved(&mut self, base_revision_json: Option<String>) -> Result<(), JsValue> {
        let base_rev = parse_optional_base_revision(base_revision_json)?;
        self.inner
            .mark_saved(base_rev)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn rebuild_frame(&mut self) {
        self.inner.rebuild_frame();
    }

    pub fn active_mode(&self) -> String {
        self.inner.active_mode().to_owned()
    }

    pub fn active_view_id(&self) -> Option<u64> {
        self.inner.active_view_id().map(|v| v.0)
    }

    pub fn view_count(&self) -> usize {
        self.inner.view_count()
    }

    pub fn view_scroll_line(&self, view_id: u64) -> Option<usize> {
        self.inner.view_scroll_line(ViewId(view_id))
    }

    pub fn view_cursor_byte(&self, view_id: u64) -> Option<usize> {
        self.inner.view_cursor_byte(ViewId(view_id))
    }

    pub fn status_message(&self) -> Option<String> {
        self.inner.status_message().map(ToOwned::to_owned)
    }

    pub fn status_line_text(&self) -> String {
        self.inner.status_line_text().to_owned()
    }

    pub fn gutter_cols(&self) -> usize {
        self.inner.gutter_cols()
    }

    pub fn layer_count(&self) -> usize {
        self.inner.layers().len()
    }

    pub fn layer_kind(&self, idx: usize) -> u8 {
        self.inner
            .layers()
            .get(idx)
            .map_or(0, |l| l.kind as u8)
    }

    pub fn layer_has_blend(&self, idx: usize) -> bool {
        self.inner.layers().get(idx).is_some_and(|l| l.has_blend)
    }

    pub fn layer_clip_x(&self, idx: usize) -> f32 {
        self.inner.layers().get(idx).map_or(0.0, |l| l.clip_rect.x)
    }

    pub fn layer_clip_y(&self, idx: usize) -> f32 {
        self.inner.layers().get(idx).map_or(0.0, |l| l.clip_rect.y)
    }

    pub fn layer_clip_w(&self, idx: usize) -> f32 {
        self.inner.layers().get(idx).map_or(0.0, |l| l.clip_rect.w)
    }

    pub fn layer_clip_h(&self, idx: usize) -> f32 {
        self.inner.layers().get(idx).map_or(0.0, |l| l.clip_rect.h)
    }

    pub fn layer_bg_start(&self, idx: usize) -> usize {
        self.inner.layers().get(idx).map_or(0, |l| l.bg.start)
    }

    pub fn layer_bg_count(&self, idx: usize) -> usize {
        self.inner.layers().get(idx).map_or(0, |l| l.bg.count)
    }

    pub fn layer_glyph_start(&self, idx: usize) -> usize {
        self.inner.layers().get(idx).map_or(0, |l| l.glyph.start)
    }

    pub fn layer_glyph_count(&self, idx: usize) -> usize {
        self.inner.layers().get(idx).map_or(0, |l| l.glyph.count)
    }

    pub fn layer_primitive_start(&self, idx: usize) -> usize {
        self.inner
            .layers()
            .get(idx)
            .map_or(0, |l| l.primitive.start)
    }

    pub fn layer_primitive_count(&self, idx: usize) -> usize {
        self.inner
            .layers()
            .get(idx)
            .map_or(0, |l| l.primitive.count)
    }

    pub fn layer_overlay_start(&self, idx: usize) -> usize {
        self.inner.layers().get(idx).map_or(0, |l| l.overlay.start)
    }

    pub fn layer_overlay_count(&self, idx: usize) -> usize {
        self.inner.layers().get(idx).map_or(0, |l| l.overlay.count)
    }

    pub fn cell_width(&self) -> f32 {
        self.inner.cell_width()
    }

    pub fn cell_height(&self) -> f32 {
        self.inner.cell_height()
    }

    pub fn cols(&self) -> usize {
        self.inner.cols()
    }

    pub fn rows(&self) -> usize {
        self.inner.rows()
    }

    pub fn default_bg_r(&self) -> f32 {
        self.inner.default_bg_r()
    }

    pub fn default_bg_g(&self) -> f32 {
        self.inner.default_bg_g()
    }

    pub fn default_bg_b(&self) -> f32 {
        self.inner.default_bg_b()
    }

    pub fn atlas_dirty(&self) -> bool {
        self.inner.atlas_dirty()
    }

    pub fn atlas_needs_full_upload(&self) -> bool {
        self.inner.atlas_needs_full_upload()
    }

    pub fn atlas_dirty_y_min(&self) -> u32 {
        self.inner.atlas_dirty_y_min()
    }

    pub fn atlas_dirty_y_max(&self) -> u32 {
        self.inner.atlas_dirty_y_max()
    }

    pub fn clear_atlas_dirty(&mut self) {
        self.inner.clear_atlas_dirty();
    }

    pub fn atlas_width(&self) -> u32 {
        self.inner.atlas_width()
    }

    pub fn atlas_height(&self) -> u32 {
        self.inner.atlas_height()
    }

    pub fn atlas_ptr(&self) -> usize {
        self.inner.atlas_bytes().as_ptr() as usize
    }

    pub fn atlas_len(&self) -> usize {
        self.inner.atlas_bytes().len()
    }

    pub fn bg_ptr(&self) -> usize {
        self.inner.bg_slice().as_ptr() as usize
    }

    pub fn bg_len(&self) -> usize {
        self.inner.bg_slice().len()
    }

    pub fn bg_count(&self) -> usize {
        self.inner.bg_count()
    }

    pub fn glyph_ptr(&self) -> usize {
        self.inner.glyph_slice().as_ptr() as usize
    }

    pub fn glyph_len(&self) -> usize {
        self.inner.glyph_slice().len()
    }

    pub fn glyph_count(&self) -> usize {
        self.inner.glyph_count()
    }

    pub fn primitive_ptr(&self) -> usize {
        self.inner.primitive_slice().as_ptr() as usize
    }

    pub fn primitive_len(&self) -> usize {
        self.inner.primitive_slice().len()
    }

    pub fn primitive_count(&self) -> usize {
        self.inner.primitive_count()
    }

    pub fn overlay_ptr(&self) -> usize {
        self.inner.overlay_slice().as_ptr() as usize
    }

    pub fn overlay_len(&self) -> usize {
        self.inner.overlay_slice().len()
    }

    pub fn overlay_count(&self) -> usize {
        self.inner.overlay_count()
    }

    pub fn clip_x(&self) -> f32 {
        self.inner.clip_x()
    }

    pub fn clip_y(&self) -> f32 {
        self.inner.clip_y()
    }

    pub fn clip_w(&self) -> f32 {
        self.inner.clip_w()
    }

    pub fn clip_h(&self) -> f32 {
        self.inner.clip_h()
    }

    pub fn get_row_text(&self, row: usize) -> String {
        self.inner.row_text(row)
    }

    pub fn cursor_row(&self) -> Option<usize> {
        self.inner.cursor_visual_row()
    }

    pub fn cursor_col(&self) -> Option<usize> {
        self.inner.cursor_visual_col()
    }

    pub fn active_text(&self) -> String {
        self.inner.active_text()
    }

    pub fn active_uri(&self) -> Option<String> {
        self.inner.active_uri()
    }

    pub fn active_display_path(&self) -> Option<String> {
        self.inner.active_display_path()
    }

    pub fn is_dirty(&self) -> bool {
        self.inner.is_dirty()
    }

    pub fn base_revision_json(&self) -> Option<String> {
        self.inner
            .base_revision()
            .and_then(|rev| serde_json::to_string(&rev).ok())
    }

    pub fn set_touch_viewport_rows(&mut self, height_rows: usize, keep_cursor_visible: bool) {
        let rows = if height_rows == 0 {
            None
        } else {
            Some(height_rows)
        };
        self.inner.set_touch_viewport_rows(rows, keep_cursor_visible);
    }

    pub fn set_scroll_line(&mut self, scroll_line: usize) {
        self.inner.set_scroll_line(scroll_line);
    }

    pub fn dom_touch_snapshot_json(&self) -> String {
        self.inner.dom_touch_snapshot_json()
    }

    pub fn set_selections_utf16(
        &mut self,
        anchor_line: usize,
        anchor_col_utf16: usize,
        head_line: usize,
        head_col_utf16: usize,
    ) -> Result<bool, JsValue> {
        self.inner
            .set_selections_utf16(anchor_line, anchor_col_utf16, head_line, head_col_utf16)
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn reconcile_dom_block(
        &mut self,
        start_line: usize,
        end_line_inclusive: usize,
        new_block_text: &str,
        is_composition_commit: bool,
    ) -> Result<bool, JsValue> {
        self.inner
            .reconcile_dom_block(
                start_line,
                end_line_inclusive,
                new_block_text,
                is_composition_commit,
            )
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn theme_css_vars_json(&self) -> String {
        self.inner.theme_css_vars_json()
    }

    pub fn undo_node_count(&self) -> usize {
        self.inner.undo_node_count()
    }

    pub fn active_overlay_json(&self) -> Result<Option<String>, JsValue> {
        self.inner
            .active_overlay_json()
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn decorations_json(&self) -> Result<String, JsValue> {
        self.inner
            .decorations_json()
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn cursor_byte(&self) -> Option<usize> {
        self.inner.cursor_byte()
    }
}

fn parse_optional_base_revision(
    base_revision_json: Option<String>,
) -> Result<Option<BaseRevision>, JsValue> {
    match base_revision_json {
        Some(raw) if !raw.is_empty() => {
            let rev = serde_json::from_str(&raw)
                .map_err(|err| JsValue::from_str(&format!("invalid base_revision: {err}")))?;
            Ok(Some(rev))
        }
        _ => Ok(None),
    }
}

#[wasm_bindgen]
pub fn spike_ping() -> u32 {
    42
}

#[cfg(feature = "syntax")]
#[wasm_bindgen]
pub struct WasmParseReport {
    completed: bool,
    canceled: bool,
    progress_callbacks: usize,
    has_tree: bool,
    root_has_error: bool,
    node_count: usize,
}

#[cfg(feature = "syntax")]
#[wasm_bindgen]
impl WasmParseReport {
    #[wasm_bindgen(getter)]
    pub fn completed(&self) -> bool {
        self.completed
    }

    #[wasm_bindgen(getter)]
    pub fn canceled(&self) -> bool {
        self.canceled
    }

    #[wasm_bindgen(getter)]
    pub fn progress_callbacks(&self) -> usize {
        self.progress_callbacks
    }

    #[wasm_bindgen(getter)]
    pub fn has_tree(&self) -> bool {
        self.has_tree
    }

    #[wasm_bindgen(getter)]
    pub fn root_has_error(&self) -> bool {
        self.root_has_error
    }

    #[wasm_bindgen(getter)]
    pub fn node_count(&self) -> usize {
        self.node_count
    }
}

#[cfg(feature = "syntax")]
impl From<ParseReport> for WasmParseReport {
    fn from(value: ParseReport) -> Self {
        Self {
            completed: value.completed,
            canceled: value.canceled,
            progress_callbacks: value.progress_callbacks,
            has_tree: value.has_tree,
            root_has_error: value.root_has_error,
            node_count: value.node_count,
        }
    }
}

#[cfg(feature = "syntax")]
#[wasm_bindgen]
pub struct WasmSyntaxSession {
    inner: SyntaxSession,
}

#[cfg(feature = "syntax")]
#[wasm_bindgen]
impl WasmSyntaxSession {
    #[wasm_bindgen(constructor)]
    pub fn new(language_id: &str) -> Result<Self, JsValue> {
        let language = SyntaxLanguage::from_id(language_id)
            .ok_or_else(|| JsValue::from_str(&format!("unknown language id: {language_id}")))?;
        let inner = SyntaxSession::new(language)
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        Ok(Self { inner })
    }

    #[wasm_bindgen(js_name = parse)]
    pub fn parse(
        &mut self,
        source: &str,
        max_progress_steps: Option<u32>,
    ) -> Result<WasmParseReport, JsValue> {
        let report = self
            .inner
            .parse(source, max_progress_steps.map(|v| v as usize))
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        Ok(report.into())
    }

    #[wasm_bindgen(js_name = editAndReparse)]
    #[allow(clippy::too_many_arguments)]
    pub fn edit_and_reparse(
        &mut self,
        start_byte: u32,
        old_end_byte: u32,
        new_end_byte: u32,
        start_row: u32,
        start_col: u32,
        old_end_row: u32,
        old_end_col: u32,
        new_end_row: u32,
        new_end_col: u32,
        new_source: &str,
        max_progress_steps: Option<u32>,
    ) -> Result<WasmParseReport, JsValue> {
        let edit = InputEdit {
            start_byte: start_byte as usize,
            old_end_byte: old_end_byte as usize,
            new_end_byte: new_end_byte as usize,
            start_position: Point::new(start_row as usize, start_col as usize),
            old_end_position: Point::new(old_end_row as usize, old_end_col as usize),
            new_end_position: Point::new(new_end_row as usize, new_end_col as usize),
        };
        let report = self
            .inner
            .edit_and_reparse(&edit, new_source, max_progress_steps.map(|v| v as usize))
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        Ok(report.into())
    }

    #[wasm_bindgen(js_name = highlightCount)]
    pub fn highlight_count(
        &self,
        source: &str,
        start_byte: u32,
        end_byte: u32,
    ) -> Result<usize, JsValue> {
        let spans = self
            .inner
            .highlight_range(source, start_byte as usize, end_byte as usize)
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        Ok(spans.len())
    }

    #[wasm_bindgen(js_name = treeStartByte)]
    pub fn tree_start_byte(&self) -> Option<u32> {
        self.inner
            .tree()
            .and_then(|tree| u32::try_from(tree.root_node().start_byte()).ok())
    }
}

#[cfg(feature = "syntax")]
#[wasm_bindgen(js_name = supportedLanguageIds)]
pub fn supported_language_ids() -> Vec<String> {
    SyntaxLanguage::ALL
        .iter()
        .map(|lang| lang.id().to_owned())
        .collect()
}

#[cfg(feature = "syntax")]
#[wasm_bindgen(js_name = sampleSourceForLanguage)]
pub fn sample_source_for_language(language_id: &str) -> Result<String, JsValue> {
    let language = SyntaxLanguage::from_id(language_id)
        .ok_or_else(|| JsValue::from_str(&format!("unknown language id: {language_id}")))?;
    Ok(sample_source(language).to_owned())
}
