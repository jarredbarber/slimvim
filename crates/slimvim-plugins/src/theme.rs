use slimvim_protocol::{ThemeAppearance, ThemeTokens};
use std::collections::BTreeMap;

pub use slimvim_protocol::{RgbaColor, ThemeError};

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
            background: RgbaColor::parse_hex_token("background", &tokens.background)
                .unwrap_or(RgbaColor::rgb(0x16, 0x18, 0x1d)),
            foreground: RgbaColor::parse_hex_token("foreground", &tokens.foreground)
                .unwrap_or(RgbaColor::rgb(0xe4, 0xe7, 0xef)),
            selection: RgbaColor::parse_hex_token("selection", &tokens.selection)
                .unwrap_or(RgbaColor::rgb(0x2d, 0x3b, 0x59)),
            cursor: RgbaColor::parse_hex_token("cursor", &tokens.cursor)
                .unwrap_or(RgbaColor::rgb(0xf6, 0xc1, 0x77)),
            gutter_fg: RgbaColor::parse_hex_token("gutter_fg", &tokens.gutter_fg)
                .unwrap_or(RgbaColor::rgb(0x6e, 0x76, 0x81)),
            gutter_bg: RgbaColor::parse_hex_token("gutter_bg", &tokens.gutter_bg)
                .unwrap_or(RgbaColor::rgb(0x16, 0x18, 0x1d)),
            line_highlight: RgbaColor::parse_hex_token("line_highlight", &tokens.line_highlight)
                .unwrap_or(RgbaColor::rgb(0x1f, 0x23, 0x2b)),
            status_bg: RgbaColor::parse_hex_token("status_bg", &tokens.status_bg)
                .unwrap_or(RgbaColor::rgb(0x1f, 0x23, 0x2b)),
            status_fg: RgbaColor::parse_hex_token("status_fg", &tokens.status_fg)
                .unwrap_or(RgbaColor::rgb(0xc7, 0xcd, 0xd9)),
            syntax: BTreeMap::new(),
            diagnostics: BTreeMap::new(),
            tokens,
        }
    }
}

impl ResolvedTheme {
    pub fn from_tokens(tokens: &ThemeTokens) -> Result<Self, ThemeError> {
        let background = RgbaColor::parse_hex_token("background", &tokens.background)?;
        let foreground = RgbaColor::parse_hex_token("foreground", &tokens.foreground)?;
        let selection = RgbaColor::parse_hex_token("selection", &tokens.selection)?;
        let cursor = RgbaColor::parse_hex_token("cursor", &tokens.cursor)?;
        let gutter_fg = RgbaColor::parse_hex_token("gutter_fg", &tokens.gutter_fg)?;
        let gutter_bg = RgbaColor::parse_hex_token("gutter_bg", &tokens.gutter_bg)?;
        let line_highlight = RgbaColor::parse_hex_token("line_highlight", &tokens.line_highlight)?;
        let status_bg = RgbaColor::parse_hex_token("status_bg", &tokens.status_bg)?;
        let status_fg = RgbaColor::parse_hex_token("status_fg", &tokens.status_fg)?;

        let mut syntax = BTreeMap::new();
        for (capture, hex) in &tokens.syntax {
            let key = capture.strip_prefix('@').unwrap_or(capture);
            let parsed = RgbaColor::parse_hex_token(&format!("syntax.{key}"), hex)?;
            syntax.insert(key.to_owned(), parsed);
        }

        let mut diagnostics = BTreeMap::new();
        for (severity, hex) in &tokens.diagnostics {
            let key = severity.to_ascii_lowercase();
            let parsed = RgbaColor::parse_hex_token(&format!("diagnostics.{key}"), hex)?;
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
