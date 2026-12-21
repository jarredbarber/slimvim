#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::fs;
use std::path::PathBuf;

use slimvim_core::{Selection, SelectionSet, Transaction, Workspace};
use slimvim_protocol::{ThemeTokens, Uri};
use slimvim_render::atlas::{
    FONT_NERD_SYMBOLS, FONT_PRIMARY, GlyphAtlas, GlyphKey, MIN_DPR, clamp_dpr,
};
use slimvim_render::frame::{
    GLYPH_STRIDE_FLOATS, QUAD_STRIDE_FLOATS, RenderFrame, parse_hex_rgb, rgb_to_rgba_f32,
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
    RenderCell {
        text: ch.to_string(),
        fg: 0xFFFFFF,
        bg: 0x000000,
        sp: 0xFFFFFF,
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
    shape_row_cells(&cells, cw, None, false, &atlas, &faces, &mut scratch, &mut fast_out);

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
                0xFFFFFF,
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
    shape_row_cells(&lig_cells, cw, None, false, &atlas, &faces, &mut scratch, &mut lig_out);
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
    shape_row_cells(&lig_cells, cw, Some(0), true, &atlas, &faces, &mut scratch, &mut split_out);
    assert_eq!(split_out.len(), 2);
    assert_eq!(split_out[0].glyph_id, unshaped_hyphen);
    assert_eq!(split_out[1].glyph_id, unshaped_gt);

    // Nerd Font fallback glyph resolves to FONT_NERD_SYMBOLS
    let nerd_cells = vec![plain_cell('\u{f121}')];
    let mut nerd_out = Vec::new();
    shape_row_cells(&nerd_cells, cw, None, false, &atlas, &faces, &mut scratch, &mut nerd_out);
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
    assert_eq!(parse_hex_rgb(&theme.background), Some(0x16181d));
    assert_eq!(rgb_to_rgba_f32(0x16181d)[3], 1.0);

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
