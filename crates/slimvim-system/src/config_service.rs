use std::path::Path;

use slimvim_config::parse_config_auto;
use slimvim_protocol::{ConfigFile, ErrorCode, ProtocolError, SystemResponse};

use crate::path_guard::{PathGuardError, resolve_within_root};

pub const WORKSPACE_CONFIG_CANDIDATES: &[&str] =
    &[".slimvim.toml", ".slimvim.json", "slimvim.toml", "slimvim.json"];

/// Loads workspace configuration from `WORKSPACE_CONFIG_CANDIDATES` within `workspace_root`,
/// returning `ConfigFile::default()` if no candidate exists.
pub fn load_workspace_config(workspace_root: &Path) -> Result<ConfigFile, ProtocolError> {
    for candidate in WORKSPACE_CONFIG_CANDIDATES {
        match resolve_within_root(workspace_root, Path::new(candidate)) {
            Ok(path) => {
                let meta = std::fs::metadata(&path).map_err(|err| ProtocolError {
                    code: ErrorCode::IoError,
                    message: format!("failed to stat config '{candidate}': {err}"),
                    retryable: false,
                })?;
                if !meta.is_file() {
                    return Err(ProtocolError {
                        code: ErrorCode::InvalidRequest,
                        message: format!("config path '{candidate}' is not a regular file"),
                        retryable: false,
                    });
                }
                let raw = std::fs::read_to_string(&path).map_err(|err| ProtocolError {
                    code: ErrorCode::InvalidRequest,
                    message: format!("failed to read config '{candidate}': {err}"),
                    retryable: false,
                })?;
                return parse_config_auto(&raw).map_err(|err| ProtocolError {
                    code: ErrorCode::InvalidRequest,
                    message: format!("invalid config '{candidate}': {err}"),
                    retryable: false,
                });
            }
            Err(PathGuardError::NotFound) => continue,
            Err(PathGuardError::OutsideRoot | PathGuardError::Traversal) => {
                return Err(ProtocolError {
                    code: ErrorCode::PathOutsideRoot,
                    message: format!("config path '{candidate}' resolves outside workspace root"),
                    retryable: false,
                });
            }
            Err(err) => {
                return Err(ProtocolError {
                    code: ErrorCode::InvalidRequest,
                    message: format!("invalid config path '{candidate}': {err}"),
                    retryable: false,
                });
            }
        }
    }

    Ok(ConfigFile::default())
}

/// Converts `load_workspace_config` into a wire `SystemResponse::Config` or `SystemResponse::Error`.
#[must_use]
pub fn load_workspace_config_response(workspace_root: &Path) -> SystemResponse {
    match load_workspace_config(workspace_root) {
        Ok(config) => SystemResponse::Config(Box::new(config)),
        Err(err) => SystemResponse::Error(err),
    }
}
