use std::collections::HashMap;
use std::sync::Arc;

use swash::FontRef;
use swash::scale::{Render, ScaleContext, Source, image::Content};
use swash::zeno::{Angle, Transform};

use crate::RenderError;

pub const FONT_PRIMARY: u8 = 0;
pub const FONT_NERD_SYMBOLS: u8 = 1;

const INITIAL_ATLAS_SIZE: u32 = 1024;
const MAX_ATLAS_SIZE: u32 = 2048;
const GLYPH_PADDING: u32 = 1;
const DEFAULT_FONT_SIZE_CSS: f32 = 14.0;
const DEFAULT_LINE_HEIGHT: f32 = 1.25;
pub const MIN_DPR: f32 = 0.25;

#[inline]
#[must_use]
pub fn clamp_dpr(dpr: f32) -> f32 {
    if dpr.is_finite() && dpr > 0.0 {
        dpr.max(MIN_DPR)
    } else {
        1.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    pub font_id: u8,
    pub glyph_id: u16,
    pub bold: bool,
    pub italic: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GlyphEntry {
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

/// CPU-side R8 glyph atlas populated from runtime font bytes.
pub struct GlyphAtlas {
    pub font_size_px: f32,
    pub nerd_font_size_px: f32,
    pub line_height: f32,
    pub cell_width: f32,
    pub cell_height: f32,
    pub baseline: f32,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub dirty: bool,
    pub needs_full_upload: bool,
    pub dirty_y_min: u32,
    pub dirty_y_max: u32,
    pub generation: u64,
    pen_x: u32,
    pen_y: u32,
    row_height: u32,
    entries: HashMap<GlyphKey, GlyphEntry>,
    scale_context: ScaleContext,
    primary_bytes: Arc<[u8]>,
    fallback_bytes: Option<Arc<[u8]>>,
    bold_bytes: Option<Arc<[u8]>>,
    italic_bytes: Option<Arc<[u8]>>,
    pub ascii_glyph_ids: [u16; 128],
    ascii_bold_glyph_ids: Option<[u16; 128]>,
    ascii_italic_glyph_ids: Option<[u16; 128]>,
}

fn build_ascii_glyph_ids(font: &FontRef<'_>) -> [u16; 128] {
    let mut ids = [0_u16; 128];
    for b in 0x20_u8..=0x7E_u8 {
        if let Some(slot) = ids.get_mut(b as usize) {
            *slot = font.charmap().map(b as char);
        }
    }
    ids
}

struct StyledFontData {
    bytes: Arc<[u8]>,
    ascii_glyph_ids: [u16; 128],
}

fn validate_optional_styled_font(
    font_bytes: Option<&[u8]>,
    err: RenderError,
) -> Result<Option<StyledFontData>, RenderError> {
    let Some(bytes) = font_bytes else {
        return Ok(None);
    };
    if bytes.is_empty() {
        return Err(err);
    }
    let font_ref = FontRef::from_index(bytes, 0).ok_or_else(|| err.clone())?;
    if rustybuzz::Face::from_slice(bytes, 0).is_none() {
        return Err(err);
    }
    Ok(Some(StyledFontData {
        bytes: Arc::<[u8]>::from(bytes),
        ascii_glyph_ids: build_ascii_glyph_ids(&font_ref),
    }))
}

impl GlyphAtlas {
    /// Construct a `GlyphAtlas` from runtime-supplied primary font bytes and optional
    /// fallback (e.g. Nerd Font Symbols) bytes.
    pub fn new(
        primary_font: &[u8],
        fallback_font: Option<&[u8]>,
        font_size_css: f32,
        line_height: f32,
        dpr: f32,
    ) -> Result<Self, RenderError> {
        if primary_font.is_empty() {
            return Err(RenderError::InvalidPrimaryFont);
        }
        let primary_ref =
            FontRef::from_index(primary_font, 0).ok_or(RenderError::InvalidPrimaryFont)?;
        if rustybuzz::Face::from_slice(primary_font, 0).is_none() {
            return Err(RenderError::InvalidPrimaryFont);
        }

        let fallback_arc = match fallback_font {
            Some(bytes) => {
                if bytes.is_empty()
                    || FontRef::from_index(bytes, 0).is_none()
                    || rustybuzz::Face::from_slice(bytes, 0).is_none()
                {
                    return Err(RenderError::InvalidFallbackFont);
                }
                Some(Arc::<[u8]>::from(bytes))
            }
            None => None,
        };

        let ascii_glyph_ids = build_ascii_glyph_ids(&primary_ref);

        let mut atlas = Self {
            font_size_px: 14.0,
            nerd_font_size_px: 14.0,
            line_height: 1.25,
            cell_width: 9.0,
            cell_height: 18.0,
            baseline: 14.0,
            width: INITIAL_ATLAS_SIZE,
            height: INITIAL_ATLAS_SIZE,
            pixels: vec![0_u8; (INITIAL_ATLAS_SIZE * INITIAL_ATLAS_SIZE) as usize],
            dirty: true,
            needs_full_upload: true,
            dirty_y_min: 0,
            dirty_y_max: INITIAL_ATLAS_SIZE,
            generation: 0,
            pen_x: GLYPH_PADDING,
            pen_y: GLYPH_PADDING,
            row_height: 0,
            entries: HashMap::new(),
            scale_context: ScaleContext::new(),
            primary_bytes: Arc::<[u8]>::from(primary_font),
            fallback_bytes: fallback_arc,
            bold_bytes: None,
            italic_bytes: None,
            ascii_glyph_ids,
            ascii_bold_glyph_ids: None,
            ascii_italic_glyph_ids: None,
        };
        atlas.set_metrics(font_size_css, line_height, dpr);
        Ok(atlas)
    }

    /// Attach optional bold and italic font faces using builder style.
    pub fn with_styled_fonts(
        mut self,
        bold_font: Option<&[u8]>,
        italic_font: Option<&[u8]>,
    ) -> Result<Self, RenderError> {
        self.set_styled_fonts(bold_font, italic_font)?;
        Ok(self)
    }

    /// Set or replace optional bold and italic font faces, resetting cached glyphs so
    /// subsequent shaping/rasterization uses the updated faces.
    pub fn set_styled_fonts(
        &mut self,
        bold_font: Option<&[u8]>,
        italic_font: Option<&[u8]>,
    ) -> Result<(), RenderError> {
        let bold_data = validate_optional_styled_font(bold_font, RenderError::InvalidBoldFont)?;
        let italic_data =
            validate_optional_styled_font(italic_font, RenderError::InvalidItalicFont)?;
        self.bold_bytes = bold_data.as_ref().map(|d| Arc::clone(&d.bytes));
        self.ascii_bold_glyph_ids = bold_data.map(|d| d.ascii_glyph_ids);
        self.italic_bytes = italic_data.as_ref().map(|d| Arc::clone(&d.bytes));
        self.ascii_italic_glyph_ids = italic_data.map(|d| d.ascii_glyph_ids);
        self.reset_atlas(INITIAL_ATLAS_SIZE);
        self.prerasterize_ascii_regular();
        Ok(())
    }

    #[inline]
    #[must_use]
    pub fn bold_bytes(&self) -> Option<Arc<[u8]>> {
        self.bold_bytes.as_ref().map(Arc::clone)
    }

    #[inline]
    #[must_use]
    pub fn italic_bytes(&self) -> Option<Arc<[u8]>> {
        self.italic_bytes.as_ref().map(Arc::clone)
    }

    #[inline]
    #[must_use]
    pub fn has_bold_font(&self) -> bool {
        self.bold_bytes.is_some()
    }

    #[inline]
    #[must_use]
    pub fn has_italic_font(&self) -> bool {
        self.italic_bytes.is_some()
    }

    #[inline]
    #[must_use]
    pub fn primary_bytes(&self) -> Arc<[u8]> {
        Arc::clone(&self.primary_bytes)
    }

    #[inline]
    #[must_use]
    pub fn fallback_bytes(&self) -> Option<Arc<[u8]>> {
        self.fallback_bytes.as_ref().map(Arc::clone)
    }

    #[inline]
    #[must_use]
    pub fn primary_font_ref(&self) -> Option<FontRef<'_>> {
        FontRef::from_index(&self.primary_bytes, 0)
    }

    #[inline]
    #[must_use]
    pub fn fallback_font_ref(&self) -> Option<FontRef<'_>> {
        self.fallback_bytes
            .as_deref()
            .and_then(|bytes| FontRef::from_index(bytes, 0))
    }

    #[inline]
    #[must_use]
    pub fn font_ref(&self, font_id: u8) -> Option<FontRef<'_>> {
        match font_id {
            FONT_NERD_SYMBOLS => self.fallback_font_ref(),
            _ => self.primary_font_ref(),
        }
    }

    #[inline]
    #[must_use]
    pub fn primary_face(&self) -> Option<rustybuzz::Face<'_>> {
        rustybuzz::Face::from_slice(&self.primary_bytes, 0)
    }

    #[inline]
    #[must_use]
    pub fn fallback_face(&self) -> Option<rustybuzz::Face<'_>> {
        self.fallback_bytes
            .as_deref()
            .and_then(|bytes| rustybuzz::Face::from_slice(bytes, 0))
    }

    #[inline]
    #[must_use]
    pub fn bold_face(&self) -> Option<rustybuzz::Face<'_>> {
        self.bold_bytes
            .as_deref()
            .and_then(|bytes| rustybuzz::Face::from_slice(bytes, 0))
    }

    #[inline]
    #[must_use]
    pub fn italic_face(&self) -> Option<rustybuzz::Face<'_>> {
        self.italic_bytes
            .as_deref()
            .and_then(|bytes| rustybuzz::Face::from_slice(bytes, 0))
    }

    #[inline]
    #[must_use]
    pub fn font_scale_px(&self, font_id: u8) -> f32 {
        match font_id {
            FONT_NERD_SYMBOLS => self.nerd_font_size_px,
            _ => self.font_size_px,
        }
    }

    #[inline]
    #[must_use]
    pub fn ascii_glyph_id(&self, byte: u8) -> u16 {
        self.ascii_glyph_ids.get(byte as usize).copied().unwrap_or(0)
    }

    #[inline]
    #[must_use]
    pub fn ascii_glyph_id_styled(&self, byte: u8, bold: bool, italic: bool) -> u16 {
        let table = match (bold, italic) {
            (true, true) => self
                .ascii_italic_glyph_ids
                .as_ref()
                .or(self.ascii_bold_glyph_ids.as_ref())
                .unwrap_or(&self.ascii_glyph_ids),
            (false, true) => self
                .ascii_italic_glyph_ids
                .as_ref()
                .unwrap_or(&self.ascii_glyph_ids),
            (true, false) => self
                .ascii_bold_glyph_ids
                .as_ref()
                .unwrap_or(&self.ascii_glyph_ids),
            (false, false) => &self.ascii_glyph_ids,
        };
        table.get(byte as usize).copied().unwrap_or(0)
    }

    /// Resolve which font slot should render `text` by checking charmaps in fallback order.
    #[must_use]
    pub fn resolve_font(&self, text: &str) -> u8 {
        let bytes = text.as_bytes();
        if bytes.len() == 1
            && let Some(&b) = bytes.first()
            && b < 128
        {
            if b == b' ' || b == 0 || self.ascii_glyph_id(b) != 0 {
                return FONT_PRIMARY;
            }
            return if self
                .fallback_font_ref()
                .is_some_and(|f| f.charmap().map(b as char) != 0)
            {
                FONT_NERD_SYMBOLS
            } else {
                FONT_PRIMARY
            };
        }

        let Some(ch) = text.chars().find(|c| *c != ' ' && *c != '\0') else {
            return FONT_PRIMARY;
        };
        let primary_hit = if (ch as u32) < 128 {
            self.ascii_glyph_id(ch as u8) != 0
        } else {
            self.primary_font_ref()
                .is_some_and(|f| f.charmap().map(ch) != 0)
        };
        if primary_hit {
            FONT_PRIMARY
        } else if self
            .fallback_font_ref()
            .is_some_and(|f| f.charmap().map(ch) != 0)
        {
            FONT_NERD_SYMBOLS
        } else {
            FONT_PRIMARY
        }
    }

    /// Map a single character to `(font_id, glyph_id)` using the fallback chain.
    #[must_use]
    pub fn resolve_char_glyph(&self, ch: char) -> (u8, u16) {
        if let Some(primary) = self.primary_font_ref() {
            let primary_gid = primary.charmap().map(ch);
            if primary_gid != 0 {
                return (FONT_PRIMARY, primary_gid);
            }
        }
        if let Some(fallback) = self.fallback_font_ref() {
            let nerd_gid = fallback.charmap().map(ch);
            if nerd_gid != 0 {
                return (FONT_NERD_SYMBOLS, nerd_gid);
            }
        }
        (FONT_PRIMARY, 0)
    }

    pub fn set_metrics(&mut self, font_size_css: f32, line_height: f32, dpr: f32) -> bool {
        let clamped_dpr = clamp_dpr(dpr);
        let safe_font_size = if font_size_css.is_finite() && font_size_css > 0.0 {
            font_size_css
        } else {
            DEFAULT_FONT_SIZE_CSS
        };
        let safe_line_height = if line_height.is_finite() && line_height > 0.0 {
            line_height
        } else {
            DEFAULT_LINE_HEIGHT
        };
        let raw_px = safe_font_size.max(6.0) * clamped_dpr;
        let px = if raw_px.is_finite() {
            raw_px.round().max(2.0)
        } else {
            DEFAULT_FONT_SIZE_CSS
        };
        let px = if px.is_finite() {
            px
        } else {
            DEFAULT_FONT_SIZE_CSS
        };
        let lh = safe_line_height.clamp(0.8, 3.0);
        if (self.font_size_px - px).abs() < 0.01
            && (self.line_height - lh).abs() < 0.001
            && !self.entries.is_empty()
        {
            return false;
        }
        self.font_size_px = px;
        self.line_height = lh;

        if let Some(font) = self.primary_font_ref() {
            let metrics = font.metrics(&[]).scale(px);
            let m_gid = font.charmap().map('M');
            let advance = font.glyph_metrics(&[]).scale(px).advance_width(m_gid);

            let raw_line_height = (metrics.ascent + metrics.descent + metrics.leading).max(px);
            self.cell_width = advance.max(px * 0.5).ceil();
            self.cell_height = (raw_line_height * lh).ceil();
            let extra = (self.cell_height - raw_line_height).max(0.0);
            self.baseline = (metrics.ascent + extra * 0.5).round();
        }

        self.nerd_font_size_px = if let Some(nerd_font) = self.fallback_font_ref() {
            let nerd_gid = nerd_font.charmap().map('\u{f121}');
            let nerd_adv = nerd_font.glyph_metrics(&[]).scale(px).advance_width(nerd_gid);
            if nerd_adv > self.cell_width && nerd_adv > 0.0 {
                (px * (self.cell_width / nerd_adv)).max(1.0)
            } else {
                px
            }
        } else {
            px
        };

        self.reset_atlas(INITIAL_ATLAS_SIZE);
        self.prerasterize_ascii_regular();
        true
    }

    fn prerasterize_ascii_regular(&mut self) {
        for code in 33_u8..=126_u8 {
            let gid = self.ascii_glyph_id(code);
            if gid != 0 {
                self.get_or_rasterize_glyph(GlyphKey {
                    font_id: FONT_PRIMARY,
                    glyph_id: gid,
                    bold: false,
                    italic: false,
                });
            }
        }
    }

    fn resolve_font_arc_and_synth(
        &self,
        font_id: u8,
        bold: bool,
        italic: bool,
    ) -> Option<(Arc<[u8]>, bool, bool)> {
        if font_id == FONT_NERD_SYMBOLS {
            return self
                .fallback_bytes
                .as_ref()
                .map(|bytes| (Arc::clone(bytes), bold, italic));
        }
        let resolved = match (bold, italic) {
            (false, false) => (Arc::clone(&self.primary_bytes), false, false),
            (true, false) => match self.bold_bytes.as_ref() {
                Some(bytes) => (Arc::clone(bytes), false, false),
                None => (Arc::clone(&self.primary_bytes), true, false),
            },
            (false, true) => match self.italic_bytes.as_ref() {
                Some(bytes) => (Arc::clone(bytes), false, false),
                None => (Arc::clone(&self.primary_bytes), false, true),
            },
            (true, true) => match (self.italic_bytes.as_ref(), self.bold_bytes.as_ref()) {
                (Some(bytes), _) => (Arc::clone(bytes), true, false),
                (None, Some(bytes)) => (Arc::clone(bytes), false, true),
                (None, None) => (Arc::clone(&self.primary_bytes), true, true),
            },
        };
        Some(resolved)
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = false;
        self.needs_full_upload = false;
        self.dirty_y_min = u32::MAX;
        self.dirty_y_max = 0;
    }

    #[inline]
    #[must_use]
    pub fn dirty_y_min(&self) -> u32 {
        if self.dirty {
            self.dirty_y_min.min(self.height)
        } else {
            0
        }
    }

    #[inline]
    #[must_use]
    pub fn dirty_y_max(&self) -> u32 {
        if self.dirty {
            self.dirty_y_max.min(self.height)
        } else {
            0
        }
    }

    fn reset_atlas(&mut self, size: u32) {
        self.width = size;
        self.height = size;
        self.pixels.clear();
        self.pixels.resize((size * size) as usize, 0);
        self.pen_x = GLYPH_PADDING;
        self.pen_y = GLYPH_PADDING;
        self.row_height = 0;
        self.entries.clear();
        self.dirty = true;
        self.needs_full_upload = true;
        self.dirty_y_min = 0;
        self.dirty_y_max = size;
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn get_or_rasterize_char(&mut self, ch: char) -> GlyphEntry {
        if ch == ' ' || ch == '\0' {
            return GlyphEntry::default();
        }
        let (font_id, glyph_id) = self.resolve_char_glyph(ch);
        self.get_or_rasterize_glyph(GlyphKey {
            font_id,
            glyph_id,
            bold: false,
            italic: false,
        })
    }

    pub fn get_or_rasterize_glyph(&mut self, key: GlyphKey) -> GlyphEntry {
        if let Some(&entry) = self.entries.get(&key) {
            return entry;
        }

        if key.glyph_id == 0 {
            let empty = GlyphEntry::default();
            self.entries.insert(key, empty);
            return empty;
        }

        let scale_px = self.font_scale_px(key.font_id);
        let image = {
            let Some((font_bytes, synth_bold, synth_italic)) =
                self.resolve_font_arc_and_synth(key.font_id, key.bold, key.italic)
            else {
                let empty = GlyphEntry::default();
                self.entries.insert(key, empty);
                return empty;
            };
            let Some(font) = FontRef::from_index(&font_bytes, 0) else {
                let empty = GlyphEntry::default();
                self.entries.insert(key, empty);
                return empty;
            };
            let mut scaler = self
                .scale_context
                .builder(font)
                .size(scale_px)
                .hint(!synth_italic)
                .build();

            let mut render = Render::new(&[Source::Outline]);
            if synth_bold {
                let strength = (scale_px * 0.04).clamp(0.4, 2.0);
                render.embolden(strength);
            }
            if synth_italic {
                render.transform(Some(Transform::skew(
                    Angle::from_degrees(14.0),
                    Angle::ZERO,
                )));
            }

            let Some(image) = render.render(&mut scaler, key.glyph_id) else {
                let empty = GlyphEntry::default();
                self.entries.insert(key, empty);
                return empty;
            };
            image
        };

        let gw = image.placement.width;
        let gh = image.placement.height;
        if gw == 0
            || gh == 0
            || image.content != Content::Mask
            || gw + GLYPH_PADDING * 2 > MAX_ATLAS_SIZE
            || gh + GLYPH_PADDING * 2 > MAX_ATLAS_SIZE
        {
            let empty = GlyphEntry::default();
            self.entries.insert(key, empty);
            return empty;
        }

        if self.pen_x + gw + GLYPH_PADDING > self.width {
            self.pen_x = GLYPH_PADDING;
            self.pen_y += self.row_height + GLYPH_PADDING;
            self.row_height = 0;
        }
        if self.pen_y + gh + GLYPH_PADDING > self.height {
            let next_size = if self.width < MAX_ATLAS_SIZE {
                (self.width * 2).min(MAX_ATLAS_SIZE)
            } else {
                MAX_ATLAS_SIZE
            };
            self.reset_atlas(next_size);
            if self.pen_x + gw + GLYPH_PADDING > self.width
                || self.pen_y + gh + GLYPH_PADDING > self.height
            {
                let empty = GlyphEntry::default();
                self.entries.insert(key, empty);
                return empty;
            }
        }

        let ax = self.pen_x;
        let ay = self.pen_y;
        let gw_usize = gw as usize;
        for row in 0..gh {
            let src_start = (row * gw) as usize;
            let src_end = src_start.saturating_add(gw_usize);
            let dst_start = ((ay + row) * self.width + ax) as usize;
            let dst_end = dst_start.saturating_add(gw_usize);
            if let (Some(src), Some(dst)) = (
                image.data.get(src_start..src_end),
                self.pixels.get_mut(dst_start..dst_end),
            ) {
                dst.copy_from_slice(src);
            }
        }

        self.pen_x += gw + GLYPH_PADDING;
        self.row_height = self.row_height.max(gh);
        let row_end = (ay + gh).min(self.height);
        if !self.dirty {
            self.dirty = true;
            self.dirty_y_min = ay;
            self.dirty_y_max = row_end;
        } else {
            self.dirty_y_min = self.dirty_y_min.min(ay);
            self.dirty_y_max = self.dirty_y_max.max(row_end);
        }

        let w_f = self.width as f32;
        let h_f = self.height as f32;
        let entry = GlyphEntry {
            u0: ax as f32 / w_f,
            v0: ay as f32 / h_f,
            u1: (ax + gw) as f32 / w_f,
            v1: (ay + gh) as f32 / h_f,
            left: image.placement.left,
            top: image.placement.top,
            width: gw,
            height: gh,
        };
        self.entries.insert(key, entry);
        entry
    }
}
