use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::{ThemeAppearance, ThemeTokens};

/// Canonical names of all built-in colorschemes bundled with `slimvim`.
pub const BUILTIN_COLORSCHEME_NAMES: &[&str] = &[
    "slimvim-default",
    "tokyonight-night",
    "tokyonight-storm",
    "tokyonight-moon",
    "catppuccin-mocha",
    "catppuccin-macchiato",
    "catppuccin-latte",
    "kanagawa-wave",
    "rose-pine",
    "gruvbox-dark",
    "nord",
    "onedark",
];

/// Return the ordered list of all built-in colorscheme preset names.
#[must_use]
pub const fn builtin_colorscheme_names() -> &'static [&'static str] {
    BUILTIN_COLORSCHEME_NAMES
}

/// Look up a built-in colorscheme preset by name (case-insensitive, trimmed).
#[must_use]
pub fn builtin_colorscheme(name: &str) -> Option<ThemeTokens> {
    match name.trim().to_ascii_lowercase().as_str() {
        "slimvim-default" => Some(ThemeTokens::default()),
        "tokyonight-night" => Some(tokyonight_night()),
        "tokyonight-storm" => Some(tokyonight_storm()),
        "tokyonight-moon" => Some(tokyonight_moon()),
        "catppuccin-mocha" => Some(catppuccin_mocha()),
        "catppuccin-macchiato" => Some(catppuccin_macchiato()),
        "catppuccin-latte" => Some(catppuccin_latte()),
        "kanagawa-wave" => Some(kanagawa_wave()),
        "rose-pine" => Some(rose_pine()),
        "gruvbox-dark" => Some(gruvbox_dark()),
        "nord" => Some(nord()),
        "onedark" => Some(onedark()),
        _ => None,
    }
}

impl ThemeTokens {
    /// Serialize this theme into a `[theme]` TOML snippet compatible with `.slimvim.toml`.
    #[must_use]
    pub fn to_toml_string(&self) -> String {
        let mut out = String::with_capacity(1024);
        let appearance = match self.appearance {
            ThemeAppearance::Dark => "dark",
            ThemeAppearance::Light => "light",
        };
        let _ = writeln!(out, "[theme]");
        let _ = writeln!(out, "name = {}", toml_string(&self.name));
        let _ = writeln!(out, "appearance = {}", toml_string(appearance));
        let _ = writeln!(out, "background = {}", toml_string(&self.background));
        let _ = writeln!(out, "foreground = {}", toml_string(&self.foreground));
        let _ = writeln!(out, "selection = {}", toml_string(&self.selection));
        let _ = writeln!(out, "cursor = {}", toml_string(&self.cursor));
        let _ = writeln!(out, "gutter_fg = {}", toml_string(&self.gutter_fg));
        let _ = writeln!(out, "gutter_bg = {}", toml_string(&self.gutter_bg));
        let _ = writeln!(out, "line_highlight = {}", toml_string(&self.line_highlight));
        let _ = writeln!(out, "status_bg = {}", toml_string(&self.status_bg));
        let _ = writeln!(out, "status_fg = {}", toml_string(&self.status_fg));

        if !self.syntax.is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "[theme.syntax]");
            for (capture, hex) in &self.syntax {
                let _ = writeln!(out, "{} = {}", toml_key(capture), toml_string(hex));
            }
        }

        if !self.diagnostics.is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "[theme.diagnostics]");
            for (severity, hex) in &self.diagnostics {
                let _ = writeln!(out, "{} = {}", toml_key(severity), toml_string(hex));
            }
        }

        out
    }
}

fn toml_key(raw: &str) -> String {
    if !raw.is_empty()
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        raw.to_owned()
    } else {
        toml_string(raw)
    }
}

fn toml_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

struct PaletteSpec<'a> {
    name: &'a str,
    appearance: ThemeAppearance,
    background: &'a str,
    foreground: &'a str,
    selection: &'a str,
    cursor: &'a str,
    gutter_fg: &'a str,
    gutter_bg: &'a str,
    line_highlight: &'a str,
    status_bg: &'a str,
    status_fg: &'a str,
    syntax: &'a [(&'a str, &'a str)],
    diagnostics: &'a [(&'a str, &'a str)],
}

fn build_tokens(spec: PaletteSpec<'_>) -> ThemeTokens {
    let mut syntax = BTreeMap::new();
    for &(capture, hex) in spec.syntax {
        syntax.insert(capture.to_owned(), hex.to_owned());
    }
    let mut diagnostics = BTreeMap::new();
    for &(severity, hex) in spec.diagnostics {
        diagnostics.insert(severity.to_owned(), hex.to_owned());
    }
    ThemeTokens {
        name: spec.name.to_owned(),
        appearance: spec.appearance,
        background: spec.background.to_owned(),
        foreground: spec.foreground.to_owned(),
        selection: spec.selection.to_owned(),
        cursor: spec.cursor.to_owned(),
        gutter_fg: spec.gutter_fg.to_owned(),
        gutter_bg: spec.gutter_bg.to_owned(),
        line_highlight: spec.line_highlight.to_owned(),
        status_bg: spec.status_bg.to_owned(),
        status_fg: spec.status_fg.to_owned(),
        syntax,
        diagnostics,
    }
}

const TOKYONIGHT_SYNTAX: &[(&str, &str)] = &[
    ("attribute", "#7aa2f7"),
    ("boolean", "#ff9e64"),
    ("comment", "#565f89"),
    ("constant", "#ff9e64"),
    ("constructor", "#bb9af7"),
    ("embedded", "#c0caf5"),
    ("escape", "#bb9af7"),
    ("function", "#7aa2f7"),
    ("keyword", "#9d7cd8"),
    ("label", "#7aa2f7"),
    ("module", "#7dcfff"),
    ("namespace", "#7dcfff"),
    ("number", "#ff9e64"),
    ("operator", "#89ddff"),
    ("property", "#73daca"),
    ("punctuation", "#89ddff"),
    ("string", "#9ece6a"),
    ("tag", "#f7768e"),
    ("text", "#c0caf5"),
    ("text.title", "#7aa2f7"),
    ("text.uri", "#73daca"),
    ("type", "#2ac3de"),
    ("variable", "#c0caf5"),
];

const TOKYONIGHT_DIAGNOSTICS: &[(&str, &str)] = &[
    ("error", "#db4b4b"),
    ("warning", "#e0af68"),
    ("info", "#0db9d7"),
    ("hint", "#1abc9c"),
];

fn tokyonight_night() -> ThemeTokens {
    build_tokens(PaletteSpec {
        name: "tokyonight-night",
        appearance: ThemeAppearance::Dark,
        background: "#1a1b26",
        foreground: "#c0caf5",
        selection: "#283457",
        cursor: "#c0caf5",
        gutter_fg: "#3b4261",
        gutter_bg: "#1a1b26",
        line_highlight: "#292e42",
        status_bg: "#16161e",
        status_fg: "#a9b1d6",
        syntax: TOKYONIGHT_SYNTAX,
        diagnostics: TOKYONIGHT_DIAGNOSTICS,
    })
}

fn tokyonight_storm() -> ThemeTokens {
    build_tokens(PaletteSpec {
        name: "tokyonight-storm",
        appearance: ThemeAppearance::Dark,
        background: "#24283b",
        foreground: "#c0caf5",
        selection: "#2e3c64",
        cursor: "#c0caf5",
        gutter_fg: "#3b4261",
        gutter_bg: "#24283b",
        line_highlight: "#292e42",
        status_bg: "#1f2335",
        status_fg: "#a9b1d6",
        syntax: TOKYONIGHT_SYNTAX,
        diagnostics: TOKYONIGHT_DIAGNOSTICS,
    })
}

fn tokyonight_moon() -> ThemeTokens {
    build_tokens(PaletteSpec {
        name: "tokyonight-moon",
        appearance: ThemeAppearance::Dark,
        background: "#222436",
        foreground: "#c8d3f5",
        selection: "#2d3f76",
        cursor: "#c8d3f5",
        gutter_fg: "#3b4261",
        gutter_bg: "#222436",
        line_highlight: "#2f334d",
        status_bg: "#1e2030",
        status_fg: "#828bb8",
        syntax: &[
            ("attribute", "#82aaff"),
            ("boolean", "#ff966c"),
            ("comment", "#636da6"),
            ("constant", "#ff966c"),
            ("constructor", "#c099ff"),
            ("embedded", "#c8d3f5"),
            ("escape", "#c099ff"),
            ("function", "#82aaff"),
            ("keyword", "#c099ff"),
            ("label", "#82aaff"),
            ("module", "#86e1fc"),
            ("namespace", "#86e1fc"),
            ("number", "#ff966c"),
            ("operator", "#89ddff"),
            ("property", "#4fd6be"),
            ("punctuation", "#89ddff"),
            ("string", "#c3e88d"),
            ("tag", "#ff757f"),
            ("text", "#c8d3f5"),
            ("text.title", "#82aaff"),
            ("text.uri", "#4fd6be"),
            ("type", "#65bcff"),
            ("variable", "#c8d3f5"),
        ],
        diagnostics: &[
            ("error", "#c53b53"),
            ("warning", "#ffc777"),
            ("info", "#0db9d7"),
            ("hint", "#4fd6be"),
        ],
    })
}

fn catppuccin_mocha() -> ThemeTokens {
    build_tokens(PaletteSpec {
        name: "catppuccin-mocha",
        appearance: ThemeAppearance::Dark,
        background: "#1e1e2e",
        foreground: "#cdd6f4",
        selection: "#45475a",
        cursor: "#f5e0dc",
        gutter_fg: "#6c7086",
        gutter_bg: "#1e1e2e",
        line_highlight: "#313244",
        status_bg: "#181825",
        status_fg: "#bac2de",
        syntax: &[
            ("attribute", "#f9e2af"),
            ("boolean", "#fab387"),
            ("comment", "#6c7086"),
            ("constant", "#fab387"),
            ("constructor", "#74c7ec"),
            ("embedded", "#f2cdcd"),
            ("escape", "#f5c2e7"),
            ("function", "#89b4fa"),
            ("keyword", "#cba6f7"),
            ("label", "#74c7ec"),
            ("module", "#b4befe"),
            ("namespace", "#b4befe"),
            ("number", "#fab387"),
            ("operator", "#89dceb"),
            ("property", "#b4befe"),
            ("punctuation", "#9399b2"),
            ("string", "#a6e3a1"),
            ("tag", "#cba6f7"),
            ("text", "#cdd6f4"),
            ("text.title", "#89b4fa"),
            ("text.uri", "#f5e0dc"),
            ("type", "#f9e2af"),
            ("variable", "#cdd6f4"),
        ],
        diagnostics: &[
            ("error", "#f38ba8"),
            ("warning", "#f9e2af"),
            ("info", "#89dceb"),
            ("hint", "#94e2d5"),
        ],
    })
}

fn catppuccin_macchiato() -> ThemeTokens {
    build_tokens(PaletteSpec {
        name: "catppuccin-macchiato",
        appearance: ThemeAppearance::Dark,
        background: "#24273a",
        foreground: "#cad3f5",
        selection: "#494d64",
        cursor: "#f4dbd6",
        gutter_fg: "#6e738d",
        gutter_bg: "#24273a",
        line_highlight: "#363a4f",
        status_bg: "#1e2030",
        status_fg: "#b8c0e0",
        syntax: &[
            ("attribute", "#eed49f"),
            ("boolean", "#f5a97f"),
            ("comment", "#6e738d"),
            ("constant", "#f5a97f"),
            ("constructor", "#7dc4e4"),
            ("embedded", "#f0c6c6"),
            ("escape", "#f5bde6"),
            ("function", "#8aadf4"),
            ("keyword", "#c6a0f6"),
            ("label", "#7dc4e4"),
            ("module", "#b7bdf8"),
            ("namespace", "#b7bdf8"),
            ("number", "#f5a97f"),
            ("operator", "#91d7e3"),
            ("property", "#b7bdf8"),
            ("punctuation", "#939ab7"),
            ("string", "#a6da95"),
            ("tag", "#c6a0f6"),
            ("text", "#cad3f5"),
            ("text.title", "#8aadf4"),
            ("text.uri", "#f4dbd6"),
            ("type", "#eed49f"),
            ("variable", "#cad3f5"),
        ],
        diagnostics: &[
            ("error", "#ed8796"),
            ("warning", "#eed49f"),
            ("info", "#91d7e3"),
            ("hint", "#8bd5ca"),
        ],
    })
}

fn catppuccin_latte() -> ThemeTokens {
    build_tokens(PaletteSpec {
        name: "catppuccin-latte",
        appearance: ThemeAppearance::Light,
        background: "#eff1f5",
        foreground: "#4c4f69",
        selection: "#bcc0cc",
        cursor: "#dc8a78",
        gutter_fg: "#9ca0b0",
        gutter_bg: "#eff1f5",
        line_highlight: "#ccd0da",
        status_bg: "#e6e9ef",
        status_fg: "#5c5f77",
        syntax: &[
            ("attribute", "#df8e1d"),
            ("boolean", "#fe640b"),
            ("comment", "#9ca0b0"),
            ("constant", "#fe640b"),
            ("constructor", "#209fb5"),
            ("embedded", "#dd7878"),
            ("escape", "#ea76cb"),
            ("function", "#1e66f5"),
            ("keyword", "#8839ef"),
            ("label", "#209fb5"),
            ("module", "#7287fd"),
            ("namespace", "#7287fd"),
            ("number", "#fe640b"),
            ("operator", "#04a5e5"),
            ("property", "#7287fd"),
            ("punctuation", "#7c7f93"),
            ("string", "#40a02b"),
            ("tag", "#8839ef"),
            ("text", "#4c4f69"),
            ("text.title", "#1e66f5"),
            ("text.uri", "#dc8a78"),
            ("type", "#df8e1d"),
            ("variable", "#4c4f69"),
        ],
        diagnostics: &[
            ("error", "#d20f39"),
            ("warning", "#df8e1d"),
            ("info", "#04a5e5"),
            ("hint", "#179299"),
        ],
    })
}

fn kanagawa_wave() -> ThemeTokens {
    build_tokens(PaletteSpec {
        name: "kanagawa-wave",
        appearance: ThemeAppearance::Dark,
        background: "#1f1f28",
        foreground: "#dcd7ba",
        selection: "#2d4f67",
        cursor: "#c8c093",
        gutter_fg: "#54546d",
        gutter_bg: "#1f1f28",
        line_highlight: "#2a2a37",
        status_bg: "#16161d",
        status_fg: "#c8c093",
        syntax: &[
            ("attribute", "#e6c384"),
            ("boolean", "#ffa066"),
            ("comment", "#727169"),
            ("constant", "#ffa066"),
            ("constructor", "#7fb4ca"),
            ("embedded", "#dcd7ba"),
            ("escape", "#c0a36e"),
            ("function", "#7e9cd8"),
            ("keyword", "#957fb8"),
            ("label", "#7e9cd8"),
            ("module", "#e6c384"),
            ("namespace", "#e6c384"),
            ("number", "#d27e99"),
            ("operator", "#c0a36e"),
            ("property", "#e6c384"),
            ("punctuation", "#9cabca"),
            ("string", "#98bb6c"),
            ("tag", "#e46876"),
            ("text", "#dcd7ba"),
            ("text.title", "#7e9cd8"),
            ("text.uri", "#7fb4ca"),
            ("type", "#7aa89f"),
            ("variable", "#dcd7ba"),
        ],
        diagnostics: &[
            ("error", "#e82424"),
            ("warning", "#ff9e3b"),
            ("info", "#658594"),
            ("hint", "#6a9589"),
        ],
    })
}

fn rose_pine() -> ThemeTokens {
    build_tokens(PaletteSpec {
        name: "rose-pine",
        appearance: ThemeAppearance::Dark,
        background: "#191724",
        foreground: "#e0def4",
        selection: "#403d52",
        cursor: "#e0def4",
        gutter_fg: "#6e6a86",
        gutter_bg: "#191724",
        line_highlight: "#1f1d2e",
        status_bg: "#1f1d2e",
        status_fg: "#908caa",
        syntax: &[
            ("attribute", "#c4a7e7"),
            ("boolean", "#ebbcba"),
            ("comment", "#6e6a86"),
            ("constant", "#f6c177"),
            ("constructor", "#9ccfd8"),
            ("embedded", "#e0def4"),
            ("escape", "#31748f"),
            ("function", "#ebbcba"),
            ("keyword", "#31748f"),
            ("label", "#9ccfd8"),
            ("module", "#9ccfd8"),
            ("namespace", "#9ccfd8"),
            ("number", "#f6c177"),
            ("operator", "#908caa"),
            ("property", "#9ccfd8"),
            ("punctuation", "#908caa"),
            ("string", "#f6c177"),
            ("tag", "#9ccfd8"),
            ("text", "#e0def4"),
            ("text.title", "#c4a7e7"),
            ("text.uri", "#c4a7e7"),
            ("type", "#9ccfd8"),
            ("variable", "#e0def4"),
        ],
        diagnostics: &[
            ("error", "#eb6f92"),
            ("warning", "#f6c177"),
            ("info", "#9ccfd8"),
            ("hint", "#c4a7e7"),
        ],
    })
}

fn gruvbox_dark() -> ThemeTokens {
    build_tokens(PaletteSpec {
        name: "gruvbox-dark",
        appearance: ThemeAppearance::Dark,
        background: "#282828",
        foreground: "#ebdbb2",
        selection: "#504945",
        cursor: "#ebdbb2",
        gutter_fg: "#7c6f64",
        gutter_bg: "#282828",
        line_highlight: "#3c3836",
        status_bg: "#3c3836",
        status_fg: "#a89984",
        syntax: &[
            ("attribute", "#8ec07c"),
            ("boolean", "#d3869b"),
            ("comment", "#928374"),
            ("constant", "#d3869b"),
            ("constructor", "#fabd2f"),
            ("embedded", "#ebdbb2"),
            ("escape", "#fe8019"),
            ("function", "#b8bb26"),
            ("keyword", "#fb4934"),
            ("label", "#fb4934"),
            ("module", "#8ec07c"),
            ("namespace", "#8ec07c"),
            ("number", "#d3869b"),
            ("operator", "#fe8019"),
            ("property", "#83a598"),
            ("punctuation", "#fe8019"),
            ("string", "#b8bb26"),
            ("tag", "#8ec07c"),
            ("text", "#ebdbb2"),
            ("text.title", "#b8bb26"),
            ("text.uri", "#83a598"),
            ("type", "#fabd2f"),
            ("variable", "#ebdbb2"),
        ],
        diagnostics: &[
            ("error", "#fb4934"),
            ("warning", "#fabd2f"),
            ("info", "#83a598"),
            ("hint", "#8ec07c"),
        ],
    })
}

fn nord() -> ThemeTokens {
    build_tokens(PaletteSpec {
        name: "nord",
        appearance: ThemeAppearance::Dark,
        background: "#2e3440",
        foreground: "#d8dee9",
        selection: "#434c5e",
        cursor: "#d8dee9",
        gutter_fg: "#4c566a",
        gutter_bg: "#2e3440",
        line_highlight: "#3b4252",
        status_bg: "#3b4252",
        status_fg: "#e5e9f0",
        syntax: &[
            ("attribute", "#8fbcbb"),
            ("boolean", "#81a1c1"),
            ("comment", "#616e88"),
            ("constant", "#b48ead"),
            ("constructor", "#8fbcbb"),
            ("embedded", "#d8dee9"),
            ("escape", "#ebcb8b"),
            ("function", "#88c0d0"),
            ("keyword", "#81a1c1"),
            ("label", "#8fbcbb"),
            ("module", "#8fbcbb"),
            ("namespace", "#8fbcbb"),
            ("number", "#b48ead"),
            ("operator", "#81a1c1"),
            ("property", "#88c0d0"),
            ("punctuation", "#eceff4"),
            ("string", "#a3be8c"),
            ("tag", "#81a1c1"),
            ("text", "#d8dee9"),
            ("text.title", "#88c0d0"),
            ("text.uri", "#a3be8c"),
            ("type", "#8fbcbb"),
            ("variable", "#d8dee9"),
        ],
        diagnostics: &[
            ("error", "#bf616a"),
            ("warning", "#ebcb8b"),
            ("info", "#88c0d0"),
            ("hint", "#8fbcbb"),
        ],
    })
}

fn onedark() -> ThemeTokens {
    build_tokens(PaletteSpec {
        name: "onedark",
        appearance: ThemeAppearance::Dark,
        background: "#282c34",
        foreground: "#abb2bf",
        selection: "#3e4451",
        cursor: "#528bff",
        gutter_fg: "#5c6370",
        gutter_bg: "#282c34",
        line_highlight: "#31353f",
        status_bg: "#21252b",
        status_fg: "#abb2bf",
        syntax: &[
            ("attribute", "#d19a66"),
            ("boolean", "#d19a66"),
            ("comment", "#5c6370"),
            ("constant", "#d19a66"),
            ("constructor", "#e5c07b"),
            ("embedded", "#abb2bf"),
            ("escape", "#56b6c2"),
            ("function", "#61afef"),
            ("keyword", "#c678dd"),
            ("label", "#e06c75"),
            ("module", "#e5c07b"),
            ("namespace", "#e5c07b"),
            ("number", "#d19a66"),
            ("operator", "#56b6c2"),
            ("property", "#e06c75"),
            ("punctuation", "#abb2bf"),
            ("string", "#98c379"),
            ("tag", "#e06c75"),
            ("text", "#abb2bf"),
            ("text.title", "#61afef"),
            ("text.uri", "#56b6c2"),
            ("type", "#e5c07b"),
            ("variable", "#e06c75"),
        ],
        diagnostics: &[
            ("error", "#e86671"),
            ("warning", "#e5c07b"),
            ("info", "#61afef"),
            ("hint", "#c678dd"),
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate_theme_tokens;

    #[test]
    fn all_builtin_colorschemes_have_valid_hex_and_complete_maps() {
        let names = builtin_colorscheme_names();
        assert_eq!(names.len(), 12);
        let default_tokens = ThemeTokens::default();

        for &name in names {
            let tokens = builtin_colorscheme(name);
            assert!(tokens.is_some(), "missing preset for {name}");
            let Some(tokens) = tokens else {
                continue;
            };
            assert_eq!(tokens.name, name);
            assert_eq!(validate_theme_tokens(&tokens), Ok(()));
            for key in default_tokens.syntax.keys() {
                assert!(
                    tokens.syntax.contains_key(key),
                    "preset {name} missing syntax key '{key}'"
                );
            }
            for key in default_tokens.diagnostics.keys() {
                assert!(
                    tokens.diagnostics.contains_key(key),
                    "preset {name} missing diagnostic key '{key}'"
                );
            }
        }
    }

    #[test]
    fn lookup_is_case_insensitive_and_rejects_unknown() {
        assert_eq!(
            builtin_colorscheme("  TokyoNight-Night "),
            builtin_colorscheme("tokyonight-night")
        );
        assert_eq!(
            builtin_colorscheme("catppuccin-latte").map(|t| t.appearance),
            Some(ThemeAppearance::Light)
        );
        assert_eq!(builtin_colorscheme("nonexistent-theme"), None);
    }

    #[test]
    fn to_toml_string_includes_theme_tables_and_escapes_values() {
        let Some(tokens) = builtin_colorscheme("tokyonight-night") else {
            return;
        };
        let toml = tokens.to_toml_string();
        assert!(toml.contains("[theme]"));
        assert!(toml.contains("name = \"tokyonight-night\""));
        assert!(toml.contains("appearance = \"dark\""));
        assert!(toml.contains("background = \"#1a1b26\""));
        assert!(toml.contains("[theme.syntax]"));
        assert!(toml.contains("\"text.title\" = \"#7aa2f7\""));
        assert!(toml.contains("[theme.diagnostics]"));
        assert!(toml.contains("error = \"#db4b4b\""));
    }
}
