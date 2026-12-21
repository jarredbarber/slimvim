use crate::context::{OverlayItem, OverlayKind, OverlaySpec, PluginContext, ViewAction};
use crate::mode_vim::ex::resolve_path_to_uri;
use crate::plugin::{PluginDispatch, infer_language_id};
use slimvim_core::{
    Buffer, DecorationKind, EditIntent, KeyCode, TextIntent, ViewId, clamp_byte_to_char_boundary,
    rope_line_content_byte_len,
};
use slimvim_protocol::{RequestId, SystemRequest, SystemResponse, Uri};
use std::collections::HashMap;

pub const QF_OVERLAY_ID: &str = "mode_vim.quickfix";
const MAX_QF_ITEMS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickfixEntry {
    pub uri: Uri,
    /// 0-based logical line index.
    pub line: usize,
    /// 0-based UTF-8 byte column within `line`.
    pub column_byte: usize,
    pub text: String,
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct QuickfixList {
    pub entries: Vec<QuickfixEntry>,
    pub current_index: usize,
    pub title: String,
}

impl QuickfixList {
    fn clear_with_title(&mut self, title: String) {
        self.entries.clear();
        self.current_index = 0;
        self.title = title;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListTarget {
    Quickfix,
    Loclist(ViewId),
}

#[derive(Debug, Clone)]
struct OpenQfOverlay {
    target: ListTarget,
    selected_index: usize,
}

#[derive(Debug, Clone)]
struct PendingGrep {
    request_id: RequestId,
    target: ListTarget,
    query: String,
}

#[derive(Debug, Clone)]
struct PendingQfJump {
    request_id: RequestId,
    target_view: Option<ViewId>,
    line: usize,
    column_byte: usize,
}

#[derive(Debug, Default)]
pub struct QuickfixState {
    quickfix: QuickfixList,
    loclists: HashMap<ViewId, QuickfixList>,
    open_overlay: Option<OpenQfOverlay>,
    pending_searches: Vec<PendingGrep>,
    pending_jump: Option<PendingQfJump>,
}

impl QuickfixState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn list(&self, target: ListTarget) -> Option<&QuickfixList> {
        match target {
            ListTarget::Quickfix => Some(&self.quickfix),
            ListTarget::Loclist(vid) => self.loclists.get(&vid),
        }
    }

    fn list_mut(&mut self, target: ListTarget) -> &mut QuickfixList {
        match target {
            ListTarget::Quickfix => &mut self.quickfix,
            ListTarget::Loclist(vid) => self.loclists.entry(vid).or_default(),
        }
    }

    pub fn open_list(&mut self, local: bool, ctx: &mut PluginContext<'_>) {
        let Some(target) = resolve_target(local, ctx) else {
            return;
        };
        let list = self.list(target).cloned().unwrap_or_default();
        let selected_index = if list.entries.is_empty() {
            0
        } else {
            list.current_index.min(list.entries.len().saturating_sub(1))
        };
        self.open_overlay = Some(OpenQfOverlay {
            target,
            selected_index,
        });
        self.refresh_overlay(ctx);
    }

    pub fn close_list(&mut self, local: bool, ctx: &mut PluginContext<'_>) {
        let Some(open) = &self.open_overlay else {
            return;
        };
        let matches_kind = matches!(
            (local, open.target),
            (false, ListTarget::Quickfix) | (true, ListTarget::Loclist(_))
        );
        if matches_kind {
            self.open_overlay = None;
            ctx.clear_overlay();
        }
    }

    pub fn force_close_overlay(&mut self, ctx: &mut PluginContext<'_>) {
        if self.open_overlay.take().is_some() {
            ctx.clear_overlay();
        }
    }

    pub fn clear_stale_overlay_state(&mut self) {
        self.open_overlay = None;
    }

    pub fn step(&mut self, local: bool, delta: isize, ctx: &mut PluginContext<'_>) {
        let Some(target) = resolve_target(local, ctx) else {
            return;
        };
        let (len, cur) = match self.list(target) {
            Some(list) if !list.entries.is_empty() => (list.entries.len(), list.current_index),
            _ => {
                ctx.set_status_message(Some("E42: No Errors".to_owned()));
                return;
            }
        };
        let next = if delta >= 0 {
            let candidate = cur.saturating_add(delta.unsigned_abs());
            if candidate >= len {
                ctx.set_status_message(Some("E553: No more items".to_owned()));
                return;
            }
            candidate
        } else {
            let back = delta.unsigned_abs();
            if back > cur {
                ctx.set_status_message(Some("E553: No more items".to_owned()));
                return;
            }
            cur.saturating_sub(back)
        };
        self.jump_to_index(target, next, ctx);
    }

    pub fn jump_one_based(
        &mut self,
        local: bool,
        one_based_index: Option<usize>,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(target) = resolve_target(local, ctx) else {
            return;
        };
        let (len, cur) = match self.list(target) {
            Some(list) if !list.entries.is_empty() => (list.entries.len(), list.current_index),
            _ => {
                ctx.set_status_message(Some("E42: No Errors".to_owned()));
                return;
            }
        };
        let idx = match one_based_index {
            Some(0) => {
                ctx.set_status_message(Some("E16: Invalid range".to_owned()));
                return;
            }
            Some(n) => {
                let zero = n.saturating_sub(1);
                if zero >= len {
                    ctx.set_status_message(Some("E16: Invalid range".to_owned()));
                    return;
                }
                zero
            }
            None => cur.min(len.saturating_sub(1)),
        };
        self.jump_to_index(target, idx, ctx);
    }

    pub fn print_list(&self, local: bool, ctx: &mut PluginContext<'_>) {
        let Some(target) = resolve_target(local, ctx) else {
            return;
        };
        let Some(list) = self.list(target) else {
            ctx.set_status_message(Some("No items".to_owned()));
            return;
        };
        if list.entries.is_empty() {
            ctx.set_status_message(Some("No items".to_owned()));
            return;
        }
        let mut lines = Vec::new();
        for (idx, entry) in list.entries.iter().take(20).enumerate() {
            let marker = if idx == list.current_index { ">" } else { " " };
            lines.push(format!(
                "{marker} {} {}:{}: {}",
                idx.saturating_add(1),
                display_uri(&entry.uri),
                entry.line.saturating_add(1),
                entry.text
            ));
        }
        ctx.set_status_message(Some(lines.join("\n")));
    }

    pub fn run_grep(
        &mut self,
        pattern: &str,
        local: bool,
        workspace_root: Option<&Uri>,
        ctx: &mut PluginContext<'_>,
    ) {
        let cleaned = strip_quotes(pattern.trim());
        if cleaned.is_empty() {
            ctx.set_status_message(Some("E471: Argument required".to_owned()));
            return;
        }
        let Some(target) = resolve_target(local, ctx) else {
            return;
        };
        let title = if local {
            format!(":lgrep {cleaned}")
        } else {
            format!(":grep {cleaned}")
        };
        self.list_mut(target).clear_with_title(title);

        if let Some(root) = workspace_root {
            let request_id = ctx.send_system_request(SystemRequest::Search {
                query: cleaned.to_owned(),
                root: Some(root.clone()),
                case_sensitive: true,
                max_results: Some(u32::try_from(MAX_QF_ITEMS).unwrap_or(200)),
            });
            self.pending_searches.push(PendingGrep {
                request_id,
                target,
                query: cleaned.to_owned(),
            });
            ctx.set_status_message(Some(format!("Searching for {cleaned}...")));
            return;
        }

        let entries = scan_open_buffers(cleaned, ctx);
        let count = entries.len();
        self.list_mut(target).entries = entries;
        if count == 0 {
            ctx.set_status_message(Some(format!("E480: No match: {cleaned}")));
        } else {
            ctx.set_status_message(Some(format!("{count} matches for {cleaned}")));
        }
        self.refresh_overlay_if_target(target, ctx);
    }

    pub fn run_expr(
        &mut self,
        expr: Option<&str>,
        local: bool,
        workspace_root: Option<&Uri>,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(target) = resolve_target(local, ctx) else {
            return;
        };
        let trimmed = expr.map(str::trim).filter(|s| !s.is_empty());
        let entries = match trimmed {
            None | Some("diagnostics") => collect_diagnostics(local, ctx),
            Some(raw) => parse_qf_expr(raw, workspace_root, ctx),
        };
        let count = entries.len();
        let list = self.list_mut(target);
        list.clear_with_title(if trimmed.is_none() || trimmed == Some("diagnostics") {
            "Diagnostics".to_owned()
        } else {
            "Expr".to_owned()
        });
        list.entries = entries;
        ctx.set_status_message(Some(format!("{count} quickfix items")));
        self.refresh_overlay_if_target(target, ctx);
    }

    pub fn handle_overlay_intent(
        &mut self,
        intent: &EditIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        let Some(open) = self.open_overlay.clone() else {
            return PluginDispatch::Pass;
        };
        match intent {
            EditIntent::KeyChord(chord) => {
                if chord.modifiers.alt || chord.modifiers.meta {
                    return PluginDispatch::Handled;
                }
                match chord.key {
                    KeyCode::Escape => {
                        self.open_overlay = None;
                        ctx.clear_overlay();
                    }
                    KeyCode::Char('q') if !chord.modifiers.ctrl => {
                        self.open_overlay = None;
                        ctx.clear_overlay();
                    }
                    KeyCode::Down => self.move_overlay_selection(1, ctx),
                    KeyCode::Up => self.move_overlay_selection(-1, ctx),
                    KeyCode::Char('j') if !chord.modifiers.ctrl => {
                        self.move_overlay_selection(1, ctx);
                    }
                    KeyCode::Char('k') if !chord.modifiers.ctrl => {
                        self.move_overlay_selection(-1, ctx);
                    }
                    KeyCode::Char('n') if chord.modifiers.ctrl => {
                        self.move_overlay_selection(1, ctx);
                    }
                    KeyCode::Char('p') if chord.modifiers.ctrl => {
                        self.move_overlay_selection(-1, ctx);
                    }
                    KeyCode::Enter => {
                        let idx = open.selected_index;
                        let target = open.target;
                        self.open_overlay = None;
                        ctx.clear_overlay();
                        self.jump_to_index(target, idx, ctx);
                    }
                    _ => {}
                }
                PluginDispatch::Handled
            }
            EditIntent::Text(TextIntent::Insert { .. }) => PluginDispatch::Handled,
            _ => PluginDispatch::Pass,
        }
    }

    pub fn on_system_response(
        &mut self,
        id: Option<&RequestId>,
        response: &SystemResponse,
        ctx: &mut PluginContext<'_>,
    ) -> bool {
        match response {
            SystemResponse::SearchMatch(hit) => {
                let Some(req_id) = id else {
                    return false;
                };
                let Some(pending) = self
                    .pending_searches
                    .iter()
                    .find(|p| &p.request_id == req_id)
                else {
                    return false;
                };
                let target = pending.target;
                let line = usize::try_from(hit.line_number.saturating_sub(1)).unwrap_or(0);
                let column_byte = usize::try_from(hit.column).unwrap_or(0);
                let entry = QuickfixEntry {
                    uri: hit.uri.clone(),
                    line,
                    column_byte,
                    text: hit.line_text.trim().to_owned(),
                    kind: None,
                };
                let list = self.list_mut(target);
                if list.entries.len() < MAX_QF_ITEMS {
                    list.entries.push(entry);
                }
                self.refresh_overlay_if_target(target, ctx);
                true
            }
            SystemResponse::SearchDone { total_matches, .. } => {
                let Some(req_id) = id else {
                    return false;
                };
                let Some(pos) = self
                    .pending_searches
                    .iter()
                    .position(|p| &p.request_id == req_id)
                else {
                    return false;
                };
                let pending = self.pending_searches.remove(pos);
                ctx.set_status_message(Some(format!(
                    "{total_matches} matches for {}",
                    pending.query
                )));
                self.refresh_overlay_if_target(pending.target, ctx);
                true
            }
            SystemResponse::Read {
                uri,
                content,
                base_revision,
                ..
            } => {
                let Some(pending) = &self.pending_jump else {
                    return false;
                };
                if id != Some(&pending.request_id) {
                    return false;
                }
                let Some(pending) = self.pending_jump.take() else {
                    return false;
                };
                if let Some(vid) = pending.target_view {
                    if ctx.workspace().view(vid).is_none() {
                        self.loclists.remove(&vid);
                        ctx.set_status_message(Some(
                            "Location list target view closed".to_owned(),
                        ));
                        return true;
                    }
                    if ctx.active_view().map(|v| v.id) != Some(vid) {
                        ctx.queue_view_action(ViewAction::Focus(vid));
                    }
                }
                let language_id = infer_language_id(uri.path()).map(str::to_owned);
                ctx.queue_view_action(ViewAction::Open {
                    uri: uri.clone(),
                    text: content.clone(),
                    base_revision: Some(base_revision.clone()),
                    language_id,
                });
                ctx.queue_view_action(ViewAction::JumpTo {
                    target_view: pending.target_view,
                    line: pending.line,
                    column_byte: pending.column_byte,
                });
                ctx.set_status_message(Some(format!(
                    "{}:{}",
                    display_uri(uri),
                    pending.line.saturating_add(1)
                )));
                true
            }
            SystemResponse::Error(err) => {
                if let Some(req_id) = id {
                    if let Some(pos) = self
                        .pending_searches
                        .iter()
                        .position(|p| &p.request_id == req_id)
                    {
                        self.pending_searches.remove(pos);
                        ctx.set_status_message(Some(format!("Search error: {}", err.message)));
                        return true;
                    }
                    if self
                        .pending_jump
                        .as_ref()
                        .is_some_and(|p| &p.request_id == req_id)
                    {
                        self.pending_jump = None;
                        ctx.set_status_message(Some(format!("Quickfix open failed: {}", err.message)));
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }

    pub fn select_index(&mut self, index: usize, ctx: &mut PluginContext<'_>) {
        let Some(target) = self.open_overlay.as_ref().map(|o| o.target) else {
            return;
        };
        let len = self.list(target).map_or(0, |l| l.entries.len());
        if let Some(open) = &mut self.open_overlay {
            open.selected_index = if len == 0 {
                0
            } else {
                index.min(len.saturating_sub(1))
            };
        }
        self.refresh_overlay(ctx);
    }

    pub fn scroll_overlay(&mut self, delta: isize, ctx: &mut PluginContext<'_>) {
        let Some(target) = self.open_overlay.as_ref().map(|o| o.target) else {
            return;
        };
        let len = self.list(target).map_or(0, |l| l.entries.len());
        if let Some(open) = &mut self.open_overlay {
            open.selected_index = if len == 0 {
                0
            } else if delta >= 0 {
                open.selected_index
                    .saturating_add(delta.unsigned_abs())
                    .min(len.saturating_sub(1))
            } else {
                open.selected_index.saturating_sub(delta.unsigned_abs())
            };
        }
        self.refresh_overlay(ctx);
    }

    pub fn confirm_overlay(&mut self, ctx: &mut PluginContext<'_>) {
        let Some(open) = self.open_overlay.take() else {
            return;
        };
        ctx.clear_overlay();
        self.jump_to_index(open.target, open.selected_index, ctx);
    }

    fn move_overlay_selection(&mut self, delta: isize, ctx: &mut PluginContext<'_>) {
        let Some(target) = self.open_overlay.as_ref().map(|o| o.target) else {
            return;
        };
        let len = self.list(target).map_or(0, |l| l.entries.len());
        let Some(open) = &mut self.open_overlay else {
            return;
        };
        if len == 0 {
            open.selected_index = 0;
        } else if delta >= 0 {
            open.selected_index = open.selected_index.saturating_add(delta.unsigned_abs()) % len;
        } else {
            let back = delta.unsigned_abs() % len;
            open.selected_index = (open.selected_index + len - back) % len;
        }
        self.refresh_overlay(ctx);
    }

    fn refresh_overlay_if_target(&mut self, target: ListTarget, ctx: &mut PluginContext<'_>) {
        if self
            .open_overlay
            .as_ref()
            .is_some_and(|open| open.target == target)
        {
            self.refresh_overlay(ctx);
        }
    }

    fn refresh_overlay(&mut self, ctx: &mut PluginContext<'_>) {
        let Some(open) = &mut self.open_overlay else {
            return;
        };
        let target = open.target;
        let list = match target {
            ListTarget::Quickfix => &self.quickfix,
            ListTarget::Loclist(vid) => match self.loclists.get(&vid) {
                Some(l) => l,
                None => {
                    let empty = QuickfixList::default();
                    return set_qf_overlay(&empty, target, 0, ctx);
                }
            },
        };
        if list.entries.is_empty() {
            open.selected_index = 0;
        } else {
            open.selected_index = open.selected_index.min(list.entries.len().saturating_sub(1));
        }
        set_qf_overlay(list, target, open.selected_index, ctx);
    }

    fn jump_to_index(&mut self, target: ListTarget, index: usize, ctx: &mut PluginContext<'_>) {
        let entry = {
            let list = self.list_mut(target);
            let Some(entry) = list.entries.get(index).cloned() else {
                ctx.set_status_message(Some("E42: No Errors".to_owned()));
                return;
            };
            list.current_index = index;
            entry
        };
        let target_view = match target {
            ListTarget::Quickfix => None,
            ListTarget::Loclist(vid) => {
                if ctx.workspace().view(vid).is_none() {
                    self.loclists.remove(&vid);
                    ctx.set_status_message(Some(
                        "Location list target view closed".to_owned(),
                    ));
                    return;
                }
                Some(vid)
            }
        };
        if let Some(existing_buf_id) = ctx.workspace().buffer_id_for_uri(&entry.uri) {
            let target_matches = match target_view {
                Some(vid) => ctx
                    .workspace()
                    .view(vid)
                    .is_some_and(|v| v.buffer_id == existing_buf_id),
                None => ctx
                    .active_view()
                    .is_some_and(|v| v.buffer_id == existing_buf_id),
            };
            if !target_matches {
                if let Some(vid) = target_view
                    && ctx.active_view().map(|v| v.id) != Some(vid)
                {
                    ctx.queue_view_action(ViewAction::Focus(vid));
                }
                ctx.queue_view_action(ViewAction::Open {
                    uri: entry.uri.clone(),
                    text: String::new(),
                    base_revision: None,
                    language_id: None,
                });
            }
            ctx.queue_view_action(ViewAction::JumpTo {
                target_view,
                line: entry.line,
                column_byte: entry.column_byte,
            });
            ctx.set_status_message(Some(format!(
                "({}/{}) {}:{}",
                index.saturating_add(1),
                self.list(target).map_or(1, |l| l.entries.len()),
                display_uri(&entry.uri),
                entry.line.saturating_add(1)
            )));
            return;
        }

        if let Some(prev) = self.pending_jump.take() {
            ctx.cancel_system_request(prev.request_id);
        }
        let request_id = ctx.send_system_request(SystemRequest::Read { uri: entry.uri });
        self.pending_jump = Some(PendingQfJump {
            request_id,
            target_view,
            line: entry.line,
            column_byte: entry.column_byte,
        });
    }
}

fn set_qf_overlay(
    list: &QuickfixList,
    target: ListTarget,
    selected_index: usize,
    ctx: &mut PluginContext<'_>,
) {
    let items: Vec<OverlayItem> = list
        .entries
        .iter()
        .take(MAX_QF_ITEMS)
        .enumerate()
        .map(|(idx, entry)| OverlayItem {
            id: format!(
                "{}:{}:{}:{}",
                idx,
                entry.uri.as_str(),
                entry.line,
                entry.column_byte
            ),
            label: format!(
                "{}:{}:{}: {}",
                display_uri(&entry.uri),
                entry.line.saturating_add(1),
                entry.column_byte.saturating_add(1),
                entry.text
            ),
            detail: entry.kind.clone(),
        })
        .collect();
    let base_title = match target {
        ListTarget::Quickfix => "Quickfix",
        ListTarget::Loclist(_) => "Location List",
    };
    let title = if list.title.is_empty() {
        format!("{base_title} ({})", items.len())
    } else {
        format!("{base_title}: {} ({})", list.title, items.len())
    };
    let prompt = match target {
        ListTarget::Quickfix => "qf> ",
        ListTarget::Loclist(_) => "loc> ",
    };
    ctx.set_overlay(OverlaySpec {
        id: QF_OVERLAY_ID.to_owned(),
        kind: OverlayKind::Picker,
        title,
        prompt: prompt.to_owned(),
        input: String::new(),
        items,
        selected_index,
        captures_focus: true,
    });
}

fn resolve_target(local: bool, ctx: &PluginContext<'_>) -> Option<ListTarget> {
    if !local {
        return Some(ListTarget::Quickfix);
    }
    ctx.active_view().map(|v| ListTarget::Loclist(v.id))
}

fn display_uri(uri: &Uri) -> &str {
    uri.path().trim_start_matches('/')
}

fn strip_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s.get(1..s.len().saturating_sub(1)).unwrap_or(s)
    } else {
        s
    }
}

fn scan_open_buffers(pattern: &str, ctx: &PluginContext<'_>) -> Vec<QuickfixEntry> {
    let mut entries = Vec::new();
    for buf_id in ctx.workspace().buffer_ids() {
        let Some(buf) = ctx.workspace().buffer(buf_id) else {
            continue;
        };
        let rope = buf.rope();
        for line_idx in 0..rope.len_lines() {
            if entries.len() >= MAX_QF_ITEMS {
                return entries;
            }
            let Some(slice) = rope.get_line(line_idx) else {
                continue;
            };
            let content_len = rope_line_content_byte_len(slice);
            let line_str = slice.to_string();
            let content = line_str.get(..content_len).unwrap_or(&line_str);
            if let Some(col_byte) = find_pattern_in_line(content, pattern) {
                entries.push(QuickfixEntry {
                    uri: buf.uri().clone(),
                    line: line_idx,
                    column_byte: col_byte,
                    text: content.trim().to_owned(),
                    kind: None,
                });
            }
        }
    }
    entries
}

fn find_pattern_in_line(line: &str, pattern: &str) -> Option<usize> {
    if pattern.is_empty() {
        return None;
    }
    // Try literal search first if there are no regex metacharacters.
    if !pattern.chars().any(|c| matches!(c, '^' | '$' | '.' | '*' | '+' | '?' | '[')) {
        return line.find(pattern);
    }
    let anchored_start = pattern.starts_with('^');
    let pat = pattern.strip_prefix('^').unwrap_or(pattern);
    let pat_chars: Vec<char> = pat.chars().collect();
    if anchored_start {
        if regex_match_here(&pat_chars, 0, line, 0) {
            return Some(0);
        }
        return None;
    }
    for (byte_idx, _) in line.char_indices() {
        if regex_match_here(&pat_chars, 0, line, byte_idx) {
            return Some(byte_idx);
        }
    }
    if line.is_empty() && regex_match_here(&pat_chars, 0, line, 0) {
        return Some(0);
    }
    None
}

fn regex_match_here(pat: &[char], pi: usize, text: &str, byte_pos: usize) -> bool {
    let Some(&c) = pat.get(pi) else {
        return true;
    };
    if c == '$' && pi + 1 == pat.len() {
        return byte_pos == text.len();
    }
    if let Some(&quant) = pat.get(pi + 1)
        && matches!(quant, '*' | '+' | '?')
    {
        match quant {
            '*' => return regex_match_star(c, pat, pi + 2, text, byte_pos),
            '+' => {
                if let Some(next_pos) = match_atom(c, text, byte_pos) {
                    return regex_match_star(c, pat, pi + 2, text, next_pos);
                }
                return false;
            }
            '?' => {
                if let Some(next_pos) = match_atom(c, text, byte_pos)
                    && regex_match_here(pat, pi + 2, text, next_pos)
                {
                    return true;
                }
                return regex_match_here(pat, pi + 2, text, byte_pos);
            }
            _ => {}
        }
    }
    if let Some(next_pos) = match_atom(c, text, byte_pos) {
        return regex_match_here(pat, pi + 1, text, next_pos);
    }
    false
}

fn regex_match_star(atom: char, pat: &[char], pi: usize, text: &str, mut byte_pos: usize) -> bool {
    let mut positions = vec![byte_pos];
    while let Some(next_pos) = match_atom(atom, text, byte_pos) {
        if next_pos == byte_pos {
            break;
        }
        byte_pos = next_pos;
        positions.push(byte_pos);
    }
    for pos in positions.into_iter().rev() {
        if regex_match_here(pat, pi, text, pos) {
            return true;
        }
    }
    false
}

fn match_atom(atom: char, text: &str, byte_pos: usize) -> Option<usize> {
    let ch = text.get(byte_pos..)?.chars().next()?;
    if atom == '.' || atom == ch {
        Some(byte_pos.saturating_add(ch.len_utf8()))
    } else {
        None
    }
}

fn collect_diagnostics(local: bool, ctx: &PluginContext<'_>) -> Vec<QuickfixEntry> {
    let mut entries = Vec::new();
    let buffer_ids: Vec<_> = if local {
        ctx.active_buffer().map(|b| vec![b.id()]).unwrap_or_default()
    } else {
        ctx.workspace().buffer_ids()
    };
    for buf_id in buffer_ids {
        let Some(buf) = ctx.workspace().buffer(buf_id) else {
            continue;
        };
        let rope = buf.rope();
        for dec in buf.decorations() {
            if dec.kind != DecorationKind::Diagnostic {
                continue;
            }
            let clamped = clamp_byte_to_char_boundary(rope, dec.start_byte);
            let line = rope.byte_to_line(clamped);
            let line_start = rope.line_to_byte(line);
            let col = clamped.saturating_sub(line_start);
            let line_text = rope
                .get_line(line)
                .map(|s| s.to_string())
                .unwrap_or_default();
            let text = dec
                .label
                .clone()
                .unwrap_or_else(|| line_text.trim().to_owned());
            entries.push(QuickfixEntry {
                uri: buf.uri().clone(),
                line,
                column_byte: col,
                text,
                kind: dec.style_token.clone(),
            });
        }
    }
    entries.sort_by(|a, b| {
        a.uri
            .as_str()
            .cmp(b.uri.as_str())
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.column_byte.cmp(&b.column_byte))
    });
    entries
}

fn parse_qf_expr(
    raw: &str,
    workspace_root: Option<&Uri>,
    ctx: &PluginContext<'_>,
) -> Vec<QuickfixEntry> {
    let active_uri = ctx.active_buffer().map(Buffer::uri);
    let mut entries = Vec::new();
    for part in raw.split(['\n', ';']) {
        let line = part.trim();
        if line.is_empty() {
            continue;
        }
        let scheme_end = line.find("://").map_or(0, |idx| idx.saturating_add(3));
        let Some((head_tail, first_colon)) = line
            .get(scheme_end..)
            .and_then(|rest| rest.find(':').map(|rel| (rest, rel)))
        else {
            continue;
        };
        let path_end = scheme_end.saturating_add(first_colon);
        let Some(raw_path) = line.get(..path_end) else {
            continue;
        };
        let Some(after_path) = head_tail.get(first_colon.saturating_add(1)..) else {
            continue;
        };
        let parts: Vec<&str> = after_path.splitn(3, ':').collect();
        if parts.len() >= 2
            && let Some(line_num) = parts.first().and_then(|s| s.trim().parse::<usize>().ok())
            && let Ok(uri) = resolve_path_to_uri(raw_path, active_uri, workspace_root)
        {
            let (col_byte, msg) = if parts.len() == 3
                && let Some(col_num) = parts.get(1).and_then(|s| s.trim().parse::<usize>().ok())
            {
                (
                    col_num.saturating_sub(1),
                    parts.get(2).map_or("", |s| s.trim()).to_owned(),
                )
            } else {
                let tail = parts.get(1..).map(|s| s.join(":")).unwrap_or_default();
                (0, tail.trim().to_owned())
            };
            entries.push(QuickfixEntry {
                uri,
                line: line_num.saturating_sub(1),
                column_byte: col_byte,
                text: msg,
                kind: None,
            });
        }
    }
    entries
}
