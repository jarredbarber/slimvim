#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use slimvim_core::{
    Buffer, BufferId, Decoration, DecorationId, DecorationKind, FoldRange, MappingBias, Selection,
    SelectionSet, SplitDirection, SplitNode, Transaction, ViewId, Viewport, VirtualLine, Workspace,
};
use slimvim_plugins::{OverlayItem, OverlayKind, OverlaySpec, ResolvedTheme};
use slimvim_protocol::{RgbaColor, ThemeAppearance, ThemeTokens, Uri};
use slimvim_render::RenderError;
use slimvim_render::atlas::{
    FONT_NERD_SYMBOLS, FONT_PRIMARY, GlyphAtlas, GlyphKey, MIN_DPR, clamp_dpr,
};
use slimvim_render::frame::{
    FrameContext, GLYPH_STRIDE_FLOATS, HitTarget, LayerKind, QUAD_STRIDE_FLOATS, RenderClipRect,
    RenderFrame, RenderOptions, SplitLayout, compute_split_layout, cursor_line_and_display_col,
    format_display_path,
};
use slimvim_render::primitives::{
    PRIM_ROUNDED_BORDER, PRIMITIVE_STRIDE_FLOATS, PrimitiveMetrics, UnderlineStyle,
    emit_box_or_block, emit_rounded_border, emit_strikethrough, emit_underline, is_box_or_block,
};
use slimvim_render::shaper::{
    RenderCell, ShapeFaces, ShapedPlacement, shape_row_cells, shape_run_rustybuzz_for_test,
};
use slimvim_syntax::SyntaxLanguage;

fn font_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/public/fonts")
        .join(name)
}

fn load_primary_font() -> Vec<u8> {
    fs::read(font_path("JetBrainsMono-Regular.ttf")).expect("read JetBrainsMono-Regular.ttf")
}

fn load_fallback_font() -> Vec<u8> {
    fs::read(font_path("SymbolsNerdFontMono-Regular.ttf"))
        .expect("read SymbolsNerdFontMono-Regular.ttf")
}

#[test]
fn glyph_atlas_rejects_invalid_runtime_font_bytes() {
    let primary = load_primary_font();

    assert_eq!(
        GlyphAtlas::new(&[], None, 14.0, 1.25, 1.0).err(),
        Some(RenderError::InvalidPrimaryFont)
    );
    assert_eq!(
        GlyphAtlas::new(b"not-a-ttf", None, 14.0, 1.25, 1.0).err(),
        Some(RenderError::InvalidPrimaryFont)
    );
    assert_eq!(
        GlyphAtlas::new(&primary, Some(b"bad-fallback"), 14.0, 1.25, 1.0).err(),
        Some(RenderError::InvalidFallbackFont)
    );
    assert!(GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).is_ok());
}

#[test]
fn glyph_atlas_metrics_dpr_fallback_and_dirty_tracking() {
    let primary = load_primary_font();
    let fallback = load_fallback_font();

    assert!((clamp_dpr(0.05) - MIN_DPR).abs() < 1e-6);
    assert!((clamp_dpr(f32::NAN) - 1.0).abs() < 1e-6);

    let mut atlas_1x = GlyphAtlas::new(&primary, Some(&fallback), 14.0, 1.25, 1.0).unwrap();
    let mut atlas_half = GlyphAtlas::new(&primary, Some(&fallback), 14.0, 1.25, 0.5).unwrap();
    let mut atlas_quarter = GlyphAtlas::new(&primary, Some(&fallback), 14.0, 1.25, 0.25).unwrap();

    assert!(atlas_half.cell_width > 0.0 && atlas_half.cell_width < atlas_1x.cell_width);
    assert!(atlas_quarter.cell_width > 0.0 && atlas_quarter.cell_width < atlas_half.cell_width);
    assert!(atlas_half.get_or_rasterize_char('M').width > 0);
    assert!(atlas_quarter.get_or_rasterize_char('M').width > 0);

    assert!(!atlas_1x.set_metrics(14.0, 1.25, 1.0));
    assert!(atlas_1x.set_metrics(16.0, 1.25, 1.0));

    assert_eq!(atlas_1x.resolve_font("   "), FONT_PRIMARY);
    assert_eq!(atlas_1x.resolve_font("A"), FONT_PRIMARY);
    assert_eq!(atlas_1x.resolve_font("\u{f121}"), FONT_NERD_SYMBOLS);

    assert!(atlas_1x.dirty);
    assert!(atlas_1x.needs_full_upload);
    assert_eq!(atlas_1x.dirty_y_min(), 0);
    assert_eq!(atlas_1x.dirty_y_max(), atlas_1x.height);

    atlas_1x.clear_dirty();
    assert!(!atlas_1x.dirty);
    assert!(!atlas_1x.needs_full_upload);

    // Pre-rasterized ASCII leaves atlas clean
    let cached = atlas_1x.get_or_rasterize_char('A');
    assert!(cached.width > 0);
    assert!(!atlas_1x.dirty);

    // New non-ASCII glyph triggers partial dirty band
    let g1 = atlas_1x.get_or_rasterize_char('\u{00E9}');
    assert!(g1.width > 0 && g1.height > 0);
    assert!(atlas_1x.dirty);
    assert!(!atlas_1x.needs_full_upload);
    assert!(atlas_1x.dirty_y_max() < atlas_1x.height);

    // Large font forces 1024 -> 2048 atlas growth and full upload flag
    let mut big = GlyphAtlas::new(&primary, None, 110.0, 1.25, 1.0).unwrap();
    big.clear_dirty();
    assert_eq!(big.width, 1024);
    for ch in '\u{00C0}'..='\u{0140}' {
        big.get_or_rasterize_char(ch);
    }
    assert_eq!(big.width, 2048);
    assert!(big.dirty);
    assert!(big.needs_full_upload);
    assert_eq!(big.dirty_y_min(), 0);
    assert_eq!(big.dirty_y_max(), 2048);

    // Missing glyph key returns zero-sized entry safely
    let missing = big.get_or_rasterize_glyph(GlyphKey {
        font_id: FONT_NERD_SYMBOLS,
        glyph_id: 1,
        bold: false,
        italic: false,
    });
    assert_eq!(missing.width, 0);
}

fn plain_cell(ch: char) -> RenderCell {
    let white = RgbaColor::rgb(0xFF, 0xFF, 0xFF);
    let black = RgbaColor::rgb(0x00, 0x00, 0x00);
    RenderCell {
        text: ch.to_string(),
        fg: white,
        bg: black,
        sp: white,
        bold: false,
        italic: false,
        underline: UnderlineStyle::None,
        strikethrough: false,
    }
}

#[test]
fn shaper_ascii_fast_path_matches_rustybuzz_and_splits_ligatures_at_cursor() {
    let primary = load_primary_font();
    let fallback = load_fallback_font();
    let atlas = GlyphAtlas::new(&primary, Some(&fallback), 14.0, 1.25, 1.0).unwrap();
    let faces = ShapeFaces::new(&atlas);
    let cw = atlas.cell_width;

    // Single printable ASCII characters and non-ligature runs match rustybuzz identically
    let sample = "ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz 0123456789 _()[]{}\"';.,";
    let cells: Vec<RenderCell> = sample.chars().map(plain_cell).collect();
    let mut fast_out: Vec<ShapedPlacement> = Vec::new();
    let mut scratch = None;
    shape_row_cells(&cells, cw, None, &atlas, &faces, &mut scratch, &mut fast_out);

    let mut rb_out: Vec<ShapedPlacement> = Vec::new();
    let mut col = 0usize;
    for part in sample.split(' ') {
        if !part.is_empty() {
            let mut byte_to_col = Vec::new();
            for (off, _) in part.char_indices() {
                byte_to_col.push((off, col));
                col += 1;
            }
            shape_run_rustybuzz_for_test(
                &atlas,
                &faces,
                FONT_PRIMARY,
                part,
                &byte_to_col,
                cw,
                RgbaColor::rgb(0xFF, 0xFF, 0xFF),
                false,
                false,
                &mut scratch,
                &mut rb_out,
            );
        }
        col += 1;
    }
    assert_eq!(fast_out, rb_out);

    // Ligature sequence `->` shapes to a ligature when cursor is absent
    let lig_cells: Vec<RenderCell> = "->".chars().map(plain_cell).collect();
    let mut lig_out = Vec::new();
    shape_row_cells(&lig_cells, cw, None, &atlas, &faces, &mut scratch, &mut lig_out);
    let unshaped_hyphen = atlas.ascii_glyph_ids[b'-' as usize];
    let unshaped_gt = atlas.ascii_glyph_ids[b'>' as usize];
    assert!(
        lig_out
            .iter()
            .any(|p| p.glyph_id != unshaped_hyphen && p.glyph_id != unshaped_gt),
        "expected ligature glyph in {lig_out:?}"
    );

    // Placing cursor on column 0 splits `->` so ligature does NOT span across cursor
    let mut split_out = Vec::new();
    shape_row_cells(&lig_cells, cw, Some(0), &atlas, &faces, &mut scratch, &mut split_out);
    assert_eq!(split_out.len(), 2);
    assert_eq!(split_out[0].glyph_id, unshaped_hyphen);
    assert_eq!(split_out[1].glyph_id, unshaped_gt);

    // Nerd Font fallback glyph resolves to FONT_NERD_SYMBOLS
    let nerd_cells = vec![plain_cell('\u{f121}')];
    let mut nerd_out = Vec::new();
    shape_row_cells(&nerd_cells, cw, None, &atlas, &faces, &mut scratch, &mut nerd_out);
    assert_eq!(nerd_out.len(), 1);
    assert_eq!(nerd_out[0].font_id, FONT_NERD_SYMBOLS);
}

#[test]
fn primitives_cover_box_block_underlines_and_strikethrough() {
    let color = [1.0, 1.0, 1.0, 1.0];
    let m = PrimitiveMetrics {
        cw: 9.0,
        ch: 24.0,
        baseline: 17.0,
        font_size_px: 14.0,
    };

    for code in 0x2500_u32..=0x259F_u32 {
        let ch = char::from_u32(code).unwrap();
        assert!(is_box_or_block(ch));
        let mut out = Vec::new();
        assert!(emit_box_or_block(ch, 0.0, 0.0, &m, color, &mut out));
        assert!(!out.is_empty());
        assert_eq!(out.len() % PRIMITIVE_STRIDE_FLOATS, 0);
    }
    assert!(!is_box_or_block('A'));

    let mut deco = Vec::new();
    for style in [
        UnderlineStyle::Single,
        UnderlineStyle::Double,
        UnderlineStyle::Curl,
        UnderlineStyle::Dotted,
        UnderlineStyle::Dashed,
    ] {
        emit_underline(style, [10.0, 20.0, 45.0], &m, 10.0, color, &mut deco);
    }
    emit_strikethrough([10.0, 20.0, 45.0], &m, color, &mut deco);
    assert!(!deco.is_empty());
    assert_eq!(deco.len() % PRIMITIVE_STRIDE_FLOATS, 0);
}

#[test]
fn render_frame_packs_workspace_buffer_selections_and_theme_into_gpu_buffers() {
    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let theme = ThemeTokens::default();
    assert_eq!(
        RgbaColor::parse_hex(&theme.background),
        Ok(RgbaColor::rgb(0x16, 0x18, 0x1d))
    );
    assert_eq!(RgbaColor::rgb(0x16, 0x18, 0x1d).to_f32_array()[3], 1.0);

    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/demo.txt").unwrap();
    let (buf_id, view_id) = ws.open_buffer(uri, "hello\tworld\nsecond line", None, None).unwrap();

    let tx = Transaction::builder(buf_id)
        .target_view(view_id)
        .set_selections(SelectionSet::single(Selection::new(0, 5)))
        .build();
    ws.apply_transaction(tx).unwrap();

    let mut frame = RenderFrame::default();
    frame.rebuild(&ws, &theme, &mut atlas, 800, 600);

    assert_eq!(frame.bg_instances.len() % QUAD_STRIDE_FLOATS, 0);
    assert_eq!(frame.glyph_instances.len() % GLYPH_STRIDE_FLOATS, 0);
    assert_eq!(frame.primitive_instances.len() % PRIMITIVE_STRIDE_FLOATS, 0);
    assert_eq!(frame.overlay_instances.len() % QUAD_STRIDE_FLOATS, 0);

    assert!(!frame.bg_instances.is_empty(), "expected background/selection quads");
    assert!(!frame.glyph_instances.is_empty(), "expected shaped glyph instances");
    assert!(!frame.overlay_instances.is_empty(), "expected cursor overlay quad");
    assert!(frame.row_texts.first().is_some_and(|r| r.contains("hello")));
    assert_eq!(frame.cursor_visual_row, Some(0));
    assert!(frame.cursor_visual_col.is_some());
}

#[test]
fn render_frame_hides_cursor_when_scrolled_past_cursor_horizontally() {
    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let theme = ThemeTokens::default();

    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/hscroll.txt").unwrap();
    let (buf_id, view_id) = ws.open_buffer(uri, "0123456789", None, None).unwrap();

    // Scroll right to col 5 while cursor sits left of scroll_col at byte 2 on a short line
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .set_selections(SelectionSet::single(Selection::cursor(2)))
            .viewport(slimvim_core::Viewport {
                scroll_line: 0,
                scroll_col: 5,
                width_cols: 80,
                height_rows: 24,
                soft_wrap: false,
                ..slimvim_core::Viewport::default()
            })
            .record_undo(false)
            .build(),
    )
    .unwrap();

    let mut frame = RenderFrame::default();
    frame.rebuild(&ws, &theme, &mut atlas, 800, 600);
    assert_eq!(frame.cursor_visual_row, None);
    assert_eq!(frame.cursor_visual_col, None);
    assert!(frame.overlay_instances.is_empty());

    // Cursor at end of line (byte 10) IS visible when scroll_col = 5
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .set_selections(SelectionSet::single(Selection::cursor(10)))
            .record_undo(false)
            .build(),
    )
    .unwrap();
    frame.rebuild(&ws, &theme, &mut atlas, 800, 600);
    assert_eq!(frame.cursor_visual_row, Some(0));
    assert_eq!(frame.cursor_visual_col, Some(frame.gutter_cols + 5));
    assert!(!frame.overlay_instances.is_empty());

    // Cursor at end of line (byte 10) is off-screen left when scroll_col = 12
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .viewport(slimvim_core::Viewport {
                scroll_line: 0,
                scroll_col: 12,
                width_cols: 80,
                height_rows: 24,
                soft_wrap: false,
                ..slimvim_core::Viewport::default()
            })
            .record_undo(false)
            .build(),
    )
    .unwrap();
    frame.rebuild(&ws, &theme, &mut atlas, 800, 600);
    assert_eq!(frame.cursor_visual_row, None);
    assert_eq!(frame.cursor_visual_col, None);
}

#[test]
fn glyph_atlas_set_metrics_guards_non_finite_and_non_positive_inputs() {
    let primary = load_primary_font();
    let mut atlas =
        GlyphAtlas::new(&primary, None, f32::NAN, f32::NAN, f32::NAN).unwrap();

    for metric in [
        atlas.font_size_px,
        atlas.nerd_font_size_px,
        atlas.line_height,
        atlas.cell_width,
        atlas.cell_height,
        atlas.baseline,
    ] {
        assert!(metric.is_finite() && metric > 0.0, "invalid metric: {metric}");
    }

    for (font_size, lh, dpr) in [
        (f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY),
        (0.0, -1.5, -2.0),
        (-10.0, 0.0, 0.0),
        (f32::MAX, f32::NAN, f32::MAX),
    ] {
        atlas.set_metrics(font_size, lh, dpr);
        for metric in [
            atlas.font_size_px,
            atlas.nerd_font_size_px,
            atlas.line_height,
            atlas.cell_width,
            atlas.cell_height,
            atlas.baseline,
        ] {
            assert!(
                metric.is_finite() && metric > 0.0,
                "invalid metric for ({font_size}, {lh}, {dpr}): {metric}"
            );
        }
    }
}

#[test]
fn render_frame_emits_single_gutter_bg_quad_without_per_cell_overdraw() {
    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let theme = ThemeTokens {
        background: "#16181d".to_owned(),
        gutter_bg: "#22252e".to_owned(),
        line_highlight: "#16181d".to_owned(),
        status_bg: "#1f232b".to_owned(),
        ..ThemeTokens::default()
    };

    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/gutter.txt").unwrap();
    ws.open_buffer(uri, "line1\nline2\nline3", None, None).unwrap();

    let mut frame = RenderFrame::default();
    frame.rebuild(&ws, &theme, &mut atlas, 800, 600);
    assert!(frame.gutter_cols > 0);

    let gutter_rgba = RgbaColor::rgb(0x22, 0x25, 0x2e).to_f32_array();
    let gutter_quads = frame
        .bg_instances
        .as_chunks::<QUAD_STRIDE_FLOATS>()
        .0
        .iter()
        .filter(|q| q[4..8] == gutter_rgba)
        .count();
    assert_eq!(
        gutter_quads, 1,
        "expected exactly one full-height gutter background quad, got {gutter_quads}"
    );

    // When gutter_bg == background and line_highlight != background, cursor line emits 0 gutter quads
    let theme_same_gutter = ThemeTokens {
        background: "#16181d".to_owned(),
        gutter_bg: "#16181d".to_owned(),
        line_highlight: "#2a2e38".to_owned(),
        status_bg: "#1f232b".to_owned(),
        ..ThemeTokens::default()
    };
    frame.rebuild(&ws, &theme_same_gutter, &mut atlas, 800, 600);
    let bg_rgba = RgbaColor::rgb(0x16, 0x18, 0x1d).to_f32_array();
    let bg_quads = frame
        .bg_instances
        .as_chunks::<QUAD_STRIDE_FLOATS>()
        .0
        .iter()
        .filter(|q| q[4..8] == bg_rgba)
        .count();
    assert_eq!(
        bg_quads, 0,
        "expected zero redundant gutter quads matching canvas bg on cursor line, got {bg_quads}"
    );
}

#[test]
fn gutter_text_cols_and_display_col_handle_tabs_utf8_and_crlf() {
    assert_eq!(RenderFrame::gutter_cols_for_line_count(20, 9), 3);
    assert_eq!(RenderFrame::text_cols_for_line_count(20, 9), 17);
    assert_eq!(RenderFrame::gutter_cols_for_line_count(20, 10), 4);
    assert_eq!(RenderFrame::text_cols_for_line_count(20, 10), 16);
    assert_eq!(RenderFrame::gutter_cols_for_line_count(7, 1), 0);
    assert_eq!(RenderFrame::text_cols_for_line_count(7, 1), 7);

    let buf = Buffer::new(
        BufferId(1),
        Uri::parse("file:///tmp/cols.txt").unwrap(),
        "a\tb\r\né🦀x",
    );
    assert_eq!(cursor_line_and_display_col(&buf, 0), (0, 0));
    assert_eq!(cursor_line_and_display_col(&buf, 1), (0, 1));
    assert_eq!(cursor_line_and_display_col(&buf, 2), (0, 4));
    assert_eq!(cursor_line_and_display_col(&buf, 3), (0, 5));
    // Clamps to line content end (excluding \r\n)
    assert_eq!(cursor_line_and_display_col(&buf, 4), (0, 5));
    // Line 1: 'é' (2B), '🦀' (4B), 'x' (1B)
    let line1_start = 5;
    assert_eq!(cursor_line_and_display_col(&buf, line1_start), (1, 0));
    assert_eq!(cursor_line_and_display_col(&buf, line1_start + 2), (1, 1));
    assert_eq!(cursor_line_and_display_col(&buf, line1_start + 6), (1, 2));
    assert_eq!(cursor_line_and_display_col(&buf, line1_start + 7), (1, 3));
}

#[test]
fn render_frame_resolves_short_and_alpha_hex_theme_tokens() {
    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();

    // #RGB, #RGBA, #RRGGBB, and #RRGGBBAA must all resolve rather than falling back to dark defaults.
    let theme = ThemeTokens {
        background: "#fff".to_owned(),
        foreground: "#1234".to_owned(),
        selection: "#abc".to_owned(),
        cursor: "#ff000080".to_owned(),
        gutter_fg: "#456".to_owned(),
        gutter_bg: "#2468".to_owned(),
        line_highlight: "#eee".to_owned(),
        status_bg: "#369c".to_owned(),
        status_fg: "#112233".to_owned(),
        ..ThemeTokens::default()
    };

    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/short_hex.txt").unwrap();
    ws.open_buffer(uri, "abc", None, None).unwrap();

    let mut frame = RenderFrame::default();
    frame.rebuild(&ws, &theme, &mut atlas, 800, 600);

    assert_eq!(frame.default_bg_rgba, [1.0, 1.0, 1.0, 1.0]);
    assert!(
        (frame.default_fg_rgba[0] - (0x11 as f32 / 255.0)).abs() < 1e-6
            && (frame.default_fg_rgba[1] - (0x22 as f32 / 255.0)).abs() < 1e-6
            && (frame.default_fg_rgba[2] - (0x33 as f32 / 255.0)).abs() < 1e-6
            && (frame.default_fg_rgba[3] - (0x44 as f32 / 255.0)).abs() < 1e-6,
        "unexpected default_fg_rgba: {:?}",
        frame.default_fg_rgba
    );

    // Cursor overlay quad should carry #ff000080 (alpha = 0x80 / 255.0)
    assert!(frame.overlay_instances.len() >= QUAD_STRIDE_FLOATS);
    let cursor_rgba = &frame.overlay_instances[4..8];
    assert!(
        (cursor_rgba[0] - 1.0).abs() < 1e-6
            && cursor_rgba[1].abs() < 1e-6
            && cursor_rgba[2].abs() < 1e-6
            && (cursor_rgba[3] - (0x80 as f32 / 255.0)).abs() < 1e-6,
        "unexpected cursor overlay rgba: {cursor_rgba:?}"
    );
}

#[test]
fn recursive_split_layout_clips_panes_and_renders_independent_cursors_on_one_buffer() {
    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let theme = ResolvedTheme::default();

    // Nested split tree: Vertical (v1 | Horizontal (v2 / v3))
    let tree = SplitNode::Split {
        direction: SplitDirection::Vertical,
        ratio_milli: 500,
        first: Box::new(SplitNode::Leaf { view_id: ViewId(1) }),
        second: Box::new(SplitNode::Split {
            direction: SplitDirection::Horizontal,
            ratio_milli: 500,
            first: Box::new(SplitNode::Leaf { view_id: ViewId(2) }),
            second: Box::new(SplitNode::Leaf { view_id: ViewId(3) }),
        }),
    };
    let layout: SplitLayout = compute_split_layout(
        Some(&tree),
        RenderClipRect {
            x: 0.0,
            y: 0.0,
            w: 800.0,
            h: 576.0,
        },
        2.0,
    );
    assert_eq!(layout.panes.len(), 3);
    assert_eq!(layout.dividers.len(), 2);
    assert!(layout.panes[0].rect.x < layout.panes[1].rect.x);
    assert!(layout.panes[1].rect.y < layout.panes[2].rect.y);

    // Real workspace with two splits sharing one BufferId at different cursors and scroll offsets
    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/split.txt").unwrap();
    let text = (0..30)
        .map(|i| format!("line_{i:02}_content"))
        .collect::<Vec<_>>()
        .join("\n");
    let (buf_id, v1) = ws.open_buffer(uri, &text, None, None).unwrap();
    let v2 = ws.split_view(v1, SplitDirection::Vertical, None).unwrap();

    // v1 at line 0 col 2; v2 (active) scrolled to line 10 with cursor on line 12
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(v1)
            .set_selections(SelectionSet::single(Selection::cursor(2)))
            .record_undo(false)
            .build(),
    )
    .unwrap();
    let line12_start = ws.buffer(buf_id).unwrap().rope().line_to_byte(12);
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(v2)
            .set_selections(SelectionSet::single(Selection::cursor(line12_start + 5)))
            .viewport(Viewport {
                scroll_line: 10,
                scroll_col: 0,
                width_cols: 40,
                height_rows: 15,
                soft_wrap: false,
                ..Viewport::default()
            })
            .record_undo(false)
            .build(),
    )
    .unwrap();

    let mut frame = RenderFrame::default();
    let ctx = FrameContext {
        active_mode: "normal",
        ..FrameContext::default()
    };
    frame.rebuild_with_context(&ws, &theme, &ctx, &mut atlas, 800, 600);

    let pane_layers: Vec<_> = frame
        .layers
        .iter()
        .filter(|l| l.kind == LayerKind::Pane)
        .collect();
    assert_eq!(pane_layers.len(), 2);
    assert!(!pane_layers[0].is_active);
    assert!(pane_layers[1].is_active);
    assert!(pane_layers[0].clip_rect.x + pane_layers[0].clip_rect.w <= pane_layers[1].clip_rect.x);

    // Every glyph in each pane must fall inside that pane's clip_rect
    for layer in &pane_layers {
        let glyphs = &frame.glyph_instances
            [layer.glyph.start * GLYPH_STRIDE_FLOATS..(layer.glyph.start + layer.glyph.count) * GLYPH_STRIDE_FLOATS];
        for g in glyphs.as_chunks::<GLYPH_STRIDE_FLOATS>().0.iter() {
            assert!(
                g[0] >= layer.clip_rect.x - 1.0 && g[0] < layer.clip_rect.x + layer.clip_rect.w + 1.0,
                "glyph x={} outside pane {:?}",
                g[0],
                layer.clip_rect
            );
            assert!(
                g[1] >= layer.clip_rect.y - 1.0 && g[1] < layer.clip_rect.y + layer.clip_rect.h + 1.0,
                "glyph y={} outside pane {:?}",
                g[1],
                layer.clip_rect
            );
        }
        // Each pane emits its own cursor overlay quad inside its own clip_rect
        assert!(layer.overlay.count > 0);
        let ov = &frame.overlay_instances
            [layer.overlay.start * QUAD_STRIDE_FLOATS..(layer.overlay.start + layer.overlay.count) * QUAD_STRIDE_FLOATS];
        assert!(ov[0] >= layer.clip_rect.x && ov[0] < layer.clip_rect.x + layer.clip_rect.w);
    }

    // Status layer exists and carries split divider + status bar
    assert!(frame.layers.iter().any(|l| l.kind == LayerKind::Status));
    assert_ne!(
        pane_layers[0].overlay.start, pane_layers[1].overlay.start,
        "independent panes must have distinct overlay ranges"
    );
}

#[test]
fn visual_projection_soft_wrap_folds_virtual_lines_and_hit_test_round_trips() {
    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let theme = ResolvedTheme::default();

    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/wrap_fold.txt").unwrap();
    // Line 0 wraps across 2+ rows at narrow width, lines 1..=3 folded, line 4 normal
    let text = "0123456789abcdefghijklmnopqrstuvwxyz\nfold_start\nfolded_a\nfolded_b\nafter_fold";
    let (buf_id, v1) = ws.open_buffer(uri, text, None, None).unwrap();
    let v2 = ws.split_view(v1, SplitDirection::Vertical, None).unwrap();

    ws.view_mut(v1).unwrap().viewport.soft_wrap = true;
    ws.view_mut(v1).unwrap().add_fold(FoldRange {
        start_line: 1,
        end_line: 3,
        placeholder: None,
    });
    ws.view_mut(v1).unwrap().add_virtual_line(VirtualLine {
        after_logical_line: 1,
        text: "// virtual hint".to_owned(),
        style_token: Some("info".to_owned()),
    });

    let mut frame = RenderFrame::default();
    frame.rebuild_with_context(&ws, &theme, &FrameContext::default(), &mut atlas, 500, 300);

    // Hit test inside left pane (v1) on wrapped continuation row (row 1) -> logical_line 0, byte_col > 0
    let p1 = frame.pane_rect(v1).unwrap();
    let p2 = frame.pane_rect(v2).unwrap();
    let (text_cols_1, _) = frame.pane_text_dims(v1).unwrap();
    let gutter_px = (RenderFrame::gutter_cols_for_line_count(
        ((p1.w / atlas.cell_width).floor() as usize).max(1),
        5,
    ) as f32)
        * atlas.cell_width;

    let hit_wrap: HitTarget = frame
        .hit_test(
            &ws,
            p1.x + gutter_px + 2.0 * atlas.cell_width,
            p1.y + 1.5 * atlas.cell_height,
            atlas.cell_width,
            atlas.cell_height,
        )
        .unwrap();
    assert_eq!(hit_wrap.view_id, v1);
    assert_eq!(hit_wrap.logical_line, 0);
    assert_eq!(hit_wrap.byte_col, text_cols_1 + 2);

    // Hit test inside right pane (v2) routes to v2
    let hit_right = frame
        .hit_test(
            &ws,
            p2.x + gutter_px + 3.0 * atlas.cell_width,
            p2.y + 0.5 * atlas.cell_height,
            atlas.cell_width,
            atlas.cell_height,
        )
        .unwrap();
    assert_eq!(hit_right.view_id, v2);
    assert_eq!(hit_right.logical_line, 0);
    assert_eq!(hit_right.byte_col, 3);

    // Verify fold summary and virtual line text rendered in v1 glyphs
    assert!(ws.buffer(buf_id).is_some());
    assert!(!frame.glyph_instances.is_empty());
    // Ensure v1's logical_to_visual matches hit_wrap round-trip
    let buf = ws.buffer(buf_id).unwrap();
    let mut proj_view = ws.view(v1).unwrap().clone();
    let (tc, tr) = frame.pane_text_dims(v1).unwrap();
    proj_view.viewport.width_cols = tc;
    proj_view.viewport.height_rows = tr;
    let proj = proj_view.project_viewport(buf);
    assert!(proj.rows.iter().any(|r| r.is_folded_summary && r.folded_line_count == 2));
    assert!(proj.rows.iter().any(|r| r.virtual_line.is_some()));
    assert_eq!(
        proj.logical_to_visual(buf, hit_wrap.logical_line, hit_wrap.byte_col),
        Some((1, 2))
    );
}

#[test]
fn viewport_syntax_highlights_and_anchored_decorations_emit_theme_colors() {
    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();

    let mut syntax = BTreeMap::new();
    syntax.insert("keyword".to_owned(), "#ff00aa".to_owned());
    syntax.insert("string".to_owned(), "#00ff88".to_owned());
    syntax.insert("number".to_owned(), "#33aaff".to_owned());
    let mut diagnostics = BTreeMap::new();
    diagnostics.insert("error".to_owned(), "#ff3344".to_owned());
    let theme = ResolvedTheme::from_tokens(&ThemeTokens {
        name: "syntax-test".to_owned(),
        appearance: ThemeAppearance::Dark,
        background: "#101216".to_owned(),
        foreground: "#dddddd".to_owned(),
        syntax,
        diagnostics,
        ..ThemeTokens::default()
    })
    .unwrap();

    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/demo.rs").unwrap();
    // 20 lines; number literal 999 only appears on offscreen line 18 (outside 5-row viewport)
    let mut lines = vec!["fn alpha() { let msg = \"hi\"; }".to_owned()];
    for i in 1..20 {
        if i == 18 {
            lines.push("fn offscreen_18() -> i32 { 999 }".to_owned());
        } else {
            lines.push(format!("fn offscreen_{i}() {{ let s = \"off\"; }}"));
        }
    }
    let src = lines.join("\n");
    let (buf_id, view_id) = ws
        .open_buffer(uri, &src, None, Some(SyntaxLanguage::Rust))
        .unwrap();

    // Add an anchored diagnostic + search decoration on line 0
    let msg_start = src.find("msg").unwrap();
    let hi_start = src.find("\"hi\"").unwrap();
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .add_decoration(Decoration {
                id: DecorationId(1),
                namespace: "lsp".to_owned(),
                kind: DecorationKind::Diagnostic,
                start_byte: msg_start,
                end_byte: msg_start + 3,
                start_bias: MappingBias::Left,
                end_bias: MappingBias::Right,
                label: Some("unused".to_owned()),
                style_token: Some("error".to_owned()),
            })
            .add_decoration(Decoration {
                id: DecorationId(2),
                namespace: "search".to_owned(),
                kind: DecorationKind::Search,
                start_byte: hi_start,
                end_byte: hi_start + 4,
                start_bias: MappingBias::Left,
                end_bias: MappingBias::Right,
                label: None,
                style_token: None,
            })
            .record_undo(false)
            .build(),
    )
    .unwrap();

    let mut frame = RenderFrame::default();
    // Small height: only ~4 text rows visible
    frame.rebuild_with_context(&ws, &theme, &FrameContext::default(), &mut atlas, 600, 120);

    let kw_rgba = RgbaColor::rgb(0xff, 0x00, 0xaa).to_f32_array();
    let str_rgba = RgbaColor::rgb(0x00, 0xff, 0x88).to_f32_array();
    let num_rgba = RgbaColor::rgb(0x33, 0xaa, 0xff).to_f32_array();
    let err_rgba = RgbaColor::rgb(0xff, 0x33, 0x44).to_f32_array();

    let has_kw = frame
        .glyph_instances
        .as_chunks::<GLYPH_STRIDE_FLOATS>()
        .0
        .iter()
        .any(|g| (g[8] - kw_rgba[0]).abs() < 1e-4 && (g[9] - kw_rgba[1]).abs() < 1e-4 && (g[10] - kw_rgba[2]).abs() < 1e-4);
    let has_str = frame
        .glyph_instances
        .as_chunks::<GLYPH_STRIDE_FLOATS>()
        .0
        .iter()
        .any(|g| (g[8] - str_rgba[0]).abs() < 1e-4 && (g[9] - str_rgba[1]).abs() < 1e-4 && (g[10] - str_rgba[2]).abs() < 1e-4);
    let has_offscreen_num = frame
        .glyph_instances
        .as_chunks::<GLYPH_STRIDE_FLOATS>()
        .0
        .iter()
        .any(|g| (g[8] - num_rgba[0]).abs() < 1e-4 && (g[9] - num_rgba[1]).abs() < 1e-4 && (g[10] - num_rgba[2]).abs() < 1e-4);
    assert!(has_kw, "expected keyword syntax glyph color");
    assert!(has_str, "expected string syntax glyph color");
    assert!(!has_offscreen_num, "offscreen line 18 syntax color must not be emitted");
    assert!(frame.row_texts.iter().all(|r| !r.contains("offscreen_18")));

    // Diagnostic underline primitive emitted with error color
    let has_diag_prim = frame
        .primitive_instances
        .as_chunks::<PRIMITIVE_STRIDE_FLOATS>()
        .0
        .iter()
        .any(|p| (p[4] - err_rgba[0]).abs() < 1e-4 && (p[5] - err_rgba[1]).abs() < 1e-4 && (p[6] - err_rgba[2]).abs() < 1e-4);
    assert!(has_diag_prim, "expected diagnostic underline primitive");

    // Insert 2 spaces at byte 0: anchored diagnostic shifts forward and remains rendered
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .replace(0, 0, "  ")
            .build(),
    )
    .unwrap();
    let shifted_diag = &ws.buffer(buf_id).unwrap().decorations()[0];
    assert_eq!(shifted_diag.start_byte, msg_start + 2);
    frame.rebuild_with_context(&ws, &theme, &FrameContext::default(), &mut atlas, 600, 120);
    assert!(
        frame
            .primitive_instances
            .as_chunks::<PRIMITIVE_STRIDE_FLOATS>()
            .0
            .iter()
            .any(|p| (p[4] - err_rgba[0]).abs() < 1e-4)
    );
}

#[test]
fn render_frame_packs_command_line_picker_overlay_and_status_bar() {
    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let theme = ResolvedTheme::default();

    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/app.rs").unwrap();
    let (buf_id, view_id) = ws.open_buffer(uri, "fn main() {}", None, None).unwrap();
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .replace(0, 0, "// ")
            .build(),
    )
    .unwrap();

    let mut frame = RenderFrame::default();

    // 1. CommandLine overlay (`:` prompt) + status bar reflects mode, filename, dirty `[+]`, and message
    let cmd_overlay = OverlaySpec {
        id: "mode_vim.cmdline".to_owned(),
        kind: OverlayKind::CommandLine,
        title: "Command".to_owned(),
        prompt: ":".to_owned(),
        input: "vsp lib.rs".to_owned(),
        items: Vec::new(),
        selected_index: 0,
        captures_focus: true,
    };
    let cmd_ctx = FrameContext {
        active_mode: "command",
        pending_operator: None,
        status_message: Some("Ready"),
        active_overlay: Some(&cmd_overlay),
        read_only: false,
        workspace_root: None,
        ..FrameContext::default()
    };
    frame.rebuild_with_context(&ws, &theme, &cmd_ctx, &mut atlas, 800, 600);
    assert!(frame.status_text().contains("COMMAND"));
    assert!(frame.status_text().contains("app.rs"));
    assert!(frame.status_text().contains("[+]"));
    assert!(frame.status_text().contains("Ln 1, Col 4"));
    let cmd_layer = frame
        .layers
        .iter()
        .find(|l| l.kind == LayerKind::Overlay)
        .expect("expected CommandLine overlay layer");
    assert!(!cmd_layer.has_blend, "CommandLine must not set has_blend");
    assert!(cmd_layer.bg.count > 0);
    assert!(cmd_layer.glyph.count > 0);
    assert!(cmd_layer.overlay.count > 0);

    // Long URI + status message must still preserve right-aligned cursor Ln/Col
    let long_ctx = FrameContext {
        active_mode: "normal",
        pending_operator: None,
        status_message: Some("a very long transient status message that exceeds the viewport"),
        active_overlay: None,
        read_only: false,
        workspace_root: None,
        ..FrameContext::default()
    };
    frame.rebuild_with_context(&ws, &theme, &long_ctx, &mut atlas, 400, 300);
    assert!(frame.status_text().contains("Ln 1, Col 4"));

    // 2. Picker overlay with items and selected index
    let picker_overlay = OverlaySpec {
        id: "picker.overlay".to_owned(),
        kind: OverlayKind::Picker,
        title: "Picker (Files)".to_owned(),
        prompt: "files> ".to_owned(),
        input: "lib".to_owned(),
        items: vec![
            OverlayItem {
                id: "1".to_owned(),
                label: "src/main.rs".to_owned(),
                detail: Some("120 B".to_owned()),
            },
            OverlayItem {
                id: "2".to_owned(),
                label: "src/lib.rs".to_owned(),
                detail: Some("420 B".to_owned()),
            },
        ],
        selected_index: 1,
        captures_focus: true,
    };
    let picker_ctx = FrameContext {
        active_mode: "normal",
        pending_operator: Some("d"),
        status_message: None,
        active_overlay: Some(&picker_overlay),
        read_only: false,
        workspace_root: None,
        ..FrameContext::default()
    };
    frame.rebuild_with_context(&ws, &theme, &picker_ctx, &mut atlas, 800, 600);
    let picker_layer = frame
        .layers
        .iter()
        .find(|l| l.kind == LayerKind::Overlay)
        .expect("expected Picker overlay layer");
    assert!(picker_layer.has_blend, "Picker floating overlay must set has_blend");
    assert!(picker_layer.bg.count >= 2, "expected modal bg + selected row bg");
    assert!(picker_layer.primitive.count >= 1, "expected rounded border primitive");
    assert!(picker_layer.glyph.count > 10, "expected title + prompt + candidate glyphs");
    assert!(picker_layer.overlay.count > 0, "expected input cursor");
}

#[test]
fn folded_summary_end_of_line_cursor_placed_before_fold_badge() {
    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let theme = ResolvedTheme::default();

    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/folded_eol.rs").unwrap();
    let (buf_id, view_id) = ws.open_buffer(uri, "abc\ndef\nghi\n", None, None).unwrap();

    // Fold lines 0..=2 (line 0 is summary row with 2 folded lines) and place cursor at byte 3 (end of "abc").
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .set_selections(SelectionSet::single(Selection::cursor(3)))
            .build(),
    )
    .unwrap();
    ws.view_mut(view_id).unwrap().add_fold(FoldRange {
        start_line: 0,
        end_line: 2,
        placeholder: None,
    });

    let mut frame = RenderFrame::default();
    let ctx = FrameContext {
        active_mode: "insert",
        pending_operator: None,
        status_message: None,
        active_overlay: None,
        read_only: false,
        workspace_root: None,
        ..FrameContext::default()
    };
    frame.rebuild_with_context(&ws, &theme, &ctx, &mut atlas, 800, 600);

    assert!(frame.row_texts[0].starts_with("abc … [2 folded]"));
    assert_eq!(frame.cursor_visual_row, Some(0));
    assert_eq!(frame.cursor_visual_col, Some(frame.gutter_cols + 3));
}

#[test]
fn rebuild_with_context_clears_frame_when_all_retries_exhausted() {
    let primary = load_primary_font();
    // Large font size so each glyph consumes ~200x280 px in the 2048x2048 max atlas.
    let mut atlas = GlyphAtlas::new(&primary, None, 220.0, 1.25, 1.0).unwrap();
    let theme = ResolvedTheme::default();

    // Populate enough distinct non-ASCII glyphs in the visible viewport so every rebuild pass
    // overflows the 2048x2048 atlas and triggers reset_atlas on all 3 attempts.
    let distinct_chars: String = (0x00C0_u32..=0x01FF_u32)
        .filter_map(char::from_u32)
        .collect();
    let text = distinct_chars
        .chars()
        .collect::<Vec<_>>()
        .chunks(32)
        .map(|chunk| chunk.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");

    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/overflow_atlas.txt").unwrap();
    ws.open_buffer(uri, &text, None, None).unwrap();

    let mut frame = RenderFrame::default();
    let ctx = FrameContext::default();
    frame.rebuild_with_context(&ws, &theme, &ctx, &mut atlas, 12_000, 6_000);

    assert!(frame.layers.is_empty());
    assert!(frame.bg_instances.is_empty());
    assert!(frame.glyph_instances.is_empty());
    assert!(frame.primitive_instances.is_empty());
    assert!(frame.overlay_instances.is_empty());
    assert!(frame.row_texts.is_empty());
}

#[test]
fn status_line_shows_tab_indicator_only_when_multiple_tabs_exist() {
    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let theme = ResolvedTheme::default();

    let mut ws = Workspace::new();
    let uri1 = Uri::parse("file:///tmp/tab1.rs").unwrap();
    ws.open_buffer(uri1, "fn one() {}", None, None).unwrap();

    let mut frame = RenderFrame::default();
    let ctx = FrameContext {
        active_mode: "normal",
        ..FrameContext::default()
    };

    // Single tab: no [Tab N/M] indicator
    frame.rebuild_with_context(&ws, &theme, &ctx, &mut atlas, 800, 600);
    assert!(!frame.status_text().contains("[Tab "));

    // Multiple tabs: displays [Tab N/M] for active tab
    ws.tab_new(None).unwrap();
    ws.tab_new(None).unwrap();
    frame.rebuild_with_context(&ws, &theme, &ctx, &mut atlas, 800, 600);
    assert!(
        frame.status_text().contains("[Tab 3/3]"),
        "expected [Tab 3/3] in status: {}",
        frame.status_text()
    );

    ws.tab_focus(1).unwrap();
    frame.rebuild_with_context(&ws, &theme, &ctx, &mut atlas, 800, 600);
    assert!(
        frame.status_text().contains("[Tab 2/3]"),
        "expected [Tab 2/3] in status: {}",
        frame.status_text()
    );
}

#[test]
fn replace_mode_renders_underline_cursor_and_replace_status_badge() {
    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let theme = ResolvedTheme::default();

    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/replace.txt").unwrap();
    ws.open_buffer(uri, "hello\nworld", None, None).unwrap();

    let mut normal_frame = RenderFrame::default();
    let normal_ctx = FrameContext {
        active_mode: "normal",
        ..FrameContext::default()
    };
    normal_frame.rebuild_with_context(&ws, &theme, &normal_ctx, &mut atlas, 800, 600);

    let mut replace_frame = RenderFrame::default();
    let replace_ctx = FrameContext {
        active_mode: "replace",
        ..FrameContext::default()
    };
    replace_frame.rebuild_with_context(&ws, &theme, &replace_ctx, &mut atlas, 800, 600);

    assert!(
        replace_frame.status_text().starts_with(" REPLACE "),
        "expected REPLACE badge, got {:?}",
        replace_frame.status_text()
    );

    let normal_pane = normal_frame
        .layers
        .iter()
        .find(|l| l.kind == LayerKind::Pane)
        .unwrap();
    let replace_pane = replace_frame
        .layers
        .iter()
        .find(|l| l.kind == LayerKind::Pane)
        .unwrap();

    // Block cursor emits 4 border quads in overlay_instances; underline cursor emits 1 bar quad.
    assert_eq!(normal_pane.overlay.count, 4);
    assert_eq!(replace_pane.overlay.count, 1);

    let ov = &replace_frame.overlay_instances[replace_pane.overlay.start * QUAD_STRIDE_FLOATS
        ..(replace_pane.overlay.start + 1) * QUAD_STRIDE_FLOATS];
    let cursor_h = ov[3];
    assert!(cursor_h > 0.0 && cursor_h < atlas.cell_height * 0.5);
    assert!(ov[1] > 0.0, "underline bar should sit near bottom of cell");
}

#[test]
fn visual_block_mode_renders_status_badge_and_multiline_selection_highlight() {
    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let theme = ResolvedTheme::default();

    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/vblock.rs").unwrap();
    let (buf_id, view_id) = ws
        .open_buffer(uri, "abcd\nefgh\nijkl", None, None)
        .unwrap();

    // Rectangular block across cols 1..=2 on lines 0..=2 (line 2 is primary with head at 'k' = byte 12)
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .set_selections(SelectionSet::from_vec(
                vec![
                    Selection::new(1, 3),
                    Selection::new(6, 8),
                    Selection::new(11, 12),
                ],
                2,
            ))
            .build(),
    )
    .unwrap();

    let mut frame = RenderFrame::default();
    let ctx = FrameContext {
        active_mode: "visual_block",
        ..FrameContext::default()
    };
    frame.rebuild_with_context(&ws, &theme, &ctx, &mut atlas, 800, 600);

    assert!(
        frame.status_text().starts_with(" V-BLOCK "),
        "expected ' V-BLOCK ' badge in status: {:?}",
        frame.status_text()
    );

    // Count bg_instances matching theme.selection color across the 3 lines:
    // line 0 has 2 cells (cols 1..3), line 1 has 2 cells (cols 1..3), line 2 has 1 cell (col 1; col 2 has cursor)
    let sel_rgba = theme.selection.to_f32_array();
    let sel_quad_count = frame
        .bg_instances
        .as_chunks::<QUAD_STRIDE_FLOATS>()
        .0
        .iter()
        .filter(|q| {
            (q[4] - sel_rgba[0]).abs() < 1e-4
                && (q[5] - sel_rgba[1]).abs() < 1e-4
                && (q[6] - sel_rgba[2]).abs() < 1e-4
        })
        .count();
    assert_eq!(sel_quad_count, 5, "expected 5 rectangular selection cell quads");

    // Only the primary cursor on line 2 should be emitted (4 edge quads for 1 Block cursor)
    assert_eq!(
        frame.overlay_instances.len(),
        4 * QUAD_STRIDE_FLOATS,
        "expected only 1 block cursor outline in visual_block mode"
    );
    assert_eq!(frame.cursor_visual_row, Some(2));
    assert_eq!(frame.cursor_visual_col, Some(frame.gutter_cols + 2));
}

#[test]
fn styled_bold_and_italic_fonts_shape_and_rasterize_distinct_glyphs() {
    let primary = load_primary_font();
    let bold = fs::read(font_path("JetBrainsMono-Bold.ttf")).expect("read JetBrainsMono-Bold.ttf");
    let italic =
        fs::read(font_path("JetBrainsMono-Italic.ttf")).expect("read JetBrainsMono-Italic.ttf");

    // Validation rejects invalid bold/italic bytes
    assert_eq!(
        GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0)
            .unwrap()
            .with_styled_fonts(Some(b"bad"), None)
            .err(),
        Some(RenderError::InvalidBoldFont)
    );
    assert_eq!(
        GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0)
            .unwrap()
            .with_styled_fonts(None, Some(b""))
            .err(),
        Some(RenderError::InvalidItalicFont)
    );

    // Fallback synthetic embolden/skew works without styled font bytes
    let mut synth_atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    assert!(!synth_atlas.has_bold_font());
    assert!(!synth_atlas.has_italic_font());
    let synth_g = synth_atlas.get_or_rasterize_glyph(GlyphKey {
        font_id: FONT_PRIMARY,
        glyph_id: synth_atlas.ascii_glyph_id(b'a'),
        bold: true,
        italic: true,
    });
    assert!(synth_g.width > 0 && synth_g.height > 0);

    // Real bold + italic fonts attach cleanly and shape syntax-styled rows
    let mut styled_atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0)
        .unwrap()
        .with_styled_fonts(Some(&bold), Some(&italic))
        .unwrap();
    assert!(styled_atlas.has_bold_font());
    assert!(styled_atlas.has_italic_font());

    let faces = ShapeFaces::new(&styled_atlas);
    let cells = vec![
        RenderCell {
            text: "f".to_owned(),
            fg: RgbaColor::rgb(0xFF, 0xFF, 0xFF),
            bg: RgbaColor::rgb(0x00, 0x00, 0x00),
            sp: RgbaColor::rgb(0xFF, 0xFF, 0xFF),
            bold: true,
            italic: false,
            underline: UnderlineStyle::None,
            strikethrough: false,
        },
        RenderCell {
            text: "a".to_owned(),
            fg: RgbaColor::rgb(0x88, 0x88, 0x88),
            bg: RgbaColor::rgb(0x00, 0x00, 0x00),
            sp: RgbaColor::rgb(0x88, 0x88, 0x88),
            bold: false,
            italic: true,
            underline: UnderlineStyle::None,
            strikethrough: false,
        },
    ];
    let mut out = Vec::new();
    let mut scratch = None;
    shape_row_cells(
        &cells,
        styled_atlas.cell_width,
        None,
        &styled_atlas,
        &faces,
        &mut scratch,
        &mut out,
    );
    assert_eq!(out.len(), 2);
    assert!(out[0].bold && !out[0].italic);
    assert!(!out[1].bold && out[1].italic);

    let reg_a = styled_atlas.get_or_rasterize_glyph(GlyphKey {
        font_id: FONT_PRIMARY,
        glyph_id: styled_atlas.ascii_glyph_id_styled(b'a', false, false),
        bold: false,
        italic: false,
    });
    let ital_a = styled_atlas.get_or_rasterize_glyph(GlyphKey {
        font_id: FONT_PRIMARY,
        glyph_id: out[1].glyph_id,
        bold: false,
        italic: true,
    });
    assert!(reg_a.width > 0 && ital_a.width > 0);
    assert_ne!(
        (reg_a.u0, reg_a.v0),
        (ital_a.u0, ital_a.v0),
        "italic glyph must occupy its own atlas entry"
    );

    // Rounded border primitive helper emits PRIM_ROUNDED_BORDER
    let mut prims = Vec::new();
    emit_rounded_border([10.0, 20.0, 120.0, 60.0], 4.0, 1.5, [1.0; 4], &mut prims);
    assert_eq!(prims.len(), PRIMITIVE_STRIDE_FLOATS);
    assert_eq!(prims[8], PRIM_ROUNDED_BORDER);
}

#[test]
fn format_display_path_and_statusline_use_workspace_relative_paths() {
    assert_eq!(
        format_display_path("file:///repo/src/main.rs", Some("file:///repo")),
        "src/main.rs"
    );
    assert_eq!(
        format_display_path("file:///repo/src/main.rs", Some("/repo/")),
        "src/main.rs"
    );
    assert_eq!(
        format_display_path("mem://scratch", Some("file:///repo")),
        "mem://scratch"
    );
    assert_eq!(
        format_display_path("file:///other/foo.rs", Some("file:///repo")),
        "/other/foo.rs"
    );

    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let theme = ResolvedTheme::default();
    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///workspace/crates/app/src/lib.rs").unwrap();
    ws.open_buffer(uri, "pub fn hi() {}", None, Some(SyntaxLanguage::Rust))
        .unwrap();

    let mut frame = RenderFrame::default();
    let ctx = FrameContext {
        active_mode: "normal",
        workspace_root: Some("file:///workspace"),
        ..FrameContext::default()
    };
    frame.rebuild_with_context(&ws, &theme, &ctx, &mut atlas, 900, 600);
    assert!(
        frame.status_text().contains("crates/app/src/lib.rs"),
        "expected relative path in statusline: {}",
        frame.status_text()
    );
    assert!(
        !frame.status_text().contains("file:///workspace"),
        "statusline should not show raw file:// workspace prefix: {}",
        frame.status_text()
    );
}

#[test]
fn ensure_view_cursor_visible_honors_scrolloff() {
    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/scrolloff.txt").unwrap();
    let content = (0..30)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (buf_id, view_id) = ws.open_buffer(uri, &content, None, None).unwrap();

    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .viewport(Viewport {
                scroll_line: 0,
                scroll_col: 0,
                width_cols: 40,
                height_rows: 10,
                soft_wrap: false,
                scrolloff: 3,
                relativenumber: false,
            })
            .record_undo(false)
            .build(),
    )
    .unwrap();

    // Cursor at line 7 (within bottom scrolloff=3 of 0..10) scrolls down to 1
    let line7 = ws.buffer(buf_id).unwrap().rope().line_to_byte(7);
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .set_selections(SelectionSet::single(Selection::cursor(line7)))
            .record_undo(false)
            .build(),
    )
    .unwrap();
    slimvim_render::frame::ensure_view_cursor_visible(&mut ws, view_id);
    assert_eq!(ws.view(view_id).unwrap().viewport.scroll_line, 1);

    // Cursor at line 29 (EOF) clamps scroll_line to total_lines - height = 20
    let line29 = ws.buffer(buf_id).unwrap().rope().line_to_byte(29);
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .set_selections(SelectionSet::single(Selection::cursor(line29)))
            .record_undo(false)
            .build(),
    )
    .unwrap();
    slimvim_render::frame::ensure_view_cursor_visible(&mut ws, view_id);
    assert_eq!(ws.view(view_id).unwrap().viewport.scroll_line, 20);

    // Moving cursor up to line 22 (within top scrolloff=3 of scroll=20) scrolls up to 19
    let line22 = ws.buffer(buf_id).unwrap().rope().line_to_byte(22);
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .set_selections(SelectionSet::single(Selection::cursor(line22)))
            .record_undo(false)
            .build(),
    )
    .unwrap();
    slimvim_render::frame::ensure_view_cursor_visible(&mut ws, view_id);
    assert_eq!(ws.view(view_id).unwrap().viewport.scroll_line, 19);
}

#[test]
fn push_gutter_cells_renders_relativenumber_with_absolute_cursor_line() {
    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let theme = ThemeTokens::default();
    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/rnu.txt").unwrap();
    let (buf_id, view_id) = ws
        .open_buffer(uri, "l0\nl1\nl2\nl3\nl4\nl5\n", None, None)
        .unwrap();

    // Cursor on logical line 2 (1-based line 3), relativenumber = true
    let line2 = ws.buffer(buf_id).unwrap().rope().line_to_byte(2);
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .set_selections(SelectionSet::single(Selection::cursor(line2)))
            .viewport(Viewport {
                scroll_line: 0,
                scroll_col: 0,
                width_cols: 40,
                height_rows: 10,
                soft_wrap: false,
                scrolloff: 0,
                relativenumber: true,
            })
            .record_undo(false)
            .build(),
    )
    .unwrap();

    let mut frame = RenderFrame::default();
    frame.rebuild(&ws, &theme, &mut atlas, 800, 600);
    let ch = atlas.cell_height;
    let cw = atlas.cell_width;
    let gutter_end_x = frame.gutter_cols as f32 * cw;

    let uv_for_digit = |digit: char, a: &mut GlyphAtlas| -> (f32, f32) {
        let gid = a.ascii_glyph_id(digit as u8);
        let entry = a.get_or_rasterize_glyph(slimvim_render::atlas::GlyphKey {
            font_id: slimvim_render::atlas::FONT_PRIMARY,
            glyph_id: gid,
            bold: false,
            italic: false,
        });
        (entry.u0, entry.v0)
    };

    let expected_row_digits = ['2', '1', '3', '1', '2', '3'];
    for (row_idx, expected_digit) in expected_row_digits.iter().enumerate() {
        let expected_uv = uv_for_digit(*expected_digit, &mut atlas);
        let row_y_min = row_idx as f32 * ch;
        let row_y_max = row_y_min + ch;
        let found = frame
            .glyph_instances
            .as_chunks::<12>()
            .0
            .iter()
            .any(|g| {
                g[0] < gutter_end_x
                    && g[1] >= row_y_min
                    && g[1] < row_y_max
                    && (g[4] - expected_uv.0).abs() < 1e-5
                    && (g[5] - expected_uv.1).abs() < 1e-5
            });
        assert!(
            found,
            "expected gutter digit '{expected_digit}' on row {row_idx}"
        );
    }
}

#[test]
fn render_options_control_relativenumber_nonumber_and_nocursorline() {
    let primary = load_primary_font();
    let mut atlas = GlyphAtlas::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let tokens = ThemeTokens {
        background: "#101010".to_owned(),
        gutter_bg: "#101010".to_owned(),
        line_highlight: "#2a2e38".to_owned(),
        ..ThemeTokens::default()
    };
    let theme = ResolvedTheme::from_tokens(&tokens).unwrap();

    let mut ws = Workspace::new();
    let uri = Uri::parse("file:///tmp/render_opts.txt").unwrap();
    let (buf_id, view_id) = ws
        .open_buffer(uri, "alpha\nbeta\ngamma\ndelta\n", None, None)
        .unwrap();
    // Put cursor on line 1 ("beta", byte offset 6)
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .set_selections(SelectionSet::single(Selection::cursor(6)))
            .build(),
    )
    .unwrap();

    let mut frame = RenderFrame::default();
    let hl_rgba = theme.line_highlight.to_f32_array();

    // Default options: number=true, relativenumber=false, cursorline=true
    frame.rebuild_with_context(&ws, &theme, &FrameContext::default(), &mut atlas, 800, 600);
    assert!(frame.gutter_cols > 0);
    assert_eq!(
        frame.gutter_texts.get(0..4),
        Some(&[" 1 ".to_owned(), " 2 ".to_owned(), " 3 ".to_owned(), " 4 ".to_owned()][..])
    );
    assert!(
        frame
            .bg_instances
            .as_chunks::<QUAD_STRIDE_FLOATS>()
            .0
            .iter()
            .any(|q| q[4..8] == hl_rgba),
        "default cursorline=true must emit line_highlight quad"
    );

    // Hybrid relativenumber: number=true, relativenumber=true -> cursor line shows 2, neighbors show 1, 1, 2
    let rnu_hybrid_ctx = FrameContext {
        options: RenderOptions {
            number: true,
            relativenumber: true,
            cursorline: true,
        },
        ..FrameContext::default()
    };
    frame.rebuild_with_context(&ws, &theme, &rnu_hybrid_ctx, &mut atlas, 800, 600);
    assert!(frame.gutter_cols > 0);
    assert_eq!(
        frame.gutter_texts.get(0..4),
        Some(&[" 1 ".to_owned(), " 2 ".to_owned(), " 1 ".to_owned(), " 2 ".to_owned()][..])
    );

    // Pure relativenumber: number=false, relativenumber=true -> cursor line shows 0
    let rnu_only_ctx = FrameContext {
        options: RenderOptions {
            number: false,
            relativenumber: true,
            cursorline: true,
        },
        ..FrameContext::default()
    };
    frame.rebuild_with_context(&ws, &theme, &rnu_only_ctx, &mut atlas, 800, 600);
    assert!(frame.gutter_cols > 0);
    assert_eq!(
        frame.gutter_texts.get(0..4),
        Some(&[" 1 ".to_owned(), " 0 ".to_owned(), " 1 ".to_owned(), " 2 ".to_owned()][..])
    );

    // nonumber + norelativenumber + nocursorline -> gutter_cols=0, no line_highlight quad
    let off_ctx = FrameContext {
        options: RenderOptions {
            number: false,
            relativenumber: false,
            cursorline: false,
        },
        ..FrameContext::default()
    };
    frame.rebuild_with_context(&ws, &theme, &off_ctx, &mut atlas, 800, 600);
    assert_eq!(frame.gutter_cols, 0);
    assert_eq!(frame.cursor_visual_col, Some(0));
    assert!(
        !frame
            .bg_instances
            .as_chunks::<QUAD_STRIDE_FLOATS>()
            .0
            .iter()
            .any(|q| q[4..8] == hl_rgba),
        "cursorline=false must not emit line_highlight quad"
    );
}
