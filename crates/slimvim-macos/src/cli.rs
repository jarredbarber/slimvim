use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use clap::Parser;
use slimvim_protocol::{Uri, UriError};
use thiserror::Error;

/// Command-line arguments for the `slimvim` native macOS editor.
#[derive(Debug, Clone, PartialEq, Parser)]
#[command(name = "slimvim", about = "Local-first editor (winit + wgpu Metal)")]
pub struct CliArgs {
    /// Optional file path or URI (`file://...`, `mem://...`) to open.
    pub file: Option<String>,

    /// Connect to a remote `slimvim-daemon` WebSocket URL (`ws://...` or `wss://...`).
    #[arg(long, value_name = "WS_URL")]
    pub remote: Option<String>,

    /// Workspace root directory for local mode (defaults to cwd or file parent).
    #[arg(long, value_name = "DIR")]
    pub workspace: Option<PathBuf>,

    /// Primary monospace font file (.ttf/.otf).
    #[arg(long, value_name = "PATH")]
    pub font: Option<PathBuf>,

    /// Fallback Nerd Font Symbols font file (.ttf/.otf).
    #[arg(long, value_name = "PATH")]
    pub fallback_font: Option<PathBuf>,

    /// Logical font size in points/CSS pixels.
    #[arg(long, default_value_t = 14.0)]
    pub font_size: f32,

    /// Line height multiplier.
    #[arg(long, default_value_t = 1.25)]
    pub line_height: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchMode {
    Local { workspace_root: PathBuf },
    Remote { ws_url: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchTarget {
    pub mode: LaunchMode,
    pub initial_uri: Uri,
    pub language_id: Option<String>,
}

#[derive(Debug, Error)]
pub enum CliError {
    #[error("failed to resolve current directory: {0}")]
    CurrentDir(#[from] std::io::Error),
    #[error("invalid URI: {0}")]
    InvalidUri(#[from] UriError),
    #[error("invalid remote URL '{0}': expected ws:// or wss://")]
    InvalidRemoteUrl(String),
}

pub fn parse_args_from<I, T>(iter: I) -> Result<CliArgs, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    CliArgs::try_parse_from(iter)
}

impl CliArgs {
    pub fn resolve_launch_target(&self) -> Result<LaunchTarget, CliError> {
        if let Some(ws_url) = &self.remote {
            if !ws_url.starts_with("ws://") && !ws_url.starts_with("wss://") {
                return Err(CliError::InvalidRemoteUrl(ws_url.clone()));
            }
            let initial_uri = match self.file.as_deref() {
                None => Uri::parse("mem://scratch")?,
                Some(raw) if raw.starts_with("file://") || raw.starts_with("mem://") => {
                    Uri::parse(raw)?
                }
                Some(raw) => {
                    let abs_like = if raw.starts_with('/') {
                        normalize_lexical_path(Path::new(raw))
                    } else if let Some(ws) = &self.workspace {
                        normalize_lexical_path(&ws.join(raw))
                    } else {
                        let cwd = std::env::current_dir()?;
                        normalize_lexical_path(&cwd.join(raw))
                    };
                    Uri::file(&abs_like.to_string_lossy())?
                }
            };
            let language_id = infer_language_id(initial_uri.path());
            return Ok(LaunchTarget {
                mode: LaunchMode::Remote {
                    ws_url: ws_url.clone(),
                },
                initial_uri,
                language_id,
            });
        }

        let cwd = std::env::current_dir()?;
        let cwd_canon = std::fs::canonicalize(&cwd).unwrap_or(cwd);

        let (workspace_root, initial_uri) = match self.file.as_deref() {
            None => {
                let ws = resolve_workspace_root(self.workspace.as_deref(), &cwd_canon);
                (ws, Uri::parse("mem://scratch")?)
            }
            Some(raw) if raw.starts_with("mem://") => {
                let ws = resolve_workspace_root(self.workspace.as_deref(), &cwd_canon);
                (ws, Uri::parse(raw)?)
            }
            Some(raw) => {
                let path = if let Some(stripped) = raw.strip_prefix("file://") {
                    PathBuf::from(stripped)
                } else {
                    PathBuf::from(raw)
                };
                let abs = if path.is_absolute() {
                    normalize_lexical_path(&path)
                } else {
                    normalize_lexical_path(&cwd_canon.join(&path))
                };
                let canon_abs = canonicalize_best_effort(&abs);
                let ws = match self.workspace.as_deref() {
                    Some(explicit_ws) => {
                        let abs_ws = if explicit_ws.is_absolute() {
                            explicit_ws.to_path_buf()
                        } else {
                            cwd_canon.join(explicit_ws)
                        };
                        std::fs::canonicalize(&abs_ws).unwrap_or(abs_ws)
                    }
                    None => {
                        if canon_abs.starts_with(&cwd_canon) {
                            cwd_canon
                        } else {
                            canon_abs
                                .parent()
                                .map(Path::to_path_buf)
                                .unwrap_or(cwd_canon)
                        }
                    }
                };
                let uri = Uri::file(&canon_abs.to_string_lossy())?;
                (ws, uri)
            }
        };

        let language_id = infer_language_id(initial_uri.path());
        Ok(LaunchTarget {
            mode: LaunchMode::Local { workspace_root },
            initial_uri,
            language_id,
        })
    }
}

fn resolve_workspace_root(explicit: Option<&Path>, cwd_canon: &Path) -> PathBuf {
    match explicit {
        Some(p) => {
            let abs = if p.is_absolute() {
                p.to_path_buf()
            } else {
                cwd_canon.join(p)
            };
            std::fs::canonicalize(&abs).unwrap_or(abs)
        }
        None => cwd_canon.to_path_buf(),
    }
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    path.to_path_buf()
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Infer a Tree-sitter language identifier from a file path extension.
#[must_use]
pub fn infer_language_id(path: &str) -> Option<String> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    let lang = match ext.as_str() {
        "rs" => "rust",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" => "python",
        "lua" => "lua",
        "json" => "json",
        "toml" => "toml",
        "md" | "markdown" => "markdown",
        "sh" | "bash" => "bash",
        _ => return None,
    };
    Some(lang.to_owned())
}
