use crate::mode_vim::edit::IndentConfig;
use crate::mode_vim::motion::line_bounds;
use crate::mode_vim::regex::Regex;
use crate::mode_vim::search::{SearchDirection, effective_line_count, find_next_regex_match};
use crate::plugin::parent_dir_uri;
use ropey::Rope;
use slimvim_core::{KeyChord, KeyCode, KeyModifiers, SplitDirection};
use slimvim_protocol::Uri;

/// Vim editor options configurable via `:set`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VimOptions {
    pub number: bool,
    pub relativenumber: bool,
    pub wrap: bool,
    pub ignorecase: bool,
    pub smartcase: bool,
    pub expandtab: bool,
    pub tabstop: usize,
    pub shiftwidth: usize,
    pub hlsearch: bool,
    pub incsearch: bool,
    pub scrolloff: usize,
    pub cursorline: bool,
    pub spell: bool,
}

impl Default for VimOptions {
    fn default() -> Self {
        let indent = IndentConfig::default();
        Self {
            number: true,
            relativenumber: false,
            wrap: false,
            ignorecase: false,
            smartcase: false,
            expandtab: indent.expandtab,
            tabstop: indent.tabstop,
            shiftwidth: indent.shiftwidth,
            hlsearch: true,
            incsearch: false,
            scrolloff: 0,
            cursorline: true,
            spell: false,
        }
    }
}

impl VimOptions {
    #[must_use]
    pub const fn indent_config(&self) -> IndentConfig {
        IndentConfig {
            shiftwidth: self.shiftwidth,
            tabstop: self.tabstop,
            expandtab: self.expandtab,
        }
    }

    pub const fn set_indent_config(&mut self, cfg: IndentConfig) {
        self.shiftwidth = cfg.shiftwidth;
        self.tabstop = cfg.tabstop;
        self.expandtab = cfg.expandtab;
    }
    /// Apply a sequence of `:set` operations, returning a status message or an error string.
    pub fn apply_set_ops(&mut self, ops: &[SetOp]) -> Result<String, String> {
        let mut messages = Vec::new();
        for op in ops {
            match op {
                SetOp::ShowAll => {
                    messages.push(format!(
                        "tabstop={} shiftwidth={} scrolloff={} {}{}{}{}{}{}{}{}{}{}",
                        self.tabstop,
                        self.shiftwidth,
                        self.scrolloff,
                        bool_space_label(self.number, "number"),
                        bool_space_label(self.relativenumber, "relativenumber"),
                        bool_space_label(self.wrap, "wrap"),
                        bool_space_label(self.ignorecase, "ignorecase"),
                        bool_space_label(self.smartcase, "smartcase"),
                        bool_space_label(self.expandtab, "expandtab"),
                        bool_space_label(self.hlsearch, "hlsearch"),
                        bool_space_label(self.incsearch, "incsearch"),
                        bool_space_label(self.cursorline, "cursorline"),
                        bool_space_label(self.spell, "spell"),
                    ));
                }
                SetOp::Query(raw) => {
                    let opt = CanonicalOption::parse(raw)
                        .ok_or_else(|| format!("E518: Unknown option: {raw}"))?;
                    messages.push(self.format_option(opt));
                }
                SetOp::Enable(raw) => {
                    let opt = CanonicalOption::parse(raw)
                        .ok_or_else(|| format!("E518: Unknown option: {raw}"))?;
                    if let Some(slot) = self.bool_slot_mut(opt) {
                        *slot = true;
                    }
                    messages.push(self.format_option(opt));
                }
                SetOp::Disable(raw) => {
                    let opt = CanonicalOption::parse(raw)
                        .ok_or_else(|| format!("E518: Unknown option: no{raw}"))?;
                    let Some(slot) = self.bool_slot_mut(opt) else {
                        return Err(format!("E474: Invalid argument: no{raw}"));
                    };
                    *slot = false;
                    messages.push(self.format_option(opt));
                }
                SetOp::Toggle(raw) => {
                    let opt = CanonicalOption::parse(raw)
                        .ok_or_else(|| format!("E518: Unknown option: {raw}!"))?;
                    let Some(slot) = self.bool_slot_mut(opt) else {
                        return Err(format!("E474: Invalid argument: {raw}!"));
                    };
                    *slot = !*slot;
                    messages.push(self.format_option(opt));
                }
                SetOp::Assign(raw, val) => {
                    let opt = CanonicalOption::parse(raw)
                        .ok_or_else(|| format!("E518: Unknown option: {raw}"))?;
                    let parsed = val
                        .parse::<usize>()
                        .map_err(|_| format!("E521: Number required after =: {raw}={val}"))?;
                    match opt {
                        CanonicalOption::Tabstop => {
                            if parsed == 0 {
                                return Err("E487: Argument must be positive: tabstop".to_owned());
                            }
                            self.tabstop = parsed.clamp(1, 32);
                        }
                        CanonicalOption::Shiftwidth => {
                            self.shiftwidth = parsed.clamp(1, 32);
                        }
                        CanonicalOption::Scrolloff => {
                            self.scrolloff = parsed.min(999);
                        }
                        _ => {
                            return Err(format!("E474: Invalid argument: {raw}={val}"));
                        }
                    }
                    messages.push(self.format_option(opt));
                }
            }
        }
        Ok(messages.join(" "))
    }

    pub fn apply_settings_json(&mut self, settings: Option<&serde_json::Value>) {
        self.set_indent_config(IndentConfig::from_settings(settings));
        let Some(obj) = settings.and_then(serde_json::Value::as_object) else {
            return;
        };
        for (key, val) in obj {
            let Some(opt) = CanonicalOption::parse(key) else {
                continue;
            };
            if let Some(b) = val.as_bool() {
                if let Some(slot) = self.bool_slot_mut(opt) {
                    *slot = b;
                }
            } else if let Some(n) = val.as_u64().and_then(|u| usize::try_from(u).ok())
                && opt == CanonicalOption::Scrolloff
            {
                self.scrolloff = n.min(999);
            }
        }
    }

    const fn bool_slot_mut(&mut self, opt: CanonicalOption) -> Option<&mut bool> {
        match opt {
            CanonicalOption::Number => Some(&mut self.number),
            CanonicalOption::Relativenumber => Some(&mut self.relativenumber),
            CanonicalOption::Wrap => Some(&mut self.wrap),
            CanonicalOption::Ignorecase => Some(&mut self.ignorecase),
            CanonicalOption::Smartcase => Some(&mut self.smartcase),
            CanonicalOption::Expandtab => Some(&mut self.expandtab),
            CanonicalOption::Hlsearch => Some(&mut self.hlsearch),
            CanonicalOption::Incsearch => Some(&mut self.incsearch),
            CanonicalOption::Cursorline => Some(&mut self.cursorline),
            CanonicalOption::Spell => Some(&mut self.spell),
            CanonicalOption::Tabstop | CanonicalOption::Shiftwidth | CanonicalOption::Scrolloff => {
                None
            }
        }
    }

    fn format_option(&self, opt: CanonicalOption) -> String {
        match opt {
            CanonicalOption::Number => bool_name(self.number, "number"),
            CanonicalOption::Relativenumber => bool_name(self.relativenumber, "relativenumber"),
            CanonicalOption::Wrap => bool_name(self.wrap, "wrap"),
            CanonicalOption::Ignorecase => bool_name(self.ignorecase, "ignorecase"),
            CanonicalOption::Smartcase => bool_name(self.smartcase, "smartcase"),
            CanonicalOption::Expandtab => bool_name(self.expandtab, "expandtab"),
            CanonicalOption::Hlsearch => bool_name(self.hlsearch, "hlsearch"),
            CanonicalOption::Incsearch => bool_name(self.incsearch, "incsearch"),
            CanonicalOption::Cursorline => bool_name(self.cursorline, "cursorline"),
            CanonicalOption::Spell => bool_name(self.spell, "spell"),
            CanonicalOption::Tabstop => format!("tabstop={}", self.tabstop),
            CanonicalOption::Shiftwidth => format!("shiftwidth={}", self.shiftwidth),
            CanonicalOption::Scrolloff => format!("scrolloff={}", self.scrolloff),
        }
    }
}

fn bool_name(val: bool, name: &str) -> String {
    if val {
        name.to_owned()
    } else {
        format!("no{name}")
    }
}

fn bool_space_label(val: bool, name: &str) -> String {
    if val {
        format!("{name} ")
    } else {
        String::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CanonicalOption {
    Number,
    Relativenumber,
    Wrap,
    Ignorecase,
    Smartcase,
    Expandtab,
    Tabstop,
    Shiftwidth,
    Hlsearch,
    Incsearch,
    Scrolloff,
    Cursorline,
    Spell,
}

impl CanonicalOption {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "number" | "nu" => Some(Self::Number),
            "relativenumber" | "rnu" => Some(Self::Relativenumber),
            "wrap" => Some(Self::Wrap),
            "ignorecase" | "ic" => Some(Self::Ignorecase),
            "smartcase" | "scs" => Some(Self::Smartcase),
            "expandtab" | "et" => Some(Self::Expandtab),
            "tabstop" | "ts" => Some(Self::Tabstop),
            "shiftwidth" | "sw" => Some(Self::Shiftwidth),
            "hlsearch" | "hls" => Some(Self::Hlsearch),
            "incsearch" | "is" => Some(Self::Incsearch),
            "scrolloff" | "so" => Some(Self::Scrolloff),
            "cursorline" | "cul" => Some(Self::Cursorline),
            "spell" => Some(Self::Spell),
            _ => None,
        }
    }
}

/// One `:set` argument operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetOp {
    Enable(String),
    Disable(String),
    Toggle(String),
    Assign(String, String),
    Query(String),
    ShowAll,
}

/// Single Ex line address atom before optional `+N`/`-N` offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExAddressAtom {
    Current,
    Last,
    Line(usize),
    Mark(char),
    SearchForward(String),
    SearchBackward(String),
}

/// Ex address consisting of an atom and signed line offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExAddress {
    pub atom: ExAddressAtom,
    pub offset: isize,
}

/// Ex line range prefix (`%`, `addr`, or `addr1,addr2` / `addr1;addr2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExRange {
    WholeFile,
    Single(ExAddress),
    Pair {
        start: ExAddress,
        end: ExAddress,
        semicolon: bool,
    },
}

/// Flags parsed from `:s/pat/rep/[flags]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SubstituteFlags {
    pub global: bool,
    pub ignore_case: Option<bool>,
    pub count_only: bool,
}

/// Parsed Ex command entered in `Command` (`:`) mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExCommand {
    Write {
        path: Option<String>,
    },
    Quit {
        force: bool,
    },
    WriteQuit {
        path: Option<String>,
    },
    SaveAs {
        path: String,
    },
    Edit {
        path: String,
    },
    Enew {
        force: bool,
    },
    New {
        path: Option<String>,
    },
    Vnew {
        path: Option<String>,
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
    SetOptions(Vec<SetOp>),
    NoHlSearch,
    GotoLine(ExRange),
    Substitute {
        range: Option<ExRange>,
        pattern: String,
        replacement: String,
        flags: SubstituteFlags,
    },
    RepeatSubstitute {
        range: Option<ExRange>,
    },
    Global {
        range: Option<ExRange>,
        invert: bool,
        pattern: String,
        command: String,
    },
    Normal {
        range: Option<ExRange>,
        keys: String,
    },
    Exec {
        range: Option<ExRange>,
        command: String,
    },
    DeleteLines {
        range: Option<ExRange>,
        register: Option<char>,
    },
    YankLines {
        range: Option<ExRange>,
        register: Option<char>,
    },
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
    Fold {
        range: Option<ExRange>,
    },
    FoldOpen,
    FoldClose,
    Explore,
    Settings,
    Commands,
    Colorscheme(Option<String>),
    ParseError(String),
    Noop,
    Unknown(String),
}

fn parse_optional_count(rest: Option<&str>) -> Option<usize> {
    match rest {
        None => Some(1),
        Some(s) => s.parse::<usize>().ok().map(|n| n.max(1)),
    }
}

fn parse_optional_index(rest: Option<&str>) -> Option<Option<usize>> {
    match rest {
        None => Some(None),
        Some(s) => s.parse::<usize>().ok().map(Some),
    }
}

impl ExCommand {
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let trimmed_start = raw.trim_start();
        let after_colon = trimmed_start.strip_prefix(':').unwrap_or(trimmed_start);
        let trimmed = after_colon.trim_start();
        if trimmed.trim().is_empty() {
            return Self::Noop;
        }

        let (range, rest_after_range) = parse_ex_range(trimmed);
        let cmd_rest = rest_after_range.trim_start();

        if cmd_rest.is_empty() {
            return match range {
                Some(r) => Self::GotoLine(r),
                None => Self::Noop,
            };
        }

        if let Some(after_bang) = cmd_rest.strip_prefix('!') {
            let cmd_str = after_bang.trim();
            if cmd_str.is_empty() {
                return Self::ParseError("E471: Argument required".to_owned());
            }
            return Self::Exec {
                range,
                command: cmd_str.to_owned(),
            };
        }

        if let Some(after_amp) = cmd_rest.strip_prefix('&') {
            if after_amp.trim().is_empty() {
                return Self::RepeatSubstitute { range };
            }
            return Self::Unknown(trimmed.to_owned());
        }

        let (cmd_name, has_bang, tail) = split_command_head(cmd_rest);
        let tail_trimmed = tail.trim();
        let rest = (!tail_trimmed.is_empty()).then_some(tail_trimmed);

        match cmd_name {
            "w" | "write" => Self::Write {
                path: rest.map(ToOwned::to_owned),
            },
            "q" | "quit" => Self::Quit { force: has_bang },
            "wq" | "x" | "exit" => Self::WriteQuit {
                path: rest.map(ToOwned::to_owned),
            },
            "sav" | "saveas" => match rest {
                Some(p) => Self::SaveAs { path: p.to_owned() },
                None => Self::ParseError("E471: Argument required".to_owned()),
            },
            "e" | "edit" => {
                if tail_trimmed.is_empty() {
                    Self::Unknown(trimmed.to_owned())
                } else {
                    Self::Edit {
                        path: tail_trimmed.to_owned(),
                    }
                }
            }
            "ene" | "enew" => Self::Enew { force: has_bang },
            "new" => Self::New {
                path: rest.map(ToOwned::to_owned),
            },
            "vne" | "vnew" => Self::Vnew {
                path: rest.map(ToOwned::to_owned),
            },
            "sp" | "split" => Self::Split {
                direction: SplitDirection::Horizontal,
                path: (!tail_trimmed.is_empty()).then(|| tail_trimmed.to_owned()),
            },
            "vsp" | "vsplit" => Self::Split {
                direction: SplitDirection::Vertical,
                path: (!tail_trimmed.is_empty()).then(|| tail_trimmed.to_owned()),
            },
            "bn" | "bnext" => Self::BufferNext { count: 1 },
            "bp" | "bprev" | "bprevious" => Self::BufferPrev { count: 1 },
            "tabnew" => Self::TabNew {
                path: (!tail_trimmed.is_empty()).then(|| tail_trimmed.to_owned()),
            },
            "tabc" | "tabclose" => Self::TabClose { force: has_bang },
            "tabn" | "tabnext" => Self::TabNext { count: 1 },
            "tabp" | "tabprev" | "tabprevious" => Self::TabPrev { count: 1 },
            "tabo" | "tabonly" => Self::TabOnly,
            "fo" | "fold" => Self::Fold { range },
            "foldo" | "foldopen" => Self::FoldOpen,
            "foldc" | "foldclose" => Self::FoldClose,
            "noh" | "nohl" | "nohls" | "nohlsearch" => Self::NoHlSearch,
            "set" | "se" | "setlocal" => match tail_trimmed {
                "wrap" => Self::SetWrap(Some(true)),
                "nowrap" => Self::SetWrap(Some(false)),
                "wrap!" => Self::SetWrap(None),
                "spell" => Self::SetSpell(Some(true)),
                "nospell" => Self::SetSpell(Some(false)),
                "spell!" => Self::SetSpell(None),
                _ => Self::SetOptions(parse_set_ops(tail_trimmed)),
            },
            "s" | "su" | "sub" | "subs" | "subst" | "substi" | "substit" | "substitu"
            | "substitut" | "substitute" => {
                if tail_trimmed.is_empty() {
                    return Self::RepeatSubstitute { range };
                }
                let sub_input = tail.trim_start();
                match parse_substitute_args(sub_input) {
                    Ok((pattern, replacement, flags)) => Self::Substitute {
                        range,
                        pattern,
                        replacement,
                        flags,
                    },
                    Err(err) => Self::ParseError(err),
                }
            }
            "g" | "gl" | "glo" | "glob" | "globa" | "global" => {
                match parse_global_args(tail.trim_start()) {
                    Ok((pattern, command)) => Self::Global {
                        range,
                        invert: has_bang,
                        pattern,
                        command,
                    },
                    Err(err) => Self::ParseError(err),
                }
            }
            "v" | "vg" | "vgl" | "vglo" | "vglob" | "vgloba" | "vglobal" => {
                match parse_global_args(tail.trim_start()) {
                    Ok((pattern, command)) => Self::Global {
                        range,
                        invert: true,
                        pattern,
                        command,
                    },
                    Err(err) => Self::ParseError(err),
                }
            }
            "norm" | "norma" | "normal" => {
                let keys = tail.strip_prefix(' ').unwrap_or(tail);
                if keys.is_empty() {
                    Self::ParseError("E471: Argument required".to_owned())
                } else {
                    Self::Normal {
                        range,
                        keys: keys.to_owned(),
                    }
                }
            }
            "d" | "de" | "del" | "dele" | "delet" | "delete" => {
                match parse_optional_register(tail_trimmed) {
                    Ok(register) => Self::DeleteLines { range, register },
                    Err(()) => Self::Unknown(trimmed.to_owned()),
                }
            }
            "y" | "ya" | "yan" | "yank" => match parse_optional_register(tail_trimmed) {
                Ok(register) => Self::YankLines { range, register },
                Err(()) => Self::Unknown(trimmed.to_owned()),
            },
            "copen" | "cope" => Self::QuickfixOpen,
            "cclose" | "ccl" => Self::QuickfixClose,
            "cn" | "cnext" => match parse_optional_count(rest) {
                Some(count) => Self::QuickfixNext { count },
                None => Self::Unknown(trimmed.to_owned()),
            },
            "cp" | "cprev" | "cprevious" => match parse_optional_count(rest) {
                Some(count) => Self::QuickfixPrev { count },
                None => Self::Unknown(trimmed.to_owned()),
            },
            "cl" | "clist" => Self::QuickfixList,
            "cc" => match parse_optional_index(rest) {
                Some(index) => Self::QuickfixJump { index },
                None => Self::Unknown(trimmed.to_owned()),
            },
            "lopen" | "lope" => Self::LoclistOpen,
            "lclose" | "lcl" => Self::LoclistClose,
            "ln" | "lnext" => match parse_optional_count(rest) {
                Some(count) => Self::LoclistNext { count },
                None => Self::Unknown(trimmed.to_owned()),
            },
            "lp" | "lprev" | "lprevious" => match parse_optional_count(rest) {
                Some(count) => Self::LoclistPrev { count },
                None => Self::Unknown(trimmed.to_owned()),
            },
            "lli" | "llist" => Self::LoclistList,
            "ll" => match parse_optional_index(rest) {
                Some(index) => Self::LoclistJump { index },
                None => Self::Unknown(trimmed.to_owned()),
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
            "diffoff" => Self::DiffOff { all: has_bang },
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
                        "new" => Self::Vnew {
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
            "Ex" | "Explore" => Self::Explore,
            "Settings" => Self::Settings,
            "Commands" | "commands" | "Palette" | "palette" => Self::Commands,
            "colo" | "colorscheme" => Self::Colorscheme(rest.map(ToOwned::to_owned)),
            _ => Self::Unknown(trimmed.to_owned()),
        }
    }
}

fn split_command_head(input: &str) -> (&str, bool, &str) {
    let mut name_end = 0usize;
    for (idx, ch) in input.char_indices() {
        if ch.is_ascii_alphabetic() {
            name_end = idx.saturating_add(ch.len_utf8());
        } else {
            break;
        }
    }
    let name = input.get(..name_end).unwrap_or("");
    let after_name = input.get(name_end..).unwrap_or("");
    if let Some(rest) = after_name.strip_prefix('!') {
        (name, true, rest)
    } else {
        (name, false, after_name)
    }
}

fn parse_optional_register(arg: &str) -> Result<Option<char>, ()> {
    if arg.is_empty() {
        return Ok(None);
    }
    let mut chars = arg.chars();
    let ch = chars.next().ok_or(())?;
    if chars.next().is_some() {
        return Err(());
    }
    if ch.is_ascii_alphabetic() || matches!(ch, '"' | '0'..='9' | '+' | '*' | '_') {
        Ok(Some(ch))
    } else {
        Err(())
    }
}

fn parse_set_ops(raw: &str) -> Vec<SetOp> {
    if raw.is_empty() {
        return vec![SetOp::ShowAll];
    }
    raw.split_whitespace()
        .map(|tok| {
            if let Some(name) = tok.strip_suffix('?') {
                SetOp::Query(name.to_owned())
            } else if let Some((name, val)) = tok.split_once('=').or_else(|| tok.split_once(':')) {
                SetOp::Assign(name.to_owned(), val.to_owned())
            } else if let Some(name) = tok.strip_suffix('!') {
                SetOp::Toggle(name.to_owned())
            } else if let Some(name) = tok.strip_prefix("inv") {
                SetOp::Toggle(name.to_owned())
            } else if let Some(name) = tok.strip_prefix("no") {
                SetOp::Disable(name.to_owned())
            } else {
                SetOp::Enable(tok.to_owned())
            }
        })
        .collect()
}

fn is_valid_delimiter(ch: char) -> bool {
    !ch.is_alphanumeric() && !ch.is_whitespace() && ch != '\\'
}

fn read_delimited_segment(input: &str, delim: char, unescape_other: bool) -> (String, &str, bool) {
    let mut out = String::new();
    let mut idx = 0usize;
    while let Some(ch) = input.get(idx..).and_then(|s| s.chars().next()) {
        if ch == delim {
            let next_idx = idx.saturating_add(ch.len_utf8());
            return (out, input.get(next_idx..).unwrap_or(""), true);
        }
        if ch == '\\' {
            let after_bs = idx.saturating_add(1);
            if let Some(esc) = input.get(after_bs..).and_then(|s| s.chars().next()) {
                if esc == delim {
                    out.push(delim);
                } else if esc == '\\' {
                    out.push('\\');
                    if !unescape_other {
                        out.push('\\');
                    }
                } else {
                    out.push('\\');
                    out.push(esc);
                }
                idx = after_bs.saturating_add(esc.len_utf8());
                continue;
            }
        }
        out.push(ch);
        idx = idx.saturating_add(ch.len_utf8());
    }
    (out, "", false)
}

fn parse_substitute_args(input: &str) -> Result<(String, String, SubstituteFlags), String> {
    let Some(delim) = input.chars().next().filter(|&c| is_valid_delimiter(c)) else {
        return Err("E146: Regular expressions can't be delimited by letters".to_owned());
    };
    let after_first = input.get(delim.len_utf8()..).unwrap_or("");
    let (pattern, after_pat, found_second) = read_delimited_segment(after_first, delim, false);
    if !found_second {
        return Err("E486: Missing replacement delimiter in :s".to_owned());
    }
    let (replacement, after_rep, _) = read_delimited_segment(after_pat, delim, true);
    let mut flags = SubstituteFlags::default();
    for ch in after_rep.trim().chars() {
        match ch {
            'g' => flags.global = true,
            'i' => flags.ignore_case = Some(true),
            'I' => flags.ignore_case = Some(false),
            'n' => flags.count_only = true,
            'c' => {}
            other => return Err(format!("E488: Trailing characters: {other}")),
        }
    }
    Ok((pattern, replacement, flags))
}

fn parse_global_args(input: &str) -> Result<(String, String), String> {
    let Some(delim) = input.chars().next().filter(|&c| is_valid_delimiter(c)) else {
        return Err("E146: Regular expressions can't be delimited by letters".to_owned());
    };
    let after_first = input.get(delim.len_utf8()..).unwrap_or("");
    let (pattern, after_pat, found_second) = read_delimited_segment(after_first, delim, false);
    if !found_second {
        return Err("E486: Missing closing delimiter in :g/:v".to_owned());
    }
    let cmd = after_pat.trim_start();
    let command = if cmd.is_empty() {
        "p".to_owned()
    } else {
        cmd.to_owned()
    };
    Ok((pattern, command))
}

fn parse_ex_range(input: &str) -> (Option<ExRange>, &str) {
    let trimmed = input.trim_start();
    if let Some(after_pct) = trimmed.strip_prefix('%') {
        return (Some(ExRange::WholeFile), after_pct);
    }

    let Some((first_addr, mut rest)) = parse_ex_address(trimmed) else {
        return (None, input);
    };
    let mut range = ExRange::Single(first_addr);

    loop {
        let after_ws = rest.trim_start();
        let Some(sep) = after_ws.chars().next().filter(|&c| c == ',' || c == ';') else {
            break;
        };
        let after_sep = after_ws.get(1..).unwrap_or("").trim_start();
        let (second_addr, next_rest) = match parse_ex_address(after_sep) {
            Some(pair) => pair,
            None => (
                ExAddress {
                    atom: ExAddressAtom::Current,
                    offset: 0,
                },
                after_sep,
            ),
        };
        let prev_end = match range {
            ExRange::Single(a) => a,
            ExRange::Pair { end, .. } => end,
            ExRange::WholeFile => ExAddress {
                atom: ExAddressAtom::Last,
                offset: 0,
            },
        };
        range = ExRange::Pair {
            start: prev_end,
            end: second_addr,
            semicolon: sep == ';',
        };
        rest = next_rest;
    }

    (Some(range), rest)
}

fn parse_ex_address(input: &str) -> Option<(ExAddress, &str)> {
    let mut rest = input.trim_start();
    let first = rest.chars().next()?;
    let atom = match first {
        '.' => {
            rest = rest.get(1..).unwrap_or("");
            ExAddressAtom::Current
        }
        '$' => {
            rest = rest.get(1..).unwrap_or("");
            ExAddressAtom::Last
        }
        '\'' => {
            let mark = rest.chars().nth(1)?;
            rest = rest.get(1 + mark.len_utf8()..).unwrap_or("");
            ExAddressAtom::Mark(mark)
        }
        '/' | '?' => {
            let after_delim = rest.get(1..).unwrap_or("");
            let (pat, next_rest, _) = read_delimited_segment(after_delim, first, false);
            rest = next_rest;
            if first == '/' {
                ExAddressAtom::SearchForward(pat)
            } else {
                ExAddressAtom::SearchBackward(pat)
            }
        }
        c if c.is_ascii_digit() => {
            let (num, next_rest) = consume_usize(rest)?;
            rest = next_rest;
            ExAddressAtom::Line(num)
        }
        '+' | '-' => ExAddressAtom::Current,
        _ => return None,
    };

    let mut offset: isize = 0;
    loop {
        let trimmed = rest.trim_start();
        let Some(sign) = trimmed.chars().next().filter(|&c| c == '+' || c == '-') else {
            break;
        };
        let after_sign = trimmed.get(1..).unwrap_or("");
        let (mag, next_rest) = if let Some((n, nr)) = consume_usize(after_sign) {
            (n, nr)
        } else {
            (1, after_sign)
        };
        let signed = isize::try_from(mag).unwrap_or(isize::MAX);
        offset = if sign == '+' {
            offset.saturating_add(signed)
        } else {
            offset.saturating_sub(signed)
        };
        rest = next_rest;
    }

    Some((ExAddress { atom, offset }, rest))
}

fn consume_usize(input: &str) -> Option<(usize, &str)> {
    let mut end = 0usize;
    let mut val = 0usize;
    for (idx, ch) in input.char_indices() {
        if let Some(d) = ch.to_digit(10) {
            val = val.saturating_mul(10).saturating_add(d as usize);
            end = idx.saturating_add(1);
        } else {
            break;
        }
    }
    (end > 0).then(|| (val, input.get(end..).unwrap_or("")))
}

/// Resolve an [`ExRange`] against `rope` to 0-based inclusive `(start_line, end_line)`.
#[allow(clippy::too_many_arguments)]
pub fn resolve_ex_range<F>(
    range: &ExRange,
    rope: &Rope,
    cur_line: usize,
    visual_lines: Option<(usize, usize)>,
    resolve_mark: F,
    last_search: Option<&str>,
    ignore_case: bool,
    smartcase: bool,
) -> Result<(usize, usize), String>
where
    F: Fn(char) -> Option<usize>,
{
    let line_count = effective_line_count(rope);
    let last_line = line_count.saturating_sub(1);
    let safe_cur = cur_line.min(last_line);

    let resolve_addr = |addr: &ExAddress, base_line: usize| -> Result<usize, String> {
        let base_zero = match &addr.atom {
            ExAddressAtom::Current => base_line,
            ExAddressAtom::Last => last_line,
            ExAddressAtom::Line(one_based) => one_based.saturating_sub(1),
            ExAddressAtom::Mark('<') => visual_lines
                .map(|(s, _)| s.min(last_line))
                .ok_or_else(|| "E20: Mark not set: '<".to_owned())?,
            ExAddressAtom::Mark('>') => visual_lines
                .map(|(_, e)| e.min(last_line))
                .ok_or_else(|| "E20: Mark not set: '>".to_owned())?,
            ExAddressAtom::Mark(ch) => resolve_mark(*ch)
                .map(|byte| rope.byte_to_line(byte.min(rope.len_bytes())).min(last_line))
                .ok_or_else(|| format!("E20: Mark not set: '{ch}"))?,
            ExAddressAtom::SearchForward(pat) | ExAddressAtom::SearchBackward(pat) => {
                let effective_pat = if pat.is_empty() {
                    last_search.ok_or_else(|| "E35: No previous regular expression".to_owned())?
                } else {
                    pat.as_str()
                };
                let regex = Regex::compile_with_smartcase(effective_pat, ignore_case, smartcase)
                    .map_err(|e| format!("Invalid regex '{effective_pat}': {e}"))?;
                let dir = if matches!(addr.atom, ExAddressAtom::SearchForward(_)) {
                    SearchDirection::Forward
                } else {
                    SearchDirection::Backward
                };
                let (line_start, content_end, _) = line_bounds(rope, base_line);
                let from_byte = match dir {
                    SearchDirection::Forward => content_end,
                    SearchDirection::Backward => line_start,
                };
                let m = find_next_regex_match(rope, &regex, from_byte, dir, 1)
                    .ok_or_else(|| format!("E486: Pattern not found: {effective_pat}"))?;
                rope.byte_to_line(m.start).min(last_line)
            }
        };

        let shifted = isize::try_from(base_zero)
            .unwrap_or(0)
            .saturating_add(addr.offset);
        if shifted < 0 || shifted > isize::try_from(last_line).unwrap_or(isize::MAX) {
            return Err("E16: Invalid range".to_owned());
        }
        Ok(usize::try_from(shifted).unwrap_or(0))
    };

    match range {
        ExRange::WholeFile => Ok((0, last_line)),
        ExRange::Single(addr) => {
            let line = resolve_addr(addr, safe_cur)?;
            Ok((line, line))
        }
        ExRange::Pair {
            start,
            end,
            semicolon,
        } => {
            let l1 = resolve_addr(start, safe_cur)?;
            let l2 = resolve_addr(end, if *semicolon { l1 } else { safe_cur })?;
            if l1 > l2 {
                return Err("E16: Invalid range".to_owned());
            }
            Ok((l1, l2))
        }
    }
}

/// Parse `:norm` key sequence (supporting `<Esc>`, `<CR>`, `<Tab>`, `<BS>`, `<Space>`, `<C-x>`).
#[must_use]
pub fn parse_normal_keys(keys: &str) -> Vec<KeyChord> {
    let mut out = Vec::new();
    let mut idx = 0usize;
    while let Some(ch) = keys.get(idx..).and_then(|s| s.chars().next()) {
        if ch == '\\'
            && keys
                .get(idx.saturating_add(1)..)
                .is_some_and(|s| s.starts_with('<'))
        {
            idx = idx.saturating_add(1);
            continue;
        }
        if ch == '<'
            && let Some(rest) = keys.get(idx.saturating_add(1)..)
            && let Some(close_rel) = rest.find('>')
            && close_rel <= 12
            && let Some(token) = rest.get(..close_rel)
            && let Some(chord) = parse_angle_key(token)
        {
            out.push(chord);
            idx = idx.saturating_add(1).saturating_add(close_rel).saturating_add(1);
            continue;
        }
        let chord = match ch {
            '\x1b' => KeyChord {
                key: KeyCode::Escape,
                modifiers: KeyModifiers::default(),
            },
            '\n' | '\r' => KeyChord {
                key: KeyCode::Enter,
                modifiers: KeyModifiers::default(),
            },
            '\t' => KeyChord {
                key: KeyCode::Tab,
                modifiers: KeyModifiers::default(),
            },
            other => KeyChord {
                key: KeyCode::Char(other),
                modifiers: KeyModifiers::default(),
            },
        };
        out.push(chord);
        idx = idx.saturating_add(ch.len_utf8());
    }
    out
}

fn parse_angle_key(token: &str) -> Option<KeyChord> {
    let lower = token.to_ascii_lowercase();
    match lower.as_str() {
        "esc" => Some(KeyChord {
            key: KeyCode::Escape,
            modifiers: KeyModifiers::default(),
        }),
        "cr" | "enter" | "return" => Some(KeyChord {
            key: KeyCode::Enter,
            modifiers: KeyModifiers::default(),
        }),
        "tab" => Some(KeyChord {
            key: KeyCode::Tab,
            modifiers: KeyModifiers::default(),
        }),
        "bs" | "backspace" => Some(KeyChord {
            key: KeyCode::Backspace,
            modifiers: KeyModifiers::default(),
        }),
        "space" => Some(KeyChord {
            key: KeyCode::Char(' '),
            modifiers: KeyModifiers::default(),
        }),
        _ => {
            if let Some(ctrl_ch) = lower.strip_prefix("c-")
                && ctrl_ch.chars().count() == 1
                && let Some(c) = ctrl_ch.chars().next()
            {
                return Some(KeyChord {
                    key: KeyCode::Char(c),
                    modifiers: KeyModifiers {
                        ctrl: true,
                        ..KeyModifiers::default()
                    },
                });
            }
            None
        }
    }
}

/// Build a POSIX shell command piping `input` into `cmd` via single-quoted `printf '%s'`.
#[must_use]
pub fn build_filter_shell_cmd(input: &str, cmd: &str) -> String {
    let mut escaped = String::with_capacity(input.len().saturating_add(16));
    for ch in input.chars() {
        if ch == '\'' {
            escaped.push_str("'\\''");
        } else {
            escaped.push(ch);
        }
    }
    format!("printf '%s' '{escaped}' | ({cmd})")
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
