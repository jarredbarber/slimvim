use rustybuzz::UnicodeBuffer;
use slimvim_protocol::RgbaColor;

use crate::atlas::{FONT_PRIMARY, GlyphAtlas};
use crate::primitives::{UnderlineStyle, is_box_or_block};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapedPlacement {
    pub font_id: u8,
    pub glyph_id: u16,
    pub col: usize,
    pub x_px: f32,
    pub y_offset_px: f32,
    pub fg: RgbaColor,
    pub bold: bool,
    pub italic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderCell {
    pub text: String,
    pub fg: RgbaColor,
    pub bg: RgbaColor,
    pub sp: RgbaColor,
    pub bold: bool,
    pub italic: bool,
    pub underline: UnderlineStyle,
    pub strikethrough: bool,
}

impl RenderCell {
    #[must_use]
    pub fn blank(fg: RgbaColor, bg: RgbaColor) -> Self {
        Self {
            text: " ".to_owned(),
            fg,
            bg,
            sp: fg,
            bold: false,
            italic: false,
            underline: UnderlineStyle::None,
            strikethrough: false,
        }
    }
}

/// Borrowed `rustybuzz::Face` handles constructed once per frame from `GlyphAtlas`.
pub struct ShapeFaces<'a> {
    primary: Option<rustybuzz::Face<'a>>,
    primary_bold: Option<rustybuzz::Face<'a>>,
    primary_italic: Option<rustybuzz::Face<'a>>,
    fallback: Option<rustybuzz::Face<'a>>,
}

impl<'a> ShapeFaces<'a> {
    #[must_use]
    pub fn new(atlas: &'a GlyphAtlas) -> Self {
        Self {
            primary: atlas.primary_face(),
            primary_bold: atlas.bold_face(),
            primary_italic: atlas.italic_face(),
            fallback: atlas.fallback_face(),
        }
    }

    #[must_use]
    pub fn from_bytes(primary: &'a [u8], fallback: Option<&'a [u8]>) -> Self {
        Self {
            primary: rustybuzz::Face::from_slice(primary, 0),
            primary_bold: None,
            primary_italic: None,
            fallback: fallback.and_then(|bytes| rustybuzz::Face::from_slice(bytes, 0)),
        }
    }

    #[must_use]
    pub fn with_styled_bytes(mut self, bold: Option<&'a [u8]>, italic: Option<&'a [u8]>) -> Self {
        self.primary_bold = bold.and_then(|bytes| rustybuzz::Face::from_slice(bytes, 0));
        self.primary_italic = italic.and_then(|bytes| rustybuzz::Face::from_slice(bytes, 0));
        self
    }

    #[inline]
    #[must_use]
    pub fn face(&self, font_id: u8) -> Option<&rustybuzz::Face<'a>> {
        self.face_for_style(font_id, false, false)
    }

    #[inline]
    #[must_use]
    pub fn face_for_style(
        &self,
        font_id: u8,
        bold: bool,
        italic: bool,
    ) -> Option<&rustybuzz::Face<'a>> {
        match font_id {
            1 => self.fallback.as_ref().or(self.primary.as_ref()),
            _ => match (bold, italic) {
                (true, true) => self
                    .primary_italic
                    .as_ref()
                    .or(self.primary_bold.as_ref())
                    .or(self.primary.as_ref()),
                (false, true) => self.primary_italic.as_ref().or(self.primary.as_ref()),
                (true, false) => self.primary_bold.as_ref().or(self.primary.as_ref()),
                (false, false) => self.primary.as_ref(),
            },
        }
    }
}

#[inline]
fn is_non_text_cell(text: &str) -> bool {
    let Some(first) = text.chars().next() else {
        return true;
    };
    first == ' ' || first == '\0' || is_box_or_block(first)
}

/// Segments a slice of `RenderCell`s into contiguous attributed runs sharing
/// `(fg, bold, italic, font_id)` and split at `cursor_col`, whitespace, and
/// box/block primitives, then shapes each run via ASCII fast path or `rustybuzz`.
#[allow(clippy::too_many_arguments)]
pub fn shape_row_cells(
    cells: &[RenderCell],
    cw: f32,
    cursor_col: Option<usize>,
    atlas: &GlyphAtlas,
    faces: &ShapeFaces<'_>,
    scratch_buf: &mut Option<UnicodeBuffer>,
    out: &mut Vec<ShapedPlacement>,
) {
    let cols = cells.len();
    let mut col = 0;
    let mut run_text = String::new();
    let mut byte_to_col: Vec<(usize, usize)> = Vec::new();

    while let Some(cell) = cells.get(col) {
        if cell.text.is_empty() || is_non_text_cell(&cell.text) {
            col += 1;
            continue;
        }

        let run_fg = cell.fg;
        let run_bold = cell.bold;
        let run_italic = cell.italic;
        let run_font_id = atlas.resolve_font(&cell.text);
        let starts_at_cursor = cursor_col == Some(col);

        run_text.clear();
        byte_to_col.clear();

        while col < cols {
            let Some(c) = cells.get(col) else {
                break;
            };
            if c.text.is_empty() || is_non_text_cell(&c.text) {
                break;
            }
            let at_cursor = cursor_col == Some(col);
            if !starts_at_cursor && at_cursor {
                break;
            }
            if c.fg != run_fg || c.bold != run_bold || c.italic != run_italic {
                break;
            }
            let c_font = atlas.resolve_font(&c.text);
            if c_font != run_font_id {
                break;
            }

            byte_to_col.push((run_text.len(), col));
            run_text.push_str(&c.text);
            col += 1;

            if col < cols
                && cursor_col != Some(col)
                && cells.get(col).is_some_and(|next| next.text.is_empty())
            {
                col += 1;
            }

            if starts_at_cursor {
                break;
            }
        }

        if run_text.is_empty() {
            continue;
        }

        shape_run_into(
            atlas,
            faces,
            run_font_id,
            &run_text,
            &byte_to_col,
            cw,
            run_fg,
            run_bold,
            run_italic,
            scratch_buf,
            out,
        );
    }
}

#[inline]
fn is_ligature_candidate_byte(b: u8) -> bool {
    matches!(
        b,
        b'-' | b'='
            | b'>'
            | b'<'
            | b'!'
            | b':'
            | b'/'
            | b'*'
            | b'+'
            | b'~'
            | b'&'
            | b'|'
            | b'?'
            | b'#'
            | b'$'
            | b'@'
            | b'^'
            | b'%'
            | b'\\'
    )
}

#[inline]
fn can_use_ascii_fast_path(font_id: u8, run_text: &str, byte_to_col: &[(usize, usize)]) -> bool {
    if font_id != FONT_PRIMARY {
        return false;
    }
    let bytes = run_text.as_bytes();
    if bytes.is_empty() || byte_to_col.len() != bytes.len() {
        return false;
    }
    if bytes.len() == 1 {
        return bytes.first().is_some_and(|&b| (0x21..=0x7E).contains(&b));
    }
    bytes
        .iter()
        .all(|&b| (0x21..=0x7E).contains(&b) && !is_ligature_candidate_byte(b))
}

#[allow(clippy::too_many_arguments)]
fn shape_run_into(
    atlas: &GlyphAtlas,
    faces: &ShapeFaces<'_>,
    font_id: u8,
    run_text: &str,
    byte_to_col: &[(usize, usize)],
    cw: f32,
    fg: RgbaColor,
    bold: bool,
    italic: bool,
    scratch_buf: &mut Option<UnicodeBuffer>,
    out: &mut Vec<ShapedPlacement>,
) {
    if can_use_ascii_fast_path(font_id, run_text, byte_to_col) {
        for (&b, &(_, col)) in run_text.as_bytes().iter().zip(byte_to_col.iter()) {
            let glyph_id = atlas.ascii_glyph_id_styled(b, bold, italic);
            if glyph_id != 0 {
                out.push(ShapedPlacement {
                    font_id: FONT_PRIMARY,
                    glyph_id,
                    col,
                    x_px: col as f32 * cw,
                    y_offset_px: 0.0,
                    fg,
                    bold,
                    italic,
                });
            }
        }
        return;
    }

    shape_run_rustybuzz(
        atlas,
        faces,
        font_id,
        run_text,
        byte_to_col,
        cw,
        fg,
        bold,
        italic,
        scratch_buf,
        out,
    );
}

#[allow(clippy::too_many_arguments)]
fn shape_run_rustybuzz(
    atlas: &GlyphAtlas,
    faces: &ShapeFaces<'_>,
    font_id: u8,
    run_text: &str,
    byte_to_col: &[(usize, usize)],
    cw: f32,
    fg: RgbaColor,
    bold: bool,
    italic: bool,
    scratch_buf: &mut Option<UnicodeBuffer>,
    out: &mut Vec<ShapedPlacement>,
) {
    let Some(face) = faces.face_for_style(font_id, bold, italic) else {
        return;
    };
    let mut buf = scratch_buf.take().unwrap_or_default();
    buf.push_str(run_text);
    buf.guess_segment_properties();

    let glyph_buf = rustybuzz::shape(face, &[], buf);
    let units_per_em = face.units_per_em().max(1) as f32;
    let scale = atlas.font_scale_px(font_id) / units_per_em;

    let mut last_col: Option<usize> = None;
    let mut pen_x = 0.0_f32;

    for (info, pos) in glyph_buf
        .glyph_infos()
        .iter()
        .zip(glyph_buf.glyph_positions().iter())
    {
        let cluster = info.cluster as usize;
        let idx = byte_to_col
            .partition_point(|&(byte_off, _)| byte_off <= cluster)
            .saturating_sub(1);
        let col = byte_to_col.get(idx).map_or(0, |&(_, c)| c);

        if last_col != Some(col) {
            last_col = Some(col);
            pen_x = col as f32 * cw;
        }

        let x_offset_px = pos.x_offset as f32 * scale;
        let y_offset_px = pos.y_offset as f32 * scale;
        let x_advance_px = pos.x_advance as f32 * scale;

        let glyph_id = info.glyph_id as u16;
        if glyph_id != 0 || font_id != FONT_PRIMARY {
            out.push(ShapedPlacement {
                font_id,
                glyph_id,
                col,
                x_px: pen_x + x_offset_px,
                y_offset_px,
                fg,
                bold,
                italic,
            });
        }

        pen_x += x_advance_px;
    }

    *scratch_buf = Some(glyph_buf.clear());
}

#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn shape_run_rustybuzz_for_test(
    atlas: &GlyphAtlas,
    faces: &ShapeFaces<'_>,
    font_id: u8,
    run_text: &str,
    byte_to_col: &[(usize, usize)],
    cw: f32,
    fg: RgbaColor,
    bold: bool,
    italic: bool,
    scratch_buf: &mut Option<UnicodeBuffer>,
    out: &mut Vec<ShapedPlacement>,
) {
    shape_run_rustybuzz(
        atlas,
        faces,
        font_id,
        run_text,
        byte_to_col,
        cw,
        fg,
        bold,
        italic,
        scratch_buf,
        out,
    );
}
