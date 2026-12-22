#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

//! Compiled plugin framework, host bootstrap, keymap chord/timeout resolver,
//! declarative TOML/JSON configuration, and semantic theme tokens for `slimvim`.

pub mod baseline;
pub mod clipboard;
pub mod command_palette;
pub mod config;
pub mod conflict;
pub mod context;
pub mod file_browser;
pub mod fuzzy;
pub mod host;
pub mod keymap;
pub mod lsp_client;
pub mod mode_touch;
pub mod mode_vim;
pub mod picker;
pub mod plugin;
pub mod settings;
pub mod theme;

pub use baseline::BaselineOutcome;
pub use clipboard::ClipboardPlugin;
pub use command_palette::{
    COMMAND_PALETTE_OVERLAY_ID, CommandPalettePlugin, WHICH_KEY_OVERLAY_ID,
};
pub use config::{
    ConfigCache, ConfigError, MemoryConfigCache, parse_config_auto, parse_config_json,
    parse_config_or_default, parse_config_toml, serialize_config_toml, validate_config,
};
pub use conflict::{
    ConflictHandle, ConflictModalState, ConflictPlugin, ConflictSnapshot, ConflictSource,
    DiffLine, DiffLineKind, DiffSummary, ErrorNotice, ExternalChangeFlag, ExternalChangeKind,
    compute_line_diff,
};
pub use context::{
    OverlayItem, OverlayKind, OverlaySpec, PluginContext, ViewAction,
};
pub use file_browser::{FILE_BROWSER_OVERLAY_ID, FileBrowserPlugin};
pub use fuzzy::{
    FuzzyScratch, PreparedCandidate, PreparedQuery, fuzzy_match_path, fuzzy_match_prepared,
    prepare_path_chars,
};
pub use host::{CommittedWalTx, DispatchReport, FocusRouter, FocusTarget, HostBootstrap, HostError};
pub use keymap::{
    ChordOutcome, KeymapEntry, KeymapError, KeymapResolver, KeymapSource, PendingOperator,
    PendingOperatorSpec, ResolvedBinding, format_key_chord, format_key_sequence,
    normalize_key_chord, parse_key_sequence, parse_key_sequence_with_leaders,
};
pub use lsp_client::{LspClientPlugin, LspFrameError, LspFramer, LspServerConfig, PositionEncoding};
pub use mode_touch::ModeTouchPlugin;
pub use mode_vim::{
    ExCommand, ModeVimPlugin, Motion, Operator, QF_OVERLAY_ID, RegisterEntry, RegisterKind,
    RegisterStore, SPELL_OVERLAY_ID, SearchDirection, TextObject, VimMode,
};
pub use picker::{DEFAULT_MAX_SEARCH_RESULTS, PICKER_OVERLAY_ID, PickerMode, PickerPlugin};
pub use plugin::{
    CommandDescriptor, DisplayOptions, Plugin, PluginDescriptor, PluginDispatch, PluginState,
    TimeoutEvent, infer_language_id,
};
pub use settings::{SETTINGS_OVERLAY_ID, SettingsPlugin, UiSettings};
pub use theme::{ResolvedTheme, RgbaColor, ThemeError};
