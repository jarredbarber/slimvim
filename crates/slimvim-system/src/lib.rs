#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

pub mod bridge;
pub mod client;
pub mod config_service;
pub mod exec_service;
pub mod file_service;
pub mod local;
pub mod lsp_service;
pub mod nvim_theme;
pub mod path_guard;
mod process_guard;
pub mod provider;
pub mod search_service;
pub mod task_guard;
pub mod utf8_stream;
pub mod watch_service;

/// Default maximum editable file size in bytes (16 MiB).
pub const DEFAULT_MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Minimum WebSocket message/frame limit in bytes (32 MiB).
pub const MIN_WS_PAYLOAD_LIMIT: usize = 32 * 1024 * 1024;

/// Computes the WebSocket message/frame size limit from `max_file_bytes`,
/// allowing room for JSON envelope overhead above `MIN_WS_PAYLOAD_LIMIT`.
#[must_use]
pub fn ws_payload_limit(max_file_bytes: u64) -> usize {
    usize::try_from(max_file_bytes)
        .unwrap_or(usize::MAX)
        .saturating_mul(2)
        .max(MIN_WS_PAYLOAD_LIMIT)
}

pub use bridge::SystemBridge;
pub use client::SystemClient;
pub use config_service::{
    WORKSPACE_CONFIG_CANDIDATES, load_workspace_config, load_workspace_config_response,
};
pub use file_service::{FileService, FileServiceError, RevisionCache};
pub use local::LocalSystem;
pub use lsp_service::LspStreamManager;
pub use nvim_theme::{
    NVIM_QUERY_GROUPS, NvimImportError, NvimImportOptions, build_nvim_hl_lua_script,
    import_neovim_colorscheme, import_neovim_colorscheme_with_options, parse_nvim_hl_json,
};
pub use path_guard::{
    PathGuardError, canonicalize_root, resolve_candidate_within_canon_root,
    resolve_child_in_verified_dir, resolve_removed_within_canon_root,
    resolve_target_within_canon_root, resolve_within_canon_root, resolve_within_root,
};
pub use provider::{
    BoxFuture, ExecResult, ListResult, ReadResult, RenameResult, SearchResult, SystemError,
    SystemEvent, SystemProvider, SystemStream, WriteCasResult,
};
pub use watch_service::WatchManager;

#[cfg(test)]
mod tests {
    use super::{DEFAULT_MAX_FILE_BYTES, MIN_WS_PAYLOAD_LIMIT, ws_payload_limit};

    #[test]
    fn ws_payload_limit_respects_floor_and_doubling() {
        assert_eq!(ws_payload_limit(0), MIN_WS_PAYLOAD_LIMIT);
        assert_eq!(ws_payload_limit(1024), MIN_WS_PAYLOAD_LIMIT);
        assert_eq!(ws_payload_limit(DEFAULT_MAX_FILE_BYTES), 32 * 1024 * 1024);
        assert_eq!(ws_payload_limit(64 * 1024 * 1024), 128 * 1024 * 1024);
        assert_eq!(ws_payload_limit(u64::MAX), usize::MAX);
    }
}
