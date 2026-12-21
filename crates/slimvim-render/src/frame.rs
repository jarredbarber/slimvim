use rustybuzz::UnicodeBuffer;
use slimvim_core::{
    Buffer, Decoration, DecorationKind, Selection, SplitDirection, SplitNode, ViewId, ViewState,
    VisualProjection, VisualRow, Workspace,
};
use slimvim_plugins::{DisplayOptions, OverlayKind, OverlaySpec, ResolvedTheme};
use slimvim_protocol::{RgbaColor, ThemeTokens};
use slimvim_syntax::HighlightSpan;

use crate::atlas::{GlyphAtlas, GlyphKey};
use crate::primitives::{
    PrimitiveMetrics, UnderlineStyle, emit_box_or_block, emit_rounded_border, emit_strikethrough,
    emit_underline, is_box_or_block,
};
use crate::shaper::{RenderCell, ShapeFaces, ShapedPlacement, shape_row_cells};

/// Floats per background or overlay quad: `[x, y, w, h, r, g, b, a]`.
pub const QUAD_STRIDE_FLOATS: usize = 8;

/// Floats per glyph instance: `[x, y, w, h, u0, v0, u1, v1, r, g, b, a]`.
pub const GLYPH_STRIDE_FLOATS: usize = 12;

const TAB_WIDTH: usize = 4;

/// Layer classification consumed by `WebGL2View` and native `wgpu` compositors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LayerKind {
    Pane = 1,
    Status = 2,
    Overlay = 3,
}

/// Contiguous instance slice inside `RenderFrame`'s packed GPU buffers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InstanceRange {
    pub start: usize,
    pub count: usize,
}

/// Layout and windowing geometry for a centered floating overlay box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlayBoxGeometry {
    pub box_cols: usize,
    pub box_x: f32,
    pub box_y: f32,
    pub box_w: f32,
    pub box_h: f32,
    pub max_items: usize,
    pub window_start: usize,
}

/// Scissor / layout rectangle in top-left physical canvas pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RenderClipRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// One scissored rendering layer (`Pane`, `Status`, or `Overlay`) with its buffer slices.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderLayer {
    pub kind: LayerKind,
    pub view_id: Option<u64>,
    pub is_active: bool,
    pub has_blend: bool,
    pub clip_rect: RenderClipRect,
    pub bg: InstanceRange,
    pub glyph: InstanceRange,
    pub primitive: InstanceRange,
    pub overlay: InstanceRange,
}

/// Pixel bounds assigned to a leaf `ViewId` by `compute_split_layout`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaneRect {
    pub view_id: ViewId,
    pub rect: RenderClipRect,
}

/// Result of recursively solving a `Workspace` split tree into pane and divider quads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SplitLayout {
    pub panes: Vec<PaneRect>,
    pub dividers: Vec<RenderClipRect>,
}

/// Pointer/wheel hit-test target resolved via `VisualProjection::visual_to_logical`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HitTarget {
    pub view_id: ViewId,
    pub logical_line: usize,
    pub byte_col: usize,
    pub char_col: usize,
    pub visual_row: usize,
    pub in_gutter: bool,
}

/// Alias for `slimvim_plugins::DisplayOptions` controlling gutter line numbers and cursor-line highlight.
pub type RenderOptions = DisplayOptions;

/// Dynamic editor UI state passed into `RenderFrame::rebuild_with_context`.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameContext<'a> {
    pub active_mode: &'a str,
    pub pending_operator: Option<&'a str>,
    pub status_message: Option<&'a str>,
    pub active_overlay: Option<&'a OverlaySpec>,
    pub read_only: bool,
    pub workspace_root: Option<&'a str>,
    pub options: DisplayOptions,
}

#[derive(Debug, Clone)]
struct PaneGeometry {
    view_id: ViewId,
    rect: RenderClipRect,
    gutter_cols: usize,
    text_cols: usize,
    text_rows: usize,
    scroll_col: usize,
    projection: VisualProjection,
}

#[derive(Debug, Clone, Copy)]
struct ResolvedHighlightSpan {
    start_byte: usize,
    end_byte: usize,
    color: RgbaColor,
    bold: bool,
    italic: bool,
    order: usize,
}

#[derive(Debug, Clone, Copy)]
enum CursorShape {
    Block,
    Beam,
    Underline,
}

/// Recursively solve a `SplitNode` tree into leaf `PaneRect`s and divider quads.
#[must_use]
pub fn compute_split_layout(
    root: Option<&SplitNode>,
    bounds: RenderClipRect,
    divider_px: f32,
) -> SplitLayout {
    let mut layout = SplitLayout::default();
    if let Some(node) = root {
        solve_split_node(node, bounds, divider_px.max(0.0), &mut layout);
    }
    layout
}

fn solve_split_node(
    node: &SplitNode,
    bounds: RenderClipRect,
    divider_px: f32,
    out: &mut SplitLayout,
) {
    match node {
        SplitNode::Leaf { view_id } => {
            out.panes.push(PaneRect {
                view_id: *view_id,
                rect: bounds,
            });
        }
        SplitNode::Split {
            direction,
            ratio_milli,
            first,
            second,
        } => {
            let ratio = (f32::from(*ratio_milli) / 1000.0).clamp(0.1, 0.9);
            match direction {
                SplitDirection::Vertical => {
                    let div = if bounds.w > divider_px + 2.0 {
                        divider_px
                    } else {
                        0.0
                    };
                    let avail = (bounds.w - div).max(2.0);
                    let w1 = (avail * ratio).round().clamp(1.0, (avail - 1.0).max(1.0));
                    let w2 = (avail - w1).max(1.0);
                    let first_rect = RenderClipRect {
                        x: bounds.x,
                        y: bounds.y,
                        w: w1,
                        h: bounds.h,
                    };
                    let second_rect = RenderClipRect {
                        x: bounds.x + w1 + div,
                        y: bounds.y,
                        w: w2,
                        h: bounds.h,
                    };
                    if div > 0.0 {
                        out.dividers.push(RenderClipRect {
                            x: bounds.x + w1,
                            y: bounds.y,
                            w: div,
                            h: bounds.h,
                        });
                    }
                    solve_split_node(first, first_rect, divider_px, out);
                    solve_split_node(second, second_rect, divider_px, out);
                }
                SplitDirection::Horizontal => {
                    let div = if bounds.h > divider_px + 2.0 {
                        divider_px
                    } else {
                        0.0
                    };
                    let avail = (bounds.h - div).max(2.0);
                    let h1 = (avail * ratio).round().clamp(1.0, (avail - 1.0).max(1.0));
                    let h2 = (avail - h1).max(1.0);
                    let first_rect = RenderClipRect {
                        x: bounds.x,
                        y: bounds.y,
                        w: bounds.w,
                        h: h1,
                    };
                    let second_rect = RenderClipRect {
                        x: bounds.x,
                        y: bounds.y + h1 + div,
                        w: bounds.w,
                        h: h2,
                    };
                    if div > 0.0 {
                        out.dividers.push(RenderClipRect {
                            x: bounds.x,
                            y: bounds.y + h1,
                            w: bounds.w,
                            h: div,
                        });
                    }
                    solve_split_node(first, first_rect, divider_px, out);
                    solve_split_node(second, second_rect, divider_px, out);
                }
            }
        }
    }
}

/// Packed GPU instance buffers and metadata produced for one rendered frame.
#[derive(Debug, Clone, Default)]
pub struct RenderFrame {
    pub bg_instances: Vec<f32>,
    pub glyph_instances: Vec<f32>,
    pub primitive_instances: Vec<f32>,
    pub overlay_instances: Vec<f32>,
    pub layers: Vec<RenderLayer>,
    pub clip_rect: RenderClipRect,
    pub default_bg_rgba: [f32; 4],
    pub default_fg_rgba: [f32; 4],
    pub cols: usize,
    pub rows: usize,
    pub gutter_cols: usize,
    pub gutter_texts: Vec<String>,
    pub row_texts: Vec<String>,
    pub cursor_visual_row: Option<usize>,
    pub cursor_visual_col: Option<usize>,
    status_line_text: String,
    pane_geometries: Vec<PaneGeometry>,
}

impl RenderFrame {
    /// Compute centered floating overlay box geometry and item windowing.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn overlay_box_geometry(
        total_cols: usize,
        total_rows: usize,
        cw: f32,
        ch: f32,
        width_px: u32,
        height_px: u32,
        item_count: usize,
        selected_index: usize,
    ) -> OverlayBoxGeometry {
        let max_cols = total_cols.saturating_sub(2).max(12);
        let box_cols = (total_cols * 7 / 10).clamp(24.min(max_cols), max_cols);
        let max_items = total_rows.saturating_sub(5).clamp(1, 10);
        let visible_items = item_count.clamp(1, max_items);
        let box_rows = 2 + visible_items;
        let box_w = (box_cols as f32 * cw).min(width_px as f32);
        let box_h = (box_rows as f32 * ch).min(height_px as f32);
        let box_x = ((width_px as f32 - box_w) * 0.5).max(0.0).floor();
        let box_y = ((height_px as f32 - box_h) * 0.35).max(0.0).floor();
        let window_start = if item_count == 0 {
            0
        } else {
            let selected = selected_index.min(item_count.saturating_sub(1));
            if selected >= max_items {
                selected + 1 - max_items
            } else {
                0
            }
        };
        OverlayBoxGeometry {
            box_cols,
            box_x,
            box_y,
            box_w,
            box_h,
            max_items,
            window_start,
        }
    }

    /// Compute total grid `(cols, rows)` for pixel dimensions and glyph cell metrics.
    #[must_use]
    pub fn grid_dimensions(
        width_px: u32,
        height_px: u32,
        cell_width: f32,
        cell_height: f32,
    ) -> (usize, usize) {
        let cw = cell_width.max(1.0);
        let ch = cell_height.max(1.0);
        let total_cols = ((width_px as f32) / cw).floor().max(1.0) as usize;
        let total_rows = ((height_px as f32) / ch).floor().max(1.0) as usize;
        (total_cols, total_rows)
    }

    /// Number of visible text rows after reserving one status bar row when `total_rows >= 2`.
    #[must_use]
    pub const fn text_rows_for_total_rows(total_rows: usize) -> usize {
        if total_rows >= 2 {
            total_rows.saturating_sub(1)
        } else {
            total_rows
        }
    }

    /// Number of line-number gutter columns reserved for `line_count` lines in `total_cols` columns.
    #[must_use]
    pub fn gutter_cols_for_line_count(total_cols: usize, line_count: usize) -> usize {
        let line_digits = digits_count(line_count.max(1));
        if total_cols > line_digits.saturating_add(6) {
            line_digits.saturating_add(2)
        } else {
            0
        }
    }

    /// Number of line-number gutter columns reserved for `line_count` lines under `options`.
    #[must_use]
    pub fn gutter_cols_for_options(
        total_cols: usize,
        line_count: usize,
        options: RenderOptions,
    ) -> usize {
        if !options.number && !options.relativenumber {
            return 0;
        }
        Self::gutter_cols_for_line_count(total_cols, line_count)
    }

    /// Number of visible text columns after subtracting the line-number gutter.
    #[must_use]
    pub fn text_cols_for_line_count(total_cols: usize, line_count: usize) -> usize {
        let gutter_cols = Self::gutter_cols_for_line_count(total_cols, line_count);
        total_cols.saturating_sub(gutter_cols).max(1)
    }

    /// Returns the formatted status line from the most recent `rebuild*` call.
    #[must_use]
    pub fn status_text(&self) -> &str {
        &self.status_line_text
    }

    /// Returns the pixel rectangle of `view_id` in the most recent frame.
    #[must_use]
    pub fn pane_rect(&self, view_id: ViewId) -> Option<RenderClipRect> {
        self.pane_geometries
            .iter()
            .find(|p| p.view_id == view_id)
            .map(|p| p.rect)
    }

    /// Returns `(text_cols, text_rows)` of `view_id` in the most recent frame.
    #[must_use]
    pub fn pane_text_dims(&self, view_id: ViewId) -> Option<(usize, usize)> {
        self.pane_geometries
            .iter()
            .find(|p| p.view_id == view_id)
            .map(|p| (p.text_cols, p.text_rows))
    }

    /// Returns all `(view_id, text_cols, text_rows)` computed for splits in the most recent frame.
    #[must_use]
    pub fn all_pane_text_dims(&self) -> Vec<(ViewId, usize, usize)> {
        self.pane_geometries
            .iter()
            .map(|p| (p.view_id, p.text_cols, p.text_rows))
            .collect()
    }

    /// Hit-test physical canvas pixel `(x_px, y_px)` against the rendered split panes.
    #[must_use]
    pub fn hit_test(
        &self,
        workspace: &Workspace,
        x_px: f32,
        y_px: f32,
        cell_width: f32,
        cell_height: f32,
    ) -> Option<HitTarget> {
        let pane = self.pane_geometries.iter().find(|p| {
            x_px >= p.rect.x
                && x_px < p.rect.x + p.rect.w
                && y_px >= p.rect.y
                && y_px < p.rect.y + p.rect.h
        })?;
        hit_test_pane(workspace, pane, x_px, y_px, cell_width, cell_height)
    }

    /// Hit-test physical canvas pixel `(x_px, y_px)` clamped to a specific `ViewId` pane (for pointer drags).
    #[must_use]
    pub fn hit_test_view(
        &self,
        workspace: &Workspace,
        view_id: ViewId,
        x_px: f32,
        y_px: f32,
        cell_width: f32,
        cell_height: f32,
    ) -> Option<HitTarget> {
        let pane = self.pane_geometries.iter().find(|p| p.view_id == view_id)?;
        hit_test_pane(workspace, pane, x_px, y_px, cell_width, cell_height)
    }

    /// Rebuild flat GPU instance buffers for `workspace` using `ThemeTokens` and default context.
    pub fn rebuild(
        &mut self,
        workspace: &Workspace,
        theme: &ThemeTokens,
        atlas: &mut GlyphAtlas,
        width_px: u32,
        height_px: u32,
    ) {
        let resolved = ResolvedTheme::from_tokens(theme).unwrap_or_default();
        self.rebuild_with_context(
            workspace,
            &resolved,
            &FrameContext::default(),
            atlas,
            width_px,
            height_px,
        );
    }

    /// Rebuild layered GPU instance buffers for all split panes, status bar, and active overlay.
    pub fn rebuild_with_context(
        &mut self,
        workspace: &Workspace,
        theme: &ResolvedTheme,
        ctx: &FrameContext<'_>,
        atlas: &mut GlyphAtlas,
        width_px: u32,
        height_px: u32,
    ) {
        self.default_bg_rgba = theme.background.to_f32_array();
        self.default_fg_rgba = theme.foreground.to_f32_array();

        let (total_cols, total_rows) =
            Self::grid_dimensions(width_px, height_px, atlas.cell_width, atlas.cell_height);
        self.cols = total_cols;
        self.rows = total_rows;
        self.clip_rect = RenderClipRect {
            x: 0.0,
            y: 0.0,
            w: width_px as f32,
            h: height_px as f32,
        };

        for _attempt in 0..3 {
            let start_gen = atlas.generation;
            self.clear_frame_buffers();

            if self.rebuild_pass(
                workspace,
                theme,
                ctx,
                atlas,
                width_px,
                height_px,
                total_cols,
                total_rows,
                start_gen,
            ) {
                return;
            }
        }
        self.clear_frame_buffers();
    }

    fn clear_frame_buffers(&mut self) {
        self.bg_instances.clear();
        self.glyph_instances.clear();
        self.primitive_instances.clear();
        self.overlay_instances.clear();
        self.layers.clear();
        self.gutter_texts.clear();
        self.row_texts.clear();
        self.pane_geometries.clear();
        self.status_line_text.clear();
        self.cursor_visual_row = None;
        self.cursor_visual_col = None;
        self.gutter_cols = 0;
    }

    #[allow(clippy::too_many_arguments)]
    fn rebuild_pass(
        &mut self,
        workspace: &Workspace,
        theme: &ResolvedTheme,
        ctx: &FrameContext<'_>,
        atlas: &mut GlyphAtlas,
        width_px: u32,
        height_px: u32,
        total_cols: usize,
        total_rows: usize,
        start_gen: u64,
    ) -> bool {
        let cw = atlas.cell_width;
        let ch = atlas.cell_height;
        let baseline = atlas.baseline;
        let prim_metrics = PrimitiveMetrics {
            cw,
            ch,
            baseline,
            font_size_px: atlas.font_size_px,
        };

        let mut scratch_buf: Option<UnicodeBuffer> = None;
        let mut placements: Vec<ShapedPlacement> = Vec::new();
        let mut row_cells: Vec<RenderCell> = Vec::with_capacity(total_cols);
        let text_rows = Self::text_rows_for_total_rows(total_rows);

        let primary_arc = atlas.primary_bytes();
        let bold_arc = atlas.bold_bytes();
        let italic_arc = atlas.italic_bytes();
        let fallback_arc = atlas.fallback_bytes();
        let faces = ShapeFaces::from_bytes(&primary_arc, fallback_arc.as_deref())
            .with_styled_bytes(bold_arc.as_deref(), italic_arc.as_deref());

        let split_layout = solve_workspace_split_layout(workspace, atlas, width_px, height_px);

        let multi_pane = split_layout.panes.len() > 1;
        let active_view_id = workspace.active_view_id();

        for pane in &split_layout.panes {
            let Some(view) = workspace.view(pane.view_id) else {
                continue;
            };
            let Some(buffer) = workspace.buffer(view.buffer_id) else {
                continue;
            };
            let is_active = active_view_id == Some(pane.view_id);

            let bg_start = self.bg_instances.len() / QUAD_STRIDE_FLOATS;
            let glyph_start = self.glyph_instances.len() / GLYPH_STRIDE_FLOATS;
            let prim_start = self.primitive_instances.len() / crate::primitives::PRIMITIVE_STRIDE_FLOATS;
            let ov_start = self.overlay_instances.len() / QUAD_STRIDE_FLOATS;

            if !self.render_pane(
                pane,
                view,
                buffer,
                is_active,
                multi_pane,
                theme,
                ctx,
                atlas,
                &faces,
                &prim_metrics,
                &mut row_cells,
                &mut scratch_buf,
                &mut placements,
                start_gen,
            ) {
                return false;
            }

            self.layers.push(RenderLayer {
                kind: LayerKind::Pane,
                view_id: Some(pane.view_id.0),
                is_active,
                has_blend: false,
                clip_rect: pane.rect,
                bg: InstanceRange {
                    start: bg_start,
                    count: (self.bg_instances.len() / QUAD_STRIDE_FLOATS).saturating_sub(bg_start),
                },
                glyph: InstanceRange {
                    start: glyph_start,
                    count: (self.glyph_instances.len() / GLYPH_STRIDE_FLOATS)
                        .saturating_sub(glyph_start),
                },
                primitive: InstanceRange {
                    start: prim_start,
                    count: (self.primitive_instances.len()
                        / crate::primitives::PRIMITIVE_STRIDE_FLOATS)
                        .saturating_sub(prim_start),
                },
                overlay: InstanceRange {
                    start: ov_start,
                    count: (self.overlay_instances.len() / QUAD_STRIDE_FLOATS)
                        .saturating_sub(ov_start),
                },
            });
        }

        // Status & divider chrome layer
        {
            let bg_start = self.bg_instances.len() / QUAD_STRIDE_FLOATS;
            let glyph_start = self.glyph_instances.len() / GLYPH_STRIDE_FLOATS;
            let prim_start =
                self.primitive_instances.len() / crate::primitives::PRIMITIVE_STRIDE_FLOATS;
            let ov_start = self.overlay_instances.len() / QUAD_STRIDE_FLOATS;

            let div_color = RgbaColor::new(theme.gutter_fg.r, theme.gutter_fg.g, theme.gutter_fg.b, 110)
                .to_f32_array();
            for div in &split_layout.dividers {
                push_quad(&mut self.bg_instances, div.x, div.y, div.w, div.h, div_color);
            }

            if total_rows >= 2 {
                let status_y = text_rows as f32 * ch;
                let sbg = theme.status_bg.to_f32_array();
                push_quad(
                    &mut self.bg_instances,
                    0.0,
                    status_y,
                    width_px as f32,
                    ch,
                    sbg,
                );

                let status_text = format_status_line(workspace, ctx, total_cols);
                self.status_line_text = status_text.clone();
                let mode_badge_len = status_mode_label(ctx.active_mode).chars().count();
                row_cells.clear();
                for (col_idx, ch_item) in status_text.chars().take(total_cols).enumerate() {
                    let is_mode_badge = mode_badge_len > 0 && col_idx < mode_badge_len;
                    let fg = if is_mode_badge {
                        theme.cursor
                    } else {
                        theme.status_fg
                    };
                    row_cells.push(RenderCell {
                        text: ch_item.to_string(),
                        fg,
                        bg: theme.status_bg,
                        sp: fg,
                        bold: is_mode_badge,
                        italic: false,
                        underline: UnderlineStyle::None,
                        strikethrough: false,
                    });
                }
                if !self.emit_cells_row(
                    &row_cells,
                    0.0,
                    status_y,
                    cw,
                    ch,
                    baseline,
                    0,
                    theme.status_bg,
                    theme.status_bg,
                    &prim_metrics,
                    None,
                    atlas,
                    &faces,
                    &mut scratch_buf,
                    &mut placements,
                    start_gen,
                ) {
                    return false;
                }
            }

            self.layers.push(RenderLayer {
                kind: LayerKind::Status,
                view_id: None,
                is_active: false,
                has_blend: false,
                clip_rect: self.clip_rect,
                bg: InstanceRange {
                    start: bg_start,
                    count: (self.bg_instances.len() / QUAD_STRIDE_FLOATS).saturating_sub(bg_start),
                },
                glyph: InstanceRange {
                    start: glyph_start,
                    count: (self.glyph_instances.len() / GLYPH_STRIDE_FLOATS)
                        .saturating_sub(glyph_start),
                },
                primitive: InstanceRange {
                    start: prim_start,
                    count: (self.primitive_instances.len()
                        / crate::primitives::PRIMITIVE_STRIDE_FLOATS)
                        .saturating_sub(prim_start),
                },
                overlay: InstanceRange {
                    start: ov_start,
                    count: (self.overlay_instances.len() / QUAD_STRIDE_FLOATS)
                        .saturating_sub(ov_start),
                },
            });
        }

        // Overlay layer (CommandLine / Picker / Modal / Popup)
        if let Some(overlay) = ctx.active_overlay {
            let bg_start = self.bg_instances.len() / QUAD_STRIDE_FLOATS;
            let glyph_start = self.glyph_instances.len() / GLYPH_STRIDE_FLOATS;
            let prim_start =
                self.primitive_instances.len() / crate::primitives::PRIMITIVE_STRIDE_FLOATS;
            let ov_start = self.overlay_instances.len() / QUAD_STRIDE_FLOATS;

            let Some(ov_clip) = self.render_overlay(
                overlay,
                theme,
                atlas,
                &faces,
                &prim_metrics,
                width_px,
                height_px,
                total_cols,
                total_rows,
                text_rows,
                &mut row_cells,
                &mut scratch_buf,
                &mut placements,
                start_gen,
            ) else {
                return false;
            };

            self.layers.push(RenderLayer {
                kind: LayerKind::Overlay,
                view_id: None,
                is_active: true,
                has_blend: overlay.kind != OverlayKind::CommandLine,
                clip_rect: ov_clip,
                bg: InstanceRange {
                    start: bg_start,
                    count: (self.bg_instances.len() / QUAD_STRIDE_FLOATS).saturating_sub(bg_start),
                },
                glyph: InstanceRange {
                    start: glyph_start,
                    count: (self.glyph_instances.len() / GLYPH_STRIDE_FLOATS)
                        .saturating_sub(glyph_start),
                },
                primitive: InstanceRange {
                    start: prim_start,
                    count: (self.primitive_instances.len()
                        / crate::primitives::PRIMITIVE_STRIDE_FLOATS)
                        .saturating_sub(prim_start),
                },
                overlay: InstanceRange {
                    start: ov_start,
                    count: (self.overlay_instances.len() / QUAD_STRIDE_FLOATS)
                        .saturating_sub(ov_start),
                },
            });
        }

        true
    }

    #[allow(clippy::too_many_arguments)]
    fn render_pane(
        &mut self,
        pane: &PaneRect,
        view: &ViewState,
        buffer: &Buffer,
        is_active: bool,
        multi_pane: bool,
        theme: &ResolvedTheme,
        ctx: &FrameContext<'_>,
        atlas: &mut GlyphAtlas,
        faces: &ShapeFaces<'_>,
        prim_metrics: &PrimitiveMetrics,
        row_cells: &mut Vec<RenderCell>,
        scratch_buf: &mut Option<UnicodeBuffer>,
        placements: &mut Vec<ShapedPlacement>,
        start_gen: u64,
    ) -> bool {
        let cw = atlas.cell_width;
        let ch = atlas.cell_height;
        let baseline = atlas.baseline;

        let pane_cols = (pane.rect.w / cw).floor().max(1.0) as usize;
        let pane_rows = (pane.rect.h / ch).floor().max(1.0) as usize;
        let line_count = buffer.len_lines().max(1);
        let line_digits = digits_count(line_count);
        let pane_options = RenderOptions {
            relativenumber: ctx.options.relativenumber || view.viewport.relativenumber,
            ..ctx.options
        };
        let gutter_cols = Self::gutter_cols_for_options(pane_cols, line_count, pane_options);
        let text_cols = pane_cols.saturating_sub(gutter_cols).max(1);

        let mut proj_view = view.clone();
        proj_view.viewport.width_cols = text_cols;
        proj_view.viewport.height_rows = pane_rows;
        let projection = proj_view.project_viewport(buffer);

        self.pane_geometries.push(PaneGeometry {
            view_id: pane.view_id,
            rect: pane.rect,
            gutter_cols,
            text_cols,
            text_rows: pane_rows,
            scroll_col: view.viewport.scroll_col,
            projection: projection.clone(),
        });

        let primary_sel = view.selections().primary();
        let primary_cursor_byte = primary_sel.head.min(buffer.len_bytes());
        let (cursor_line, _) = buffer.utf8_byte_to_line_col_utf8(primary_cursor_byte);

        if is_active {
            self.gutter_cols = gutter_cols;
        }

        // Paint gutter background band across pane height
        if gutter_cols > 0 && theme.gutter_bg != theme.background {
            push_quad(
                &mut self.bg_instances,
                pane.rect.x,
                pane.rect.y,
                gutter_cols as f32 * cw,
                pane.rect.h,
                theme.gutter_bg.to_f32_array(),
            );
        }

        // Subtle left accent bar on focused pane when splits exist
        if multi_pane && is_active {
            let accent_w = (cw * 0.2).clamp(2.0, 3.0);
            push_quad(
                &mut self.bg_instances,
                pane.rect.x,
                pane.rect.y,
                accent_w,
                pane.rect.h,
                theme.cursor.to_f32_array(),
            );
        }

        // Viewport-bounded Tree-sitter syntax highlights
        let syntax_spans = resolve_viewport_syntax(buffer, &projection, theme);

        // Pre-compute visual target rows for every selection cursor via VisualProjection::logical_to_visual
        let mut cursor_targets: Vec<(usize, usize, bool)> =
            Vec::with_capacity(view.selections().selections().len());
        let primary_idx = view.selections().primary_index();
        let is_visual_block = is_active && ctx.active_mode == "visual_block";
        for (idx, sel) in view.selections().selections().iter().enumerate() {
            if is_visual_block && idx != primary_idx {
                continue;
            }
            let byte = sel.head.min(buffer.len_bytes());
            let (line, col_byte) = buffer.utf8_byte_to_line_col_utf8(byte);
            if let Some((vis_row, _)) = projection.logical_to_visual(buffer, line, col_byte) {
                cursor_targets.push((vis_row, byte, idx == primary_idx));
            }
        }

        let cursor_shape = if !is_active {
            CursorShape::Block
        } else if ctx.active_mode == "insert" {
            CursorShape::Beam
        } else if ctx.active_mode == "replace"
            || (ctx.active_mode == "normal" && ctx.pending_operator.is_some())
        {
            CursorShape::Underline
        } else if ctx.active_mode.is_empty() {
            // Default tracer/modeless mode preserves thin beam cursor
            CursorShape::Beam
        } else {
            CursorShape::Block
        };

        for (v_idx, vrow) in projection.rows.iter().enumerate() {
            if v_idx >= pane_rows {
                break;
            }
            let y = pane.rect.y + v_idx as f32 * ch;
            row_cells.clear();

            let is_cursor_line = ctx.options.cursorline
                && is_active
                && vrow.virtual_line.is_none()
                && vrow.logical_line == cursor_line;
            let row_default_bg = if is_cursor_line {
                theme.line_highlight
            } else {
                theme.background
            };

            if is_cursor_line && row_default_bg != theme.background {
                push_quad(
                    &mut self.bg_instances,
                    pane.rect.x + gutter_cols as f32 * cw,
                    y,
                    text_cols as f32 * cw,
                    ch,
                    row_default_bg.to_f32_array(),
                );
            }

            if gutter_cols > 0 {
                let gutter_label = push_gutter_cells(
                    row_cells,
                    vrow,
                    cursor_line,
                    pane_options,
                    gutter_cols,
                    line_digits,
                    theme.gutter_fg,
                    theme.gutter_bg,
                );
                if is_active {
                    self.gutter_texts.push(gutter_label);
                }
            }

            let mut visible_text = String::new();
            let mut matched_cursors: Vec<(usize, bool)> = Vec::new();
            let primary_col_on_row = build_row_text_cells(
                buffer,
                vrow,
                view,
                gutter_cols,
                text_cols,
                &cursor_targets,
                &syntax_spans,
                buffer.decorations(),
                theme,
                row_default_bg,
                row_cells,
                &mut visible_text,
                &mut matched_cursors,
            );
            if is_active {
                self.row_texts.push(visible_text);
            }

            if is_active && let Some(c_col) = primary_col_on_row {
                self.cursor_visual_row = Some(v_idx);
                self.cursor_visual_col = Some(c_col);
            }

            for &(c_col, is_primary) in &matched_cursors {
                let cx = pane.rect.x + c_col as f32 * cw;
                let cursor_color = if is_active && is_primary {
                    theme.cursor
                } else if is_active {
                    RgbaColor::new(
                        theme.cursor.r,
                        theme.cursor.g,
                        theme.cursor.b,
                        theme.cursor.a / 2,
                    )
                } else {
                    RgbaColor::new(theme.gutter_fg.r, theme.gutter_fg.g, theme.gutter_fg.b, 180)
                };
                emit_cursor_quads(
                    &mut self.bg_instances,
                    &mut self.overlay_instances,
                    cx,
                    y,
                    cw,
                    ch,
                    if is_active {
                        cursor_shape
                    } else {
                        CursorShape::Block
                    },
                    cursor_color,
                    is_active,
                );
            }

            if !self.emit_cells_row(
                row_cells,
                pane.rect.x,
                y,
                cw,
                ch,
                baseline,
                gutter_cols,
                theme.gutter_bg,
                row_default_bg,
                prim_metrics,
                primary_col_on_row,
                atlas,
                faces,
                scratch_buf,
                placements,
                start_gen,
            ) {
                return false;
            }
        }

        true
    }

    #[allow(clippy::too_many_arguments)]
    fn render_overlay(
        &mut self,
        overlay: &OverlaySpec,
        theme: &ResolvedTheme,
        atlas: &mut GlyphAtlas,
        faces: &ShapeFaces<'_>,
        prim_metrics: &PrimitiveMetrics,
        width_px: u32,
        height_px: u32,
        total_cols: usize,
        total_rows: usize,
        text_rows: usize,
        row_cells: &mut Vec<RenderCell>,
        scratch_buf: &mut Option<UnicodeBuffer>,
        placements: &mut Vec<ShapedPlacement>,
        start_gen: u64,
    ) -> Option<RenderClipRect> {
        let cw = atlas.cell_width;
        let ch = atlas.cell_height;
        let baseline = atlas.baseline;

        if overlay.kind == OverlayKind::CommandLine {
            let y = if total_rows >= 3 {
                text_rows.saturating_sub(1) as f32 * ch
            } else if total_rows >= 2 {
                text_rows as f32 * ch
            } else {
                0.0
            };
            let w = width_px as f32;
            let clip = RenderClipRect { x: 0.0, y, w, h: ch };
            push_quad(
                &mut self.bg_instances,
                0.0,
                y,
                w,
                ch,
                theme.status_bg.to_f32_array(),
            );
            push_quad(
                &mut self.bg_instances,
                0.0,
                y,
                w,
                1.0,
                theme.cursor.to_f32_array(),
            );

            let full_line = format!("{}{}", overlay.prompt, overlay.input);
            let char_len = full_line.chars().count();
            let skip = char_len.saturating_sub(total_cols.saturating_sub(1));
            row_cells.clear();
            for (i, ch_item) in full_line.chars().skip(skip).take(total_cols).enumerate() {
                let is_prompt = skip == 0 && i < overlay.prompt.chars().count();
                let fg = if is_prompt {
                    theme.cursor
                } else {
                    theme.status_fg
                };
                row_cells.push(RenderCell {
                    text: ch_item.to_string(),
                    fg,
                    bg: theme.status_bg,
                    sp: fg,
                    bold: is_prompt,
                    italic: false,
                    underline: UnderlineStyle::None,
                    strikethrough: false,
                });
            }
            let cursor_col = char_len.saturating_sub(skip).min(total_cols.saturating_sub(1));
            let beam_w = (cw * 0.18).max(2.0);
            push_quad(
                &mut self.overlay_instances,
                cursor_col as f32 * cw,
                y,
                beam_w,
                ch,
                theme.cursor.to_f32_array(),
            );

            if !self.emit_cells_row(
                row_cells,
                0.0,
                y,
                cw,
                ch,
                baseline,
                0,
                theme.status_bg,
                theme.status_bg,
                prim_metrics,
                None,
                atlas,
                faces,
                scratch_buf,
                placements,
                start_gen,
            ) {
                return None;
            }
            return Some(clip);
        }

        // Picker / Modal / Popup centered floating box
        let geom = Self::overlay_box_geometry(
            total_cols,
            total_rows,
            cw,
            ch,
            width_px,
            height_px,
            overlay.items.len(),
            overlay.selected_index,
        );
        let box_cols = geom.box_cols;
        let max_items = geom.max_items;
        let box_w = geom.box_w;
        let box_h = geom.box_h;
        let box_x = geom.box_x;
        let box_y = geom.box_y;
        let clip = RenderClipRect {
            x: box_x,
            y: box_y,
            w: box_w,
            h: box_h,
        };

        let panel_bg = theme.status_bg;
        let border_rgba = RgbaColor::new(theme.gutter_fg.r, theme.gutter_fg.g, theme.gutter_fg.b, 220)
            .to_f32_array();
        let divider_rgba = RgbaColor::new(theme.gutter_fg.r, theme.gutter_fg.g, theme.gutter_fg.b, 110)
            .to_f32_array();
        push_quad(
            &mut self.bg_instances,
            box_x + 1.0,
            box_y + 1.0,
            (box_w - 2.0).max(0.0),
            (box_h - 2.0).max(0.0),
            panel_bg.to_f32_array(),
        );
        emit_rounded_border(
            [box_x, box_y, box_w, box_h],
            4.0,
            1.5,
            border_rgba,
            &mut self.primitive_instances,
        );
        push_quad(
            &mut self.bg_instances,
            box_x + 2.0,
            box_y + ch - 1.0,
            (box_w - 4.0).max(0.0),
            1.0,
            divider_rgba,
        );

        // Row 0: Title
        row_cells.clear();
        for ch_item in format!(" {}", overlay.title).chars().take(box_cols) {
            row_cells.push(RenderCell {
                text: ch_item.to_string(),
                fg: theme.cursor,
                bg: panel_bg,
                sp: theme.cursor,
                bold: true,
                italic: false,
                underline: UnderlineStyle::None,
                strikethrough: false,
            });
        }
        if !self.emit_cells_row(
            row_cells,
            box_x,
            box_y,
            cw,
            ch,
            baseline,
            0,
            panel_bg,
            panel_bg,
            prim_metrics,
            None,
            atlas,
            faces,
            scratch_buf,
            placements,
            start_gen,
        ) {
            return None;
        }

        // Row 1: Prompt + Input + Cursor
        let prompt_y = box_y + ch;
        let prompt_line = format!(" {}{}", overlay.prompt, overlay.input);
        let prompt_len = prompt_line.chars().count();
        let skip = prompt_len.saturating_sub(box_cols.saturating_sub(1));
        row_cells.clear();
        for (i, ch_item) in prompt_line.chars().skip(skip).take(box_cols).enumerate() {
            let is_prompt = skip == 0 && i <= overlay.prompt.chars().count();
            let fg = if is_prompt {
                theme.cursor
            } else {
                theme.foreground
            };
            row_cells.push(RenderCell {
                text: ch_item.to_string(),
                fg,
                bg: panel_bg,
                sp: fg,
                bold: is_prompt,
                italic: false,
                underline: UnderlineStyle::None,
                strikethrough: false,
            });
        }
        let input_cursor_col = prompt_len.saturating_sub(skip).min(box_cols.saturating_sub(1));
        push_quad(
            &mut self.overlay_instances,
            box_x + input_cursor_col as f32 * cw,
            prompt_y,
            (cw * 0.18).max(2.0),
            ch,
            theme.cursor.to_f32_array(),
        );
        if !self.emit_cells_row(
            row_cells,
            box_x,
            prompt_y,
            cw,
            ch,
            baseline,
            0,
            panel_bg,
            panel_bg,
            prim_metrics,
            None,
            atlas,
            faces,
            scratch_buf,
            placements,
            start_gen,
        ) {
            return None;
        }

        // Candidate items window
        if overlay.items.is_empty() {
            if overlay.kind != OverlayKind::Popup {
                let item_y = box_y + 2.0 * ch;
                row_cells.clear();
                for ch_item in " (no matches)".chars().take(box_cols) {
                    row_cells.push(RenderCell {
                        text: ch_item.to_string(),
                        fg: theme.gutter_fg,
                        bg: panel_bg,
                        sp: theme.gutter_fg,
                        bold: false,
                        italic: true,
                        underline: UnderlineStyle::None,
                        strikethrough: false,
                    });
                }
                if !self.emit_cells_row(
                    row_cells,
                    box_x,
                    item_y,
                    cw,
                    ch,
                    baseline,
                    0,
                    panel_bg,
                    panel_bg,
                    prim_metrics,
                    None,
                    atlas,
                    faces,
                    scratch_buf,
                    placements,
                    start_gen,
                ) {
                    return None;
                }
            }
        } else {
            let selected = overlay
                .selected_index
                .min(overlay.items.len().saturating_sub(1));
            let window_start = geom.window_start;
            let query_chars: Vec<char> = overlay
                .input
                .chars()
                .filter(|c| !c.is_whitespace())
                .flat_map(char::to_lowercase)
                .collect();

            for (row_offset, item) in overlay
                .items
                .iter()
                .skip(window_start)
                .take(max_items)
                .enumerate()
            {
                let item_idx = window_start + row_offset;
                let is_sel = item_idx == selected;
                let item_y = box_y + (2 + row_offset) as f32 * ch;
                let row_bg = if is_sel { theme.selection } else { panel_bg };
                if is_sel {
                    push_quad(
                        &mut self.bg_instances,
                        box_x + 2.0,
                        item_y,
                        (box_w - 4.0).max(0.0),
                        ch,
                        row_bg.to_f32_array(),
                    );
                }

                let prefix = if is_sel { "> " } else { "  " };
                let match_positions = fuzzy_highlight_positions(&item.label, &query_chars);
                row_cells.clear();
                for ch_item in prefix.chars() {
                    row_cells.push(RenderCell {
                        text: ch_item.to_string(),
                        fg: if is_sel { theme.cursor } else { theme.gutter_fg },
                        bg: row_bg,
                        sp: theme.cursor,
                        bold: is_sel,
                        italic: false,
                        underline: UnderlineStyle::None,
                        strikethrough: false,
                    });
                }

                let detail_str = item.detail.as_deref().unwrap_or("");
                let detail_chars = if detail_str.is_empty() {
                    0
                } else {
                    detail_str.chars().count().saturating_add(1)
                };
                let label_budget = box_cols
                    .saturating_sub(2)
                    .saturating_sub(if box_cols > detail_chars + 10 {
                        detail_chars
                    } else {
                        0
                    });

                for (ci, ch_item) in item.label.chars().take(label_budget).enumerate() {
                    let highlighted = match_positions.contains(&ci);
                    let fg = if highlighted {
                        theme.cursor
                    } else {
                        theme.foreground
                    };
                    row_cells.push(RenderCell {
                        text: ch_item.to_string(),
                        fg,
                        bg: row_bg,
                        sp: fg,
                        bold: highlighted,
                        italic: false,
                        underline: UnderlineStyle::None,
                        strikethrough: false,
                    });
                }

                if !detail_str.is_empty() && box_cols > detail_chars + 10 {
                    while row_cells.len() < box_cols.saturating_sub(detail_chars) {
                        row_cells.push(RenderCell::blank(theme.gutter_fg, row_bg));
                    }
                    for ch_item in detail_str.chars().take(detail_chars) {
                        row_cells.push(RenderCell {
                            text: ch_item.to_string(),
                            fg: theme.gutter_fg,
                            bg: row_bg,
                            sp: theme.gutter_fg,
                            bold: false,
                            italic: true,
                            underline: UnderlineStyle::None,
                            strikethrough: false,
                        });
                    }
                }

                if !self.emit_cells_row(
                    row_cells,
                    box_x,
                    item_y,
                    cw,
                    ch,
                    baseline,
                    0,
                    row_bg,
                    row_bg,
                    prim_metrics,
                    None,
                    atlas,
                    faces,
                    scratch_buf,
                    placements,
                    start_gen,
                ) {
                    return None;
                }
            }
        }

        Some(clip)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_cells_row(
        &mut self,
        row_cells: &[RenderCell],
        origin_x: f32,
        y: f32,
        cw: f32,
        ch: f32,
        baseline: f32,
        gutter_cols: usize,
        gutter_bg: RgbaColor,
        row_default_bg: RgbaColor,
        prim_metrics: &PrimitiveMetrics,
        cursor_col: Option<usize>,
        atlas: &mut GlyphAtlas,
        faces: &ShapeFaces<'_>,
        scratch_buf: &mut Option<UnicodeBuffer>,
        placements: &mut Vec<ShapedPlacement>,
        start_gen: u64,
    ) -> bool {
        let mut ul_span: Option<(UnderlineStyle, RgbaColor, usize, usize)> = None;
        let mut strike_span: Option<(RgbaColor, usize, usize)> = None;

        for (col, cell) in row_cells.iter().enumerate() {
            let x = origin_x + col as f32 * cw;
            let col_default_bg = if col < gutter_cols {
                gutter_bg
            } else {
                row_default_bg
            };
            if cell.bg != col_default_bg {
                let c = cell.bg.to_f32_array();
                self.bg_instances
                    .extend_from_slice(&[x, y, cw, ch, c[0], c[1], c[2], c[3]]);
            }

            if let Some(first_ch) = cell.text.chars().next()
                && is_box_or_block(first_ch)
            {
                emit_box_or_block(
                    first_ch,
                    x,
                    y,
                    prim_metrics,
                    cell.fg.to_f32_array(),
                    &mut self.primitive_instances,
                );
            }

            match (ul_span, cell.underline) {
                (Some((cur_style, cur_sp, start_col, end_col)), next_style)
                    if cur_style == next_style && cur_sp == cell.sp && end_col == col =>
                {
                    ul_span = Some((cur_style, cur_sp, start_col, col + 1));
                }
                (prev, next_style) => {
                    flush_underline_span(
                        &mut self.primitive_instances,
                        prev,
                        origin_x,
                        y,
                        cw,
                        prim_metrics,
                    );
                    ul_span = if next_style != UnderlineStyle::None {
                        Some((next_style, cell.sp, col, col + 1))
                    } else {
                        None
                    };
                }
            }

            match (strike_span, cell.strikethrough) {
                (Some((cur_fg, start_col, end_col)), true)
                    if cur_fg == cell.fg && end_col == col =>
                {
                    strike_span = Some((cur_fg, start_col, col + 1));
                }
                (prev, next_strike) => {
                    flush_strikethrough_span(
                        &mut self.primitive_instances,
                        prev,
                        origin_x,
                        y,
                        cw,
                        prim_metrics,
                    );
                    strike_span = if next_strike {
                        Some((cell.fg, col, col + 1))
                    } else {
                        None
                    };
                }
            }
        }

        flush_underline_span(
            &mut self.primitive_instances,
            ul_span,
            origin_x,
            y,
            cw,
            prim_metrics,
        );
        flush_strikethrough_span(
            &mut self.primitive_instances,
            strike_span,
            origin_x,
            y,
            cw,
            prim_metrics,
        );

        placements.clear();
        shape_row_cells(
            row_cells,
            cw,
            cursor_col,
            atlas,
            faces,
            scratch_buf,
            placements,
        );

        for p in placements.iter() {
            let glyph = atlas.get_or_rasterize_glyph(GlyphKey {
                font_id: p.font_id,
                glyph_id: p.glyph_id,
                bold: p.bold,
                italic: p.italic,
            });
            if atlas.generation != start_gen {
                return false;
            }
            if glyph.width > 0 && glyph.height > 0 {
                let gx = origin_x + p.x_px + glyph.left as f32;
                let gy = y + baseline - glyph.top as f32 - p.y_offset_px;
                let gw = glyph.width as f32;
                let gh = glyph.height as f32;
                let fc = p.fg.to_f32_array();
                self.glyph_instances.extend_from_slice(&[
                    gx, gy, gw, gh, glyph.u0, glyph.v0, glyph.u1, glyph.v1, fc[0], fc[1], fc[2],
                    fc[3],
                ]);
            }
        }
        true
    }
}

fn push_quad(out: &mut Vec<f32>, x: f32, y: f32, w: f32, h: f32, rgba: [f32; 4]) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    out.extend_from_slice(&[x, y, w, h, rgba[0], rgba[1], rgba[2], rgba[3]]);
}

#[allow(clippy::too_many_arguments)]
fn emit_cursor_quads(
    bg_out: &mut Vec<f32>,
    ov_out: &mut Vec<f32>,
    cx: f32,
    y: f32,
    cw: f32,
    ch: f32,
    shape: CursorShape,
    color: RgbaColor,
    is_active: bool,
) {
    let cc = color.to_f32_array();
    match shape {
        CursorShape::Beam => {
            let bar_w = (cw * 0.18).max(2.0);
            push_quad(ov_out, cx, y, bar_w, ch, cc);
        }
        CursorShape::Underline => {
            let bar_h = (ch * 0.18).max(2.0);
            push_quad(ov_out, cx, y + ch - bar_h, cw, bar_h, cc);
        }
        CursorShape::Block => {
            let t = (cw * 0.14).clamp(1.0, 2.0);
            if is_active {
                let tint = [cc[0], cc[1], cc[2], cc[3] * 0.24];
                push_quad(bg_out, cx, y, cw, ch, tint);
            }
            // Emit top edge first so overlay_instances[0..8] always carries exact cursor RGBA
            push_quad(ov_out, cx, y, cw, t, cc);
            push_quad(ov_out, cx, y + ch - t, cw, t, cc);
            push_quad(ov_out, cx, y + t, t, (ch - 2.0 * t).max(0.0), cc);
            push_quad(ov_out, cx + cw - t, y + t, t, (ch - 2.0 * t).max(0.0), cc);
        }
    }
}

fn hit_test_pane(
    workspace: &Workspace,
    pane: &PaneGeometry,
    x_px: f32,
    y_px: f32,
    cell_width: f32,
    cell_height: f32,
) -> Option<HitTarget> {
    let view = workspace.view(pane.view_id)?;
    let buffer = workspace.buffer(view.buffer_id)?;
    let cw = cell_width.max(1.0);
    let ch = cell_height.max(1.0);

    let local_x = (x_px - pane.rect.x).clamp(0.0, (pane.rect.w - 1.0).max(0.0));
    let local_y = (y_px - pane.rect.y).clamp(0.0, (pane.rect.h - 1.0).max(0.0));

    let col_in_pane = (local_x / cw).floor() as usize;
    let in_gutter = col_in_pane < pane.gutter_cols;
    let vis_text_col = col_in_pane.saturating_sub(pane.gutter_cols);

    if pane.projection.rows.is_empty() {
        return Some(HitTarget {
            view_id: pane.view_id,
            logical_line: 0,
            byte_col: 0,
            char_col: 0,
            visual_row: 0,
            in_gutter,
        });
    }

    let max_vrow = pane.projection.rows.len().saturating_sub(1);
    let visual_row = ((local_y / ch).floor() as usize).min(max_vrow);
    let vrow = pane.projection.rows.get(visual_row)?;

    let target_display_col = if view.viewport.soft_wrap {
        vis_text_col
    } else {
        vis_text_col.saturating_add(pane.scroll_col)
    };

    let char_col = display_col_to_row_char_col(buffer, vrow, target_display_col);
    let (logical_line, byte_col) = pane
        .projection
        .visual_to_logical(buffer, visual_row, char_col)?;

    Some(HitTarget {
        view_id: pane.view_id,
        logical_line,
        byte_col,
        char_col,
        visual_row,
        in_gutter,
    })
}

fn display_col_to_row_char_col(
    buffer: &Buffer,
    vrow: &VisualRow,
    target_display_col: usize,
) -> usize {
    if vrow.virtual_line.is_some() {
        return 0;
    }
    let rope = buffer.rope();
    let end = vrow.byte_end.min(rope.len_bytes());
    let start = vrow.byte_start.min(end);
    let Some(slice) = rope.get_byte_slice(start..end) else {
        return 0;
    };
    let mut disp = 0usize;
    let mut char_idx = 0usize;
    for ch in slice.chars() {
        let next_disp = advance_display_col(disp, ch);
        if target_display_col < next_disp {
            return char_idx;
        }
        disp = next_disp;
        char_idx = char_idx.saturating_add(1);
    }
    char_idx
}

fn syntax_font_style(capture: &str) -> (bool, bool) {
    let key = capture.strip_prefix('@').unwrap_or(capture);
    let top = key.split('.').next().unwrap_or(key);
    match top {
        "comment" | "type" => (false, true),
        "keyword" | "function" | "tag" => (true, false),
        "text" => {
            if key == "text.title" || key.starts_with("text.title.") {
                (true, false)
            } else if key == "text.emphasis" || key.starts_with("text.emphasis.") {
                (false, true)
            } else if key == "text.strong" || key.starts_with("text.strong.") {
                (true, false)
            } else {
                (false, false)
            }
        }
        _ => (false, false),
    }
}

fn resolve_viewport_syntax(
    buffer: &Buffer,
    projection: &VisualProjection,
    theme: &ResolvedTheme,
) -> Vec<ResolvedHighlightSpan> {
    let mut min_line = usize::MAX;
    let mut max_line = 0usize;
    let mut any_real_row = false;

    for row in &projection.rows {
        if row.virtual_line.is_none() {
            min_line = min_line.min(row.logical_line);
            max_line = max_line.max(row.logical_line);
            any_real_row = true;
        }
    }
    if !any_real_row {
        return Vec::new();
    }

    let raw_spans: Vec<HighlightSpan> = buffer
        .highlight_viewport(min_line, max_line.saturating_add(1))
        .unwrap_or_default();

    let mut resolved = Vec::new();
    for (order, span) in raw_spans.into_iter().enumerate() {
        if span.end_byte > span.start_byte
            && let Some(color) = theme.try_syntax_color(&span.capture_name)
        {
            let (bold, italic) = syntax_font_style(&span.capture_name);
            resolved.push(ResolvedHighlightSpan {
                start_byte: span.start_byte,
                end_byte: span.end_byte,
                color,
                bold,
                italic,
                order,
            });
        }
    }
    resolved
}

fn syntax_style_at_byte(
    byte_offset: usize,
    spans: &[ResolvedHighlightSpan],
    default_fg: RgbaColor,
) -> (RgbaColor, bool, bool) {
    let mut best: Option<(usize, usize, RgbaColor, bool, bool)> = None;
    for span in spans {
        if byte_offset >= span.start_byte && byte_offset < span.end_byte {
            let len = span.end_byte - span.start_byte;
            let replace = match best {
                None => true,
                Some((best_len, best_order, _, _, _)) => {
                    len < best_len || (len == best_len && span.order > best_order)
                }
            };
            if replace {
                best = Some((len, span.order, span.color, span.bold, span.italic));
            }
        }
    }
    best.map_or((default_fg, false, false), |(_, _, color, bold, italic)| {
        (color, bold, italic)
    })
}

fn decoration_style_at_byte(
    byte_offset: usize,
    decorations: &[Decoration],
    theme: &ResolvedTheme,
) -> (Option<RgbaColor>, UnderlineStyle, RgbaColor) {
    let mut bg: Option<RgbaColor> = None;
    let mut underline = UnderlineStyle::None;
    let mut sp = theme.foreground;

    for deco in decorations {
        if byte_offset < deco.start_byte || byte_offset >= deco.end_byte {
            continue;
        }
        match deco.kind {
            DecorationKind::Diagnostic => {
                let sev = deco.style_token.as_deref().unwrap_or("error");
                let color = theme.diagnostic_color(sev);
                let style = match sev.to_ascii_lowercase().as_str() {
                    "hint" => UnderlineStyle::Dotted,
                    "info" => UnderlineStyle::Dashed,
                    "warning" | "warn" => UnderlineStyle::Curl,
                    _ => UnderlineStyle::Curl,
                };
                // Error takes visual precedence over weaker diagnostic underlines
                if underline == UnderlineStyle::None || sev.eq_ignore_ascii_case("error") {
                    underline = style;
                    sp = color;
                }
            }
            DecorationKind::Search => {
                let color = deco
                    .style_token
                    .as_deref()
                    .and_then(|t| theme.try_style_token(t))
                    .unwrap_or_else(|| {
                        RgbaColor::new(
                            theme.cursor.r / 2,
                            theme.cursor.g / 2,
                            theme.cursor.b / 3,
                            255,
                        )
                    });
                bg = Some(color);
            }
            DecorationKind::Highlight | DecorationKind::Bookmark | DecorationKind::Custom(_) => {
                if let Some(tok) = deco.style_token.as_deref() {
                    if let Some(ul_sev) = tok.strip_prefix("underline.") {
                        underline = UnderlineStyle::Single;
                        sp = theme.style_token(ul_sev);
                    } else if let Some(color) = theme.try_style_token(tok) {
                        bg = Some(color);
                    }
                } else {
                    bg = Some(theme.line_highlight);
                }
            }
        }
    }

    (bg, underline, sp)
}

fn fuzzy_highlight_positions(label: &str, query_lower: &[char]) -> Vec<usize> {
    if query_lower.is_empty() {
        return Vec::new();
    }
    let mut positions = Vec::with_capacity(query_lower.len());
    let mut qi = 0usize;
    for (ci, ch) in label.chars().enumerate() {
        let Some(&target) = query_lower.get(qi) else {
            break;
        };
        if ch.to_lowercase().any(|lc| lc == target) {
            positions.push(ci);
            qi += 1;
        }
    }
    if qi == query_lower.len() {
        positions
    } else {
        Vec::new()
    }
}

fn flush_underline_span(
    out: &mut Vec<f32>,
    span: Option<(UnderlineStyle, RgbaColor, usize, usize)>,
    origin_x: f32,
    y: f32,
    cw: f32,
    prim_metrics: &PrimitiveMetrics,
) {
    if let Some((cur_style, cur_sp, start_col, end_col)) = span {
        let sx = origin_x + start_col as f32 * cw;
        let sw = (end_col - start_col) as f32 * cw;
        emit_underline(
            cur_style,
            [sx, y, sw],
            prim_metrics,
            sx,
            cur_sp.to_f32_array(),
            out,
        );
    }
}

fn flush_strikethrough_span(
    out: &mut Vec<f32>,
    span: Option<(RgbaColor, usize, usize)>,
    origin_x: f32,
    y: f32,
    cw: f32,
    prim_metrics: &PrimitiveMetrics,
) {
    if let Some((cur_fg, start_col, end_col)) = span {
        let sx = origin_x + start_col as f32 * cw;
        let sw = (end_col - start_col) as f32 * cw;
        emit_strikethrough([sx, y, sw], prim_metrics, cur_fg.to_f32_array(), out);
    }
}

#[allow(clippy::too_many_arguments)]
fn push_gutter_cells(
    out: &mut Vec<RenderCell>,
    vrow: &VisualRow,
    cursor_line: usize,
    options: RenderOptions,
    gutter_cols: usize,
    line_digits: usize,
    fg: RgbaColor,
    bg: RgbaColor,
) -> String {
    let label = if vrow.virtual_line.is_none() && vrow.wrap_index == 0 {
        let marker = if vrow.is_folded_summary { '+' } else { ' ' };
        let display_num = if options.relativenumber {
            if vrow.logical_line == cursor_line {
                if options.number {
                    vrow.logical_line + 1
                } else {
                    0
                }
            } else {
                vrow.logical_line.abs_diff(cursor_line)
            }
        } else {
            vrow.logical_line + 1
        };
        format!("{:>width$}{marker}", display_num, width = line_digits + 1)
    } else {
        " ".repeat(gutter_cols)
    };
    for ch in label.chars().take(gutter_cols) {
        out.push(RenderCell {
            text: ch.to_string(),
            fg,
            bg,
            sp: fg,
            bold: false,
            italic: false,
            underline: UnderlineStyle::None,
            strikethrough: false,
        });
    }
    while out.len() < gutter_cols {
        out.push(RenderCell::blank(fg, bg));
    }
    label
}

#[allow(clippy::too_many_arguments)]
fn build_row_text_cells(
    buffer: &Buffer,
    vrow: &VisualRow,
    view: &ViewState,
    gutter_cols: usize,
    text_cols: usize,
    cursor_targets: &[(usize, usize, bool)],
    syntax_spans: &[ResolvedHighlightSpan],
    decorations: &[Decoration],
    theme: &ResolvedTheme,
    row_default_bg: RgbaColor,
    out_cells: &mut Vec<RenderCell>,
    visible_text: &mut String,
    out_cursors: &mut Vec<(usize, bool)>,
) -> Option<usize> {
    if let Some(vline) = &vrow.virtual_line {
        let fg = vline
            .style_token
            .as_deref()
            .and_then(|tok| theme.try_style_token(tok))
            .unwrap_or(theme.gutter_fg);
        for ch in vline.text.chars().take(text_cols) {
            visible_text.push(ch);
            out_cells.push(RenderCell {
                text: ch.to_string(),
                fg,
                bg: row_default_bg,
                sp: fg,
                bold: false,
                italic: true,
                underline: UnderlineStyle::None,
                strikethrough: false,
            });
        }
        return None;
    }

    let rope = buffer.rope();
    let line_end = vrow.byte_end.min(rope.len_bytes());
    let line_start = vrow.byte_start.min(line_end);
    let scroll_col = if view.viewport.soft_wrap {
        0
    } else {
        view.viewport.scroll_col
    };
    let selections = view.selections().selections();

    let mut logical_col = 0usize;
    let mut byte_offset = line_start;
    let mut primary_cursor_col: Option<usize> = None;

    if let Some(slice) = rope.get_byte_slice(line_start..line_end) {
        for ch in slice.chars() {
            for &(target_vrow, target_byte, is_primary) in cursor_targets {
                if target_vrow == vrow.visual_row
                    && byte_offset == target_byte
                    && logical_col >= scroll_col
                    && logical_col - scroll_col < text_cols
                {
                    let c_col = gutter_cols.saturating_add(logical_col - scroll_col);
                    out_cursors.push((c_col, is_primary));
                    if is_primary && primary_cursor_col.is_none() {
                        primary_cursor_col = Some(c_col);
                    }
                }
            }

            let is_selected = byte_in_selections(byte_offset, selections);
            let (fg, bold, italic) =
                syntax_style_at_byte(byte_offset, syntax_spans, theme.foreground);
            let (deco_bg, underline, sp) =
                decoration_style_at_byte(byte_offset, decorations, theme);
            let cell_bg = if is_selected {
                theme.selection
            } else {
                deco_bg.unwrap_or(row_default_bg)
            };

            if ch == '\t' {
                let spaces = TAB_WIDTH - (logical_col % TAB_WIDTH);
                for _ in 0..spaces {
                    if logical_col >= scroll_col {
                        let vis_idx = logical_col - scroll_col;
                        if vis_idx >= text_cols {
                            break;
                        }
                        visible_text.push(' ');
                        out_cells.push(RenderCell {
                            text: " ".to_owned(),
                            fg,
                            bg: cell_bg,
                            sp,
                            bold,
                            italic,
                            underline,
                            strikethrough: false,
                        });
                    }
                    logical_col = logical_col.saturating_add(1);
                }
            } else {
                if logical_col >= scroll_col {
                    let vis_idx = logical_col - scroll_col;
                    if vis_idx >= text_cols {
                        break;
                    }
                    visible_text.push(ch);
                    out_cells.push(RenderCell {
                        text: ch.to_string(),
                        fg,
                        bg: cell_bg,
                        sp,
                        bold,
                        italic,
                        underline,
                        strikethrough: false,
                    });
                }
                logical_col = logical_col.saturating_add(1);
            }

            byte_offset = byte_offset.saturating_add(ch.len_utf8());
        }
    }

    for &(target_vrow, target_byte, is_primary) in cursor_targets {
        if target_vrow == vrow.visual_row && target_byte == line_end {
            let vis_idx = logical_col.saturating_sub(scroll_col);
            if logical_col >= scroll_col && vis_idx < text_cols {
                let c_col = gutter_cols.saturating_add(vis_idx);
                if !out_cursors.iter().any(|&(col, prim)| col == c_col && prim == is_primary) {
                    out_cursors.push((c_col, is_primary));
                }
                if is_primary && primary_cursor_col.is_none() {
                    primary_cursor_col = Some(c_col);
                }
            }
        }
    }

    if vrow.is_folded_summary && vrow.folded_line_count > 0 {
        let fold_badge = format!(" … [{} folded]", vrow.folded_line_count);
        for ch in fold_badge.chars() {
            if logical_col >= scroll_col {
                let vis_idx = logical_col - scroll_col;
                if vis_idx >= text_cols {
                    break;
                }
                visible_text.push(ch);
                out_cells.push(RenderCell {
                    text: ch.to_string(),
                    fg: theme.gutter_fg,
                    bg: row_default_bg,
                    sp: theme.gutter_fg,
                    bold: false,
                    italic: true,
                    underline: UnderlineStyle::None,
                    strikethrough: false,
                });
            }
            logical_col = logical_col.saturating_add(1);
        }
    }

    primary_cursor_col
}

fn byte_in_selections(byte_offset: usize, selections: &[Selection]) -> bool {
    selections
        .iter()
        .any(|sel| !sel.is_collapsed() && byte_offset >= sel.start() && byte_offset < sel.end())
}

#[inline]
fn advance_display_col(logical_col: usize, ch: char) -> usize {
    if ch == '\t' {
        logical_col.saturating_add(TAB_WIDTH - (logical_col % TAB_WIDTH))
    } else {
        logical_col.saturating_add(1)
    }
}

/// Compute `(logical_line, display_col)` for `byte_offset` using the same
/// tab-expansion (`TAB_WIDTH`) and char-column rules as `RenderFrame::rebuild`.
#[must_use]
pub fn cursor_line_and_display_col(buffer: &Buffer, byte_offset: usize) -> (usize, usize) {
    let rope = buffer.rope();
    let clamped = buffer.clamp_byte_to_char_boundary(byte_offset);
    let line_idx = rope.byte_to_line(clamped);
    let line_start = rope.line_to_byte(line_idx);
    let content_bytes = buffer.line_content_byte_len(line_idx).unwrap_or(0);
    let target_byte = clamped.min(line_start.saturating_add(content_bytes));

    let mut display_col = 0usize;
    if let Some(slice) = rope.get_byte_slice(line_start..target_byte) {
        for ch in slice.chars() {
            display_col = advance_display_col(display_col, ch);
        }
    }
    (line_idx, display_col)
}

fn solve_workspace_split_layout(
    workspace: &Workspace,
    atlas: &GlyphAtlas,
    width_px: u32,
    height_px: u32,
) -> SplitLayout {
    let cw = atlas.cell_width.max(1.0);
    let ch = atlas.cell_height.max(1.0);
    let (_, total_rows) = RenderFrame::grid_dimensions(width_px, height_px, cw, ch);
    let text_rows = RenderFrame::text_rows_for_total_rows(total_rows);
    let text_area_h = if total_rows >= 2 {
        (text_rows as f32 * ch).min(height_px as f32).max(ch)
    } else {
        height_px as f32
    };
    let divider_px = (atlas.font_size_px * 0.14).round().clamp(1.0, 3.0);
    let area = RenderClipRect {
        x: 0.0,
        y: 0.0,
        w: width_px as f32,
        h: text_area_h,
    };
    let mut layout = compute_split_layout(workspace.root_split(), area, divider_px);
    if layout.panes.is_empty()
        && let Some(active_id) = workspace.active_view_id()
    {
        layout.panes.push(PaneRect {
            view_id: active_id,
            rect: area,
        });
    }
    layout
}

/// Synchronize `width_cols` and `height_rows` across every split pane in `workspace`.
pub fn sync_workspace_viewports(
    workspace: &mut Workspace,
    atlas: &GlyphAtlas,
    width_px: u32,
    height_px: u32,
    active_override_rows: Option<usize>,
) {
    sync_workspace_viewports_with_gutter(
        workspace,
        atlas,
        width_px,
        height_px,
        active_override_rows,
        true,
    );
}

/// Synchronize `width_cols` and `height_rows` across every split pane in `workspace`,
/// accounting for whether the line-number gutter is visible.
pub fn sync_workspace_viewports_with_gutter(
    workspace: &mut Workspace,
    atlas: &GlyphAtlas,
    width_px: u32,
    height_px: u32,
    active_override_rows: Option<usize>,
    show_gutter: bool,
) {
    let cw = atlas.cell_width.max(1.0);
    let ch = atlas.cell_height.max(1.0);
    let layout = solve_workspace_split_layout(workspace, atlas, width_px, height_px);
    let active_id = workspace.active_view_id();

    for pane in layout.panes {
        let pane_cols = (pane.rect.w / cw).floor().max(1.0) as usize;
        let pane_rows = if active_id == Some(pane.view_id) {
            active_override_rows
                .unwrap_or_else(|| (pane.rect.h / ch).floor().max(1.0) as usize)
        } else {
            (pane.rect.h / ch).floor().max(1.0) as usize
        };
        let line_count = workspace
            .view(pane.view_id)
            .and_then(|v| workspace.buffer(v.buffer_id))
            .map_or(1, Buffer::len_lines);
        let has_rnu = workspace
            .view(pane.view_id)
            .is_some_and(|v| v.viewport.relativenumber);
        let text_cols = if show_gutter || has_rnu {
            RenderFrame::text_cols_for_line_count(pane_cols, line_count)
        } else {
            pane_cols.max(1)
        };
        if let Some(view) = workspace.view_mut(pane.view_id) {
            view.viewport.width_cols = text_cols;
            view.viewport.height_rows = pane_rows;
        }
    }
}

/// Scroll `view_id`'s viewport just enough to keep its primary cursor visible,
/// respecting both soft-wrapped and unwrapped horizontal/vertical projections.
pub fn ensure_view_cursor_visible(workspace: &mut Workspace, view_id: ViewId) {
    let Some(view) = workspace.view(view_id) else {
        return;
    };
    let Some(buf) = workspace.buffer(view.buffer_id) else {
        return;
    };
    let head = view.selections().primary().head.min(buf.len_bytes());
    let (cursor_line, cursor_col) = cursor_line_and_display_col(buf, head);
    let (_, cursor_col_byte) = buf.utf8_byte_to_line_col_utf8(head);
    let height = view.viewport.height_rows.max(1);
    let width = view.viewport.width_cols.max(1);
    let total_lines = buf.len_lines().max(1);
    let eff_so = view.viewport.scrolloff.min((height.saturating_sub(1)) / 2);
    let max_scroll = total_lines.saturating_sub(height);
    let mut scroll_line = view.viewport.scroll_line;
    let mut scroll_col = view.viewport.scroll_col;

    if view.viewport.soft_wrap {
        scroll_col = 0;
        if cursor_line < scroll_line.saturating_add(eff_so) {
            scroll_line = cursor_line.saturating_sub(eff_so);
        } else {
            let max_vis_row = height.saturating_sub(eff_so);
            let mut probe = view.clone();
            while scroll_line < cursor_line {
                probe.viewport.scroll_line = scroll_line;
                let vis_row = probe
                    .project_viewport(buf)
                    .logical_to_visual(buf, cursor_line, cursor_col_byte)
                    .map(|(row, _)| row);
                if vis_row.is_some_and(|r| r < max_vis_row) {
                    break;
                }
                if scroll_line >= max_scroll && vis_row.is_some() {
                    break;
                }
                scroll_line = scroll_line.saturating_add(1);
            }
        }
    } else {
        if cursor_line < scroll_line.saturating_add(eff_so) {
            scroll_line = cursor_line.saturating_sub(eff_so);
        } else if cursor_line >= scroll_line.saturating_add(height) {
            scroll_line = cursor_line
                .saturating_add(1)
                .saturating_add(eff_so)
                .saturating_sub(height)
                .min(max_scroll);
        } else if eff_so > 0
            && cursor_line >= scroll_line.saturating_add(height).saturating_sub(eff_so)
        {
            let desired = cursor_line
                .saturating_add(1)
                .saturating_add(eff_so)
                .saturating_sub(height)
                .min(max_scroll);
            if desired > scroll_line {
                scroll_line = desired;
            }
        }

        if cursor_col < scroll_col {
            scroll_col = cursor_col;
        } else if cursor_col >= scroll_col.saturating_add(width) {
            scroll_col = cursor_col.saturating_add(1).saturating_sub(width);
        }
    }

    if let Some(view_mut) = workspace.view_mut(view_id) {
        view_mut.viewport.scroll_line = scroll_line;
        view_mut.viewport.scroll_col = scroll_col;
    }
}

fn digits_count(n: usize) -> usize {
    let mut val = n.max(1);
    let mut digits = 0usize;
    while val > 0 {
        digits += 1;
        val /= 10;
    }
    digits.max(1)
}

/// Format a buffer URI into a clean display path relative to `workspace_root` when possible,
/// keeping `mem://` scratch URIs intact.
#[must_use]
pub fn format_display_path(uri: &str, workspace_root: Option<&str>) -> String {
    if uri.starts_with("mem://") {
        return uri.to_owned();
    }
    let path = uri.strip_prefix("file://").unwrap_or(uri);
    if let Some(root) = workspace_root.filter(|r| !r.is_empty()) {
        let root_raw = root.strip_prefix("file://").unwrap_or(root);
        let root_clean = root_raw.trim_end_matches('/');
        if root_clean.is_empty() {
            if let Some(rel) = path.strip_prefix('/')
                && !rel.is_empty()
            {
                return rel.to_owned();
            }
        } else if path == root_clean {
            return ".".to_owned();
        } else if let Some(rest) = path.strip_prefix(root_clean)
            && let Some(rel) = rest.strip_prefix('/')
            && !rel.is_empty()
        {
            return rel.to_owned();
        }
    }
    path.to_owned()
}

fn status_mode_label(active_mode: &str) -> String {
    match active_mode {
        "" => String::new(),
        "visual_line" => " V-LINE  ".to_owned(),
        "visual_block" => " V-BLOCK ".to_owned(),
        other => format!(" {} ", other.to_ascii_uppercase()),
    }
}

fn format_status_line(
    workspace: &Workspace,
    ctx: &FrameContext<'_>,
    total_cols: usize,
) -> String {
    let Some(view) = workspace.active_view() else {
        return " ".repeat(total_cols);
    };
    let Some(buffer) = workspace.buffer(view.buffer_id) else {
        return " ".repeat(total_cols);
    };
    let cursor_byte = view.selections().primary().head.min(buffer.len_bytes());
    let (line, col) = buffer.utf8_byte_to_line_col_utf8(cursor_byte);

    let uri_str = format_display_path(buffer.uri().as_str(), ctx.workspace_root);
    let mode_label = status_mode_label(ctx.active_mode);
    let ro_badge = if ctx.read_only { "[RO] " } else { "" };
    let dirty_flag = if buffer.is_dirty() { " [+]" } else { "" };
    let wrap_badge = if view.viewport.soft_wrap { " [WRAP]" } else { "" };
    let msg_part = ctx
        .status_message
        .filter(|m| !m.is_empty())
        .map_or(String::new(), |m| format!("  {m}"));

    let pending_part = ctx
        .pending_operator
        .filter(|p| !p.is_empty())
        .map_or(String::new(), |p| format!("{p}  "));
    let tab_badge = if workspace.tabs().len() > 1 {
        format!(
            "[Tab {}/{}] ",
            workspace.active_tab_index().saturating_add(1),
            workspace.tabs().len()
        )
    } else {
        String::new()
    };
    let right = format!("{pending_part}{tab_badge}Ln {}, Col {} ", line + 1, col + 1);
    let right_len = right.chars().count();

    let mut left = format!("{mode_label}{ro_badge}{uri_str}{dirty_flag}{wrap_badge}{msg_part}");
    if left.chars().count().saturating_add(right_len).saturating_add(1) > total_cols
        && let Some(slash_idx) = uri_str.rfind('/')
    {
        let tail = uri_str.get(slash_idx..).unwrap_or(&uri_str);
        let short_uri = format!("…{tail}");
        left = format!("{mode_label}{ro_badge}{short_uri}{dirty_flag}{wrap_badge}{msg_part}");
    }

    let left_len = left.chars().count();
    if left_len.saturating_add(right_len).saturating_add(1) <= total_cols {
        let pad = total_cols.saturating_sub(left_len + right_len);
        format!("{left}{}{right}", " ".repeat(pad))
    } else if total_cols > right_len.saturating_add(4) {
        let max_left = total_cols.saturating_sub(right_len.saturating_add(1));
        let truncated: String = if max_left >= 2 {
            let mut s: String = left.chars().take(max_left - 1).collect();
            s.push('…');
            s
        } else {
            left.chars().take(max_left).collect()
        };
        format!("{truncated} {right}")
    } else {
        left.chars().take(total_cols).collect()
    }
}
