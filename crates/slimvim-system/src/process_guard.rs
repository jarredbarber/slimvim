use std::io;
use std::path::{Path, PathBuf};

use slimvim_protocol::{ErrorCode, ProtocolError, Uri};

use crate::file_service::FileServiceError;
use crate::path_guard::resolve_candidate_within_canon_root;

pub(crate) fn validate_command(command: &str, args: &[String]) -> Result<(), ProtocolError> {
    if command.is_empty() || command.trim().is_empty() || command.chars().any(char::is_control) {
        return Err(ProtocolError {
            code: ErrorCode::InvalidRequest,
            message: "command must be non-empty and must not contain control characters"
                .to_owned(),
            retryable: false,
        });
    }

    if args.iter().any(|arg| arg.contains('\0')) {
        return Err(ProtocolError {
            code: ErrorCode::InvalidRequest,
            message: "command arguments must not contain NUL bytes".to_owned(),
            retryable: false,
        });
    }

    Ok(())
}

pub(crate) fn resolve_cwd_within_canon_root(
    canon_root: &Path,
    cwd: Option<&Uri>,
) -> Result<PathBuf, FileServiceError> {
    let Some(uri) = cwd else {
        return Ok(canon_root.to_path_buf());
    };
    if !uri.is_file() {
        return Err(FileServiceError::UnsupportedScheme);
    }
    let resolved = resolve_candidate_within_canon_root(canon_root, Path::new(uri.path()))?;
    let meta = std::fs::metadata(&resolved)?;
    if !meta.is_dir() {
        return Err(FileServiceError::NotDirectory);
    }
    Ok(resolved)
}

pub(crate) fn map_spawn_error(command: &str, err: &io::Error) -> ProtocolError {
    let code = match err.kind() {
        io::ErrorKind::NotFound => ErrorCode::NotFound,
        io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
        _ => ErrorCode::IoError,
    };
    ProtocolError {
        code,
        message: format!("failed to spawn '{command}': {err}"),
        retryable: false,
    }
}
