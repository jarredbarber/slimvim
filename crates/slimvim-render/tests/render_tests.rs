#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::fs;
use std::path::PathBuf;

use slimvim_core::{Buffer, BufferId, Selection, SelectionSet, Transaction, Workspace};
use slimvim_protocol::{RgbaColor, ThemeTokens, Uri};
use slimvim_render::atlas::{
    FONT_NERD_SYMBOLS, FONT_PRIMARY, GlyphAtlas, GlyphKey, MIN_DPR, clamp_dpr,
};
use slimvim_render::frame::{
    GLYPH_STRIDE_FLOATS, QUAD_STRIDE_FLOATS, RenderFrame, cursor_line_and_display_col,
};
use slimvim_render::primitives::{
    PRIMITIVE_STRIDE_FLOATS, PrimitiveMetrics, UnderlineStyle, emit_box_or_block,
    emit_strikethrough, emit_underline, is_box_or_block,
};
use slimvim_render::shaper::{
    RenderCell, ShapeFaces, ShapedPlacement, shape_row_cells, shape_run_rustybuzz_for_test,
};
use slimvim_render::RenderError;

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
