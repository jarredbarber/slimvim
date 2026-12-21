use std::future::Future;
use std::pin::Pin;

use slimvim_protocol::{
    BaseRevision, ConfigFile, ConflictInfo, ErrorCode, FileMetadata, LspStreamCancel,
    LspStreamChunk, LspStreamExit, LspStreamStart, ProtocolError, RequestId, SearchMatch,
    SystemResponse, Uri, WatchEvent,
};
use tokio::sync::{broadcast, mpsc};

use crate::file_service::FileServiceError;

/// Object-safe boxed future alias used by `SystemProvider`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Unified error type across in-process `LocalSystem` and remote `SystemClient`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SystemError {
    #[error("{code:?}: {message}")]
    Protocol {
        code: ErrorCode,
        message: String,
        retryable: bool,
    },
    #[error("transport error: {0}")]
    Transport(String),
    #[error("connection closed: {0}")]
    Disconnected(String),
    #[error("request canceled")]
    Canceled,
    #[error("unexpected response: {0}")]
    UnexpectedResponse(String),
}

impl SystemError {
    #[must_use]
    pub fn from_protocol(err: ProtocolError) -> Self {
        Self::Protocol {
            code: err.code,
            message: err.message,
            retryable: err.retryable,
        }
    }

    #[must_use]
    pub fn to_protocol_error(&self) -> ProtocolError {
        match self {
            Self::Protocol {
                code,
                message,
                retryable,
            } => ProtocolError {
                code: *code,
                message: message.clone(),
                retryable: *retryable,
            },
            Self::Transport(msg) | Self::Disconnected(msg) => ProtocolError {
                code: ErrorCode::IoError,
                message: msg.clone(),
                retryable: true,
            },
            Self::Canceled => ProtocolError {
                code: ErrorCode::Canceled,
                message: "request canceled".to_owned(),
                retryable: false,
            },
            Self::UnexpectedResponse(msg) => ProtocolError {
                code: ErrorCode::Internal,
                message: msg.clone(),
                retryable: false,
            },
        }
    }

    #[must_use]
    pub const fn error_code(&self) -> ErrorCode {
        match self {
            Self::Protocol { code, .. } => *code,
            Self::Transport(_) | Self::Disconnected(_) => ErrorCode::IoError,
            Self::Canceled => ErrorCode::Canceled,
            Self::UnexpectedResponse(_) => ErrorCode::Internal,
        }
    }

    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::Protocol { retryable, .. } => *retryable,
            Self::Transport(_) | Self::Disconnected(_) => true,
            Self::Canceled | Self::UnexpectedResponse(_) => false,
        }
    }
}

impl From<ProtocolError> for SystemError {
    fn from(err: ProtocolError) -> Self {
        Self::from_protocol(err)
    }
}

impl From<FileServiceError> for SystemError {
    fn from(err: FileServiceError) -> Self {
        Self::from_protocol(err.to_protocol_error())
    }
}

/// Unsolicited host notifications emitted by a `SystemProvider`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemEvent {
    Watch(WatchEvent),
    LspStreamChunk(LspStreamChunk),
    LspStreamExit(LspStreamExit),
}

impl SystemEvent {
    #[must_use]
    pub fn into_response(self) -> SystemResponse {
        match self {
            Self::Watch(ev) => SystemResponse::WatchEvent(ev),
            Self::LspStreamChunk(chunk) => SystemResponse::LspStreamChunk(chunk),
            Self::LspStreamExit(exit) => SystemResponse::LspStreamExit(exit),
        }
    }
}

/// Result of a `SystemProvider::read` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadResult {
    pub uri: Uri,
    pub content: String,
    pub base_revision: BaseRevision,
    pub metadata: FileMetadata,
}

/// Result of a `SystemProvider::write_cas` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteCasResult {
    Ok {
        uri: Uri,
        base_revision: BaseRevision,
        metadata: FileMetadata,
    },
    Conflict(ConflictInfo),
}

/// Result of a `SystemProvider::list` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListResult {
    pub uri: Uri,
    pub entries: Vec<FileMetadata>,
}

/// Result of a `SystemProvider::rename` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameResult {
    pub from: Uri,
    pub to: Uri,
}

/// Collected result of a streaming `SystemProvider::search` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    pub matches: Vec<SearchMatch>,
    pub total_matches: u64,
    pub truncated: bool,
}

/// Collected result of a streaming `SystemProvider::exec` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
}

/// Streaming response handle for `search` and `exec` operations.
pub struct SystemStream {
    request_id: RequestId,
    rx: mpsc::Receiver<Result<SystemResponse, SystemError>>,
}

impl SystemStream {
    #[must_use]
    pub fn new(
        request_id: RequestId,
        rx: mpsc::Receiver<Result<SystemResponse, SystemError>>,
    ) -> Self {
        Self { request_id, rx }
    }

    #[must_use]
    pub const fn request_id(&self) -> &RequestId {
        &self.request_id
    }

    pub async fn recv(&mut self) -> Option<Result<SystemResponse, SystemError>> {
        self.rx.recv().await
    }

    pub async fn collect_search(mut self) -> Result<SearchResult, SystemError> {
        let mut matches = Vec::new();
        while let Some(item) = self.recv().await {
            match item? {
                SystemResponse::SearchMatch(m) => matches.push(m),
                SystemResponse::SearchDone {
                    total_matches,
                    truncated,
                } => {
                    return Ok(SearchResult {
                        matches,
                        total_matches,
                        truncated,
                    });
                }
                SystemResponse::Canceled { .. } => return Err(SystemError::Canceled),
                SystemResponse::Error(err) => return Err(SystemError::from_protocol(err)),
                other => {
                    return Err(SystemError::UnexpectedResponse(format!(
                        "expected search response, got {other:?}"
                    )));
                }
            }
        }
        Err(SystemError::Canceled)
    }

    pub async fn collect_exec(mut self) -> Result<ExecResult, SystemError> {
        let mut stdout = String::new();
        let mut stderr = String::new();
        while let Some(item) = self.recv().await {
            match item? {
                SystemResponse::ExecOutput {
                    stdout: out,
                    stderr: err,
                } => {
                    stdout.push_str(&out);
                    stderr.push_str(&err);
                }
                SystemResponse::ExecDone { exit_code } => {
                    return Ok(ExecResult {
                        stdout,
                        stderr,
                        exit_code,
                    });
                }
                SystemResponse::Canceled { .. } => return Err(SystemError::Canceled),
                SystemResponse::Error(err) => return Err(SystemError::from_protocol(err)),
                other => {
                    return Err(SystemError::UnexpectedResponse(format!(
                        "expected exec response, got {other:?}"
                    )));
                }
            }
        }
        Err(SystemError::Canceled)
    }
}

/// Object-safe asynchronous boundary for host filesystem, watch, search, exec, config, and LSP I/O.
pub trait SystemProvider: Send + Sync {
    fn stat<'a>(&'a self, uri: &'a Uri) -> BoxFuture<'a, Result<FileMetadata, SystemError>>;

    fn read<'a>(&'a self, uri: &'a Uri) -> BoxFuture<'a, Result<ReadResult, SystemError>>;

    fn write_cas<'a>(
        &'a self,
        uri: &'a Uri,
        expected_base: Option<BaseRevision>,
        content: &'a str,
    ) -> BoxFuture<'a, Result<WriteCasResult, SystemError>>;

    fn list<'a>(
        &'a self,
        uri: &'a Uri,
        recursive: bool,
    ) -> BoxFuture<'a, Result<ListResult, SystemError>>;

    fn rename<'a>(
        &'a self,
        from: &'a Uri,
        to: &'a Uri,
    ) -> BoxFuture<'a, Result<RenameResult, SystemError>>;

    fn remove<'a>(&'a self, uri: &'a Uri) -> BoxFuture<'a, Result<Uri, SystemError>>;

    fn watch<'a>(
        &'a self,
        uri: &'a Uri,
        recursive: bool,
    ) -> BoxFuture<'a, Result<Uri, SystemError>>;

    fn unwatch<'a>(&'a self, uri: &'a Uri) -> BoxFuture<'a, Result<Uri, SystemError>>;

    fn search(
        &self,
        query: String,
        root: Option<Uri>,
        case_sensitive: bool,
        max_results: Option<u32>,
    ) -> BoxFuture<'_, Result<SystemStream, SystemError>>;

    fn exec(
        &self,
        command: String,
        args: Vec<String>,
        cwd: Option<Uri>,
    ) -> BoxFuture<'_, Result<SystemStream, SystemError>>;

    fn lsp_stream_start(&self, req: LspStreamStart) -> BoxFuture<'_, Result<u64, SystemError>>;

    fn lsp_stream_chunk(&self, chunk: LspStreamChunk) -> BoxFuture<'_, Result<(), SystemError>>;

    fn lsp_stream_cancel(&self, cancel: LspStreamCancel)
    -> BoxFuture<'_, Result<u64, SystemError>>;

    fn get_config(&self) -> BoxFuture<'_, Result<ConfigFile, SystemError>>;

    fn cancel<'a>(
        &'a self,
        target_id: &'a RequestId,
    ) -> BoxFuture<'a, Result<RequestId, SystemError>>;

    fn subscribe_events(&self) -> broadcast::Receiver<SystemEvent>;
}
