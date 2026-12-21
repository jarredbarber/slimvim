use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use slimvim_protocol::{
    ErrorCode, LspStreamCancel, LspStreamChunk, LspStreamExit, LspStreamStart, ProtocolError, Uri,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, broadcast, oneshot, watch};

use crate::file_service::FileServiceError;
use crate::path_guard::resolve_candidate_within_canon_root;
use crate::provider::{SystemError, SystemEvent};
use crate::utf8_stream::{decode_utf8_chunk, flush_pending_lossy};

const READ_CHUNK_SIZE: usize = 8 * 1024;
const CANCEL_REAP_TIMEOUT: Duration = Duration::from_secs(2);

struct ActiveLspStream {
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
    cancel_tx: watch::Sender<bool>,
    done_rx: watch::Receiver<bool>,
    abort_handle: tokio::task::AbortHandle,
}

struct DoneGuard(watch::Sender<bool>);

impl Drop for DoneGuard {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

/// Manages local language-server stdio subprocesses within a canonical workspace root.
#[derive(Clone)]
pub struct LspStreamManager {
    canon_root: std::path::PathBuf,
    events_tx: broadcast::Sender<SystemEvent>,
    streams: Arc<Mutex<HashMap<u64, ActiveLspStream>>>,
}

impl LspStreamManager {
    #[must_use]
    pub fn new(canon_root: std::path::PathBuf, events_tx: broadcast::Sender<SystemEvent>) -> Self {
        Self {
            canon_root,
            events_tx,
            streams: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn start(&self, req: LspStreamStart) -> Result<u64, SystemError> {
        let (stream_id, ready_tx) = self.start_gated(req).await?;
        let _ = ready_tx.send(());
        Ok(stream_id)
    }

    pub async fn start_gated(
        &self,
        req: LspStreamStart,
    ) -> Result<(u64, oneshot::Sender<()>), SystemError> {
        if req.command.is_empty()
            || req.command.trim().is_empty()
            || req.command.chars().any(char::is_control)
        {
            return Err(SystemError::from_protocol(ProtocolError {
                code: ErrorCode::InvalidRequest,
                message: "LSP command must be non-empty and must not contain control characters"
                    .to_owned(),
                retryable: false,
            }));
        }

        if req.args.iter().any(|arg| arg.contains('\0')) {
            return Err(SystemError::from_protocol(ProtocolError {
                code: ErrorCode::InvalidRequest,
                message: "LSP arguments must not contain NUL bytes".to_owned(),
                retryable: false,
            }));
        }

        let resolved_cwd = resolve_lsp_cwd(&self.canon_root, req.root_uri.as_ref())?;

        {
            let guard = self
                .streams
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.contains_key(&req.stream_id) {
                return Err(SystemError::from_protocol(ProtocolError {
                    code: ErrorCode::InvalidRequest,
                    message: format!("LSP stream {} is already active", req.stream_id),
                    retryable: false,
                }));
            }
        }

        let mut cmd = Command::new(&req.command);
        cmd.args(&req.args)
            .current_dir(&resolved_cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|err| {
            let code = match err.kind() {
                io::ErrorKind::NotFound => ErrorCode::NotFound,
                io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
                _ => ErrorCode::IoError,
            };
            SystemError::from_protocol(ProtocolError {
                code,
                message: format!("failed to spawn LSP command '{}': {err}", req.command),
                retryable: false,
            })
        })?;

        let stdin = Arc::new(AsyncMutex::new(child.stdin.take()));
        let stdout_opt = child.stdout.take();
        let stderr_opt = child.stderr.take();

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (done_tx, done_rx) = watch::channel(false);
        let (ready_tx, ready_rx) = oneshot::channel::<()>();

        let stream_id = req.stream_id;
        let events_tx = self.events_tx.clone();
        let streams_ref = Arc::clone(&self.streams);

        let join_handle = tokio::spawn(async move {
            let _done = DoneGuard(done_tx);
            let _ = ready_rx.await;
            run_lsp_stdio_loop(
                stream_id,
                child,
                stdout_opt,
                stderr_opt,
                events_tx,
                cancel_rx,
            )
            .await;
            let mut guard = streams_ref
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(&stream_id);
        });

        let mut guard = self
            .streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.contains_key(&stream_id) {
            let _ = cancel_tx.send(true);
            join_handle.abort();
            return Err(SystemError::from_protocol(ProtocolError {
                code: ErrorCode::InvalidRequest,
                message: format!("LSP stream {stream_id} is already active"),
                retryable: false,
            }));
        }

        guard.insert(
            stream_id,
            ActiveLspStream {
                stdin,
                cancel_tx,
                done_rx,
                abort_handle: join_handle.abort_handle(),
            },
        );

        Ok((stream_id, ready_tx))
    }

    pub async fn send_chunk(&self, chunk: LspStreamChunk) -> Result<(), SystemError> {
        if chunk.is_stderr {
            return Err(SystemError::from_protocol(ProtocolError {
                code: ErrorCode::InvalidRequest,
                message: "inbound LSP stdin chunk cannot have is_stderr=true".to_owned(),
                retryable: false,
            }));
        }

        let stdin_arc = {
            let guard = self
                .streams
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get(&chunk.stream_id)
                .map(|entry| Arc::clone(&entry.stdin))
        }
        .ok_or_else(|| {
            SystemError::from_protocol(ProtocolError {
                code: ErrorCode::NotFound,
                message: format!("LSP stream {} not found", chunk.stream_id),
                retryable: false,
            })
        })?;

        let mut stdin_guard = stdin_arc.lock().await;
        let Some(stdin) = stdin_guard.as_mut() else {
            return Err(SystemError::from_protocol(ProtocolError {
                code: ErrorCode::IoError,
                message: format!("LSP stream {} stdin is closed", chunk.stream_id),
                retryable: false,
            }));
        };

        stdin
            .write_all(chunk.payload.as_bytes())
            .await
            .map_err(|err| {
                SystemError::from_protocol(ProtocolError {
                    code: ErrorCode::IoError,
                    message: format!("failed writing to LSP stdin: {err}"),
                    retryable: false,
                })
            })?;
        stdin.flush().await.map_err(|err| {
            SystemError::from_protocol(ProtocolError {
                code: ErrorCode::IoError,
                message: format!("failed flushing LSP stdin: {err}"),
                retryable: false,
            })
        })?;

        Ok(())
    }

    pub async fn cancel(&self, cancel: LspStreamCancel) -> Result<u64, SystemError> {
        let entry = {
            let mut guard = self
                .streams
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(&cancel.stream_id)
        };

        let Some(mut stream) = entry else {
            return Err(SystemError::from_protocol(ProtocolError {
                code: ErrorCode::NotFound,
                message: format!("LSP stream {} not found", cancel.stream_id),
                retryable: false,
            }));
        };

        {
            let mut stdin_guard = stream.stdin.lock().await;
            *stdin_guard = None;
        }
        let _ = stream.cancel_tx.send(true);
        if tokio::time::timeout(CANCEL_REAP_TIMEOUT, stream.done_rx.wait_for(|&done| done))
            .await
            .is_err()
        {
            stream.abort_handle.abort();
        }

        Ok(cancel.stream_id)
    }

    pub async fn shutdown_all(&self) {
        let streams: Vec<ActiveLspStream> = {
            let mut guard = self
                .streams
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.drain().map(|(_, s)| s).collect()
        };

        for mut stream in streams {
            {
                let mut stdin_guard = stream.stdin.lock().await;
                *stdin_guard = None;
            }
            let _ = stream.cancel_tx.send(true);
            if tokio::time::timeout(CANCEL_REAP_TIMEOUT, stream.done_rx.wait_for(|&done| done))
                .await
                .is_err()
            {
                stream.abort_handle.abort();
            }
        }
    }

    pub fn cancel_all_sync(&self) {
        let mut guard = self
            .streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (_, stream) in guard.drain() {
            let _ = stream.cancel_tx.send(true);
            stream.abort_handle.abort();
        }
    }

    #[must_use]
    pub fn active_count(&self) -> usize {
        self.streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

fn resolve_lsp_cwd(
    canon_root: &Path,
    root_uri: Option<&Uri>,
) -> Result<std::path::PathBuf, SystemError> {
    let Some(uri) = root_uri else {
        return Ok(canon_root.to_path_buf());
    };
    if !uri.is_file() {
        return Err(FileServiceError::UnsupportedScheme.into());
    }
    let resolved = resolve_candidate_within_canon_root(canon_root, Path::new(uri.path()))
        .map_err(FileServiceError::from)?;
    let meta = std::fs::metadata(&resolved).map_err(FileServiceError::from)?;
    if !meta.is_dir() {
        return Err(FileServiceError::NotDirectory.into());
    }
    Ok(resolved)
}

async fn run_lsp_stdio_loop(
    stream_id: u64,
    mut child: tokio::process::Child,
    mut stdout_opt: Option<tokio::process::ChildStdout>,
    mut stderr_opt: Option<tokio::process::ChildStderr>,
    events_tx: broadcast::Sender<SystemEvent>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let mut stdout_pending = Vec::new();
    let mut stderr_pending = Vec::new();
    let mut stdout_buf = [0_u8; READ_CHUNK_SIZE];
    let mut stderr_buf = [0_u8; READ_CHUNK_SIZE];
    let mut canceled = *cancel_rx.borrow();

    while !canceled && (stdout_opt.is_some() || stderr_opt.is_some()) {
        tokio::select! {
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    canceled = true;
                }
            }
            res = read_stream(&mut stdout_opt, &mut stdout_buf), if stdout_opt.is_some() => {
                match res {
                    Ok(0) => {
                        stdout_opt = None;
                        let tail = flush_pending_lossy(&mut stdout_pending);
                        if !tail.is_empty() {
                            let _ = events_tx.send(SystemEvent::LspStreamChunk(LspStreamChunk {
                                stream_id,
                                payload: tail,
                                is_stderr: false,
                            }));
                        }
                    }
                    Ok(n) => {
                        if let Some(chunk) = stdout_buf.get(..n) {
                            let payload = decode_utf8_chunk(&mut stdout_pending, chunk);
                            if !payload.is_empty() {
                                let _ = events_tx.send(SystemEvent::LspStreamChunk(LspStreamChunk {
                                    stream_id,
                                    payload,
                                    is_stderr: false,
                                }));
                            }
                        }
                    }
                    Err(_) => {
                        stdout_opt = None;
                    }
                }
            }
            res = read_stream(&mut stderr_opt, &mut stderr_buf), if stderr_opt.is_some() => {
                match res {
                    Ok(0) => {
                        stderr_opt = None;
                        let tail = flush_pending_lossy(&mut stderr_pending);
                        if !tail.is_empty() {
                            let _ = events_tx.send(SystemEvent::LspStreamChunk(LspStreamChunk {
                                stream_id,
                                payload: tail,
                                is_stderr: true,
                            }));
                        }
                    }
                    Ok(n) => {
                        if let Some(chunk) = stderr_buf.get(..n) {
                            let payload = decode_utf8_chunk(&mut stderr_pending, chunk);
                            if !payload.is_empty() {
                                let _ = events_tx.send(SystemEvent::LspStreamChunk(LspStreamChunk {
                                    stream_id,
                                    payload,
                                    is_stderr: true,
                                }));
                            }
                        }
                    }
                    Err(_) => {
                        stderr_opt = None;
                    }
                }
            }
        }
    }

    let (exit_code, reason) = if canceled {
        let _ = child.kill().await;
        let code = child.wait().await.ok().and_then(|s| s.code());
        (code, Some("canceled".to_owned()))
    } else {
        let code = tokio::select! {
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    let _ = child.kill().await;
                    let code = child.wait().await.ok().and_then(|s| s.code());
                    (code, Some("canceled".to_owned()))
                } else {
                    let code = child.wait().await.ok().and_then(|s| s.code());
                    (code, None)
                }
            }
            status = child.wait() => {
                (status.ok().and_then(|s| s.code()), None)
            }
        };
        code
    };

    let _ = events_tx.send(SystemEvent::LspStreamExit(LspStreamExit {
        stream_id,
        exit_code,
        reason,
    }));
}

async fn read_stream<R: tokio::io::AsyncRead + Unpin>(
    stream: &mut Option<R>,
    buf: &mut [u8],
) -> io::Result<usize> {
    match stream.as_mut() {
        Some(reader) => reader.read(buf).await,
        None => Ok(0),
    }
}
