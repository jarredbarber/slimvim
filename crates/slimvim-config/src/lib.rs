#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

//! Lightweight declarative configuration parsing, validation, and caching
//! for `slimvim` (`editor` and `slimvim-daemon`).

pub mod key_sequence;

pub use key_sequence::{
    KeymapError, ParsedKey, ParsedModifiers, parse_key_sequence_tokens, validate_key_sequence,
};

use slimvim_protocol::{
    ConfigFile, ThemeError, builtin_colorscheme, validate_theme_tokens,
};
use thiserror::Error;

/// Errors produced when parsing, validating, or caching `ConfigFile`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ConfigError {
    #[error("TOML config parse error: {0}")]
    Toml(String),
    #[error("JSON config parse error: {0}")]
    Json(String),
    #[error("invalid config structure: {0}")]
    InvalidStructure(String),
    #[error("unsupported config version: {0}")]
    UnsupportedVersion(u32),
    #[error("invalid theme in config: {0}")]
    InvalidTheme(#[from] ThemeError),
    #[error("invalid keymap sequence '{sequence}': {error}")]
    InvalidKeymap {
        sequence: String,
        #[source]
        error: KeymapError,
    },
    #[error("config cache error: {0}")]
    Cache(String),
}

const KNOWN_TOP_LEVEL_KEYS: &[&str] = &[
    "version",
    "enabled_plugins",
    "disabled_plugins",
    "plugin_settings",
    "keymaps",
    "theme",
    "max_file_bytes",
    "max_syntax_bytes",
];

/// Validate semantic invariants of a parsed `ConfigFile`.
pub fn validate_config(config: &ConfigFile) -> Result<(), ConfigError> {
    if config.version != 1 {
        return Err(ConfigError::UnsupportedVersion(config.version));
    }
    validate_theme_tokens(&config.theme)?;
    for kb in &config.keymaps {
        if kb.mode.trim().is_empty() {
            return Err(ConfigError::InvalidStructure(
                "keymap binding 'mode' cannot be empty".to_owned(),
            ));
        }
        if kb.command.trim().is_empty() {
            return Err(ConfigError::InvalidStructure(
                "keymap binding 'command' cannot be empty".to_owned(),
            ));
        }
        validate_key_sequence(&kb.sequence).map_err(|error| ConfigError::InvalidKeymap {
            sequence: kb.sequence.clone(),
            error,
        })?;
    }
    Ok(())
}

/// Parse and validate a declarative TOML configuration into `slimvim_protocol::ConfigFile`.
pub fn parse_config_toml(input: &str) -> Result<ConfigFile, ConfigError> {
    let toml_value: toml::Value =
        toml::from_str(input).map_err(|err| ConfigError::Toml(err.to_string()))?;
    let json_value = serde_json::to_value(toml_value)
        .map_err(|err| ConfigError::InvalidStructure(err.to_string()))?;
    decode_and_validate(json_value)
}

/// Parse and validate a declarative JSON configuration into `slimvim_protocol::ConfigFile`.
pub fn parse_config_json(input: &str) -> Result<ConfigFile, ConfigError> {
    let json_value: serde_json::Value =
        serde_json::from_str(input).map_err(|err| ConfigError::Json(err.to_string()))?;
    decode_and_validate(json_value)
}

/// Auto-detect JSON (leading `{`) vs TOML and parse into `slimvim_protocol::ConfigFile`.
pub fn parse_config_auto(input: &str) -> Result<ConfigFile, ConfigError> {
    if input.trim_start().starts_with('{') {
        parse_config_json(input)
    } else {
        parse_config_toml(input)
    }
}

/// Parse a configuration string, falling back to `ConfigFile::default()` on error.
#[must_use]
pub fn parse_config_or_default(input: &str) -> (ConfigFile, Option<ConfigError>) {
    match parse_config_auto(input) {
        Ok(cfg) => (cfg, None),
        Err(err) => (ConfigFile::default(), Some(err)),
    }
}

/// Validate and serialize a `ConfigFile` into pretty TOML for persistence.
pub fn serialize_config_toml(config: &ConfigFile) -> Result<String, ConfigError> {
    validate_config(config)?;
    toml::to_string_pretty(config).map_err(|err| ConfigError::Toml(err.to_string()))
}

fn decode_and_validate(raw: serde_json::Value) -> Result<ConfigFile, ConfigError> {
    let serde_json::Value::Object(map) = raw else {
        return Err(ConfigError::InvalidStructure(
            "config root must be an object/table".to_owned(),
        ));
    };

    for key in map.keys() {
        if !KNOWN_TOP_LEVEL_KEYS.contains(&key.as_str()) {
            return Err(ConfigError::InvalidStructure(format!(
                "unknown top-level config field '{key}'"
            )));
        }
    }

    let mut base_config = ConfigFile::default();
    if let Some(serde_json::Value::Object(theme_map)) = map.get("theme")
        && let Some(serde_json::Value::String(theme_name)) = theme_map.get("name")
        && let Some(preset) = builtin_colorscheme(theme_name)
    {
        base_config.theme = preset;
    }

    let mut merged = serde_json::to_value(base_config)
        .map_err(|err| ConfigError::InvalidStructure(err.to_string()))?;

    let mut normalized_map = map;
    if let Some(serde_json::Value::Array(items)) = normalized_map.get_mut("keymaps") {
        for item in items {
            if let serde_json::Value::Object(kb_map) = item
                && !kb_map.contains_key("args")
            {
                kb_map.insert("args".to_owned(), serde_json::Value::Array(Vec::new()));
            }
        }
    }

    merge_json_objects(&mut merged, serde_json::Value::Object(normalized_map));

    let config: ConfigFile = serde_json::from_value(merged)
        .map_err(|err| ConfigError::InvalidStructure(err.to_string()))?;
    validate_config(&config)?;
    Ok(config)
}

fn merge_json_objects(base: &mut serde_json::Value, overlay: serde_json::Value) {
    match (base, overlay) {
        (serde_json::Value::Object(base_map), serde_json::Value::Object(overlay_map)) => {
            for (key, value) in overlay_map {
                match base_map.get_mut(&key) {
                    Some(existing) if existing.is_object() && value.is_object() => {
                        merge_json_objects(existing, value);
                    }
                    _ => {
                        base_map.insert(key, value);
                    }
                }
            }
        }
        (base_slot, overlay_val) => {
            *base_slot = overlay_val;
        }
    }
}

/// Local cache abstraction for offline configuration hydration.
pub trait ConfigCache {
    fn load(&self) -> Result<Option<ConfigFile>, ConfigError>;
    fn save(&mut self, config: &ConfigFile) -> Result<(), ConfigError>;
    fn clear(&mut self) -> Result<(), ConfigError>;
}

/// In-memory JSON-backed `ConfigCache` suitable for tests and non-persistent hosts.
#[derive(Debug, Clone, Default)]
pub struct MemoryConfigCache {
    stored_json: Option<String>,
}

impl MemoryConfigCache {
    #[must_use]
    pub const fn new() -> Self {
        Self { stored_json: None }
    }

    #[must_use]
    pub fn raw_json(&self) -> Option<&str> {
        self.stored_json.as_deref()
    }
}

impl ConfigCache for MemoryConfigCache {
    fn load(&self) -> Result<Option<ConfigFile>, ConfigError> {
        let Some(raw) = self.stored_json.as_deref() else {
            return Ok(None);
        };
        parse_config_json(raw).map(Some)
    }

    fn save(&mut self, config: &ConfigFile) -> Result<(), ConfigError> {
        validate_config(config)?;
        let json = serde_json::to_string(config)
            .map_err(|err| ConfigError::Cache(err.to_string()))?;
        self.stored_json = Some(json);
        Ok(())
    }

    fn clear(&mut self) -> Result<(), ConfigError> {
        self.stored_json = None;
        Ok(())
    }
}
