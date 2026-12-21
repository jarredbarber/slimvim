#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

pub mod bridge;
pub mod client;
pub mod config_service;
pub mod exec_service;
pub mod file_service;
pub mod local;
pub mod lsp_service;
pub mod path_guard;
pub mod provider;
pub mod search_service;
pub mod utf8_stream;
pub mod watch_service;

pub use bridge::SystemBridge;
pub use client::SystemClient;
pub use config_service::{
    WORKSPACE_CONFIG_CANDIDATES, load_workspace_config, load_workspace_config_response,
};
pub use file_service::{FileService, FileServiceError, RevisionCache};
pub use local::LocalSystem;
pub use lsp_service::LspStreamManager;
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
