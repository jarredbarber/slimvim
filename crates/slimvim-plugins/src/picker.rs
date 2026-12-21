use crate::context::{OverlayItem, OverlayKind, OverlaySpec, PluginContext, ViewAction};
use crate::fuzzy::{FuzzyScratch, PreparedQuery, fuzzy_match_prepared};
use crate::host::FocusTarget;
use crate::plugin::{Plugin, PluginDispatch};
use slimvim_core::{DeleteDirection, EditIntent, KeyCode, TextIntent};
use slimvim_protocol::{
    FileMetadata, KeymapBinding, RequestId, SearchMatch, SystemRequest, SystemResponse, Uri,
};

pub const PICKER_OVERLAY_ID: &str = "picker.overlay";
pub const DEFAULT_MAX_SEARCH_RESULTS: u32 = 100;
const MAX_OVERLAY_ITEMS: usize = 200;

/// Active picker source mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PickerMode {
    #[default]
    Files,
    Buffers,
    Search,
}

impl PickerMode {
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Files => "Files",
            Self::Buffers => "Buffers",
            Self::Search => "Search",
        }
    }

    #[must_use]
    pub const fn prompt(self) -> &'static str {
        match self {
            Self::Files => "files> ",
            Self::Buffers => "buffers> ",
            Self::Search => "search> ",
        }
    }

    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Files => Self::Buffers,
            Self::Buffers => Self::Search,
            Self::Search => Self::Files,
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "files" | "file" => Some(Self::Files),
            "buffers" | "buffer" | "buf" => Some(Self::Buffers),
            "search" | "grep" => Some(Self::Search),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct CachedFileCandidate {
    uri: Uri,
    rel_path: String,
    path_chars: Vec<char>,
    path_lower: Vec<char>,
    filename_start: usize,
    byte_len: u64,
}

#[derive(Debug, Clone)]
enum PickerTarget {
    OpenUri {
        uri: Uri,
        jump: Option<(usize, usize)>,
    },
}

#[derive(Debug, Clone)]
struct PendingOpen {
    request_id: RequestId,
    jump: Option<(usize, usize)>,
}

/// Toggleable fuzzy file, open-buffer, and live content search picker overlay plugin.
#[derive(Debug)]
pub struct PickerPlugin {
    is_open: bool,
    mode: PickerMode,
    query: String,
    selected_index: usize,
    root_uri: Option<Uri>,
    case_sensitive: bool,
    max_results: u32,
    cached_files: Vec<CachedFileCandidate>,
    search_hits: Vec<SearchMatch>,
    visible_targets: Vec<PickerTarget>,
    active_list_request: Option<RequestId>,
    active_search_request: Option<RequestId>,
    pending_open: Option<PendingOpen>,
}

impl Default for PickerPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl PickerPlugin {
    #[must_use]
    pub fn new() -> Self {
        Self {
            is_open: false,
            mode: PickerMode::default(),
            query: String::new(),
            selected_index: 0,
            root_uri: None,
            case_sensitive: false,
            max_results: DEFAULT_MAX_SEARCH_RESULTS,
            cached_files: Vec::new(),
            search_hits: Vec::new(),
            visible_targets: Vec::new(),
            active_list_request: None,
            active_search_request: None,
            pending_open: None,
        }
    }

    #[must_use]
    pub fn with_root_uri(mut self, root_uri: Uri) -> Self {
        self.root_uri = Some(root_uri);
        self
    }

    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.is_open
    }

    #[must_use]
    pub const fn mode(&self) -> PickerMode {
        self.mode
    }

    fn effective_root_uri(&self, ctx: &PluginContext<'_>) -> Option<Uri> {
        if let Some(root) = &self.root_uri {
            return Some(root.clone());
        }
        if let Some(buf) = ctx.active_buffer()
            && buf.uri().is_file()
        {
            return parent_dir_uri(buf.uri());
        }
        for buf_id in ctx.workspace().buffer_ids() {
            if let Some(buf) = ctx.workspace().buffer(buf_id)
                && buf.uri().is_file()
            {
                return parent_dir_uri(buf.uri());
            }
        }
        None
    }

    fn display_rel_path(&self, uri: &Uri) -> String {
        if let Some(root) = &self.root_uri {
            let root_path = root.path().trim_end_matches('/');
            let uri_path = uri.path();
            if let Some(rest) = uri_path.strip_prefix(root_path) {
                let trimmed = rest.trim_start_matches('/');
                if !trimmed.is_empty() {
                    return trimmed.to_owned();
                }
            }
        }
        if uri.is_file() {
            uri.path().trim_start_matches('/').to_owned()
        } else {
            uri.as_str().to_owned()
        }
    }

    fn cancel_search(&mut self, ctx: &mut PluginContext<'_>) {
        if let Some(id) = self.active_search_request.take() {
            ctx.cancel_system_request(id);
        }
    }

    fn cancel_all_requests(&mut self, ctx: &mut PluginContext<'_>) {
        self.cancel_search(ctx);
        if let Some(id) = self.active_list_request.take() {
            ctx.cancel_system_request(id);
        }
        if let Some(pending) = self.pending_open.take() {
            ctx.cancel_system_request(pending.request_id);
        }
    }

    fn open_with_mode(
        &mut self,
        mode: PickerMode,
        initial_query: Option<&str>,
        ctx: &mut PluginContext<'_>,
    ) {
        self.cancel_search(ctx);
        self.is_open = true;
        self.mode = mode;
        self.query = initial_query.unwrap_or_default().to_owned();
        self.selected_index = 0;

        match mode {
            PickerMode::Files => {
                if let Some(root) = self.effective_root_uri(ctx) {
                    if let Some(prev) = self.active_list_request.take() {
                        ctx.cancel_system_request(prev);
                    }
                    let id = ctx.send_system_request(SystemRequest::List {
                        uri: root,
                        recursive: true,
                    });
                    self.active_list_request = Some(id);
                }
            }
            PickerMode::Buffers => {}
            PickerMode::Search => {
                self.search_hits.clear();
                self.trigger_search_if_needed(ctx);
            }
        }

        self.refresh_overlay(ctx);
    }

    fn close_overlay(&mut self, ctx: &mut PluginContext<'_>) {
        self.cancel_search(ctx);
        if let Some(id) = self.active_list_request.take() {
            ctx.cancel_system_request(id);
        }
        self.is_open = false;
        self.visible_targets.clear();
        ctx.clear_overlay();
    }

    fn trigger_search_if_needed(&mut self, ctx: &mut PluginContext<'_>) {
        self.cancel_search(ctx);
        self.search_hits.clear();
        if self.mode != PickerMode::Search || self.query.is_empty() {
            return;
        }
        let id = ctx.send_system_request(SystemRequest::Search {
            query: self.query.clone(),
            root: self.root_uri.clone(),
            case_sensitive: self.case_sensitive,
            max_results: Some(self.max_results),
        });
        self.active_search_request = Some(id);
    }

    fn on_query_changed(&mut self, ctx: &mut PluginContext<'_>) {
        self.selected_index = 0;
        if self.mode == PickerMode::Search {
            self.trigger_search_if_needed(ctx);
        }
        self.refresh_overlay(ctx);
    }

    fn refresh_overlay(&mut self, ctx: &mut PluginContext<'_>) {
        if !self.is_open {
            return;
        }

        let mut items: Vec<OverlayItem> = Vec::new();
        let mut targets: Vec<PickerTarget> = Vec::new();
        let mut scratch = FuzzyScratch::default();
        let prepared = PreparedQuery::new(&self.query);

        match self.mode {
            PickerMode::Files => {
                if prepared.is_empty() {
                    for cand in self.cached_files.iter().take(MAX_OVERLAY_ITEMS) {
                        items.push(OverlayItem {
                            id: cand.uri.as_str().to_owned(),
                            label: cand.rel_path.clone(),
                            detail: Some(format!("{} B", cand.byte_len)),
                        });
                        targets.push(PickerTarget::OpenUri {
                            uri: cand.uri.clone(),
                            jump: None,
                        });
                    }
                } else {
                    let mut ranked: Vec<(i64, usize)> = Vec::new();
                    for (idx, cand) in self.cached_files.iter().enumerate() {
                        if let Some((score, _)) = fuzzy_match_prepared(
                            &prepared,
                            &cand.path_chars,
                            &cand.path_lower,
                            cand.filename_start,
                            &mut scratch,
                        ) {
                            ranked.push((score, idx));
                        }
                    }
                    ranked.sort_by(|a, b| {
                        b.0.cmp(&a.0).then_with(|| {
                            let pa = self.cached_files.get(a.1).map_or("", |c| c.rel_path.as_str());
                            let pb = self.cached_files.get(b.1).map_or("", |c| c.rel_path.as_str());
                            pa.cmp(pb)
                        })
                    });
                    for (_, idx) in ranked.into_iter().take(MAX_OVERLAY_ITEMS) {
                        if let Some(cand) = self.cached_files.get(idx) {
                            items.push(OverlayItem {
                                id: cand.uri.as_str().to_owned(),
                                label: cand.rel_path.clone(),
                                detail: Some(format!("{} B", cand.byte_len)),
                            });
                            targets.push(PickerTarget::OpenUri {
                                uri: cand.uri.clone(),
                                jump: None,
                            });
                        }
                    }
                }
            }
            PickerMode::Buffers => {
                let mut candidates: Vec<(i64, String, Uri, String)> = Vec::new();
                for buf_id in ctx.workspace().buffer_ids() {
                    let Some(buf) = ctx.workspace().buffer(buf_id) else {
                        continue;
                    };
                    let label = self.display_rel_path(buf.uri());
                    let detail = if buf.is_dirty() {
                        format!("buf #{} [modified]", buf.id().0)
                    } else {
                        format!("buf #{}", buf.id().0)
                    };
                    if prepared.is_empty() {
                        candidates.push((0, label, buf.uri().clone(), detail));
                    } else {
                        let chars: Vec<char> = label.chars().collect();
                        let lower: Vec<char> = chars
                            .iter()
                            .map(|c| c.to_lowercase().next().unwrap_or(*c))
                            .collect();
                        let fname_start = chars
                            .iter()
                            .rposition(|&c| c == '/' || c == '\\')
                            .map_or(0, |p| p.saturating_add(1));
                        if let Some((score, _)) = fuzzy_match_prepared(
                            &prepared,
                            &chars,
                            &lower,
                            fname_start,
                            &mut scratch,
                        ) {
                            candidates.push((score, label, buf.uri().clone(), detail));
                        }
                    }
                }
                if !prepared.is_empty() {
                    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                }
                for (_, label, uri, detail) in candidates.into_iter().take(MAX_OVERLAY_ITEMS) {
                    items.push(OverlayItem {
                        id: uri.as_str().to_owned(),
                        label,
                        detail: Some(detail),
                    });
                    targets.push(PickerTarget::OpenUri { uri, jump: None });
                }
            }
            PickerMode::Search => {
                for hit in self.search_hits.iter().take(MAX_OVERLAY_ITEMS) {
                    let rel = self.display_rel_path(&hit.uri);
                    items.push(OverlayItem {
                        id: format!("{}:{}:{}", hit.uri.as_str(), hit.line_number, hit.column),
                        label: format!("{}:{}: {}", rel, hit.line_number, hit.line_text.trim()),
                        detail: Some(hit.uri.as_str().to_owned()),
                    });
                    let line_0 = usize::try_from(hit.line_number.saturating_sub(1)).unwrap_or(0);
                    let col_byte = usize::try_from(hit.column).unwrap_or(0);
                    targets.push(PickerTarget::OpenUri {
                        uri: hit.uri.clone(),
                        jump: Some((line_0, col_byte)),
                    });
                }
            }
        }

        if items.is_empty() {
            self.selected_index = 0;
        } else {
            self.selected_index = self.selected_index.min(items.len().saturating_sub(1));
        }
        self.visible_targets = targets;

        ctx.set_overlay(OverlaySpec {
            id: PICKER_OVERLAY_ID.to_owned(),
            kind: OverlayKind::Picker,
            title: format!("Picker ({})", self.mode.title()),
            prompt: self.mode.prompt().to_owned(),
            input: self.query.clone(),
            items,
            selected_index: self.selected_index,
            captures_focus: true,
        });
    }

    fn move_selection(&mut self, delta: isize, ctx: &mut PluginContext<'_>) {
        if !self.is_open || self.visible_targets.is_empty() {
            return;
        }
        let len = self.visible_targets.len();
        let next = if delta >= 0 {
            self.selected_index.saturating_add(delta.unsigned_abs()) % len
        } else {
            let back = delta.unsigned_abs() % len;
            (self.selected_index + len - back) % len
        };
        self.selected_index = next;
        self.refresh_overlay(ctx);
    }

    fn confirm_selection(&mut self, ctx: &mut PluginContext<'_>) {
        let Some(target) = self.visible_targets.get(self.selected_index).cloned() else {
            return;
        };
        let PickerTarget::OpenUri { uri, jump } = target;
        self.close_overlay(ctx);

        if ctx.workspace().buffer_id_for_uri(&uri).is_some() {
            ctx.queue_view_action(ViewAction::Open {
                uri,
                text: String::new(),
                base_revision: None,
                language_id: None,
            });
            if let Some((line, column_byte)) = jump {
                ctx.queue_view_action(ViewAction::JumpTo {
                    target_view: None,
                    line,
                    column_byte,
                });
            }
            return;
        }

        if let Some(prev) = self.pending_open.take() {
            ctx.cancel_system_request(prev.request_id);
        }
        let req_id = ctx.send_system_request(SystemRequest::Read { uri });
        self.pending_open = Some(PendingOpen {
            request_id: req_id,
            jump,
        });
    }

    fn ingest_file_list(&mut self, entries: &[FileMetadata]) {
        let mut next: Vec<CachedFileCandidate> = entries
            .iter()
            .filter(|meta| !meta.is_dir)
            .map(|meta| {
                let rel_path = self.display_rel_path(&meta.uri);
                let path_chars: Vec<char> = rel_path.chars().collect();
                let path_lower: Vec<char> = path_chars
                    .iter()
                    .map(|c| c.to_lowercase().next().unwrap_or(*c))
                    .collect();
                let filename_start = path_chars
                    .iter()
                    .rposition(|&c| c == '/' || c == '\\')
                    .map_or(0, |p| p.saturating_add(1));
                CachedFileCandidate {
                    uri: meta.uri.clone(),
                    rel_path,
                    path_chars,
                    path_lower,
                    filename_start,
                    byte_len: meta.byte_len,
                }
            })
            .collect();
        next.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        self.cached_files = next;
    }

    fn has_overlay_focus(&self, ctx: &PluginContext<'_>) -> bool {
        self.is_open
            && matches!(ctx.focus_target(), FocusTarget::Overlay(id) if id == PICKER_OVERLAY_ID)
    }
}

impl Plugin for PickerPlugin {
    fn id(&self) -> &'static str {
        "picker"
    }

    fn default_keymaps(&self) -> Vec<KeymapBinding> {
        vec![KeymapBinding {
            mode: "normal".to_owned(),
            sequence: "<C-p>".to_owned(),
            command: "picker.files".to_owned(),
            args: Vec::new(),
        }]
    }

    fn on_disable(&mut self, ctx: &mut PluginContext<'_>) {
        self.cancel_all_requests(ctx);
        self.is_open = false;
        self.visible_targets.clear();
        self.search_hits.clear();
    }

    fn on_config_change(
        &mut self,
        settings: Option<&serde_json::Value>,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(obj) = settings.and_then(|v| v.as_object()) else {
            return;
        };
        if let Some(root_str) = obj.get("root_uri").and_then(|v| v.as_str())
            && let Ok(uri) = Uri::parse(root_str)
        {
            self.root_uri = Some(uri);
        }
        if let Some(cs) = obj.get("case_sensitive").and_then(|v| v.as_bool()) {
            self.case_sensitive = cs;
        }
        if let Some(max_res) = obj
            .get("max_results")
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok())
        {
            self.max_results = max_res.max(1);
        }
        if self.is_open {
            self.refresh_overlay(ctx);
        }
    }

    fn handle_intent(
        &mut self,
        intent: &EditIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        if !self.has_overlay_focus(ctx) {
            return PluginDispatch::Pass;
        }

        match intent {
            EditIntent::KeyChord(chord) => {
                match chord.key {
                    KeyCode::Escape => self.close_overlay(ctx),
                    KeyCode::Enter => self.confirm_selection(ctx),
                    KeyCode::Down => self.move_selection(1, ctx),
                    KeyCode::Up => self.move_selection(-1, ctx),
                    KeyCode::Tab => {
                        let next_mode = self.mode.next();
                        let current_query = self.query.clone();
                        self.open_with_mode(next_mode, Some(&current_query), ctx);
                    }
                    KeyCode::Backspace => {
                        if chord.modifiers.ctrl {
                            self.query.clear();
                            self.on_query_changed(ctx);
                        } else if self.query.pop().is_some() {
                            self.on_query_changed(ctx);
                        }
                    }
                    KeyCode::Char('n' | 'j') if chord.modifiers.ctrl => {
                        self.move_selection(1, ctx);
                    }
                    KeyCode::Char('p' | 'k') if chord.modifiers.ctrl => {
                        self.move_selection(-1, ctx);
                    }
                    KeyCode::Char(c)
                        if !chord.modifiers.ctrl
                            && !chord.modifiers.alt
                            && !chord.modifiers.meta =>
                    {
                        self.query.push(c);
                        self.on_query_changed(ctx);
                    }
                    _ => {}
                }
                PluginDispatch::Handled
            }
            EditIntent::Text(text_intent) => {
                match text_intent {
                    TextIntent::Insert { text } | TextIntent::CompositionCommit { text, .. } => {
                        self.query.push_str(text);
                        self.on_query_changed(ctx);
                    }
                    TextIntent::Delete {
                        direction: DeleteDirection::Backward,
                        ..
                    } if self.query.pop().is_some() => {
                        self.on_query_changed(ctx);
                    }
                    _ => {}
                }
                PluginDispatch::Handled
            }
            EditIntent::Command { .. } => PluginDispatch::Pass,
        }
    }

    fn handle_command(
        &mut self,
        name: &str,
        args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match name {
            "picker.open" => {
                let mode = args
                    .first()
                    .and_then(|s| PickerMode::parse(s))
                    .unwrap_or(PickerMode::Files);
                let q = args.get(1).map(String::as_str);
                self.open_with_mode(mode, q, ctx);
                PluginDispatch::Handled
            }
            "picker.files" => {
                if let Some(arg) = args.first()
                    && let Ok(uri) = Uri::parse(arg)
                    && uri.is_file()
                {
                    self.root_uri = Some(uri);
                }
                self.open_with_mode(PickerMode::Files, None, ctx);
                PluginDispatch::Handled
            }
            "picker.buffers" => {
                self.open_with_mode(PickerMode::Buffers, None, ctx);
                PluginDispatch::Handled
            }
            "picker.search" => {
                let q = args.first().map(String::as_str);
                self.open_with_mode(PickerMode::Search, q, ctx);
                PluginDispatch::Handled
            }
            "picker.close" => {
                if self.is_open {
                    self.close_overlay(ctx);
                }
                PluginDispatch::Handled
            }
            "picker.next" => {
                self.move_selection(1, ctx);
                PluginDispatch::Handled
            }
            "picker.prev" => {
                self.move_selection(-1, ctx);
                PluginDispatch::Handled
            }
            "picker.select" | "picker.confirm" => {
                self.confirm_selection(ctx);
                PluginDispatch::Handled
            }
            "picker.set_mode" => {
                if let Some(mode) = args.first().and_then(|s| PickerMode::parse(s)) {
                    let q = self.query.clone();
                    self.open_with_mode(mode, Some(&q), ctx);
                }
                PluginDispatch::Handled
            }
            "picker.set_query" => {
                self.query = args.first().cloned().unwrap_or_default();
                self.on_query_changed(ctx);
                PluginDispatch::Handled
            }
            _ => PluginDispatch::Pass,
        }
    }

    fn on_system_response(
        &mut self,
        id: Option<&RequestId>,
        response: &SystemResponse,
        ctx: &mut PluginContext<'_>,
    ) {
        match response {
            SystemResponse::List { entries, .. } => {
                let matches_pending = self.active_list_request.is_none()
                    || id.is_some_and(|req| self.active_list_request.as_ref() == Some(req));
                if matches_pending {
                    self.active_list_request = None;
                    self.ingest_file_list(entries);
                    if self.is_open && self.mode == PickerMode::Files {
                        self.refresh_overlay(ctx);
                    }
                }
            }
            SystemResponse::SearchMatch(hit) => {
                if id.is_some_and(|req| self.active_search_request.as_ref() == Some(req)) {
                    self.search_hits.push(hit.clone());
                    if self.is_open && self.mode == PickerMode::Search {
                        self.refresh_overlay(ctx);
                    }
                }
            }
            SystemResponse::SearchDone { .. } => {
                if id.is_some_and(|req| self.active_search_request.as_ref() == Some(req)) {
                    self.active_search_request = None;
                }
            }
            SystemResponse::Canceled { target_id } => {
                if self.active_search_request.as_ref() == Some(target_id) {
                    self.active_search_request = None;
                }
                if self.active_list_request.as_ref() == Some(target_id) {
                    self.active_list_request = None;
                }
            }
            SystemResponse::Read {
                uri,
                content,
                base_revision,
                ..
            } => {
                if let Some(pending) = &self.pending_open
                    && id == Some(&pending.request_id)
                {
                    let jump = pending.jump;
                    self.pending_open = None;
                    let lang = infer_language_id(uri).map(str::to_owned);
                    ctx.queue_view_action(ViewAction::Open {
                        uri: uri.clone(),
                        text: content.clone(),
                        base_revision: Some(base_revision.clone()),
                        language_id: lang,
                    });
                    if let Some((line, column_byte)) = jump {
                        ctx.queue_view_action(ViewAction::JumpTo {
                            target_view: None,
                            line,
                            column_byte,
                        });
                    }
                }
            }
            SystemResponse::Error(err) => {
                if let Some(pending) = &self.pending_open
                    && id == Some(&pending.request_id)
                {
                    self.pending_open = None;
                    ctx.set_status_message(Some(format!("picker open failed: {}", err.message)));
                } else if id.is_some_and(|req| self.active_search_request.as_ref() == Some(req)) {
                    self.active_search_request = None;
                    ctx.set_status_message(Some(format!("picker search failed: {}", err.message)));
                }
            }
            _ => {}
        }
    }
}

fn parent_dir_uri(uri: &Uri) -> Option<Uri> {
    if !uri.is_file() {
        return None;
    }
    let path = uri.path();
    let trimmed = path.trim_end_matches('/');
    let parent = match trimmed.rfind('/') {
        Some(0) | None => "/",
        Some(idx) => trimmed.get(..idx)?,
    };
    Uri::file(parent).ok()
}

fn infer_language_id(uri: &Uri) -> Option<&'static str> {
    let path = uri.path();
    let ext = path.rsplit('.').next()?;
    if ext == path {
        return None;
    }
    match ext.to_ascii_lowercase().as_str() {
        "rs" => Some("rust"),
        "ts" => Some("typescript"),
        "tsx" => Some("tsx"),
        "js" | "mjs" | "cjs" => Some("javascript"),
        "py" => Some("python"),
        "lua" => Some("lua"),
        "json" => Some("json"),
        "toml" => Some("toml"),
        "md" | "markdown" => Some("markdown"),
        "sh" | "bash" => Some("bash"),
        _ => None,
    }
}
