use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use slimvim_protocol::{
    ErrorCode, ProtocolError, RequestId, SystemResponse, SystemResponseEnvelope, Uri,
};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

use crate::file_service::{FileService, FileServiceError};
use crate::path_guard::resolve_candidate_within_canon_root;

const DEFAULT_EXEC_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_EXEC_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const READ_CHUNK_SIZE: usize = 8 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct ExecParams {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<Uri>,
}

pub(crate) async fn run_exec(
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

    let mut stdout_opt = child.stdout.take();
    let mut stderr_opt = child.stderr.take();
    let mut stdout_pending: Vec<u8> = Vec::new();
    let mut stderr_pending: Vec<u8> = Vec::new();
    let mut stdout_buf = [0u8; READ_CHUNK_SIZE];
    let mut stderr_buf = [0u8; READ_CHUNK_SIZE];
    let mut total_bytes: usize = 0;

    let deadline = tokio::time::Instant::now() + DEFAULT_EXEC_TIMEOUT;
    let sleep = tokio::time::sleep_until(deadline);
    tokio::pin!(sleep);

    let mut canceled = *cancel_rx.borrow();
    let mut timed_out = false;
    let mut output_capped = false;

    while !canceled && (stdout_opt.is_some() || stderr_opt.is_some()) {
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
            res = read_stream(&mut stdout_opt, &mut stdout_buf), if stdout_opt.is_some() => {
                match res {
                    Ok(0) => {
                        stdout_opt = None;
                        let tail = flush_pending_lossy(&mut stdout_pending);
                        if !tail.is_empty()
                            && outbound_tx
                                .send(SystemResponseEnvelope::new(
                                    Some(req_id.clone()),
                                    SystemResponse::ExecOutput {
                                        stdout: tail,
                                        stderr: String::new(),
                                    },
                                ))
                                .await
                                .is_err()
                        {
                            canceled = true;
                        }
                    }
                    Ok(n) => {
                        total_bytes = total_bytes.saturating_add(n);
                        if total_bytes > MAX_EXEC_OUTPUT_BYTES {
                            output_capped = true;
                            break;
                        }
                        if let Some(chunk) = stdout_buf.get(..n) {
                            let text = decode_utf8_chunk(&mut stdout_pending, chunk);
                            if !text.is_empty()
                                && outbound_tx
                                    .send(SystemResponseEnvelope::new(
                                        Some(req_id.clone()),
                                        SystemResponse::ExecOutput {
                                            stdout: text,
                                            stderr: String::new(),
                                        },
                                    ))
                                    .await
                                    .is_err()
                            {
                                canceled = true;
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
                        if !tail.is_empty()
                            && outbound_tx
                                .send(SystemResponseEnvelope::new(
                                    Some(req_id.clone()),
                                    SystemResponse::ExecOutput {
                                        stdout: String::new(),
                                        stderr: tail,
                                    },
                                ))
                                .await
                                .is_err()
                        {
                            canceled = true;
                        }
                    }
                    Ok(n) => {
                        total_bytes = total_bytes.saturating_add(n);
                        if total_bytes > MAX_EXEC_OUTPUT_BYTES {
                            output_capped = true;
                            break;
                        }
                        if let Some(chunk) = stderr_buf.get(..n) {
                            let text = decode_utf8_chunk(&mut stderr_pending, chunk);
                            if !text.is_empty()
                                && outbound_tx
                                    .send(SystemResponseEnvelope::new(
                                        Some(req_id.clone()),
                                        SystemResponse::ExecOutput {
                                            stdout: String::new(),
                                            stderr: text,
                                        },
                                    ))
                                    .await
                                    .is_err()
                            {
                                canceled = true;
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

async fn read_stream<R: tokio::io::AsyncRead + Unpin>(
    stream: &mut Option<R>,
    buf: &mut [u8],
) -> io::Result<usize> {
    match stream.as_mut() {
        Some(reader) => reader.read(buf).await,
        None => Ok(0),
    }
}

fn decode_utf8_chunk(pending: &mut Vec<u8>, chunk: &[u8]) -> String {
    pending.extend_from_slice(chunk);
    let mut out = String::new();
    loop {
        match std::str::from_utf8(pending) {
            Ok(valid) => {
                out.push_str(valid);
                pending.clear();
                break;
            }
            Err(err) => {
                let valid_len = err.valid_up_to();
                if let Some(prefix) = pending.get(..valid_len)
                    && let Ok(valid) = std::str::from_utf8(prefix)
                {
                    out.push_str(valid);
                }
                if let Some(invalid_len) = err.error_len() {
                    out.push('\u{FFFD}');
                    let drain_to = valid_len.saturating_add(invalid_len).min(pending.len());
                    pending.drain(..drain_to);
                } else {
                    pending.drain(..valid_len);
                    break;
                }
            }
        }
    }
    out
}

fn flush_pending_lossy(pending: &mut Vec<u8>) -> String {
    if pending.is_empty() {
        return String::new();
    }
    let out = String::from_utf8_lossy(pending).into_owned();
    pending.clear();
    out
}
