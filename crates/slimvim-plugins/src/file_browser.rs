use crate::context::{OverlayItem, OverlayKind, OverlaySpec, PluginContext, ViewAction};
use crate::fuzzy::{FuzzyScratch, PreparedCandidate, PreparedQuery};
use crate::host::FocusTarget;
use crate::plugin::{Plugin, PluginDispatch, infer_language_id, parent_dir_uri};
use slimvim_core::{DeleteDirection, EditIntent, KeyCode, SplitDirection, TextIntent};
use slimvim_protocol::{FileMetadata, KeymapBinding, RequestId, SystemRequest, SystemResponse, Uri};

pub const FILE_BROWSER_OVERLAY_ID: &str = "file_browser.overlay";

#[derive(Debug, Clone, PartialEq, Eq)]
enum BrowserSubMode {
    Normal,
    Filter,
    Create,
    Rename {
        target_uri: Uri,
        original_name: String,
    },
    DeleteConfirm {
        target_uri: Uri,
        target_name: String,
        is_dir: bool,
    },
}

#[derive(Debug, Clone)]
enum VisibleEntry {
    Parent { uri: Uri },
    Item(FileMetadata),
}

#[derive(Debug, Clone)]
struct PendingOpen {
    request_id: RequestId,
    split: Option<SplitDirection>,
}

#[derive(Debug, Clone)]
enum PendingFileOp {
    Create { request_id: RequestId },
    Rename { request_id: RequestId },
    Remove { request_id: RequestId },
}

impl PendingFileOp {
    fn request_id(&self) -> &RequestId {
        match self {
            Self::Create { request_id }
            | Self::Rename { request_id }
            | Self::Remove { request_id } => request_id,
        }
    }
}

/// Floating directory browser overlay plugin (`<Space> e`).
#[derive(Debug)]
pub struct FileBrowserPlugin {
    is_open: bool,
    sub_mode: BrowserSubMode,
    root_uri: Option<Uri>,
    current_dir: Option<Uri>,
    entries: Vec<FileMetadata>,
    visible_entries: Vec<VisibleEntry>,
    filter: String,
    prompt_input: String,
    selected_index: usize,
    active_list_request: Option<RequestId>,
    pending_open: Option<PendingOpen>,
    pending_op: Option<PendingFileOp>,
}

impl Default for FileBrowserPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl FileBrowserPlugin {
    #[must_use]
    pub fn new() -> Self {
        Self {
            is_open: false,
            sub_mode: BrowserSubMode::Normal,
            root_uri: None,
            current_dir: None,
            entries: Vec::new(),
            visible_entries: Vec::new(),
            filter: String::new(),
            prompt_input: String::new(),
            selected_index: 0,
            active_list_request: None,
            pending_open: None,
            pending_op: None,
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
    pub const fn current_dir(&self) -> Option<&Uri> {
        self.current_dir.as_ref()
    }

    #[must_use]
    pub const fn root_uri(&self) -> Option<&Uri> {
        self.root_uri.as_ref()
    }

    fn effective_start_dir(&self, ctx: &PluginContext<'_>) -> Option<Uri> {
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

    fn cancel_active_list(&mut self, ctx: &mut PluginContext<'_>) {
        if let Some(id) = self.active_list_request.take() {
            ctx.cancel_system_request(id);
        }
    }

    fn cancel_all_requests(&mut self, ctx: &mut PluginContext<'_>) {
        self.cancel_active_list(ctx);
        if let Some(pending) = self.pending_open.take() {
            ctx.cancel_system_request(pending.request_id);
        }
        if let Some(op) = self.pending_op.take() {
            ctx.cancel_system_request(op.request_id().clone());
        }
    }

    fn request_list(&mut self, dir: Uri, ctx: &mut PluginContext<'_>) {
        self.cancel_active_list(ctx);
        self.current_dir = Some(dir.clone());
        self.sub_mode = BrowserSubMode::Normal;
        self.entries.clear();
        self.filter.clear();
        self.prompt_input.clear();
        self.selected_index = 0;
        let id = ctx.send_system_request(SystemRequest::List {
            uri: dir,
            recursive: false,
        });
        self.active_list_request = Some(id);
        if self.is_open {
            self.refresh_overlay(ctx);
        }
    }

    fn refresh_current_dir(&mut self, ctx: &mut PluginContext<'_>) {
        let Some(dir) = self.current_dir.clone() else {
            return;
        };
        self.cancel_active_list(ctx);
        let id = ctx.send_system_request(SystemRequest::List {
            uri: dir,
            recursive: false,
        });
        self.active_list_request = Some(id);
    }

    fn open_browser(&mut self, start_arg: Option<&str>, ctx: &mut PluginContext<'_>) {
        let start_dir = start_arg
            .and_then(parse_dir_uri)
            .or_else(|| self.effective_start_dir(ctx));

        self.is_open = true;
        self.sub_mode = BrowserSubMode::Normal;
        self.filter.clear();
        self.prompt_input.clear();
        self.selected_index = 0;
        self.entries.clear();
        self.visible_entries.clear();

        if let Some(dir) = start_dir {
            let clamped = self.clamp_to_root(dir);
            self.request_list(clamped, ctx);
        } else {
            self.current_dir = None;
            ctx.set_status_message(Some("file browser: no workspace root".to_owned()));
            self.refresh_overlay(ctx);
        }
    }

    fn close_overlay(&mut self, ctx: &mut PluginContext<'_>) {
        self.cancel_active_list(ctx);
        self.is_open = false;
        self.sub_mode = BrowserSubMode::Normal;
        self.filter.clear();
        self.prompt_input.clear();
        self.visible_entries.clear();
        ctx.clear_overlay();
    }

    fn clamp_to_root(&self, dir: Uri) -> Uri {
        if let Some(root) = &self.root_uri
            && !is_within_root(&dir, root)
        {
            return root.clone();
        }
        dir
    }

    fn parent_entry_uri(&self) -> Option<Uri> {
        let current = self.current_dir.as_ref()?;
        if let Some(root) = &self.root_uri
            && (normalized_dir_path(current) == normalized_dir_path(root)
                || !is_within_root(current, root))
        {
            return None;
        }
        let parent = parent_dir_uri(current)?;
        if normalized_dir_path(&parent) == normalized_dir_path(current) {
            return None;
        }
        Some(self.clamp_to_root(parent))
    }

    fn go_up(&mut self, ctx: &mut PluginContext<'_>) {
        if let Some(parent) = self.parent_entry_uri() {
            self.request_list(parent, ctx);
        }
    }

    fn display_dir_label(&self) -> String {
        let Some(current) = &self.current_dir else {
            return "(no root)".to_owned();
        };
        if let Some(root) = &self.root_uri {
            let root_norm = normalized_dir_path(root);
            let cur_norm = normalized_dir_path(current);
            if cur_norm == root_norm {
                return "/".to_owned();
            }
            if let Some(rest) = cur_norm.strip_prefix(root_norm) {
                let rel = rest.trim_start_matches('/');
                if !rel.is_empty() {
                    return format!("{rel}/");
                }
            }
        }
        let path = current.path();
        if path.ends_with('/') {
            path.to_owned()
        } else {
            format!("{path}/")
        }
    }

    fn refresh_overlay(&mut self, ctx: &mut PluginContext<'_>) {
        if !self.is_open {
            return;
        }

        let mut items: Vec<OverlayItem> = Vec::new();
        let mut visible: Vec<VisibleEntry> = Vec::new();
        let mut scratch = FuzzyScratch::default();
        let prepared = PreparedQuery::new(&self.filter);

        if let Some(parent_uri) = self.parent_entry_uri() {
            let matches_parent = prepared.is_empty()
                || PreparedCandidate::new("../")
                    .match_query(&prepared, &mut scratch)
                    .is_some();
            if matches_parent {
                items.push(OverlayItem {
                    id: parent_uri.as_str().to_owned(),
                    label: "../".to_owned(),
                    detail: Some("dir".to_owned()),
                });
                visible.push(VisibleEntry::Parent { uri: parent_uri });
            }
        }

        for entry in &self.entries {
            let name = uri_file_name(&entry.uri);
            if name.is_empty() {
                continue;
            }
            let label = if entry.is_dir {
                format!("{name}/")
            } else {
                name.to_owned()
            };
            if !prepared.is_empty()
                && PreparedCandidate::new(&label)
                    .match_query(&prepared, &mut scratch)
                    .is_none()
            {
                continue;
            }
            let detail = if entry.is_dir {
                "dir".to_owned()
            } else {
                format!("{} B", entry.byte_len)
            };
            items.push(OverlayItem {
                id: entry.uri.as_str().to_owned(),
                label,
                detail: Some(detail),
            });
            visible.push(VisibleEntry::Item(entry.clone()));
        }

        if items.is_empty() {
            self.selected_index = 0;
        } else {
            self.selected_index = self.selected_index.min(items.len().saturating_sub(1));
        }
        self.visible_entries = visible;

        let (prompt, input) = match &self.sub_mode {
            BrowserSubMode::Normal => {
                if self.filter.is_empty() {
                    ("browse> ".to_owned(), String::new())
                } else {
                    ("filter: /".to_owned(), self.filter.clone())
                }
            }
            BrowserSubMode::Filter => ("/".to_owned(), self.filter.clone()),
            BrowserSubMode::Create => ("create> ".to_owned(), self.prompt_input.clone()),
            BrowserSubMode::Rename { .. } => ("rename> ".to_owned(), self.prompt_input.clone()),
            BrowserSubMode::DeleteConfirm {
                target_name,
                is_dir,
                ..
            } => {
                let suffix = if *is_dir { "/" } else { "" };
                (
                    format!("delete {target_name}{suffix}? (y/N) "),
                    String::new(),
                )
            }
        };

        ctx.set_overlay(OverlaySpec {
            id: FILE_BROWSER_OVERLAY_ID.to_owned(),
            kind: OverlayKind::Modal,
            title: format!("Files: {}", self.display_dir_label()),
            prompt,
            input,
            items,
            selected_index: self.selected_index,
            captures_focus: true,
        });
    }

    fn move_selection(&mut self, delta: isize, wrap: bool, ctx: &mut PluginContext<'_>) {
        if !self.is_open || self.visible_entries.is_empty() {
            return;
        }
        let len = self.visible_entries.len();
        let next = if wrap {
            if delta >= 0 {
                self.selected_index.saturating_add(delta.unsigned_abs()) % len
            } else {
                let back = delta.unsigned_abs() % len;
                (self.selected_index + len - back) % len
            }
        } else if delta >= 0 {
            self.selected_index
                .saturating_add(delta.unsigned_abs())
                .min(len.saturating_sub(1))
        } else {
            self.selected_index.saturating_sub(delta.unsigned_abs())
        };
        self.selected_index = next;
        self.refresh_overlay(ctx);
    }

    fn selected_item(&self) -> Option<&FileMetadata> {
        match self.visible_entries.get(self.selected_index) {
            Some(VisibleEntry::Item(meta)) => Some(meta),
            _ => None,
        }
    }

    fn open_file(
        &mut self,
        uri: Uri,
        split: Option<SplitDirection>,
        ctx: &mut PluginContext<'_>,
    ) {
        self.close_overlay(ctx);

        if let Some(buf_id) = ctx.workspace().buffer_id_for_uri(&uri) {
            if let Some(direction) = split {
                ctx.queue_view_action(ViewAction::Split {
                    target_view: None,
                    direction,
                    buffer_id: Some(buf_id),
                });
            } else {
                ctx.queue_view_action(ViewAction::Open {
                    uri,
                    text: String::new(),
                    base_revision: None,
                    language_id: None,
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
            split,
        });
    }

    fn activate_selected(&mut self, ctx: &mut PluginContext<'_>) {
        let Some(entry) = self.visible_entries.get(self.selected_index).cloned() else {
            return;
        };
        match entry {
            VisibleEntry::Parent { uri } => self.request_list(uri, ctx),
            VisibleEntry::Item(meta) => {
                if meta.is_dir {
                    self.request_list(meta.uri, ctx);
                } else {
                    self.open_file(meta.uri, None, ctx);
                }
            }
        }
    }

    fn open_selected_split(&mut self, direction: SplitDirection, ctx: &mut PluginContext<'_>) {
        let Some(meta) = self.selected_item().cloned() else {
            return;
        };
        if meta.is_dir {
            ctx.set_status_message(Some("file browser: cannot split directory".to_owned()));
            return;
        }
        self.open_file(meta.uri, Some(direction), ctx);
    }

    fn start_create_prompt(&mut self, ctx: &mut PluginContext<'_>) {
        self.sub_mode = BrowserSubMode::Create;
        self.prompt_input.clear();
        self.refresh_overlay(ctx);
    }

    fn start_rename_prompt(&mut self, ctx: &mut PluginContext<'_>) {
        let Some(meta) = self.selected_item().cloned() else {
            return;
        };
        let original_name = uri_file_name(&meta.uri).to_owned();
        if original_name.is_empty() {
            return;
        }
        self.prompt_input = original_name.clone();
        self.sub_mode = BrowserSubMode::Rename {
            target_uri: meta.uri,
            original_name,
        };
        self.refresh_overlay(ctx);
    }

    fn start_delete_confirm(&mut self, ctx: &mut PluginContext<'_>) {
        let Some(meta) = self.selected_item().cloned() else {
            return;
        };
        let target_name = uri_file_name(&meta.uri).to_owned();
        if target_name.is_empty() {
            return;
        }
        self.prompt_input.clear();
        self.sub_mode = BrowserSubMode::DeleteConfirm {
            target_uri: meta.uri,
            target_name,
            is_dir: meta.is_dir,
        };
        self.refresh_overlay(ctx);
    }

    fn submit_create(&mut self, raw_name: &str, ctx: &mut PluginContext<'_>) {
        let Some(dir) = self.current_dir.clone() else {
            self.sub_mode = BrowserSubMode::Normal;
            self.refresh_overlay(ctx);
            return;
        };
        let Some(target_uri) = join_child_uri(&dir, raw_name) else {
            ctx.set_status_message(Some("file browser: invalid file name".to_owned()));
            self.sub_mode = BrowserSubMode::Normal;
            self.prompt_input.clear();
            self.refresh_overlay(ctx);
            return;
        };
        if let Some(prev) = self.pending_op.take() {
            ctx.cancel_system_request(prev.request_id().clone());
        }
        let req_id = ctx.send_system_request(SystemRequest::WriteCas {
            uri: target_uri,
            expected_base: None,
            content: String::new(),
        });
        self.pending_op = Some(PendingFileOp::Create { request_id: req_id });
        self.sub_mode = BrowserSubMode::Normal;
        self.prompt_input.clear();
        self.refresh_overlay(ctx);
    }

    fn submit_rename(
        &mut self,
        from: Uri,
        original_name: &str,
        raw_name: &str,
        ctx: &mut PluginContext<'_>,
    ) {
        let trimmed = raw_name.trim();
        if trimmed.is_empty() || trimmed == original_name {
            self.sub_mode = BrowserSubMode::Normal;
            self.prompt_input.clear();
            self.refresh_overlay(ctx);
            return;
        }
        let Some(parent) = parent_dir_uri(&from).or_else(|| self.current_dir.clone()) else {
            self.sub_mode = BrowserSubMode::Normal;
            self.prompt_input.clear();
            self.refresh_overlay(ctx);
            return;
        };
        let Some(to_uri) = join_child_uri(&parent, trimmed) else {
            ctx.set_status_message(Some("file browser: invalid target name".to_owned()));
            self.sub_mode = BrowserSubMode::Normal;
            self.prompt_input.clear();
            self.refresh_overlay(ctx);
            return;
        };
        if let Some(prev) = self.pending_op.take() {
            ctx.cancel_system_request(prev.request_id().clone());
        }
        let req_id = ctx.send_system_request(SystemRequest::Rename {
            from,
            to: to_uri,
        });
        self.pending_op = Some(PendingFileOp::Rename { request_id: req_id });
        self.sub_mode = BrowserSubMode::Normal;
        self.prompt_input.clear();
        self.refresh_overlay(ctx);
    }

    fn submit_delete(&mut self, target_uri: Uri, ctx: &mut PluginContext<'_>) {
        if let Some(prev) = self.pending_op.take() {
            ctx.cancel_system_request(prev.request_id().clone());
        }
        let req_id = ctx.send_system_request(SystemRequest::Remove { uri: target_uri });
        self.pending_op = Some(PendingFileOp::Remove { request_id: req_id });
        self.sub_mode = BrowserSubMode::Normal;
        self.prompt_input.clear();
        self.refresh_overlay(ctx);
    }

    fn confirm_current_mode(&mut self, ctx: &mut PluginContext<'_>) {
        match self.sub_mode.clone() {
            BrowserSubMode::Normal | BrowserSubMode::Filter => {
                self.activate_selected(ctx);
            }
            BrowserSubMode::Create => {
                let name = self.prompt_input.clone();
                self.submit_create(&name, ctx);
            }
            BrowserSubMode::Rename {
                target_uri,
                original_name,
            } => {
                let name = self.prompt_input.clone();
                self.submit_rename(target_uri, &original_name, &name, ctx);
            }
            BrowserSubMode::DeleteConfirm { target_uri, .. } => {
                self.submit_delete(target_uri, ctx);
            }
        }
    }

    fn handle_action_command(&mut self, args: &[String], ctx: &mut PluginContext<'_>) {
        let Some(kind) = args.first().map(|s| s.trim().to_ascii_lowercase()) else {
            return;
        };
        if !self.is_open && kind != "open" {
            return;
        }
        match kind.as_str() {
            "up" | "parent" => self.go_up(ctx),
            "filter" => {
                if let Some(val) = args.get(1) {
                    self.filter = val.clone();
                    self.selected_index = 0;
                }
                self.sub_mode = BrowserSubMode::Filter;
                self.refresh_overlay(ctx);
            }
            "set_filter" => {
                self.filter = args.get(1).cloned().unwrap_or_default();
                self.selected_index = 0;
                self.refresh_overlay(ctx);
            }
            "set_input" => {
                self.prompt_input = args.get(1).cloned().unwrap_or_default();
                self.refresh_overlay(ctx);
            }
            "create" => {
                if let Some(name) = args.get(1).map(String::as_str)
                    && !name.trim().is_empty()
                {
                    self.submit_create(name, ctx);
                } else {
                    self.start_create_prompt(ctx);
                }
            }
            "rename" => {
                if let Some(name) = args.get(1).map(String::as_str)
                    && !name.trim().is_empty()
                    && let Some(meta) = self.selected_item().cloned()
                {
                    let original_name = uri_file_name(&meta.uri).to_owned();
                    self.submit_rename(meta.uri, &original_name, name, ctx);
                } else {
                    self.start_rename_prompt(ctx);
                }
            }
            "delete" => {
                if args.get(1).map(String::as_str) == Some("confirm")
                    && let Some(meta) = self.selected_item().cloned()
                {
                    self.submit_delete(meta.uri, ctx);
                } else {
                    self.start_delete_confirm(ctx);
                }
            }
            "confirm" => self.confirm_current_mode(ctx),
            "cancel" => {
                if self.sub_mode == BrowserSubMode::Normal {
                    self.close_overlay(ctx);
                } else {
                    if self.sub_mode == BrowserSubMode::Filter {
                        self.filter.clear();
                        self.selected_index = 0;
                    }
                    self.sub_mode = BrowserSubMode::Normal;
                    self.prompt_input.clear();
                    self.refresh_overlay(ctx);
                }
            }
            "split_horizontal" | "split" => {
                self.open_selected_split(SplitDirection::Horizontal, ctx);
            }
            "split_vertical" | "vsplit" => {
                self.open_selected_split(SplitDirection::Vertical, ctx);
            }
            "refresh" => {
                self.refresh_current_dir(ctx);
            }
            _ => {}
        }
    }

    fn ingest_entries(&mut self, mut entries: Vec<FileMetadata>) {
        entries.sort_by(|a, b| {
            let name_a = uri_file_name(&a.uri);
            let name_b = uri_file_name(&b.uri);
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| name_a.to_ascii_lowercase().cmp(&name_b.to_ascii_lowercase()))
                .then_with(|| name_a.cmp(name_b))
        });
        self.entries = entries;
    }

    fn has_overlay_focus(&self, ctx: &PluginContext<'_>) -> bool {
        self.is_open
            && matches!(ctx.focus_target(), FocusTarget::Overlay(id) if id == FILE_BROWSER_OVERLAY_ID)
    }
}

impl Plugin for FileBrowserPlugin {
    fn id(&self) -> &'static str {
        "file_browser"
    }

    fn default_keymaps(&self) -> Vec<KeymapBinding> {
        vec![KeymapBinding {
            mode: "normal".to_owned(),
            sequence: "<Space> e".to_owned(),
            command: "file_browser.open".to_owned(),
            args: Vec::new(),
        }]
    }

    fn on_disable(&mut self, ctx: &mut PluginContext<'_>) {
        self.cancel_all_requests(ctx);
        self.is_open = false;
        self.visible_entries.clear();
        self.entries.clear();
    }

    fn on_config_change(
        &mut self,
        settings: Option<&serde_json::Value>,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(obj) = settings.and_then(|v| v.as_object()) else {
            return;
        };
        if let Some(root_str) = obj
            .get("root_uri")
            .or_else(|| obj.get("workspace_root"))
            .and_then(|v| v.as_str())
            && let Some(uri) = parse_dir_uri(root_str)
        {
            self.root_uri = Some(uri);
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
                let no_mods = !chord.modifiers.ctrl && !chord.modifiers.alt && !chord.modifiers.meta;
                match self.sub_mode.clone() {
                    BrowserSubMode::Normal => match chord.key {
                        KeyCode::Escape => self.close_overlay(ctx),
                        KeyCode::Char('q') if no_mods => self.close_overlay(ctx),
                        KeyCode::Enter => self.activate_selected(ctx),
                        KeyCode::Down => self.move_selection(1, true, ctx),
                        KeyCode::Up => self.move_selection(-1, true, ctx),
                        KeyCode::Char('j') if no_mods => self.move_selection(1, true, ctx),
                        KeyCode::Char('k') if no_mods => self.move_selection(-1, true, ctx),
                        KeyCode::Char('n' | 'j') if chord.modifiers.ctrl => {
                            self.move_selection(1, true, ctx);
                        }
                        KeyCode::Char('p' | 'k') if chord.modifiers.ctrl => {
                            self.move_selection(-1, true, ctx);
                        }
                        KeyCode::Char('-') if no_mods => self.go_up(ctx),
                        KeyCode::Backspace => self.go_up(ctx),
                        KeyCode::Char('/') if no_mods => {
                            self.sub_mode = BrowserSubMode::Filter;
                            self.refresh_overlay(ctx);
                        }
                        KeyCode::Char('a') if no_mods => self.start_create_prompt(ctx),
                        KeyCode::Char('r') if no_mods => self.start_rename_prompt(ctx),
                        KeyCode::Char('d') if no_mods => self.start_delete_confirm(ctx),
                        KeyCode::Char('s') if no_mods => {
                            self.open_selected_split(SplitDirection::Horizontal, ctx);
                        }
                        KeyCode::Char('v') if no_mods => {
                            self.open_selected_split(SplitDirection::Vertical, ctx);
                        }
                        _ => {}
                    },
                    BrowserSubMode::Filter => match chord.key {
                        KeyCode::Escape => {
                            self.filter.clear();
                            self.selected_index = 0;
                            self.sub_mode = BrowserSubMode::Normal;
                            self.refresh_overlay(ctx);
                        }
                        KeyCode::Enter => self.activate_selected(ctx),
                        KeyCode::Down => self.move_selection(1, true, ctx),
                        KeyCode::Up => self.move_selection(-1, true, ctx),
                        KeyCode::Char('n' | 'j') if chord.modifiers.ctrl => {
                            self.move_selection(1, true, ctx);
                        }
                        KeyCode::Char('p' | 'k') if chord.modifiers.ctrl => {
                            self.move_selection(-1, true, ctx);
                        }
                        KeyCode::Backspace => {
                            if chord.modifiers.ctrl {
                                self.filter.clear();
                                self.selected_index = 0;
                                self.refresh_overlay(ctx);
                            } else if self.filter.pop().is_some() {
                                self.selected_index = 0;
                                self.refresh_overlay(ctx);
                            }
                        }
                        KeyCode::Char(c) if no_mods => {
                            self.filter.push(c);
                            self.selected_index = 0;
                            self.refresh_overlay(ctx);
                        }
                        _ => {}
                    },
                    BrowserSubMode::Create => match chord.key {
                        KeyCode::Escape => {
                            self.sub_mode = BrowserSubMode::Normal;
                            self.prompt_input.clear();
                            self.refresh_overlay(ctx);
                        }
                        KeyCode::Enter => {
                            let name = self.prompt_input.clone();
                            self.submit_create(&name, ctx);
                        }
                        KeyCode::Backspace => {
                            if self.prompt_input.pop().is_some() {
                                self.refresh_overlay(ctx);
                            }
                        }
                        KeyCode::Char(c) if no_mods => {
                            self.prompt_input.push(c);
                            self.refresh_overlay(ctx);
                        }
                        _ => {}
                    },
                    BrowserSubMode::Rename {
                        target_uri,
                        original_name,
                    } => match chord.key {
                        KeyCode::Escape => {
                            self.sub_mode = BrowserSubMode::Normal;
                            self.prompt_input.clear();
                            self.refresh_overlay(ctx);
                        }
                        KeyCode::Enter => {
                            let name = self.prompt_input.clone();
                            self.submit_rename(target_uri, &original_name, &name, ctx);
                        }
                        KeyCode::Backspace => {
                            if self.prompt_input.pop().is_some() {
                                self.refresh_overlay(ctx);
                            }
                        }
                        KeyCode::Char(c) if no_mods => {
                            self.prompt_input.push(c);
                            self.refresh_overlay(ctx);
                        }
                        _ => {}
                    },
                    BrowserSubMode::DeleteConfirm { target_uri, .. } => match chord.key {
                        KeyCode::Char('y' | 'Y') if no_mods => self.submit_delete(target_uri, ctx),
                        KeyCode::Enter => self.submit_delete(target_uri, ctx),
                        KeyCode::Escape | KeyCode::Char('n' | 'N' | 'q') => {
                            self.sub_mode = BrowserSubMode::Normal;
                            self.refresh_overlay(ctx);
                        }
                        _ => {}
                    },
                }
                PluginDispatch::Handled
            }
            EditIntent::Text(text_intent) => {
                match &self.sub_mode {
                    BrowserSubMode::Filter => match text_intent {
                        TextIntent::Insert { text }
                        | TextIntent::CompositionCommit { text, .. } => {
                            self.filter.push_str(text);
                            self.selected_index = 0;
                            self.refresh_overlay(ctx);
                        }
                        TextIntent::Delete {
                            direction: DeleteDirection::Backward,
                            ..
                        } if self.filter.pop().is_some() => {
                            self.selected_index = 0;
                            self.refresh_overlay(ctx);
                        }
                        _ => {}
                    },
                    BrowserSubMode::Create | BrowserSubMode::Rename { .. } => match text_intent {
                        TextIntent::Insert { text }
                        | TextIntent::CompositionCommit { text, .. } => {
                            self.prompt_input.push_str(text);
                            self.refresh_overlay(ctx);
                        }
                        TextIntent::Delete {
                            direction: DeleteDirection::Backward,
                            ..
                        } if self.prompt_input.pop().is_some() => {
                            self.refresh_overlay(ctx);
                        }
                        _ => {}
                    },
                    BrowserSubMode::Normal | BrowserSubMode::DeleteConfirm { .. } => {}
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
            "file_browser.open" => {
                let start = args.first().map(String::as_str);
                self.open_browser(start, ctx);
                PluginDispatch::Handled
            }
            "file_browser.close" => {
                if self.is_open {
                    self.close_overlay(ctx);
                }
                PluginDispatch::Handled
            }
            "file_browser.toggle" => {
                if self.is_open {
                    self.close_overlay(ctx);
                } else {
                    let start = args.first().map(String::as_str);
                    self.open_browser(start, ctx);
                }
                PluginDispatch::Handled
            }
            "file_browser.select_index" => {
                if self.is_open
                    && !self.visible_entries.is_empty()
                    && let Some(idx) = args.first().and_then(|s| s.parse::<usize>().ok())
                {
                    self.selected_index = idx.min(self.visible_entries.len().saturating_sub(1));
                    self.refresh_overlay(ctx);
                }
                PluginDispatch::Handled
            }
            "file_browser.activate" => {
                if self.is_open {
                    self.activate_selected(ctx);
                }
                PluginDispatch::Handled
            }
            "file_browser.scroll" => {
                if self.is_open
                    && let Some(delta) = args.first().and_then(|s| s.parse::<isize>().ok())
                {
                    self.move_selection(delta, false, ctx);
                }
                PluginDispatch::Handled
            }
            "file_browser.action" => {
                self.handle_action_command(args, ctx);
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
            SystemResponse::List { uri, entries } => {
                if id.is_some_and(|req| self.active_list_request.as_ref() == Some(req)) {
                    self.active_list_request = None;
                    self.current_dir = Some(uri.clone());
                    self.ingest_entries(entries.clone());
                    if self.is_open {
                        self.refresh_overlay(ctx);
                    }
                }
            }
            SystemResponse::Canceled { target_id } => {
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
                    let split = pending.split;
                    self.pending_open = None;
                    let lang = infer_language_id(uri.path()).map(str::to_owned);
                    if let Some(direction) = split {
                        ctx.queue_view_action(ViewAction::Split {
                            target_view: None,
                            direction,
                            buffer_id: None,
                        });
                    }
                    ctx.queue_view_action(ViewAction::Open {
                        uri: uri.clone(),
                        text: content.clone(),
                        base_revision: Some(base_revision.clone()),
                        language_id: lang,
                    });
                }
            }
            SystemResponse::WriteCasOk {
                uri,
                base_revision,
                ..
            } => {
                if let Some(PendingFileOp::Create { request_id }) = &self.pending_op
                    && id == Some(request_id)
                {
                    self.pending_op = None;
                    self.refresh_current_dir(ctx);
                    if self.is_open {
                        self.is_open = false;
                        self.sub_mode = BrowserSubMode::Normal;
                        self.filter.clear();
                        self.prompt_input.clear();
                        self.visible_entries.clear();
                        ctx.clear_overlay();
                    }
                    let lang = infer_language_id(uri.path()).map(str::to_owned);
                    ctx.queue_view_action(ViewAction::Open {
                        uri: uri.clone(),
                        text: String::new(),
                        base_revision: Some(base_revision.clone()),
                        language_id: lang,
                    });
                    ctx.set_status_message(Some(format!("Created {}", uri_file_name(uri))));
                }
            }
            SystemResponse::WriteCasConflict(conflict) => {
                if let Some(PendingFileOp::Create { request_id }) = &self.pending_op
                    && id == Some(request_id)
                {
                    self.pending_op = None;
                    ctx.set_status_message(Some(format!(
                        "create failed: {}",
                        conflict.message
                    )));
                    if self.is_open {
                        self.refresh_overlay(ctx);
                    }
                }
            }
            SystemResponse::RenameOk { from, to } => {
                if let Some(PendingFileOp::Rename { request_id }) = &self.pending_op
                    && id == Some(request_id)
                {
                    self.pending_op = None;
                    ctx.set_status_message(Some(format!(
                        "Renamed {} -> {}",
                        uri_file_name(from),
                        uri_file_name(to)
                    )));
                    self.refresh_current_dir(ctx);
                }
            }
            SystemResponse::RemoveOk { uri } => {
                if let Some(PendingFileOp::Remove { request_id }) = &self.pending_op
                    && id == Some(request_id)
                {
                    self.pending_op = None;
                    ctx.set_status_message(Some(format!("Deleted {}", uri_file_name(uri))));
                    self.refresh_current_dir(ctx);
                }
            }
            SystemResponse::Error(err) => {
                if let Some(pending) = &self.pending_open
                    && id == Some(&pending.request_id)
                {
                    self.pending_open = None;
                    ctx.set_status_message(Some(format!("file browser open failed: {}", err.message)));
                } else if id.is_some_and(|req| self.active_list_request.as_ref() == Some(req)) {
                    self.active_list_request = None;
                    ctx.set_status_message(Some(format!("file browser list failed: {}", err.message)));
                } else if let Some(op) = &self.pending_op
                    && id == Some(op.request_id())
                {
                    let label = match op {
                        PendingFileOp::Create { .. } => "create",
                        PendingFileOp::Rename { .. } => "rename",
                        PendingFileOp::Remove { .. } => "delete",
                    };
                    self.pending_op = None;
                    ctx.set_status_message(Some(format!("file browser {label} failed: {}", err.message)));
                    if self.is_open {
                        self.refresh_overlay(ctx);
                    }
                }
            }
            _ => {}
        }
    }
}

fn parse_dir_uri(raw: &str) -> Option<Uri> {
    if raw.starts_with("file://") {
        Uri::parse(raw).ok().filter(Uri::is_file)
    } else if raw.starts_with('/') {
        Uri::file(raw).ok()
    } else {
        None
    }
}

fn normalized_dir_path(uri: &Uri) -> &str {
    let trimmed = uri.path().trim_end_matches('/');
    if trimmed.is_empty() { "/" } else { trimmed }
}

fn is_within_root(dir: &Uri, root: &Uri) -> bool {
    let d = normalized_dir_path(dir);
    let r = normalized_dir_path(root);
    if r == "/" {
        return true;
    }
    d == r || (d.starts_with(r) && d.as_bytes().get(r.len()) == Some(&b'/'))
}

fn uri_file_name(uri: &Uri) -> &str {
    uri.path()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
}

fn join_child_uri(dir: &Uri, raw_name: &str) -> Option<Uri> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return None;
    }
    let base = normalized_dir_path(dir);
    let joined = if base == "/" {
        format!("/{trimmed}")
    } else {
        format!("{base}/{trimmed}")
    };
    Uri::file(&joined).ok()
}
