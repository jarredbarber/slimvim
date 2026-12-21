use serde::{Deserialize, Serialize};
use slimvim_protocol::{ThemeAppearance, ThemeTokens};
use std::collections::BTreeMap;
use thiserror::Error;

/// Errors produced when parsing or validating `ThemeTokens`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ThemeError {
    #[error("invalid hex color for token '{token}': '{value}'")]
    InvalidHexColor { token: String, value: String },
}

/// RGBA color value in 8-bit sRGB channels for `WebGL2View`, `wgpu`, and CSS vars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RgbaColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl RgbaColor {
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Parse `#RGB`, `#RGBA`, `#RRGGBB`, or `#RRGGBBAA` into an `RgbaColor`.
    pub fn parse_hex(raw: &str) -> Result<Self, ThemeError> {
        parse_hex_token("", raw)
    }

    #[must_use]
    pub const fn to_u8_array(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }

    #[must_use]
    pub fn to_f32_array(self) -> [f32; 4] {
        [
            f32::from(self.r) / 255.0,
            f32::from(self.g) / 255.0,
            f32::from(self.b) / 255.0,
            f32::from(self.a) / 255.0,
        ]
    }

    #[must_use]
    pub fn to_css_hex(self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }
}

fn parse_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn parse_hex_pair(hi: u8, lo: u8) -> Option<u8> {
    let h = parse_hex_nibble(hi)?;
    let l = parse_hex_nibble(lo)?;
    Some((h << 4) | l)
}

fn parse_hex_token(token: &str, raw: &str) -> Result<RgbaColor, ThemeError> {
    let err = || ThemeError::InvalidHexColor {
        token: token.to_owned(),
        value: raw.to_owned(),
    };

    let Some(hex) = raw.strip_prefix('#') else {
        return Err(err());
    };
    let bytes = hex.as_bytes();
    match bytes {
        [r, g, b] => {
            let r = parse_hex_nibble(*r).ok_or_else(err)? * 17;
            let g = parse_hex_nibble(*g).ok_or_else(err)? * 17;
            let b = parse_hex_nibble(*b).ok_or_else(err)? * 17;
            Ok(RgbaColor::rgb(r, g, b))
        }
        [r, g, b, a] => {
            let r = parse_hex_nibble(*r).ok_or_else(err)? * 17;
            let g = parse_hex_nibble(*g).ok_or_else(err)? * 17;
            let b = parse_hex_nibble(*b).ok_or_else(err)? * 17;
            let a = parse_hex_nibble(*a).ok_or_else(err)? * 17;
            Ok(RgbaColor::new(r, g, b, a))
        }
        [r1, r2, g1, g2, b1, b2] => {
            let r = parse_hex_pair(*r1, *r2).ok_or_else(err)?;
            let g = parse_hex_pair(*g1, *g2).ok_or_else(err)?;
            let b = parse_hex_pair(*b1, *b2).ok_or_else(err)?;
            Ok(RgbaColor::rgb(r, g, b))
        }
        [r1, r2, g1, g2, b1, b2, a1, a2] => {
            let r = parse_hex_pair(*r1, *r2).ok_or_else(err)?;
            let g = parse_hex_pair(*g1, *g2).ok_or_else(err)?;
            let b = parse_hex_pair(*b1, *b2).ok_or_else(err)?;
            let a = parse_hex_pair(*a1, *a2).ok_or_else(err)?;
            Ok(RgbaColor::new(r, g, b, a))
        }
        _ => Err(err()),
    }
}

/// Validated, pre-parsed semantic theme shared by `WebGL2View`, `wgpu`, and `DomTouchView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTheme {
    pub name: String,
    pub appearance: ThemeAppearance,
    pub background: RgbaColor,
    pub foreground: RgbaColor,
    pub selection: RgbaColor,
    pub cursor: RgbaColor,
    pub gutter_fg: RgbaColor,
    pub gutter_bg: RgbaColor,
    pub line_highlight: RgbaColor,
    pub status_bg: RgbaColor,
    pub status_fg: RgbaColor,
    syntax: BTreeMap<String, RgbaColor>,
    diagnostics: BTreeMap<String, RgbaColor>,
    tokens: ThemeTokens,
}

impl Default for ResolvedTheme {
    fn default() -> Self {
        let tokens = ThemeTokens::default();
        // ThemeTokens::default() uses valid hex literals; fallback constants avoid unwrap/expect.
        Self {
            name: tokens.name.clone(),
            appearance: tokens.appearance,
            background: parse_hex_token("background", &tokens.background)
                .unwrap_or(RgbaColor::rgb(0x16, 0x18, 0x1d)),
            foreground: parse_hex_token("foreground", &tokens.foreground)
                .unwrap_or(RgbaColor::rgb(0xe4, 0xe7, 0xef)),
            selection: parse_hex_token("selection", &tokens.selection)
                .unwrap_or(RgbaColor::rgb(0x2d, 0x3b, 0x59)),
            cursor: parse_hex_token("cursor", &tokens.cursor)
                .unwrap_or(RgbaColor::rgb(0xf6, 0xc1, 0x77)),
            gutter_fg: parse_hex_token("gutter_fg", &tokens.gutter_fg)
                .unwrap_or(RgbaColor::rgb(0x6e, 0x76, 0x81)),
            gutter_bg: parse_hex_token("gutter_bg", &tokens.gutter_bg)
                .unwrap_or(RgbaColor::rgb(0x16, 0x18, 0x1d)),
            line_highlight: parse_hex_token("line_highlight", &tokens.line_highlight)
                .unwrap_or(RgbaColor::rgb(0x1f, 0x23, 0x2b)),
            status_bg: parse_hex_token("status_bg", &tokens.status_bg)
                .unwrap_or(RgbaColor::rgb(0x1f, 0x23, 0x2b)),
            status_fg: parse_hex_token("status_fg", &tokens.status_fg)
                .unwrap_or(RgbaColor::rgb(0xc7, 0xcd, 0xd9)),
            syntax: BTreeMap::new(),
            diagnostics: BTreeMap::new(),
            tokens,
        }
    }
}

impl ResolvedTheme {
    pub fn from_tokens(tokens: &ThemeTokens) -> Result<Self, ThemeError> {
        let background = parse_hex_token("background", &tokens.background)?;
        let foreground = parse_hex_token("foreground", &tokens.foreground)?;
        let selection = parse_hex_token("selection", &tokens.selection)?;
        let cursor = parse_hex_token("cursor", &tokens.cursor)?;
        let gutter_fg = parse_hex_token("gutter_fg", &tokens.gutter_fg)?;
        let gutter_bg = parse_hex_token("gutter_bg", &tokens.gutter_bg)?;
        let line_highlight = parse_hex_token("line_highlight", &tokens.line_highlight)?;
        let status_bg = parse_hex_token("status_bg", &tokens.status_bg)?;
        let status_fg = parse_hex_token("status_fg", &tokens.status_fg)?;

        let mut syntax = BTreeMap::new();
        for (capture, hex) in &tokens.syntax {
            let key = capture.strip_prefix('@').unwrap_or(capture);
            let parsed = parse_hex_token(&format!("syntax.{key}"), hex)?;
            syntax.insert(key.to_owned(), parsed);
        }

        let mut diagnostics = BTreeMap::new();
        for (severity, hex) in &tokens.diagnostics {
            let key = severity.to_ascii_lowercase();
            let parsed = parse_hex_token(&format!("diagnostics.{key}"), hex)?;
            diagnostics.insert(key, parsed);
        }

        Ok(Self {
            name: tokens.name.clone(),
            appearance: tokens.appearance,
            background,
            foreground,
            selection,
            cursor,
            gutter_fg,
            gutter_bg,
            line_highlight,
            status_bg,
            status_fg,
            syntax,
            diagnostics,
            tokens: tokens.clone(),
        })
    }

    #[must_use]
    pub const fn tokens(&self) -> &ThemeTokens {
        &self.tokens
    }

    /// Resolve a Tree-sitter capture hierarchically (e.g., `keyword.control.rust` -> `keyword.control` -> `keyword`).
    #[must_use]
    pub fn try_syntax_color(&self, capture: &str) -> Option<RgbaColor> {
        let mut key = capture.strip_prefix('@').unwrap_or(capture);
        while !key.is_empty() {
            if let Some(&color) = self.syntax.get(key) {
                return Some(color);
            }
            let (parent, _) = key.rsplit_once('.')?;
            key = parent;
        }
        None
    }

    /// Resolve a Tree-sitter capture hierarchically, falling back to `foreground`.
    #[must_use]
    pub fn syntax_color(&self, capture: &str) -> RgbaColor {
        self.try_syntax_color(capture).unwrap_or(self.foreground)
    }

    #[must_use]
    pub fn try_diagnostic_color(&self, severity: &str) -> Option<RgbaColor> {
        let key = severity.to_ascii_lowercase();
        self.diagnostics.get(&key).copied().or_else(|| {
            if key == "warn" {
                self.diagnostics.get("warning").copied()
            } else {
                None
            }
        })
    }

    #[must_use]
    pub fn diagnostic_color(&self, severity: &str) -> RgbaColor {
        self.try_diagnostic_color(severity).unwrap_or(self.foreground)
    }

    /// Generate CSS custom properties consumed by `DomTouchView` and host UI chrome.
    #[must_use]
    pub fn to_css_vars(&self) -> BTreeMap<String, String> {
        let mut vars = BTreeMap::new();
        let appearance = match self.appearance {
            ThemeAppearance::Dark => "dark",
            ThemeAppearance::Light => "light",
        };
        vars.insert("--slimvim-appearance".to_owned(), appearance.to_owned());
        vars.insert("--slimvim-bg".to_owned(), self.background.to_css_hex());
        vars.insert("--slimvim-fg".to_owned(), self.foreground.to_css_hex());
        vars.insert("--slimvim-selection".to_owned(), self.selection.to_css_hex());
        vars.insert("--slimvim-cursor".to_owned(), self.cursor.to_css_hex());
        vars.insert("--slimvim-gutter-fg".to_owned(), self.gutter_fg.to_css_hex());
        vars.insert("--slimvim-gutter-bg".to_owned(), self.gutter_bg.to_css_hex());
        vars.insert(
            "--slimvim-line-highlight".to_owned(),
            self.line_highlight.to_css_hex(),
        );
        vars.insert("--slimvim-status-bg".to_owned(), self.status_bg.to_css_hex());
        vars.insert("--slimvim-status-fg".to_owned(), self.status_fg.to_css_hex());

        for (capture, color) in &self.syntax {
            let slug = capture.replace('.', "-");
            vars.insert(format!("--slimvim-syntax-{slug}"), color.to_css_hex());
        }
        for (severity, color) in &self.diagnostics {
            vars.insert(
                format!("--slimvim-diagnostic-{severity}"),
                color.to_css_hex(),
            );
        }
        vars
    }
}
