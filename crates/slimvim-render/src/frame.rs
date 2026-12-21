use rustybuzz::UnicodeBuffer;
use slimvim_core::{Buffer, Selection, ViewState, VisualRow, Workspace};
use slimvim_protocol::ThemeTokens;

use crate::atlas::{GlyphAtlas, GlyphKey};
use crate::primitives::{
    PrimitiveMetrics, UnderlineStyle, emit_box_or_block, emit_strikethrough, emit_underline,
    is_box_or_block,
};
use crate::shaper::{RenderCell, ShapeFaces, ShapedPlacement, shape_row_cells};

/// Floats per background or overlay quad: `[x, y, w, h, r, g, b, a]`.
pub const QUAD_STRIDE_FLOATS: usize = 8;

/// Floats per glyph instance: `[x, y, w, h, u0, v0, u1, v1, r, g, b, a]`.
pub const GLYPH_STRIDE_FLOATS: usize = 12;

const TAB_WIDTH: usize = 4;

#[inline]
#[must_use]
pub fn rgb_to_rgba_f32(rgb: u32) -> [f32; 4] {
    let r = ((rgb >> 16) & 0xFF) as f32 / 255.0;
    let g = ((rgb >> 8) & 0xFF) as f32 / 255.0;
    let b = (rgb & 0xFF) as f32 / 255.0;
    [r, g, b, 1.0]
}

#[must_use]
pub fn parse_hex_rgb(hex: &str) -> Option<u32> {
    let trimmed = hex.trim();
    let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if digits.len() != 6 {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedTheme {
    pub bg: u32,
    pub fg: u32,
    pub selection: u32,
    pub cursor: u32,
    pub gutter_fg: u32,
    pub gutter_bg: u32,
    pub line_highlight: u32,
    pub status_bg: u32,
    pub status_fg: u32,
}

impl ResolvedTheme {
    #[must_use]
    pub fn from_tokens(tokens: &ThemeTokens) -> Self {
        let bg = parse_hex_rgb(&tokens.background).unwrap_or(0x16181d);
        let fg = parse_hex_rgb(&tokens.foreground).unwrap_or(0xe4e7ef);
        Self {
            bg,
            fg,
            selection: parse_hex_rgb(&tokens.selection).unwrap_or(0x2d3b59),
            cursor: parse_hex_rgb(&tokens.cursor).unwrap_or(0xf6c177),
            gutter_fg: parse_hex_rgb(&tokens.gutter_fg).unwrap_or(0x6e7681),
            gutter_bg: parse_hex_rgb(&tokens.gutter_bg).unwrap_or(bg),
            line_highlight: parse_hex_rgb(&tokens.line_highlight).unwrap_or(0x1f232b),
            status_bg: parse_hex_rgb(&tokens.status_bg).unwrap_or(0x1f232b),
            status_fg: parse_hex_rgb(&tokens.status_fg).unwrap_or(0xc7cdd9),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RenderClipRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Packed GPU instance buffers and metadata produced for one rendered frame.
#[derive(Debug, Default)]
pub struct RenderFrame {
    pub bg_instances: Vec<f32>,
    pub glyph_instances: Vec<f32>,
    pub primitive_instances: Vec<f32>,
    pub overlay_instances: Vec<f32>,
    pub clip_rect: RenderClipRect,
    pub default_bg_rgba: [f32; 4],
    pub default_fg_rgba: [f32; 4],
    pub cols: usize,
    pub rows: usize,
    pub gutter_cols: usize,
    pub row_texts: Vec<String>,
    pub cursor_visual_row: Option<usize>,
    pub cursor_visual_col: Option<usize>,
}

impl RenderFrame {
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

    /// Number of visible text columns after subtracting the line-number gutter.
    #[must_use]
    pub fn text_cols_for_line_count(total_cols: usize, line_count: usize) -> usize {
        let gutter_cols = Self::gutter_cols_for_line_count(total_cols, line_count);
        total_cols.saturating_sub(gutter_cols).max(1)
    }

    /// Rebuild flat GPU instance buffers for the active `Workspace` view using
    /// `ThemeTokens` and `GlyphAtlas`. Retries up to 3 times if rasterization grows the atlas.
    pub fn rebuild(
        &mut self,
        workspace: &Workspace,
        theme: &ThemeTokens,
        atlas: &mut GlyphAtlas,
        width_px: u32,
        height_px: u32,
    ) {
        let resolved = ResolvedTheme::from_tokens(theme);
        self.default_bg_rgba = rgb_to_rgba_f32(resolved.bg);
        self.default_fg_rgba = rgb_to_rgba_f32(resolved.fg);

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
            self.bg_instances.clear();
            self.glyph_instances.clear();
            self.primitive_instances.clear();
            self.overlay_instances.clear();
            self.row_texts.clear();
            self.cursor_visual_row = None;
            self.cursor_visual_col = None;
            self.gutter_cols = 0;

            if self.rebuild_pass(workspace, resolved, atlas, total_cols, total_rows, start_gen) {
                return;
            }
        }
    }

    fn rebuild_pass(
        &mut self,
        workspace: &Workspace,
        theme: ResolvedTheme,
        atlas: &mut GlyphAtlas,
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

        let Some(active_view) = workspace.active_view() else {
            return true;
        };
        let Some(buffer) = workspace.buffer(active_view.buffer_id) else {
            return true;
        };

        let line_count = buffer.len_lines().max(1);
        let line_digits = digits_count(line_count);
        let gutter_cols = Self::gutter_cols_for_line_count(total_cols, line_count);
        self.gutter_cols = gutter_cols;
        let text_cols = total_cols.saturating_sub(gutter_cols).max(1);

        let mut proj_view = active_view.clone();
        proj_view.viewport.width_cols = text_cols;
        proj_view.viewport.height_rows = text_rows;
        let projection = proj_view.project_viewport(buffer);

        let primary_sel = active_view.selections().primary();
        let cursor_byte = primary_sel.head.min(buffer.len_bytes());
        let (cursor_line, _) = buffer.utf8_byte_to_line_col_utf8(cursor_byte);

        // Paint gutter background band across text rows
        if gutter_cols > 0 && theme.gutter_bg != theme.bg {
            let c = rgb_to_rgba_f32(theme.gutter_bg);
            self.bg_instances.extend_from_slice(&[
                0.0,
                0.0,
                gutter_cols as f32 * cw,
                text_rows as f32 * ch,
                c[0],
                c[1],
                c[2],
                c[3],
            ]);
        }

        let primary_arc = atlas.primary_bytes();
        let fallback_arc = atlas.fallback_bytes();
        let faces = ShapeFaces::from_bytes(&primary_arc, fallback_arc.as_deref());

        for (v_idx, vrow) in projection.rows.iter().enumerate() {
            if v_idx >= text_rows {
                break;
            }
            let y = v_idx as f32 * ch;
            row_cells.clear();

            let is_cursor_line = vrow.virtual_line.is_none() && vrow.logical_line == cursor_line;
            let row_default_bg = if is_cursor_line {
                theme.line_highlight
            } else {
                theme.bg
            };

            if is_cursor_line && row_default_bg != theme.bg {
                let c = rgb_to_rgba_f32(row_default_bg);
                self.bg_instances.extend_from_slice(&[
                    gutter_cols as f32 * cw,
                    y,
                    text_cols as f32 * cw,
                    ch,
                    c[0],
                    c[1],
                    c[2],
                    c[3],
                ]);
            }

            if gutter_cols > 0 {
                push_gutter_cells(
                    &mut row_cells,
                    vrow,
                    gutter_cols,
                    line_digits,
                    theme.gutter_fg,
                    theme.gutter_bg,
                );
            }

            let mut visible_text = String::new();
            let cursor_col = build_row_text_cells(
                buffer,
                vrow,
                active_view,
                gutter_cols,
                text_cols,
                cursor_byte,
                theme,
                row_default_bg,
                &mut row_cells,
                &mut visible_text,
            );
            self.row_texts.push(visible_text);

            if let Some(c_col) = cursor_col {
                self.cursor_visual_row = Some(v_idx);
                self.cursor_visual_col = Some(c_col);
                let cx = c_col as f32 * cw;
                let bar_w = (cw * 0.18).max(2.0);
                let cc = rgb_to_rgba_f32(theme.cursor);
                self.overlay_instances
                    .extend_from_slice(&[cx, y, bar_w, ch, cc[0], cc[1], cc[2], cc[3]]);
            }

            if !self.emit_cells_row(
                &row_cells,
                y,
                cw,
                ch,
                baseline,
                gutter_cols,
                theme.gutter_bg,
                row_default_bg,
                &prim_metrics,
                cursor_col,
                atlas,
                &faces,
                &mut scratch_buf,
                &mut placements,
                start_gen,
            ) {
                return false;
            }
        }

        // Status bar row at bottom of viewport
        if total_rows >= 2 {
            let status_y = text_rows as f32 * ch;
            let sbg = rgb_to_rgba_f32(theme.status_bg);
            self.bg_instances.extend_from_slice(&[
                0.0,
                status_y,
                total_cols as f32 * cw,
                ch,
                sbg[0],
                sbg[1],
                sbg[2],
                sbg[3],
            ]);

            let status_text = format_status_line(buffer, cursor_byte, total_cols);
            row_cells.clear();
            for ch_item in status_text.chars().take(total_cols) {
                row_cells.push(RenderCell {
                    text: ch_item.to_string(),
                    fg: theme.status_fg,
                    bg: theme.status_bg,
                    sp: theme.status_fg,
                    bold: false,
                    italic: false,
                    underline: UnderlineStyle::None,
                    strikethrough: false,
                });
            }
            if !self.emit_cells_row(
                &row_cells,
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

        true
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_cells_row(
        &mut self,
        row_cells: &[RenderCell],
        y: f32,
        cw: f32,
        ch: f32,
        baseline: f32,
        gutter_cols: usize,
        gutter_bg: u32,
        row_default_bg: u32,
        prim_metrics: &PrimitiveMetrics,
        cursor_col: Option<usize>,
        atlas: &mut GlyphAtlas,
        faces: &ShapeFaces<'_>,
        scratch_buf: &mut Option<UnicodeBuffer>,
        placements: &mut Vec<ShapedPlacement>,
        start_gen: u64,
    ) -> bool {
        let mut ul_span: Option<(UnderlineStyle, u32, usize, usize)> = None;
        let mut strike_span: Option<(u32, usize, usize)> = None;

        for (col, cell) in row_cells.iter().enumerate() {
            let x = col as f32 * cw;
            let col_default_bg = if col < gutter_cols {
                gutter_bg
            } else {
                row_default_bg
            };
            if cell.bg != col_default_bg {
                let c = rgb_to_rgba_f32(cell.bg);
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
                    rgb_to_rgba_f32(cell.fg),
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

        flush_underline_span(&mut self.primitive_instances, ul_span, y, cw, prim_metrics);
        flush_strikethrough_span(&mut self.primitive_instances, strike_span, y, cw, prim_metrics);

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
                let gx = p.x_px + glyph.left as f32;
                let gy = y + baseline - glyph.top as f32 - p.y_offset_px;
                let gw = glyph.width as f32;
                let gh = glyph.height as f32;
                let fc = rgb_to_rgba_f32(p.fg);
                self.glyph_instances.extend_from_slice(&[
                    gx, gy, gw, gh, glyph.u0, glyph.v0, glyph.u1, glyph.v1, fc[0], fc[1], fc[2],
                    fc[3],
                ]);
            }
        }
        true
    }
}

fn flush_underline_span(
    out: &mut Vec<f32>,
    span: Option<(UnderlineStyle, u32, usize, usize)>,
    y: f32,
    cw: f32,
    prim_metrics: &PrimitiveMetrics,
) {
    if let Some((cur_style, cur_sp, start_col, end_col)) = span {
        let sx = start_col as f32 * cw;
        let sw = (end_col - start_col) as f32 * cw;
        emit_underline(
            cur_style,
            [sx, y, sw],
            prim_metrics,
            sx,
            rgb_to_rgba_f32(cur_sp),
            out,
        );
    }
}

fn flush_strikethrough_span(
    out: &mut Vec<f32>,
    span: Option<(u32, usize, usize)>,
    y: f32,
    cw: f32,
    prim_metrics: &PrimitiveMetrics,
) {
    if let Some((cur_fg, start_col, end_col)) = span {
        let sx = start_col as f32 * cw;
        let sw = (end_col - start_col) as f32 * cw;
        emit_strikethrough([sx, y, sw], prim_metrics, rgb_to_rgba_f32(cur_fg), out);
    }
}

fn push_gutter_cells(
    out: &mut Vec<RenderCell>,
    vrow: &VisualRow,
    gutter_cols: usize,
    line_digits: usize,
    fg: u32,
    bg: u32,
) {
    let label = if vrow.virtual_line.is_none() && vrow.wrap_index == 0 {
        format!("{:>width$} ", vrow.logical_line + 1, width = line_digits + 1)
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
}

#[allow(clippy::too_many_arguments)]
fn build_row_text_cells(
    buffer: &Buffer,
    vrow: &VisualRow,
    view: &ViewState,
    gutter_cols: usize,
    text_cols: usize,
    cursor_byte: usize,
    theme: ResolvedTheme,
    row_default_bg: u32,
    out_cells: &mut Vec<RenderCell>,
    visible_text: &mut String,
) -> Option<usize> {
    if let Some(vline) = &vrow.virtual_line {
        for ch in vline.text.chars().take(text_cols) {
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
        return None;
    }

    let rope = buffer.rope();
    let line_end = vrow.byte_end.min(rope.len_bytes());
    let line_start = vrow.byte_start.min(line_end);
    let scroll_col = view.viewport.scroll_col;
    let selections = view.selections().selections();

    let mut logical_col = 0usize;
    let mut byte_offset = line_start;
    let mut cursor_col: Option<usize> = None;

    if let Some(slice) = rope.get_byte_slice(line_start..line_end) {
        for ch in slice.chars() {
            if byte_offset == cursor_byte
                && cursor_col.is_none()
                && logical_col >= scroll_col
                && logical_col - scroll_col < text_cols
            {
                cursor_col = Some(gutter_cols.saturating_add(logical_col - scroll_col));
            }

            let is_selected = byte_in_selections(byte_offset, selections);
            let cell_bg = if is_selected {
                theme.selection
            } else {
                row_default_bg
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
                        out_cells.push(RenderCell::blank(theme.fg, cell_bg));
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
                        fg: theme.fg,
                        bg: cell_bg,
                        sp: theme.fg,
                        bold: false,
                        italic: false,
                        underline: UnderlineStyle::None,
                        strikethrough: false,
                    });
                }
                logical_col = logical_col.saturating_add(1);
            }

            byte_offset = byte_offset.saturating_add(ch.len_utf8());
        }
    }

    if cursor_col.is_none() && cursor_byte == line_end {
        let vis_idx = logical_col.saturating_sub(scroll_col);
        if logical_col >= scroll_col && vis_idx < text_cols {
            cursor_col = Some(gutter_cols.saturating_add(vis_idx));
        }
    }

    cursor_col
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

fn digits_count(n: usize) -> usize {
    let mut val = n.max(1);
    let mut digits = 0usize;
    while val > 0 {
        digits += 1;
        val /= 10;
    }
    digits.max(1)
}

fn format_status_line(buffer: &Buffer, cursor_byte: usize, total_cols: usize) -> String {
    let (line, col) = buffer.utf8_byte_to_line_col_utf8(cursor_byte);
    let dirty_flag = if buffer.is_dirty() { " [+]" } else { "" };
    let left = format!(" {}{}", buffer.uri().as_str(), dirty_flag);
    let right = format!("Ln {}, Col {} ", line + 1, col + 1);
    let left_len = left.chars().count();
    let right_len = right.chars().count();
    if left_len.saturating_add(right_len).saturating_add(1) <= total_cols {
        let pad = total_cols.saturating_sub(left_len + right_len);
        format!("{left}{}{right}", " ".repeat(pad))
    } else {
        left.chars().take(total_cols).collect()
    }
}
