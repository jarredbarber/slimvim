#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

//! Compiled plugin framework, host bootstrap, keymap chord/timeout resolver,
//! declarative TOML/JSON configuration, and semantic theme tokens for `slimvim`.

pub mod config;
pub mod context;
pub mod host;
pub mod keymap;
pub mod plugin;
pub mod theme;

pub use config::{
    ConfigCache, ConfigError, MemoryConfigCache, parse_config_auto, parse_config_json,
    parse_config_or_default, parse_config_toml, validate_config,
};
pub use context::{
    OverlayItem, OverlayKind, OverlaySpec, PluginContext, ViewAction,
};
pub use host::{DispatchReport, FocusRouter, FocusTarget, HostBootstrap, HostError};
pub use keymap::{
    ChordOutcome, KeymapEntry, KeymapError, KeymapResolver, KeymapSource, PendingOperator,
    PendingOperatorSpec, ResolvedBinding, normalize_key_chord, parse_key_sequence,
};
pub use plugin::{Plugin, PluginDescriptor, PluginDispatch, PluginState, TimeoutEvent};
pub use theme::{ResolvedTheme, RgbaColor, ThemeError};
