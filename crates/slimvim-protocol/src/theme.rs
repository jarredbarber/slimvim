use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ThemeTokens;

/// Errors produced when parsing or validating hex theme color tokens.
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
        Self::parse_hex_token("", raw)
    }

    /// Parse `#RGB`, `#RGBA`, `#RRGGBB`, or `#RRGGBBAA` into an `RgbaColor`,
    /// attributing parse errors to `token`.
    pub fn parse_hex_token(token: &str, raw: &str) -> Result<Self, ThemeError> {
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
                Ok(Self::rgb(r, g, b))
            }
            [r, g, b, a] => {
                let r = parse_hex_nibble(*r).ok_or_else(err)? * 17;
                let g = parse_hex_nibble(*g).ok_or_else(err)? * 17;
                let b = parse_hex_nibble(*b).ok_or_else(err)? * 17;
                let a = parse_hex_nibble(*a).ok_or_else(err)? * 17;
                Ok(Self::new(r, g, b, a))
            }
            [r1, r2, g1, g2, b1, b2] => {
                let r = parse_hex_pair(*r1, *r2).ok_or_else(err)?;
                let g = parse_hex_pair(*g1, *g2).ok_or_else(err)?;
                let b = parse_hex_pair(*b1, *b2).ok_or_else(err)?;
                Ok(Self::rgb(r, g, b))
            }
            [r1, r2, g1, g2, b1, b2, a1, a2] => {
                let r = parse_hex_pair(*r1, *r2).ok_or_else(err)?;
                let g = parse_hex_pair(*g1, *g2).ok_or_else(err)?;
                let b = parse_hex_pair(*b1, *b2).ok_or_else(err)?;
                let a = parse_hex_pair(*a1, *a2).ok_or_else(err)?;
                Ok(Self::new(r, g, b, a))
            }
            _ => Err(err()),
        }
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

/// Validate all color tokens in `ThemeTokens` using canonical hex parsing.
pub fn validate_theme_tokens(tokens: &ThemeTokens) -> Result<(), ThemeError> {
    for (name, value) in [
        ("background", tokens.background.as_str()),
        ("foreground", tokens.foreground.as_str()),
        ("selection", tokens.selection.as_str()),
        ("cursor", tokens.cursor.as_str()),
        ("gutter_fg", tokens.gutter_fg.as_str()),
        ("gutter_bg", tokens.gutter_bg.as_str()),
        ("line_highlight", tokens.line_highlight.as_str()),
        ("status_bg", tokens.status_bg.as_str()),
        ("status_fg", tokens.status_fg.as_str()),
    ] {
        RgbaColor::parse_hex_token(name, value)?;
    }

    for (capture, hex) in &tokens.syntax {
        let key = capture.strip_prefix('@').unwrap_or(capture);
        RgbaColor::parse_hex_token(&format!("syntax.{key}"), hex)?;
    }

    for (severity, hex) in &tokens.diagnostics {
        let key = severity.to_ascii_lowercase();
        RgbaColor::parse_hex_token(&format!("diagnostics.{key}"), hex)?;
    }

    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_canonical_hex_formats_and_rejects_invalid() {
        assert_eq!(RgbaColor::parse_hex("#abc"), Ok(RgbaColor::rgb(0xaa, 0xbb, 0xcc)));
        assert_eq!(
            RgbaColor::parse_hex("#abc8"),
            Ok(RgbaColor::new(0xaa, 0xbb, 0xcc, 0x88))
        );
        assert_eq!(
            RgbaColor::parse_hex("#112233"),
            Ok(RgbaColor::rgb(0x11, 0x22, 0x33))
        );
        assert_eq!(
            RgbaColor::parse_hex("#11223380"),
            Ok(RgbaColor::new(0x11, 0x22, 0x33, 0x80))
        );

        assert!(matches!(
            RgbaColor::parse_hex("112233"),
            Err(ThemeError::InvalidHexColor { .. })
        ));
        assert!(matches!(
            RgbaColor::parse_hex("#12345"),
            Err(ThemeError::InvalidHexColor { .. })
        ));
        assert!(matches!(
            RgbaColor::parse_hex("#zzzzzz"),
            Err(ThemeError::InvalidHexColor { .. })
        ));
    }

    #[test]
    fn validate_theme_tokens_accepts_default_and_rejects_bad_syntax_hex() {
        let mut tokens = ThemeTokens::default();
        assert_eq!(validate_theme_tokens(&tokens), Ok(()));
        tokens.syntax.insert("@keyword".to_owned(), "bad".to_owned());
        assert_eq!(
            validate_theme_tokens(&tokens),
            Err(ThemeError::InvalidHexColor {
                token: "syntax.keyword".to_owned(),
                value: "bad".to_owned(),
            })
        );
    }
}
