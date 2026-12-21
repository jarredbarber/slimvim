use slimvim_core::SplitDirection;
use slimvim_protocol::Uri;

/// Parsed Ex command entered in `Command` (`:`) mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExCommand {
    Write,
    Quit {
        force: bool,
    },
    WriteQuit,
    Edit {
        path: String,
    },
    Split {
        direction: SplitDirection,
        path: Option<String>,
    },
    BufferNext {
        count: isize,
    },
    BufferPrev {
        count: isize,
    },
    Noop,
    Unknown(String),
}

impl ExCommand {
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim().strip_prefix(':').unwrap_or(raw.trim()).trim();
        if trimmed.is_empty() {
            return Self::Noop;
        }

        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let cmd = parts.next().unwrap_or("");
        let rest = parts.next().map(str::trim).filter(|s| !s.is_empty());

        match cmd {
            "w" | "write" => Self::Write,
            "q" | "quit" => Self::Quit { force: false },
            "q!" | "quit!" => Self::Quit { force: true },
            "wq" | "x" | "exit" => Self::WriteQuit,
            "e" | "edit" => match rest {
                Some(path) => Self::Edit {
                    path: path.to_owned(),
                },
                None => Self::Unknown(trimmed.to_owned()),
            },
            "sp" | "split" => Self::Split {
                direction: SplitDirection::Horizontal,
                path: rest.map(ToOwned::to_owned),
            },
            "vsp" | "vsplit" => Self::Split {
                direction: SplitDirection::Vertical,
                path: rest.map(ToOwned::to_owned),
            },
            "bn" | "bnext" => Self::BufferNext { count: 1 },
            "bp" | "bprev" | "bprevious" => Self::BufferPrev { count: 1 },
            _ => Self::Unknown(trimmed.to_owned()),
        }
    }
}

/// Resolve an Ex command path relative to the active `file://` buffer or configured workspace root.
pub fn resolve_path_to_uri(
    raw_path: &str,
    active_buffer_uri: Option<&Uri>,
    workspace_root: Option<&Uri>,
) -> Result<Uri, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err("empty path".to_owned());
    }
    if trimmed.starts_with("file://") || trimmed.starts_with("mem://") {
        return Uri::parse(trimmed).map_err(|e| e.to_string());
    }
    if trimmed.starts_with('/') {
        let normalized = normalize_posix_path(trimmed);
        return Uri::file(&normalized).map_err(|e| e.to_string());
    }

    let base_dir = if let Some(buf_uri) = active_buffer_uri
        && buf_uri.is_file()
    {
        parent_dir(buf_uri.path())
    } else if let Some(root_uri) = workspace_root
        && root_uri.is_file()
    {
        root_uri.path()
    } else {
        "/"
    };

    let joined = if base_dir.ends_with('/') {
        format!("{base_dir}{trimmed}")
    } else {
        format!("{base_dir}/{trimmed}")
    };
    let normalized = normalize_posix_path(&joined);
    Uri::file(&normalized).map_err(|e| e.to_string())
}

fn parent_dir(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(idx) => path.get(..idx).unwrap_or("/"),
    }
}

fn normalize_posix_path(path: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", stack.join("/"))
    }
}

/// Infer a Tree-sitter `language_id` from a file path extension.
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
