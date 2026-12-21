use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{ErrorKind, Read, Write as _};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use slimvim_protocol::{RgbaColor, ThemeAppearance, ThemeError, ThemeTokens, validate_theme_tokens};
use thiserror::Error;

const OUTPUT_BEGIN_MARKER: &str = "__SLIMVIM_THEME_BEGIN__";
const OUTPUT_END_MARKER: &str = "__SLIMVIM_THEME_END__";
const DEFAULT_IMPORT_TIMEOUT: Duration = Duration::from_secs(10);

/// Highlight groups queried from Neovim via `vim.api.nvim_get_hl(0, { name = ..., link = false })`.
pub const NVIM_QUERY_GROUPS: &[&str] = &[
    // Standard UI and syntax groups
    "Normal",
    "Visual",
    "Cursor",
    "LineNr",
    "CursorLine",
    "StatusLine",
    "Comment",
    "String",
    "Keyword",
    "Function",
    "Type",
    "Constant",
    "Number",
    "Boolean",
    "Operator",
    "Identifier",
    "Special",
    "Statement",
    "PreProc",
    "Error",
    "Title",
    "Delimiter",
    // Tree-sitter @ captures
    "@comment",
    "@string",
    "@keyword",
    "@function",
    "@type",
    "@variable",
    "@property",
    "@number",
    "@boolean",
    "@operator",
    "@punctuation",
    "@constant",
    "@module",
    "@attribute",
    "@tag",
    "@text.title",
    "@text.uri",
    "@constructor",
    "@namespace",
    "@label",
    "@string.escape",
    // Diagnostic highlight groups
    "DiagnosticError",
    "DiagnosticWarn",
    "DiagnosticInfo",
    "DiagnosticHint",
];

/// Errors produced while importing a Neovim colorscheme via headless `nvim`.
#[derive(Debug, Error)]
pub enum NvimImportError {
    #[error("colorscheme name cannot be empty")]
    EmptyColorschemeName,
    #[error("neovim binary '{bin}' was not found on PATH; install Neovim or pass --nvim-bin")]
    NvimNotFound {
        bin: String,
        #[source]
        source: std::io::Error,
    },
    #[error("neovim invocation I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("neovim exited with failure ({status:?}): {stderr}")]
    NvimFailed { status: Option<i32>, stderr: String },
    #[error("neovim headless import timed out after {seconds}s")]
    Timeout { seconds: u64 },
    #[error("failed to parse neovim highlight JSON: {0}")]
    InvalidJson(String),
    #[error("invalid color value for group '{group}' ({channel}): {value}")]
    InvalidColorValue {
        group: String,
        channel: &'static str,
        value: String,
    },
    #[error("imported theme failed validation: {0}")]
    InvalidTheme(#[from] ThemeError),
}

/// Configuration for invoking headless Neovim during theme import.
#[derive(Debug, Clone)]
pub struct NvimImportOptions<'a> {
    pub nvim_bin: Option<&'a str>,
    pub load_plugins: bool,
    pub timeout: Duration,
}

impl Default for NvimImportOptions<'_> {
    fn default() -> Self {
        Self {
            nvim_bin: None,
            load_plugins: false,
            timeout: DEFAULT_IMPORT_TIMEOUT,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawNvimHlPayload {
    #[serde(default)]
    background: Option<String>,
    #[serde(default)]
    groups: BTreeMap<String, RawNvimHlGroup>,
}

#[derive(Debug, Default, Deserialize)]
struct RawNvimHlGroup {
    #[serde(default)]
    fg: Option<serde_json::Value>,
    #[serde(default)]
    bg: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default)]
struct ParsedGroup {
    fg: Option<String>,
    bg: Option<String>,
}

/// Build a self-contained Lua script that loads `colorscheme` and emits `nvim_get_hl` JSON to stdout.
#[must_use]
pub fn build_nvim_hl_lua_script(colorscheme: &str) -> String {
    let mut lua = String::with_capacity(2048);
    let escaped_name = lua_string_literal(colorscheme.trim());
    let _ = writeln!(lua, "vim.o.termguicolors = true");
    let _ = writeln!(lua, "local scheme_name = {escaped_name}");
    let _ = writeln!(lua, "local ok, err = pcall(vim.cmd.colorscheme, scheme_name)");
    let _ = writeln!(lua, "if not ok then");
    let _ = writeln!(
        lua,
        "  io.stderr:write(\"failed to load colorscheme '\" .. scheme_name .. \"': \" .. tostring(err) .. \"\\n\")"
    );
    let _ = writeln!(lua, "  vim.cmd(\"cq 1\")");
    let _ = writeln!(lua, "end");
    let _ = writeln!(lua, "local group_names = {{");
    for group in NVIM_QUERY_GROUPS {
        let _ = writeln!(lua, "  {},", lua_string_literal(group));
    }
    let _ = writeln!(lua, "}}");
    let _ = writeln!(lua, "local groups = vim.empty_dict()");
    let _ = writeln!(lua, "for _, g in ipairs(group_names) do");
    let _ = writeln!(
        lua,
        "  local hl = vim.api.nvim_get_hl(0, {{ name = g, link = false }})"
    );
    let _ = writeln!(lua, "  if type(hl) == \"table\" and (hl.fg ~= nil or hl.bg ~= nil) then");
    let _ = writeln!(lua, "    local entry = {{}}");
    let _ = writeln!(lua, "    if type(hl.fg) == \"number\" then entry.fg = hl.fg end");
    let _ = writeln!(lua, "    if type(hl.bg) == \"number\" then entry.bg = hl.bg end");
    let _ = writeln!(lua, "    if entry.fg ~= nil or entry.bg ~= nil then");
    let _ = writeln!(lua, "      groups[g] = entry");
    let _ = writeln!(lua, "    end");
    let _ = writeln!(lua, "  end");
    let _ = writeln!(lua, "end");
    let _ = writeln!(
        lua,
        "local payload = {{ background = vim.o.background, groups = groups }}"
    );
    let _ = writeln!(
        lua,
        "io.stdout:write({})",
        lua_string_literal(&format!("{OUTPUT_BEGIN_MARKER}\n"))
    );
    let _ = writeln!(lua, "io.stdout:write(vim.json.encode(payload))");
    let _ = writeln!(
        lua,
        "io.stdout:write({})",
        lua_string_literal(&format!("\n{OUTPUT_END_MARKER}\n"))
    );
    let _ = writeln!(lua, "io.stdout:flush()");
    let _ = writeln!(lua, "vim.cmd(\"qall!\")");
    lua
}

fn lua_string_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Parse JSON emitted by the Neovim highlight query script into validated `ThemeTokens`.
pub fn parse_nvim_hl_json(name: &str, raw: &str) -> Result<ThemeTokens, NvimImportError> {
    let trimmed_name = name.trim();
    if trimmed_name.is_empty() {
        return Err(NvimImportError::EmptyColorschemeName);
    }

    let json_slice = extract_json_payload(raw);
    let payload: RawNvimHlPayload = serde_json::from_str(json_slice)
        .map_err(|err| NvimImportError::InvalidJson(err.to_string()))?;

    let appearance = match payload.background.as_deref().map(str::trim) {
        Some(bg) if bg.eq_ignore_ascii_case("light") => ThemeAppearance::Light,
        _ => ThemeAppearance::Dark,
    };

    let mut groups: BTreeMap<String, ParsedGroup> = BTreeMap::new();
    for (group_name, raw_group) in payload.groups {
        let fg = parse_hl_channel(&group_name, "fg", raw_group.fg.as_ref())?;
        let bg = parse_hl_channel(&group_name, "bg", raw_group.bg.as_ref())?;
        groups.insert(group_name, ParsedGroup { fg, bg });
    }

    let fallback = match appearance {
        ThemeAppearance::Dark => ThemeTokens::default(),
        ThemeAppearance::Light => light_fallback_tokens(),
    };

    let fg_of = |names: &[&str]| -> Option<String> {
        names
            .iter()
            .find_map(|g| groups.get(*g).and_then(|entry| entry.fg.clone()))
    };
    let bg_of = |names: &[&str]| -> Option<String> {
        names
            .iter()
            .find_map(|g| groups.get(*g).and_then(|entry| entry.bg.clone()))
    };

    let background = bg_of(&["Normal"]).unwrap_or_else(|| fallback.background.clone());
    let foreground = fg_of(&["Normal"]).unwrap_or_else(|| fallback.foreground.clone());
    let line_highlight = bg_of(&["CursorLine"]).unwrap_or_else(|| fallback.line_highlight.clone());
    let selection = bg_of(&["Visual", "CursorLine"]).unwrap_or_else(|| fallback.selection.clone());
    let cursor = bg_of(&["Cursor"])
        .or_else(|| fg_of(&["Cursor"]))
        .unwrap_or_else(|| foreground.clone());
    let gutter_fg = fg_of(&["LineNr", "Comment"]).unwrap_or_else(|| fallback.gutter_fg.clone());
    let gutter_bg = bg_of(&["LineNr"]).unwrap_or_else(|| background.clone());
    let status_bg = bg_of(&["StatusLine"]).unwrap_or_else(|| line_highlight.clone());
    let status_fg = fg_of(&["StatusLine"]).unwrap_or_else(|| foreground.clone());

    let comment = fg_of(&["@comment", "Comment"]).unwrap_or_else(|| gutter_fg.clone());
    let string = fg_of(&["@string", "String"]).unwrap_or_else(|| fallback_syntax(&fallback, "string", &foreground));
    let keyword = fg_of(&["@keyword", "Keyword", "Statement"])
        .unwrap_or_else(|| fallback_syntax(&fallback, "keyword", &foreground));
    let function = fg_of(&["@function", "Function"])
        .unwrap_or_else(|| fallback_syntax(&fallback, "function", &foreground));
    let typ = fg_of(&["@type", "Type"]).unwrap_or_else(|| fallback_syntax(&fallback, "type", &foreground));
    let variable = fg_of(&["@variable", "Identifier"]).unwrap_or_else(|| foreground.clone());
    let property = fg_of(&["@property", "@variable", "Identifier"]).unwrap_or_else(|| variable.clone());
    let number = fg_of(&["@number", "Number", "Constant"])
        .unwrap_or_else(|| fallback_syntax(&fallback, "number", &foreground));
    let boolean = fg_of(&["@boolean", "Boolean", "Constant"]).unwrap_or_else(|| number.clone());
    let operator = fg_of(&["@operator", "Operator"]).unwrap_or_else(|| foreground.clone());
    let punctuation = fg_of(&["@punctuation", "Delimiter", "Operator"]).unwrap_or_else(|| operator.clone());
    let constant = fg_of(&["@constant", "Constant"]).unwrap_or_else(|| number.clone());
    let module = fg_of(&["@module", "@namespace", "PreProc", "Type"]).unwrap_or_else(|| typ.clone());
    let namespace = fg_of(&["@namespace", "@module", "PreProc", "Type"]).unwrap_or_else(|| module.clone());
    let attribute = fg_of(&["@attribute", "PreProc", "Special"]).unwrap_or_else(|| keyword.clone());
    let constructor = fg_of(&["@constructor", "Type", "Special"]).unwrap_or_else(|| typ.clone());
    let label = fg_of(&["@label", "Statement", "Keyword"]).unwrap_or_else(|| keyword.clone());
    let escape = fg_of(&["@string.escape", "Special"]).unwrap_or_else(|| string.clone());
    let tag = fg_of(&["@tag", "Special", "Keyword"]).unwrap_or_else(|| keyword.clone());
    let embedded = fg_of(&["Special"]).unwrap_or_else(|| foreground.clone());
    let text_title = fg_of(&["@text.title", "Title", "Function"]).unwrap_or_else(|| function.clone());
    let text_uri = fg_of(&["@text.uri", "String", "Special"]).unwrap_or_else(|| string.clone());

    let mut syntax = BTreeMap::new();
    for (capture, hex) in [
        ("attribute", attribute),
        ("boolean", boolean),
        ("comment", comment),
        ("constant", constant),
        ("constructor", constructor),
        ("embedded", embedded),
        ("escape", escape),
        ("function", function),
        ("keyword", keyword),
        ("label", label),
        ("module", module),
        ("namespace", namespace),
        ("number", number),
        ("operator", operator),
        ("property", property),
        ("punctuation", punctuation),
        ("string", string),
        ("tag", tag),
        ("text", foreground.clone()),
        ("text.title", text_title),
        ("text.uri", text_uri),
        ("type", typ),
        ("variable", variable),
    ] {
        syntax.insert(capture.to_owned(), hex);
    }

    let mut diagnostics = BTreeMap::new();
    diagnostics.insert(
        "error".to_owned(),
        fg_of(&["DiagnosticError", "Error"])
            .unwrap_or_else(|| fallback_diag(&fallback, "error", "#eb6f92")),
    );
    diagnostics.insert(
        "warning".to_owned(),
        fg_of(&["DiagnosticWarn"])
            .unwrap_or_else(|| fallback_diag(&fallback, "warning", "#f6c177")),
    );
    diagnostics.insert(
        "info".to_owned(),
        fg_of(&["DiagnosticInfo"])
            .unwrap_or_else(|| fallback_diag(&fallback, "info", "#9ccfd8")),
    );
    diagnostics.insert(
        "hint".to_owned(),
        fg_of(&["DiagnosticHint"])
            .unwrap_or_else(|| fallback_diag(&fallback, "hint", "#31748f")),
    );

    let tokens = ThemeTokens {
        name: trimmed_name.to_owned(),
        appearance,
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
    };

    validate_theme_tokens(&tokens)?;
    Ok(tokens)
}

/// Invoke headless Neovim to extract highlight groups for `name` into validated `ThemeTokens`.
pub fn import_neovim_colorscheme(
    name: &str,
    nvim_bin: Option<&str>,
) -> Result<ThemeTokens, NvimImportError> {
    import_neovim_colorscheme_with_options(
        name,
        &NvimImportOptions {
            nvim_bin,
            ..NvimImportOptions::default()
        },
    )
}

/// Invoke headless Neovim with explicit options to extract `name` into validated `ThemeTokens`.
pub fn import_neovim_colorscheme_with_options(
    name: &str,
    options: &NvimImportOptions<'_>,
) -> Result<ThemeTokens, NvimImportError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(NvimImportError::EmptyColorschemeName);
    }

    let mut script_file = tempfile::Builder::new()
        .prefix("slimvim-nvim-theme-")
        .suffix(".lua")
        .tempfile()?;
    let script = build_nvim_hl_lua_script(trimmed);
    script_file.write_all(script.as_bytes())?;
    script_file.flush()?;

    let bin = options.nvim_bin.unwrap_or("nvim");
    let mut cmd = Command::new(bin);
    cmd.arg("--headless");
    if !options.load_plugins {
        cmd.args(["-u", "NONE", "--noplugin"]);
    }
    cmd.arg("-S").arg(script_file.path()).arg("+qall!");
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == ErrorKind::NotFound {
            NvimImportError::NvimNotFound {
                bin: bin.to_owned(),
                source: err,
            }
        } else {
            NvimImportError::Io(err)
        }
    })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_handle = std::thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_handle = std::thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + options.timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_handle.join();
            let _ = stderr_handle.join();
            return Err(NvimImportError::Timeout {
                seconds: options.timeout.as_secs().max(1),
            });
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let stderr = String::from_utf8_lossy(&stderr_bytes);

    if !status.success() {
        return Err(NvimImportError::NvimFailed {
            status: status.code(),
            stderr: stderr.trim().to_owned(),
        });
    }

    parse_nvim_hl_json(trimmed, &stdout)
}

fn extract_json_payload(raw: &str) -> &str {
    if let Some((_, after_begin)) = raw.split_once(OUTPUT_BEGIN_MARKER)
        && let Some((between, _)) = after_begin.split_once(OUTPUT_END_MARKER)
    {
        return between.trim();
    }
    raw.trim()
}

fn parse_hl_channel(
    group: &str,
    channel: &'static str,
    value: Option<&serde_json::Value>,
) -> Result<Option<String>, NvimImportError> {
    let Some(val) = value else {
        return Ok(None);
    };
    match val {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Number(num) => {
            let Some(rgb) = num.as_u64() else {
                return Err(NvimImportError::InvalidColorValue {
                    group: group.to_owned(),
                    channel,
                    value: num.to_string(),
                });
            };
            if rgb > 0x00ff_ffff {
                return Err(NvimImportError::InvalidColorValue {
                    group: group.to_owned(),
                    channel,
                    value: num.to_string(),
                });
            }
            Ok(Some(format!("#{:06x}", rgb)))
        }
        serde_json::Value::String(s) => {
            let rgba = RgbaColor::parse_hex(s.trim()).map_err(|_| {
                NvimImportError::InvalidColorValue {
                    group: group.to_owned(),
                    channel,
                    value: s.clone(),
                }
            })?;
            Ok(Some(rgba.to_css_hex()))
        }
        other => Err(NvimImportError::InvalidColorValue {
            group: group.to_owned(),
            channel,
            value: other.to_string(),
        }),
    }
}

fn fallback_syntax(fallback: &ThemeTokens, key: &str, default: &str) -> String {
    fallback
        .syntax
        .get(key)
        .cloned()
        .unwrap_or_else(|| default.to_owned())
}

fn fallback_diag(fallback: &ThemeTokens, key: &str, default: &str) -> String {
    fallback
        .diagnostics
        .get(key)
        .cloned()
        .unwrap_or_else(|| default.to_owned())
}

fn light_fallback_tokens() -> ThemeTokens {
    let mut syntax = BTreeMap::new();
    for (capture, hex) in [
        ("string", "#40a02b"),
        ("keyword", "#8839ef"),
        ("function", "#1e66f5"),
        ("type", "#df8e1d"),
        ("number", "#fe640b"),
    ] {
        syntax.insert(capture.to_owned(), hex.to_owned());
    }
    let mut diagnostics = BTreeMap::new();
    for (sev, hex) in [
        ("error", "#d20f39"),
        ("warning", "#df8e1d"),
        ("info", "#04a5e5"),
        ("hint", "#179299"),
    ] {
        diagnostics.insert(sev.to_owned(), hex.to_owned());
    }
    ThemeTokens {
        name: "light-fallback".to_owned(),
        appearance: ThemeAppearance::Light,
        background: "#eff1f5".to_owned(),
        foreground: "#4c4f69".to_owned(),
        selection: "#bcc0cc".to_owned(),
        cursor: "#dc8a78".to_owned(),
        gutter_fg: "#9ca0b0".to_owned(),
        gutter_bg: "#eff1f5".to_owned(),
        line_highlight: "#ccd0da".to_owned(),
        status_bg: "#e6e9ef".to_owned(),
        status_fg: "#5c5f77".to_owned(),
        syntax,
        diagnostics,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lua_script_contains_required_groups_and_escapes_scheme_name() {
        let lua = build_nvim_hl_lua_script("tokyonight-night");
        assert!(lua.contains("vim.o.termguicolors = true"));
        assert!(lua.contains("vim.cmd.colorscheme"));
        assert!(lua.contains("nvim_get_hl(0, { name = g, link = false })"));
        assert!(lua.contains("vim.o.background"));
        for required in [
            "\"Normal\"",
            "\"Visual\"",
            "\"Cursor\"",
            "\"LineNr\"",
            "\"CursorLine\"",
            "\"StatusLine\"",
            "\"Comment\"",
            "\"String\"",
            "\"Keyword\"",
            "\"Function\"",
            "\"Type\"",
            "\"Constant\"",
            "\"Number\"",
            "\"Boolean\"",
            "\"Operator\"",
            "\"Identifier\"",
            "\"Special\"",
            "\"Statement\"",
            "\"PreProc\"",
            "\"Error\"",
            "\"@comment\"",
            "\"@string\"",
            "\"@keyword\"",
            "\"@function\"",
            "\"@type\"",
            "\"@variable\"",
            "\"@property\"",
            "\"@number\"",
            "\"@boolean\"",
            "\"@operator\"",
            "\"@punctuation\"",
            "\"@constant\"",
            "\"@module\"",
            "\"@attribute\"",
            "\"@tag\"",
            "\"@text.title\"",
            "\"@text.uri\"",
            "\"DiagnosticError\"",
            "\"DiagnosticWarn\"",
            "\"DiagnosticInfo\"",
            "\"DiagnosticHint\"",
        ] {
            assert!(lua.contains(required), "Lua script missing group {required}");
        }

        let escaped = build_nvim_hl_lua_script("weird\"scheme\\name");
        assert!(escaped.contains("local scheme_name = \"weird\\\"scheme\\\\name\""));
    }

    #[test]
    fn parse_nvim_hl_json_converts_24bit_ints_and_applies_fallbacks() {
        let json = r#"{
            "background": "dark",
            "groups": {
                "Normal": { "fg": 12634869, "bg": 1710886 },
                "Visual": { "bg": 2634839 },
                "Cursor": { "bg": 16171383 },
                "LineNr": { "fg": 3883617 },
                "CursorLine": { "bg": 2698818 },
                "StatusLine": { "fg": 11121110, "bg": 1447454 },
                "Comment": { "fg": 5660553 },
                "@string": { "fg": 10407530 },
                "Keyword": { "fg": 10321112 },
                "@function": { "fg": 8037111 },
                "@type": { "fg": 2802654 },
                "DiagnosticError": { "fg": 14371659 },
                "DiagnosticWarn": { "fg": 14724968 },
                "DiagnosticInfo": { "fg": 899543 },
                "DiagnosticHint": { "fg": 1752220 }
            }
        }"#;

        let tokens = parse_nvim_hl_json("tokyonight-night", json)
            .unwrap_or_else(|e| panic!("parse_nvim_hl_json: {e}"));
        assert_eq!(tokens.name, "tokyonight-night");
        assert_eq!(tokens.appearance, ThemeAppearance::Dark);
        assert_eq!(tokens.background, "#1a1b26");
        assert_eq!(tokens.foreground, "#c0caf5");
        assert_eq!(tokens.selection, "#283457");
        assert_eq!(tokens.cursor, "#f6c177");
        assert_eq!(tokens.gutter_fg, "#3b4261");
        assert_eq!(tokens.gutter_bg, "#1a1b26");
        assert_eq!(tokens.line_highlight, "#292e42");
        assert_eq!(tokens.status_bg, "#16161e");
        assert_eq!(tokens.status_fg, "#a9b1d6");
        assert_eq!(tokens.syntax.get("string").map(String::as_str), Some("#9ece6a"));
        assert_eq!(tokens.syntax.get("keyword").map(String::as_str), Some("#9d7cd8"));
        assert_eq!(tokens.syntax.get("function").map(String::as_str), Some("#7aa2f7"));
        assert_eq!(tokens.syntax.get("type").map(String::as_str), Some("#2ac3de"));
        assert_eq!(tokens.diagnostics.get("error").map(String::as_str), Some("#db4b4b"));
        assert_eq!(tokens.diagnostics.get("warning").map(String::as_str), Some("#e0af68"));
        assert_eq!(tokens.diagnostics.get("info").map(String::as_str), Some("#0db9d7"));
        assert_eq!(tokens.diagnostics.get("hint").map(String::as_str), Some("#1abc9c"));
        assert_eq!(validate_theme_tokens(&tokens), Ok(()));
    }

    #[test]
    fn parse_nvim_hl_json_extracts_marked_payload_and_handles_light_and_missing_nvim() {
        let noisy = format!(
            "warning: user plugin message\n{OUTPUT_BEGIN_MARKER}\n{{\"background\":\"light\",\"groups\":{{\"Normal\":{{\"fg\":5001065,\"bg\":15725045}}}}}}\n{OUTPUT_END_MARKER}\n"
        );
        let tokens = parse_nvim_hl_json("custom-light", &noisy)
            .unwrap_or_else(|e| panic!("marked parse: {e}"));
        assert_eq!(tokens.appearance, ThemeAppearance::Light);
        assert_eq!(tokens.background, "#eff1f5");
        assert_eq!(tokens.foreground, "#4c4f69");
        assert_eq!(validate_theme_tokens(&tokens), Ok(()));

        let err = import_neovim_colorscheme("habamax", Some("slimvim-nonexistent-nvim-bin-xyz"));
        assert!(matches!(err, Err(NvimImportError::NvimNotFound { .. })));
    }
}
