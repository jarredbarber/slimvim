use crate::context::{OverlayItem, OverlayKind, OverlaySpec, PluginContext, ViewAction};
use crate::host::FocusTarget;
use crate::plugin::{Plugin, PluginDispatch, parent_dir_uri};
use serde::{Deserialize, Serialize};
use slimvim_config::serialize_config_toml;
use slimvim_core::{EditIntent, KeyCode};
use slimvim_protocol::{
    ConfigFile, ErrorCode, KeymapBinding, RequestId, SystemRequest, SystemResponse, Uri,
    builtin_colorscheme, builtin_colorscheme_names,
};

pub const SETTINGS_OVERLAY_ID: &str = "settings.overlay";

pub const DEFAULT_FONT_SIZE_PX: f32 = 14.0;
pub const MIN_FONT_SIZE_PX: i32 = 10;
pub const MAX_FONT_SIZE_PX: i32 = 28;

pub const DEFAULT_LINE_HEIGHT: f32 = 1.25;
pub const MIN_LINE_HEIGHT_HUNDREDTHS: i32 = 100;
pub const MAX_LINE_HEIGHT_HUNDREDTHS: i32 = 200;
pub const LINE_HEIGHT_STEP_HUNDREDTHS: i32 = 5;

pub const DEFAULT_FLOATING_OPACITY: f32 = 0.90;
pub const MIN_FLOATING_OPACITY_HUNDREDTHS: i32 = 40;
pub const MAX_FLOATING_OPACITY_HUNDREDTHS: i32 = 100;
pub const FLOATING_OPACITY_STEP_HUNDREDTHS: i32 = 5;

pub const DEFAULT_BACKDROP_BLUR: bool = true;
pub const DEFAULT_SOFT_WRAP: bool = false;
pub const DEFAULT_SCROLLOFF: usize = 0;
pub const MAX_SCROLLOFF: usize = 20;
pub const DEFAULT_RELATIVENUMBER: bool = false;

pub const COMPILED_PLUGIN_IDS: &[&str] = &[
    "mode_vim",
    "mode_touch",
    "picker",
    "lsp_client",
    "clipboard",
    "conflict",
    "file_browser",
];

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    pub font_size: f32,
    pub line_height: f32,
    pub floating_opacity: f32,
    pub backdrop_blur: bool,
    pub soft_wrap: bool,
    pub scrolloff: usize,
    pub relativenumber: bool,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            font_size: DEFAULT_FONT_SIZE_PX,
            line_height: DEFAULT_LINE_HEIGHT,
            floating_opacity: DEFAULT_FLOATING_OPACITY,
            backdrop_blur: DEFAULT_BACKDROP_BLUR,
            soft_wrap: DEFAULT_SOFT_WRAP,
            scrolloff: DEFAULT_SCROLLOFF,
            relativenumber: DEFAULT_RELATIVENUMBER,
        }
    }
}

impl UiSettings {
    #[must_use]
    pub fn clamped(mut self) -> Self {
        let font_px = if self.font_size.is_finite() {
            (self.font_size.round() as i32).clamp(MIN_FONT_SIZE_PX, MAX_FONT_SIZE_PX)
        } else {
            DEFAULT_FONT_SIZE_PX as i32
        };
        self.font_size = font_px as f32;

        let lh_h = if self.line_height.is_finite() {
            snap_step(
                (self.line_height * 100.0).round() as i32,
                MIN_LINE_HEIGHT_HUNDREDTHS,
                MAX_LINE_HEIGHT_HUNDREDTHS,
                LINE_HEIGHT_STEP_HUNDREDTHS,
            )
        } else {
            125
        };
        self.line_height = (lh_h as f32) / 100.0;

        let op_h = if self.floating_opacity.is_finite() {
            snap_step(
                (self.floating_opacity * 100.0).round() as i32,
                MIN_FLOATING_OPACITY_HUNDREDTHS,
                MAX_FLOATING_OPACITY_HUNDREDTHS,
                FLOATING_OPACITY_STEP_HUNDREDTHS,
            )
        } else {
            90
        };
        self.floating_opacity = (op_h as f32) / 100.0;

        self.scrolloff = self.scrolloff.min(MAX_SCROLLOFF);
        self
    }

    #[must_use]
    pub fn from_config(config: &ConfigFile) -> Self {
        match config.plugin_settings.get("ui") {
            Some(val) => Self::from_json_value(val),
            None => Self::default(),
        }
    }

    #[must_use]
    pub fn from_json_value(value: &serde_json::Value) -> Self {
        let mut settings = Self::default();
        settings.merge_json_value(value);
        settings
    }

    pub fn merge_json_value(&mut self, value: &serde_json::Value) {
        let Some(obj) = value.as_object() else {
            return;
        };
        if let Some(v) = obj.get("font_size").and_then(serde_json::Value::as_f64)
            && v.is_finite()
        {
            self.font_size = v as f32;
        }
        if let Some(v) = obj.get("line_height").and_then(serde_json::Value::as_f64)
            && v.is_finite()
        {
            self.line_height = v as f32;
        }
        if let Some(v) = obj
            .get("floating_opacity")
            .and_then(serde_json::Value::as_f64)
            && v.is_finite()
        {
            self.floating_opacity = v as f32;
        }
        if let Some(v) = obj.get("backdrop_blur").and_then(serde_json::Value::as_bool) {
            self.backdrop_blur = v;
        }
        if let Some(v) = obj.get("soft_wrap").and_then(serde_json::Value::as_bool) {
            self.soft_wrap = v;
        }
        if let Some(v) = obj.get("scrolloff").and_then(serde_json::Value::as_u64) {
            self.scrolloff = usize::try_from(v).unwrap_or(MAX_SCROLLOFF);
        }
        if let Some(v) = obj
            .get("relativenumber")
            .and_then(serde_json::Value::as_bool)
        {
            self.relativenumber = v;
        }
        *self = (*self).clamped();
    }

    #[must_use]
    pub fn to_json_value(&self) -> serde_json::Value {
        let c = (*self).clamped();
        let font_px = c.font_size.round() as i64;
        let lh_h = (c.line_height * 100.0).round() as i64;
        let op_h = (c.floating_opacity * 100.0).round() as i64;
        serde_json::json!({
            "font_size": font_px,
            "line_height": (lh_h as f64) / 100.0,
            "floating_opacity": (op_h as f64) / 100.0,
            "backdrop_blur": c.backdrop_blur,
            "soft_wrap": c.soft_wrap,
            "scrolloff": c.scrolloff,
            "relativenumber": c.relativenumber,
        })
    }

    pub fn apply_to_config(&self, config: &mut ConfigFile) {
        config
            .plugin_settings
            .insert("ui".to_owned(), self.to_json_value());
    }

    #[must_use]
    pub fn font_size_px(&self) -> i32 {
        (self.font_size.round() as i32).clamp(MIN_FONT_SIZE_PX, MAX_FONT_SIZE_PX)
    }

    #[must_use]
    pub fn line_height_hundredths(&self) -> i32 {
        snap_step(
            (self.line_height * 100.0).round() as i32,
            MIN_LINE_HEIGHT_HUNDREDTHS,
            MAX_LINE_HEIGHT_HUNDREDTHS,
            LINE_HEIGHT_STEP_HUNDREDTHS,
        )
    }

    #[must_use]
    pub fn floating_opacity_hundredths(&self) -> i32 {
        snap_step(
            (self.floating_opacity * 100.0).round() as i32,
            MIN_FLOATING_OPACITY_HUNDREDTHS,
            MAX_FLOATING_OPACITY_HUNDREDTHS,
            FLOATING_OPACITY_STEP_HUNDREDTHS,
        )
    }
}

fn snap_step(raw: i32, min: i32, max: i32, step: i32) -> i32 {
    let clamped = raw.clamp(min, max);
    let offset = clamped - min;
    let rounded = ((offset + step / 2) / step) * step;
    (min + rounded).clamp(min, max)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingRow {
    Colorscheme,
    FontSize,
    LineHeight,
    FloatingOpacity,
    BackdropBlur,
    SoftWrap,
    Scrolloff,
    Relativenumber,
    PluginToggle(&'static str),
    Save,
}

const SETTINGS_ROWS: &[SettingRow] = &[
    SettingRow::Colorscheme,
    SettingRow::FontSize,
    SettingRow::LineHeight,
    SettingRow::FloatingOpacity,
    SettingRow::BackdropBlur,
    SettingRow::SoftWrap,
    SettingRow::Scrolloff,
    SettingRow::Relativenumber,
    SettingRow::PluginToggle("mode_vim"),
    SettingRow::PluginToggle("mode_touch"),
    SettingRow::PluginToggle("picker"),
    SettingRow::PluginToggle("lsp_client"),
    SettingRow::PluginToggle("clipboard"),
    SettingRow::PluginToggle("conflict"),
    SettingRow::PluginToggle("file_browser"),
    SettingRow::Save,
];

#[derive(Debug, Clone)]
struct PendingSaveRead {
    request_id: RequestId,
    config_uri: Uri,
}

/// Floating settings panel plugin (`<Space> ,`) with live preview and `.slimvim.toml` persistence.
#[derive(Debug)]
pub struct SettingsPlugin {
    is_open: bool,
    selected_index: usize,
    root_uri: Option<Uri>,
    pending_save_read: Option<PendingSaveRead>,
    pending_save_write: Option<RequestId>,
}

impl Default for SettingsPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsPlugin {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            is_open: false,
            selected_index: 0,
            root_uri: None,
            pending_save_read: None,
            pending_save_write: None,
        }
    }

    #[must_use]
    pub fn with_root_uri(mut self, root_uri: Uri) -> Self {
        self.root_uri = Some(root_uri);
        self
    }

    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.is_open
    }

    #[must_use]
    pub const fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn effective_root_uri(&self, ctx: &PluginContext<'_>) -> Option<Uri> {
        if let Some(root) = &self.root_uri {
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

    fn config_file_uri(&self, ctx: &PluginContext<'_>) -> Option<Uri> {
        let root = self.effective_root_uri(ctx)?;
        let base = root.as_str().trim_end_matches('/');
        Uri::parse(&format!("{base}/.slimvim.toml")).ok()
    }

    fn current_ui(&self, ctx: &PluginContext<'_>) -> UiSettings {
        let mut ui = UiSettings::from_config(ctx.config());
        if let Some(view) = ctx.active_view() {
            ui.soft_wrap = view.viewport.soft_wrap;
            ui.scrolloff = view.viewport.scrolloff.min(MAX_SCROLLOFF);
            ui.relativenumber = view.viewport.relativenumber;
        }
        ui.clamped()
    }

    fn open_overlay(&mut self, ctx: &mut PluginContext<'_>) {
        self.is_open = true;
        self.selected_index = self
            .selected_index
            .min(SETTINGS_ROWS.len().saturating_sub(1));
        let cfg = ctx.config().clone();
        self.refresh_overlay_with(&cfg, None, ctx);
    }

    fn close_overlay(&mut self, ctx: &mut PluginContext<'_>) {
        self.is_open = false;
        ctx.clear_overlay();
    }

    fn move_selection(&mut self, delta: isize, wrap: bool, ctx: &mut PluginContext<'_>) {
        if !self.is_open || SETTINGS_ROWS.is_empty() {
            return;
        }
        let len = SETTINGS_ROWS.len();
        let next = if wrap {
            if delta >= 0 {
                self.selected_index.saturating_add(delta.unsigned_abs()) % len
            } else {
                let back = delta.unsigned_abs() % len;
                (self.selected_index + len - back) % len
            }
        } else if delta >= 0 {
            self.selected_index
                .saturating_add(delta.unsigned_abs())
                .min(len.saturating_sub(1))
        } else {
            self.selected_index.saturating_sub(delta.unsigned_abs())
        };
        self.selected_index = next;
        let cfg = ctx.config().clone();
        self.refresh_overlay_with(&cfg, None, ctx);
    }

    fn adjust_selected(&mut self, delta: isize, wrap_numeric: bool, ctx: &mut PluginContext<'_>) {
        let Some(&row) = SETTINGS_ROWS.get(self.selected_index) else {
            return;
        };
        let mut cfg = ctx.config().clone();
        let mut ui = self.current_ui(ctx);
        let mut plugin_override: Option<(&'static str, bool)> = None;

        match row {
            SettingRow::Colorscheme => {
                let names = builtin_colorscheme_names();
                if names.is_empty() {
                    return;
                }
                let step = if delta == 0 { 1 } else { delta };
                let cur_name = cfg.theme.name.trim();
                let cur_idx = names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case(cur_name))
                    .unwrap_or(0);
                let len = names.len();
                let next_idx = if step >= 0 {
                    cur_idx.saturating_add(step.unsigned_abs()) % len
                } else {
                    let back = step.unsigned_abs() % len;
                    (cur_idx + len - back) % len
                };
                if let Some(&next_name) = names.get(next_idx)
                    && let Some(tokens) = builtin_colorscheme(next_name)
                {
                    cfg.theme = tokens.clone();
                    ctx.set_theme(tokens);
                    ctx.set_status_message(Some(format!("Colorscheme: {next_name}")));
                    ctx.set_config(cfg.clone());
                }
            }
            SettingRow::FontSize => {
                let cur = ui.font_size_px();
                let step = i32::try_from(delta).unwrap_or(if delta > 0 { i32::MAX } else { i32::MIN });
                let next = if wrap_numeric && step > 0 && cur >= MAX_FONT_SIZE_PX {
                    MIN_FONT_SIZE_PX
                } else {
                    cur.saturating_add(step)
                        .clamp(MIN_FONT_SIZE_PX, MAX_FONT_SIZE_PX)
                };
                ui.font_size = next as f32;
                ui.apply_to_config(&mut cfg);
                ctx.set_config(cfg.clone());
                ctx.set_status_message(Some(format!("Font size: {next} px")));
            }
            SettingRow::LineHeight => {
                let cur = ui.line_height_hundredths();
                let step = i32::try_from(delta)
                    .unwrap_or(if delta > 0 { i32::MAX } else { i32::MIN })
                    .saturating_mul(LINE_HEIGHT_STEP_HUNDREDTHS);
                let next = if wrap_numeric && step > 0 && cur >= MAX_LINE_HEIGHT_HUNDREDTHS {
                    MIN_LINE_HEIGHT_HUNDREDTHS
                } else {
                    snap_step(
                        cur.saturating_add(step),
                        MIN_LINE_HEIGHT_HUNDREDTHS,
                        MAX_LINE_HEIGHT_HUNDREDTHS,
                        LINE_HEIGHT_STEP_HUNDREDTHS,
                    )
                };
                ui.line_height = (next as f32) / 100.0;
                ui.apply_to_config(&mut cfg);
                ctx.set_config(cfg.clone());
                ctx.set_status_message(Some(format!("Line height: {:.2}", (next as f64) / 100.0)));
            }
            SettingRow::FloatingOpacity => {
                let cur = ui.floating_opacity_hundredths();
                let step = i32::try_from(delta)
                    .unwrap_or(if delta > 0 { i32::MAX } else { i32::MIN })
                    .saturating_mul(FLOATING_OPACITY_STEP_HUNDREDTHS);
                let next = if wrap_numeric && step > 0 && cur >= MAX_FLOATING_OPACITY_HUNDREDTHS {
                    MIN_FLOATING_OPACITY_HUNDREDTHS
                } else {
                    snap_step(
                        cur.saturating_add(step),
                        MIN_FLOATING_OPACITY_HUNDREDTHS,
                        MAX_FLOATING_OPACITY_HUNDREDTHS,
                        FLOATING_OPACITY_STEP_HUNDREDTHS,
                    )
                };
                ui.floating_opacity = (next as f32) / 100.0;
                ui.apply_to_config(&mut cfg);
                ctx.set_config(cfg.clone());
                ctx.set_status_message(Some(format!(
                    "Floating opacity: {:.2}",
                    (next as f64) / 100.0
                )));
            }
            SettingRow::BackdropBlur => {
                ui.backdrop_blur = !ui.backdrop_blur;
                ui.apply_to_config(&mut cfg);
                ctx.set_config(cfg.clone());
                ctx.set_status_message(Some(format!(
                    "Backdrop blur: {}",
                    if ui.backdrop_blur { "on" } else { "off" }
                )));
            }
            SettingRow::SoftWrap => {
                ui.soft_wrap = !ui.soft_wrap;
                ui.apply_to_config(&mut cfg);
                ctx.queue_view_action(ViewAction::UpdateViewportOptions {
                    target_view: None,
                    soft_wrap: Some(ui.soft_wrap),
                    scrolloff: None,
                    relativenumber: None,
                });
                ctx.set_config(cfg.clone());
                ctx.set_status_message(Some(format!(
                    "Soft wrap: {}",
                    if ui.soft_wrap { "on" } else { "off" }
                )));
            }
            SettingRow::Scrolloff => {
                let cur = ui.scrolloff;
                let next = if wrap_numeric && delta > 0 && cur >= MAX_SCROLLOFF {
                    0
                } else {
                    cur.saturating_add_signed(delta).min(MAX_SCROLLOFF)
                };
                ui.scrolloff = next;
                ui.apply_to_config(&mut cfg);
                ctx.queue_view_action(ViewAction::UpdateViewportOptions {
                    target_view: None,
                    soft_wrap: None,
                    scrolloff: Some(ui.scrolloff),
                    relativenumber: None,
                });
                ctx.set_config(cfg.clone());
                ctx.set_status_message(Some(format!("Scrolloff: {next}")));
            }
            SettingRow::Relativenumber => {
                ui.relativenumber = !ui.relativenumber;
                ui.apply_to_config(&mut cfg);
                ctx.queue_view_action(ViewAction::UpdateViewportOptions {
                    target_view: None,
                    soft_wrap: None,
                    scrolloff: None,
                    relativenumber: Some(ui.relativenumber),
                });
                ctx.set_config(cfg.clone());
                ctx.set_status_message(Some(format!(
                    "Relative number: {}",
                    if ui.relativenumber { "on" } else { "off" }
                )));
            }
            SettingRow::PluginToggle(plugin_id) => {
                let cur = ctx.is_plugin_enabled(plugin_id).unwrap_or(false);
                let next = !cur;
                cfg.enabled_plugins.retain(|p| p != plugin_id);
                cfg.disabled_plugins.retain(|p| p != plugin_id);
                if next {
                    cfg.enabled_plugins.push(plugin_id.to_owned());
                } else {
                    cfg.disabled_plugins.push(plugin_id.to_owned());
                }
                plugin_override = Some((plugin_id, next));
                ctx.set_config(cfg.clone());
                ctx.set_status_message(Some(format!(
                    "Plugin {plugin_id}: {}",
                    if next { "enabled" } else { "disabled" }
                )));
            }
            SettingRow::Save => {}
        }

        if self.is_open {
            self.refresh_overlay_with(&cfg, plugin_override, ctx);
        }
    }

    fn activate_selected(&mut self, ctx: &mut PluginContext<'_>) {
        let Some(&row) = SETTINGS_ROWS.get(self.selected_index) else {
            return;
        };
        if row == SettingRow::Save {
            self.save_settings(ctx);
            return;
        }
        self.adjust_selected(1, true, ctx);
    }

    fn save_settings(&mut self, ctx: &mut PluginContext<'_>) {
        let Some(config_uri) = self.config_file_uri(ctx) else {
            ctx.set_status_message(Some(
                "settings: no workspace root for .slimvim.toml".to_owned(),
            ));
            return;
        };
        if let Some(prev) = self.pending_save_read.take() {
            ctx.cancel_system_request(prev.request_id);
        }
        if let Some(prev_write) = self.pending_save_write.take() {
            ctx.cancel_system_request(prev_write);
        }
        let req_id = ctx.send_system_request(SystemRequest::Read {
            uri: config_uri.clone(),
        });
        self.pending_save_read = Some(PendingSaveRead {
            request_id: req_id,
            config_uri,
        });
        ctx.set_status_message(Some("Saving settings to .slimvim.toml...".to_owned()));
    }

    fn write_config_toml(
        &mut self,
        uri: Uri,
        expected_base: Option<slimvim_protocol::BaseRevision>,
        ctx: &mut PluginContext<'_>,
    ) {
        let mut cfg = ctx.config().clone();
        let ui = self.current_ui(ctx);
        ui.apply_to_config(&mut cfg);
        let toml_text = match serialize_config_toml(&cfg) {
            Ok(raw) => raw,
            Err(err) => {
                ctx.set_status_message(Some(format!("Settings serialize error: {err}")));
                return;
            }
        };
        let req_id = ctx.send_system_request(SystemRequest::WriteCas {
            uri,
            expected_base,
            content: toml_text,
        });
        self.pending_save_write = Some(req_id);
    }

    fn refresh_overlay_with(
        &self,
        config: &ConfigFile,
        plugin_override: Option<(&'static str, bool)>,
        ctx: &mut PluginContext<'_>,
    ) {
        if !self.is_open {
            return;
        }
        let mut ui = UiSettings::from_config(config);
        if let Some(view) = ctx.active_view() {
            // Prefer updated config when `ui` is explicitly set in config; if we just edited it,
            // `config.plugin_settings["ui"]` already has the latest values.
            if !config.plugin_settings.contains_key("ui") {
                ui.soft_wrap = view.viewport.soft_wrap;
                ui.scrolloff = view.viewport.scrolloff.min(MAX_SCROLLOFF);
                ui.relativenumber = view.viewport.relativenumber;
            }
        }
        let ui = ui.clamped();

        let mut items = Vec::with_capacity(SETTINGS_ROWS.len());
        for &row in SETTINGS_ROWS {
            let item = match row {
                SettingRow::Colorscheme => OverlayItem {
                    id: "colorscheme".to_owned(),
                    label: "Colorscheme".to_owned(),
                    detail: Some(config.theme.name.clone()),
                },
                SettingRow::FontSize => OverlayItem {
                    id: "font_size".to_owned(),
                    label: "Font size".to_owned(),
                    detail: Some(format!("{} px", ui.font_size_px())),
                },
                SettingRow::LineHeight => OverlayItem {
                    id: "line_height".to_owned(),
                    label: "Line height".to_owned(),
                    detail: Some(format!("{:.2}", f64::from(ui.line_height_hundredths()) / 100.0)),
                },
                SettingRow::FloatingOpacity => OverlayItem {
                    id: "floating_opacity".to_owned(),
                    label: "Floating opacity".to_owned(),
                    detail: Some(format!(
                        "{:.2}",
                        f64::from(ui.floating_opacity_hundredths()) / 100.0
                    )),
                },
                SettingRow::BackdropBlur => OverlayItem {
                    id: "backdrop_blur".to_owned(),
                    label: "Backdrop blur".to_owned(),
                    detail: Some(if ui.backdrop_blur { "on" } else { "off" }.to_owned()),
                },
                SettingRow::SoftWrap => OverlayItem {
                    id: "soft_wrap".to_owned(),
                    label: "Soft wrap".to_owned(),
                    detail: Some(if ui.soft_wrap { "on" } else { "off" }.to_owned()),
                },
                SettingRow::Scrolloff => OverlayItem {
                    id: "scrolloff".to_owned(),
                    label: "Scrolloff".to_owned(),
                    detail: Some(format!("{} lines", ui.scrolloff)),
                },
                SettingRow::Relativenumber => OverlayItem {
                    id: "relativenumber".to_owned(),
                    label: "Relative number".to_owned(),
                    detail: Some(if ui.relativenumber { "on" } else { "off" }.to_owned()),
                },
                SettingRow::PluginToggle(plugin_id) => {
                    let enabled = match plugin_override {
                        Some((id, val)) if id == plugin_id => val,
                        _ => ctx.is_plugin_enabled(plugin_id).unwrap_or(false),
                    };
                    OverlayItem {
                        id: format!("plugin.{plugin_id}"),
                        label: format!("Plugin: {plugin_id}"),
                        detail: Some(if enabled { "enabled" } else { "disabled" }.to_owned()),
                    }
                }
                SettingRow::Save => OverlayItem {
                    id: "save".to_owned(),
                    label: "Save to .slimvim.toml".to_owned(),
                    detail: Some("s / Enter".to_owned()),
                },
            };
            items.push(item);
        }

        ctx.set_overlay(OverlaySpec {
            id: SETTINGS_OVERLAY_ID.to_owned(),
            kind: OverlayKind::Modal,
            title: "Settings".to_owned(),
            prompt: "j/k move · h/l adjust · Enter toggle · s save · q close".to_owned(),
            input: String::new(),
            items,
            selected_index: self.selected_index,
            captures_focus: true,
        });
    }

    fn has_overlay_focus(&self, ctx: &PluginContext<'_>) -> bool {
        self.is_open
            && matches!(ctx.focus_target(), FocusTarget::Overlay(id) if id == SETTINGS_OVERLAY_ID)
    }
}

impl Plugin for SettingsPlugin {
    fn id(&self) -> &'static str {
        "settings"
    }

    fn default_keymaps(&self) -> Vec<KeymapBinding> {
        vec![KeymapBinding {
            mode: "normal".to_owned(),
            sequence: "<Space> ,".to_owned(),
            command: "settings.open".to_owned(),
            args: Vec::new(),
        }]
    }

    fn on_disable(&mut self, ctx: &mut PluginContext<'_>) {
        if let Some(prev) = self.pending_save_read.take() {
            ctx.cancel_system_request(prev.request_id);
        }
        if let Some(prev) = self.pending_save_write.take() {
            ctx.cancel_system_request(prev);
        }
        self.is_open = false;
    }

    fn on_config_change(
        &mut self,
        settings: Option<&serde_json::Value>,
        ctx: &mut PluginContext<'_>,
    ) {
        if let Some(obj) = settings.and_then(|v| v.as_object())
            && let Some(raw) = obj
                .get("root_uri")
                .or_else(|| obj.get("workspace_root"))
                .and_then(|v| v.as_str())
            && let Some(uri) = parse_dir_uri(raw)
        {
            self.root_uri = Some(uri);
        }
        if self.is_open {
            let cfg = ctx.config().clone();
            self.refresh_overlay_with(&cfg, None, ctx);
        }
    }

    fn handle_intent(
        &mut self,
        intent: &EditIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        if !self.has_overlay_focus(ctx) {
            return PluginDispatch::Pass;
        }
        match intent {
            EditIntent::KeyChord(chord) => {
                let no_mods = !chord.modifiers.ctrl && !chord.modifiers.alt && !chord.modifiers.meta;
                match chord.key {
                    KeyCode::Escape => self.close_overlay(ctx),
                    KeyCode::Char('q') if no_mods => self.close_overlay(ctx),
                    KeyCode::Down => self.move_selection(1, true, ctx),
                    KeyCode::Up => self.move_selection(-1, true, ctx),
                    KeyCode::Char('j') if no_mods => self.move_selection(1, true, ctx),
                    KeyCode::Char('k') if no_mods => self.move_selection(-1, true, ctx),
                    KeyCode::Char('n' | 'j') if chord.modifiers.ctrl => {
                        self.move_selection(1, true, ctx);
                    }
                    KeyCode::Char('p' | 'k') if chord.modifiers.ctrl => {
                        self.move_selection(-1, true, ctx);
                    }
                    KeyCode::Left => self.adjust_selected(-1, false, ctx),
                    KeyCode::Right => self.adjust_selected(1, false, ctx),
                    KeyCode::Char('h' | '-') if no_mods => self.adjust_selected(-1, false, ctx),
                    KeyCode::Char('l' | '+' | '=') if no_mods => {
                        self.adjust_selected(1, false, ctx);
                    }
                    KeyCode::Enter | KeyCode::Char(' ') if no_mods => self.activate_selected(ctx),
                    KeyCode::Char('s') if no_mods => self.save_settings(ctx),
                    _ => {}
                }
                PluginDispatch::Handled
            }
            EditIntent::Text(_) => PluginDispatch::Handled,
            EditIntent::Command { .. } => PluginDispatch::Pass,
        }
    }

    fn handle_command(
        &mut self,
        name: &str,
        args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match name {
            "settings.open" => {
                self.open_overlay(ctx);
                PluginDispatch::Handled
            }
            "settings.close" => {
                self.close_overlay(ctx);
                PluginDispatch::Handled
            }
            "settings.toggle" => {
                if self.is_open {
                    self.close_overlay(ctx);
                } else {
                    self.open_overlay(ctx);
                }
                PluginDispatch::Handled
            }
            "settings.select_index" => {
                if self.is_open
                    && let Some(idx) = args.first().and_then(|s| s.parse::<usize>().ok())
                {
                    self.selected_index = idx.min(SETTINGS_ROWS.len().saturating_sub(1));
                    let cfg = ctx.config().clone();
                    self.refresh_overlay_with(&cfg, None, ctx);
                }
                PluginDispatch::Handled
            }
            "settings.scroll" => {
                if self.is_open {
                    let delta = args
                        .first()
                        .and_then(|s| s.parse::<isize>().ok())
                        .unwrap_or(0);
                    if delta != 0 {
                        self.move_selection(delta, false, ctx);
                    }
                }
                PluginDispatch::Handled
            }
            "settings.adjust" => {
                if !self.is_open {
                    self.open_overlay(ctx);
                }
                let delta = args
                    .first()
                    .and_then(|s| s.parse::<isize>().ok())
                    .unwrap_or(1);
                self.adjust_selected(delta, false, ctx);
                PluginDispatch::Handled
            }
            "settings.activate" => {
                if self.is_open {
                    self.activate_selected(ctx);
                }
                PluginDispatch::Handled
            }
            "settings.save" => {
                self.save_settings(ctx);
                PluginDispatch::Handled
            }
            _ => PluginDispatch::Pass,
        }
    }

    fn on_system_response(
        &mut self,
        request_id: Option<&RequestId>,
        response: &SystemResponse,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(req_id) = request_id else {
            return;
        };
        if self
            .pending_save_read
            .as_ref()
            .is_some_and(|pending| &pending.request_id == req_id)
        {
            let Some(pending) = self.pending_save_read.take() else {
                return;
            };
            match response {
                SystemResponse::Read {
                    uri,
                    base_revision,
                    ..
                } => {
                    self.write_config_toml(uri.clone(), Some(base_revision.clone()), ctx);
                }
                SystemResponse::Error(err) if err.code == ErrorCode::NotFound => {
                    self.write_config_toml(pending.config_uri, None, ctx);
                }
                SystemResponse::Error(err) => {
                    ctx.set_status_message(Some(format!(
                        "Settings read failed: {}",
                        err.message
                    )));
                }
                _ => {}
            }
            return;
        }

        if self.pending_save_write.as_ref() == Some(req_id) {
            self.pending_save_write = None;
            match response {
                SystemResponse::WriteCasOk { .. } => {
                    ctx.set_status_message(Some("Settings saved to .slimvim.toml".to_owned()));
                    if self.is_open {
                        let cfg = ctx.config().clone();
                        self.refresh_overlay_with(&cfg, None, ctx);
                    }
                }
                SystemResponse::WriteCasConflict(conflict) => {
                    ctx.set_status_message(Some(format!(
                        "Settings save conflict: {}",
                        conflict.message
                    )));
                }
                SystemResponse::Error(err) => {
                    ctx.set_status_message(Some(format!(
                        "Settings save failed: {}",
                        err.message
                    )));
                }
                _ => {}
            }
        }
    }
}

fn parse_dir_uri(raw: &str) -> Option<Uri> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("file://") {
        Uri::parse(trimmed).ok()
    } else {
        Uri::file(trimmed).ok()
    }
}
