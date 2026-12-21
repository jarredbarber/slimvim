use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use slimvim_protocol::{
    ErrorCode, ProtocolError, RequestId, SystemResponse, SystemResponseEnvelope, Uri,
};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

use crate::file_service::{FileService, FileServiceError};
use crate::path_guard::resolve_candidate_within_canon_root;
use crate::utf8_stream::{PipeRead, Utf8Pipe};

const DEFAULT_EXEC_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_EXEC_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ExecParams {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<Uri>,
}

pub async fn run_exec(
    file_service: FileService,
    params: ExecParams,
    req_id: RequestId,
    outbound_tx: mpsc::Sender<SystemResponseEnvelope>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    if params.command.is_empty()
        || params.command.trim().is_empty()
        || params.command.chars().any(char::is_control)
    {
        let _ = outbound_tx
            .send(SystemResponseEnvelope::new(
                Some(req_id),
                SystemResponse::Error(ProtocolError {
                    code: ErrorCode::InvalidRequest,
                    message: "command must be non-empty and must not contain control characters"
                        .to_owned(),
                    retryable: false,
                }),
            ))
            .await;
        return;
    }

    if params.args.iter().any(|arg| arg.contains('\0')) {
        let _ = outbound_tx
            .send(SystemResponseEnvelope::new(
                Some(req_id),
                SystemResponse::Error(ProtocolError {
                    code: ErrorCode::InvalidRequest,
                    message: "command arguments must not contain NUL bytes".to_owned(),
                    retryable: false,
                }),
            ))
            .await;
        return;
    }

    let resolved_cwd = match resolve_exec_cwd(&file_service, params.cwd.as_ref()) {
        Ok(cwd) => cwd,
        Err(err) => {
            let _ = outbound_tx
                .send(SystemResponseEnvelope::new(
                    Some(req_id),
                    SystemResponse::Error(err.to_protocol_error()),
                ))
                .await;
            return;
        }
    };

    let mut cmd = Command::new(&params.command);
    cmd.args(&params.args)
        .current_dir(&resolved_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            let code = match err.kind() {
                io::ErrorKind::NotFound => ErrorCode::NotFound,
                io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
                _ => ErrorCode::IoError,
            };
            let _ = outbound_tx
                .send(SystemResponseEnvelope::new(
                    Some(req_id),
                    SystemResponse::Error(ProtocolError {
                        code,
                        message: format!("failed to spawn '{}': {err}", params.command),
                        retryable: false,
                    }),
                ))
                .await;
            return;
        }
    };

    let mut stdout: Utf8Pipe<_> = Utf8Pipe::new(child.stdout.take());
    let mut stderr: Utf8Pipe<_> = Utf8Pipe::new(child.stderr.take());
    let mut total_bytes: usize = 0;

    let deadline = tokio::time::Instant::now() + DEFAULT_EXEC_TIMEOUT;
    let sleep = tokio::time::sleep_until(deadline);
    tokio::pin!(sleep);

    let mut canceled = *cancel_rx.borrow();
    let mut timed_out = false;
    let mut output_capped = false;

    while !canceled && (stdout.is_open() || stderr.is_open()) {
        tokio::select! {
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    canceled = true;
                }
            }
            () = &mut sleep => {
                timed_out = true;
                break;
            }
            read = stdout.next_chunk(), if stdout.is_open() => {
                match handle_exec_pipe_read(read, &mut total_bytes, &req_id, &outbound_tx, false).await {
                    ExecPipeStep::Continue => {}
                    ExecPipeStep::Canceled => canceled = true,
                    ExecPipeStep::OutputCapped => {
                        output_capped = true;
                        break;
                    }
                }
            }
            read = stderr.next_chunk(), if stderr.is_open() => {
                match handle_exec_pipe_read(read, &mut total_bytes, &req_id, &outbound_tx, true).await {
                    ExecPipeStep::Continue => {}
                    ExecPipeStep::Canceled => canceled = true,
                    ExecPipeStep::OutputCapped => {
                        output_capped = true;
                        break;
                    }
                }
            }
        }
    }

    if canceled {
        let _ = child.kill().await;
        let _ = child.wait().await;
        return;
    }

    if timed_out {
        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = outbound_tx
            .send(SystemResponseEnvelope::new(
                Some(req_id),
                SystemResponse::Error(ProtocolError {
                    code: ErrorCode::IoError,
                    message: "command execution timed out".to_owned(),
                    retryable: false,
                }),
            ))
            .await;
        return;
    }

    if output_capped {
        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = outbound_tx
            .send(SystemResponseEnvelope::new(
                Some(req_id),
                SystemResponse::Error(ProtocolError {
                    code: ErrorCode::FileTooLarge,
                    message: format!("command output exceeded {MAX_EXEC_OUTPUT_BYTES} byte cap"),
                    retryable: false,
                }),
            ))
            .await;
        return;
    }

    let exit_code = tokio::select! {
        changed = cancel_rx.changed() => {
            if changed.is_err() || *cancel_rx.borrow() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return;
            }
            child.wait().await.ok().and_then(|s| s.code())
        }
        status = child.wait() => {
            status.ok().and_then(|s| s.code())
        }
    };

    let _ = outbound_tx
        .send(SystemResponseEnvelope::new(
            Some(req_id),
            SystemResponse::ExecDone { exit_code },
        ))
        .await;
}

fn resolve_exec_cwd(
    file_service: &FileService,
    cwd: Option<&Uri>,
) -> Result<PathBuf, FileServiceError> {
    let Some(uri) = cwd else {
        return Ok(file_service.canon_root().to_path_buf());
    };
    if !uri.is_file() {
        return Err(FileServiceError::UnsupportedScheme);
    }
    let resolved =
        resolve_candidate_within_canon_root(file_service.canon_root(), Path::new(uri.path()))?;
    let meta = std::fs::metadata(&resolved)?;
    if !meta.is_dir() {
        return Err(FileServiceError::NotDirectory);
    }
    Ok(resolved)
}

enum ExecPipeStep {
    Continue,
    Canceled,
    OutputCapped,
}

async fn handle_exec_pipe_read(
    read: PipeRead,
    total_bytes: &mut usize,
    req_id: &RequestId,
    outbound_tx: &mpsc::Sender<SystemResponseEnvelope>,
    is_stderr: bool,
) -> ExecPipeStep {
    let text = match read {
        PipeRead::Data { raw_bytes, text } => {
            *total_bytes = total_bytes.saturating_add(raw_bytes);
            if *total_bytes > MAX_EXEC_OUTPUT_BYTES {
                return ExecPipeStep::OutputCapped;
            }
            let Some(text) = text else {
                return ExecPipeStep::Continue;
            };
            text
        }
        PipeRead::Closed { tail: Some(tail) } => tail,
        PipeRead::Closed { tail: None } => return ExecPipeStep::Continue,
    };

    let response = if is_stderr {
        SystemResponse::ExecOutput {
            stdout: String::new(),
            stderr: text,
        }
    } else {
        SystemResponse::ExecOutput {
            stdout: text,
            stderr: String::new(),
        }
    };

    if outbound_tx
        .send(SystemResponseEnvelope::new(Some(req_id.clone()), response))
        .await
        .is_err()
    {
        ExecPipeStep::Canceled
    } else {
        ExecPipeStep::Continue
    }
}
