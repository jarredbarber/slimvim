#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

//! Shared wire protocol types, URI identifiers, and JSON-RPC envelopes
//! shared by `editor` and `slimvim-daemon`.

pub mod messages;
pub mod uri;

pub use messages::{
    BaseRevision, ConfigFile, ConflictInfo, ErrorCode, FileMetadata, JSONRPC_VERSION,
    KeymapBinding, LspStreamCancel, LspStreamChunk, LspStreamExit, LspStreamStart, ProtocolError,
    RequestId, SearchMatch, SearchSubmatch, SystemRequest, SystemRequestEnvelope, SystemResponse,
    SystemResponseEnvelope, ThemeAppearance, ThemeTokens, WatchEvent,
};
pub use uri::{Uri, UriError, UriScheme};
