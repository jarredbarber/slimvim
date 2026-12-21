use crate::plugin::parent_dir_uri;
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
    TabNew {
        path: Option<String>,
    },
    TabClose {
        force: bool,
    },
    TabNext {
        count: usize,
    },
    TabPrev {
        count: usize,
    },
    TabOnly,
    SetWrap(Option<bool>),
    SetSpell(Option<bool>),
    SetShiftwidth(usize),
    SetTabstop(usize),
    SetExpandtab(bool),
    QuickfixOpen,
    QuickfixClose,
    QuickfixNext {
        count: usize,
    },
    QuickfixPrev {
        count: usize,
    },
    QuickfixList,
    QuickfixJump {
        index: Option<usize>,
    },
    LoclistOpen,
    LoclistClose,
    LoclistNext {
        count: usize,
    },
    LoclistPrev {
        count: usize,
    },
    LoclistList,
    LoclistJump {
        index: Option<usize>,
    },
    Grep {
        pattern: String,
        local: bool,
    },
    QuickfixExpr {
        expr: Option<String>,
        local: bool,
    },
    DiffThis,
    DiffOff {
        all: bool,
    },
    DiffSplit {
        path: Option<String>,
        direction: SplitDirection,
    },
    DiffGet,
    DiffPut,
    DiffUpdate,
    Noop,
    Unknown(String),
}

fn parse_optional_count(rest: Option<&str>, trimmed: &str) -> Result<usize, ExCommand> {
    match rest {
        None => Ok(1),
        Some(s) => s
            .parse::<usize>()
            .map(|n| n.max(1))
            .map_err(|_| ExCommand::Unknown(trimmed.to_owned())),
    }
}

fn parse_optional_index(rest: Option<&str>, trimmed: &str) -> Result<Option<usize>, ExCommand> {
    match rest {
        None => Ok(None),
        Some(s) => s
            .parse::<usize>()
            .map(Some)
            .map_err(|_| ExCommand::Unknown(trimmed.to_owned())),
    }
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
            "tabnew" => Self::TabNew {
                path: rest.map(ToOwned::to_owned),
            },
            "tabc" | "tabclose" => Self::TabClose { force: false },
            "tabc!" | "tabclose!" => Self::TabClose { force: true },
            "tabn" | "tabnext" => Self::TabNext { count: 1 },
            "tabp" | "tabprev" | "tabprevious" => Self::TabPrev { count: 1 },
            "tabo" | "tabonly" | "tabo!" | "tabonly!" => Self::TabOnly,
            "set" | "setlocal" => match rest {
                Some("wrap") => Self::SetWrap(Some(true)),
                Some("nowrap") => Self::SetWrap(Some(false)),
                Some("wrap!") => Self::SetWrap(None),
                Some("spell") => Self::SetSpell(Some(true)),
                Some("nospell") => Self::SetSpell(Some(false)),
                Some("spell!") => Self::SetSpell(None),
                Some("expandtab" | "et") => Self::SetExpandtab(true),
                Some("noexpandtab" | "noet") => Self::SetExpandtab(false),
                Some(spec) => {
                    parse_set_numeric(spec).unwrap_or_else(|| Self::Unknown(trimmed.to_owned()))
                }
                None => Self::Unknown(trimmed.to_owned()),
            },
            "copen" | "cope" => Self::QuickfixOpen,
            "cclose" | "ccl" => Self::QuickfixClose,
            "cn" | "cnext" => match parse_optional_count(rest, trimmed) {
                Ok(count) => Self::QuickfixNext { count },
                Err(unknown) => unknown,
            },
            "cp" | "cprev" | "cprevious" => match parse_optional_count(rest, trimmed) {
                Ok(count) => Self::QuickfixPrev { count },
                Err(unknown) => unknown,
            },
            "cl" | "clist" => Self::QuickfixList,
            "cc" => match parse_optional_index(rest, trimmed) {
                Ok(index) => Self::QuickfixJump { index },
                Err(unknown) => unknown,
            },
            "lopen" | "lope" => Self::LoclistOpen,
            "lclose" | "lcl" => Self::LoclistClose,
            "ln" | "lnext" => match parse_optional_count(rest, trimmed) {
                Ok(count) => Self::LoclistNext { count },
                Err(unknown) => unknown,
            },
            "lp" | "lprev" | "lprevious" => match parse_optional_count(rest, trimmed) {
                Ok(count) => Self::LoclistPrev { count },
                Err(unknown) => unknown,
            },
            "lli" | "llist" => Self::LoclistList,
            "ll" => match parse_optional_index(rest, trimmed) {
                Ok(index) => Self::LoclistJump { index },
                Err(unknown) => unknown,
            },
            "grep" => match rest {
                Some(pat) => Self::Grep {
                    pattern: pat.to_owned(),
                    local: false,
                },
                None => Self::Unknown(trimmed.to_owned()),
            },
            "lgrep" => match rest {
                Some(pat) => Self::Grep {
                    pattern: pat.to_owned(),
                    local: true,
                },
                None => Self::Unknown(trimmed.to_owned()),
            },
            "cexpr" | "cgetexpr" => Self::QuickfixExpr {
                expr: rest.map(ToOwned::to_owned),
                local: false,
            },
            "lexpr" | "lgetexpr" => Self::QuickfixExpr {
                expr: rest.map(ToOwned::to_owned),
                local: true,
            },
            "diffthis" => Self::DiffThis,
            "diffoff" => Self::DiffOff { all: false },
            "diffoff!" => Self::DiffOff { all: true },
            "diffsplit" | "diffs" => Self::DiffSplit {
                path: rest.map(ToOwned::to_owned),
                direction: SplitDirection::Horizontal,
            },
            "vdiffsplit" => Self::DiffSplit {
                path: rest.map(ToOwned::to_owned),
                direction: SplitDirection::Vertical,
            },
            "vert" | "vertical" => match rest {
                Some(sub) => {
                    let mut sub_parts = sub.splitn(2, char::is_whitespace);
                    let sub_cmd = sub_parts.next().unwrap_or("");
                    let sub_rest = sub_parts.next().map(str::trim).filter(|s| !s.is_empty());
                    match sub_cmd {
                        "diffsplit" | "diffs" => Self::DiffSplit {
                            path: sub_rest.map(ToOwned::to_owned),
                            direction: SplitDirection::Vertical,
                        },
                        "sp" | "split" => Self::Split {
                            direction: SplitDirection::Vertical,
                            path: sub_rest.map(ToOwned::to_owned),
                        },
                        _ => Self::Unknown(trimmed.to_owned()),
                    }
                }
                None => Self::Unknown(trimmed.to_owned()),
            },
            "diffget" | "diffg" => Self::DiffGet,
            "diffput" | "diffpu" => Self::DiffPut,
            "diffupdate" | "diffu" => Self::DiffUpdate,
            _ => Self::Unknown(trimmed.to_owned()),
        }
    }
}

fn parse_set_numeric(spec: &str) -> Option<ExCommand> {
    let (key, val_str) = spec.split_once('=')?;
    let val = val_str.trim().parse::<usize>().ok()?;
    let clamped = val.clamp(1, 32);
    match key.trim() {
        "shiftwidth" | "sw" => Some(ExCommand::SetShiftwidth(clamped)),
        "tabstop" | "ts" => Some(ExCommand::SetTabstop(clamped)),
        _ => None,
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

    let parent_uri;
    let base_dir = if let Some(parent) = active_buffer_uri.and_then(parent_dir_uri) {
        parent_uri = parent;
        parent_uri.path()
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
