use crate::context::{PluginContext, ViewAction};
use crate::mode_vim::ex::resolve_path_to_uri;
use crate::plugin::{CommandDescriptor, Plugin, PluginDispatch, infer_language_id};
use serde::{Deserialize, Serialize};
use slimvim_core::{BufferId, EditOrigin, SelectionSet, Transaction};
use slimvim_protocol::{
    BaseRevision, ConflictInfo, ErrorCode, ProtocolError, RequestId, SystemRequest,
    SystemResponse, Uri, WatchEvent,
};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

const MAX_DIFF_CELLS: usize = 200_000;
const MAX_NOTICES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    LocalOnly,
    RemoteOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub local_line: Option<usize>,
    pub remote_line: Option<usize>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DiffSummary {
    pub unchanged_lines: usize,
    pub local_only_lines: usize,
    pub remote_only_lines: usize,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictSource {
    WriteCas,
    ExternalWatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictModalState {
    pub uri: Uri,
    pub source: ConflictSource,
    pub exists_on_disk: bool,
    pub loading_remote: bool,
    pub message: String,
    pub expected_base: Option<BaseRevision>,
    pub current_base: Option<BaseRevision>,
    pub local_text: String,
    pub remote_text: Option<String>,
    pub diff: DiffSummary,
    pub modal_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalChangeKind {
    Modified,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalChangeFlag {
    pub uri: Uri,
    pub kind: ExternalChangeKind,
    pub remote_base: Option<BaseRevision>,
    pub remote_text: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorNotice {
    pub id: u64,
    pub code: ErrorCode,
    pub title: String,
    pub message: String,
    pub uri: Option<Uri>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictSnapshot {
    pub active_conflict: Option<ConflictModalState>,
    pub external_changes: Vec<ExternalChangeFlag>,
    pub notices: Vec<ErrorNotice>,
}

#[derive(Debug, Clone)]
enum PendingRequest {
    OpenFile {
        uri: Uri,
        language_id: Option<String>,
    },
    Save {
        uri: Uri,
    },
    ConflictRemote {
        uri: Uri,
    },
    WatchCleanReload {
        uri: Uri,
    },
    AdoptRemote {
        uri: Uri,
    },
    KeepLocal {
        uri: Uri,
    },
    SaveAs {
        source_uri: Uri,
        target_uri: Uri,
        content: String,
    },
}

#[derive(Debug, Default)]
struct ConflictState {
    active_conflict: Option<ConflictModalState>,
    external_changes: Vec<ExternalChangeFlag>,
    notices: Vec<ErrorNotice>,
    next_notice_id: u64,
    pending_requests: HashMap<RequestId, PendingRequest>,
    wal_clear_uris: VecDeque<Uri>,
}

impl ConflictState {
    fn push_notice(&mut self, code: ErrorCode, message: String, uri: Option<Uri>) {
        self.next_notice_id = self.next_notice_id.saturating_add(1);
        let id = self.next_notice_id;
        let title = notice_title(code).to_owned();
        if self.notices.len() >= MAX_NOTICES {
            self.notices.remove(0);
        }
        self.notices.push(ErrorNotice {
            id,
            code,
            title,
            message,
            uri,
        });
    }

    fn clear_external_for(&mut self, uri: &Uri) {
        self.external_changes.retain(|flag| &flag.uri != uri);
    }

    fn upsert_external(&mut self, flag: ExternalChangeFlag) {
        if let Some(existing) = self
            .external_changes
            .iter_mut()
            .find(|item| item.uri == flag.uri)
        {
            *existing = flag;
        } else {
            self.external_changes.push(flag);
        }
    }

    fn queue_wal_clear(&mut self, uri: Uri) {
        if !self.wal_clear_uris.contains(&uri) {
            self.wal_clear_uris.push_back(uri);
        }
    }
}

/// Thread-safe handle for inspecting `ConflictPlugin` state and draining WAL-clear requests.
#[derive(Debug, Clone)]
pub struct ConflictHandle {
    inner: Arc<Mutex<ConflictState>>,
}

impl ConflictHandle {
    #[must_use]
    pub fn snapshot(&self) -> ConflictSnapshot {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ConflictSnapshot {
            active_conflict: guard.active_conflict.clone(),
            external_changes: guard.external_changes.clone(),
            notices: guard.notices.clone(),
        }
    }

    pub fn take_wal_clear_uris(&self) -> Vec<Uri> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.wal_clear_uris.drain(..).collect()
    }
}

/// Compiled plugin handling `write_cas` conflicts, `WatchEvent` sync, and file error notices.
pub struct ConflictPlugin {
    handle: ConflictHandle,
}

impl Default for ConflictPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl ConflictPlugin {
    #[must_use]
    pub fn new() -> Self {
        Self {
            handle: ConflictHandle {
                inner: Arc::new(Mutex::new(ConflictState::default())),
            },
        }
    }

    #[must_use]
    pub fn handle(&self) -> ConflictHandle {
        self.handle.clone()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ConflictState> {
        self.handle
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn resolve_target_uri(&self, arg: Option<&String>, ctx: &PluginContext<'_>) -> Option<Uri> {
        if let Some(raw) = arg
            && let Ok(parsed) = Uri::parse(raw)
        {
            return Some(parsed);
        }
        {
            let guard = self.lock_state();
            if let Some(active) = &guard.active_conflict {
                return Some(active.uri.clone());
            }
        }
        ctx.active_buffer().map(|b| b.uri().clone())
    }

    fn cmd_open_file(&self, args: &[String], ctx: &mut PluginContext<'_>) -> PluginDispatch {
        let Some(raw_uri) = args.first() else {
            return PluginDispatch::Pass;
        };
        let uri = match Uri::parse(raw_uri) {
            Ok(uri) => uri,
            Err(_) => match Uri::file(raw_uri) {
                Ok(uri) => uri,
                Err(err) => {
                    let mut guard = self.lock_state();
                    guard.push_notice(ErrorCode::InvalidRequest, err.to_string(), None);
                    return PluginDispatch::Handled;
                }
            },
        };
        let language_id = args
            .get(1)
            .cloned()
            .or_else(|| infer_language_id(uri.path()).map(str::to_owned));
        let req_id = ctx.send_system_request(SystemRequest::Read { uri: uri.clone() });
        self.lock_state()
            .pending_requests
            .insert(req_id, PendingRequest::OpenFile { uri, language_id });
        PluginDispatch::Handled
    }

    fn cmd_save(&self, args: &[String], ctx: &mut PluginContext<'_>) -> PluginDispatch {
        let target_uri = if let Some(raw) = args.first() {
            match Uri::parse(raw) {
                Ok(uri) => uri,
                Err(_) => match Uri::file(raw) {
                    Ok(uri) => uri,
                    Err(err) => {
                        let msg = err.to_string();
                        self.lock_state()
                            .push_notice(ErrorCode::InvalidRequest, msg.clone(), None);
                        ctx.set_status_message(Some(msg));
                        return PluginDispatch::Handled;
                    }
                },
            }
        } else if let Some(buf) = ctx.active_buffer() {
            buf.uri().clone()
        } else {
            return PluginDispatch::Handled;
        };

        if !target_uri.is_file() {
            let msg = if target_uri.is_mem() {
                "E32: No file name (use :w <path>)".to_owned()
            } else {
                format!("Cannot save non-file buffer {target_uri}")
            };
            self.lock_state().push_notice(
                ErrorCode::InvalidRequest,
                msg.clone(),
                Some(target_uri),
            );
            ctx.set_status_message(Some(msg));
            return PluginDispatch::Handled;
        }

        let Some(content) = buffer_text_for_uri(ctx, &target_uri) else {
            let msg = format!("Buffer not open for {target_uri}");
            self.lock_state()
                .push_notice(ErrorCode::NotFound, msg.clone(), Some(target_uri));
            ctx.set_status_message(Some(msg));
            return PluginDispatch::Handled;
        };
        let expected_base = buffer_base_for_uri(ctx, &target_uri);

        let req_id = ctx.send_system_request(SystemRequest::WriteCas {
            uri: target_uri.clone(),
            expected_base,
            content,
        });
        self.lock_state()
            .pending_requests
            .insert(req_id, PendingRequest::Save { uri: target_uri });
        PluginDispatch::Handled
    }

    fn cmd_report_error(&self, args: &[String], ctx: &mut PluginContext<'_>) -> PluginDispatch {
        let code = args
            .first()
            .map_or(ErrorCode::IoError, |raw| parse_error_code(raw));
        let Some(message) = args.get(1).cloned().filter(|m| !m.is_empty()) else {
            return PluginDispatch::Handled;
        };
        let uri = args
            .get(2)
            .filter(|raw| !raw.is_empty())
            .and_then(|raw| Uri::parse(raw).ok());

        self.lock_state()
            .push_notice(code, message.clone(), uri);
        ctx.set_status_message(Some(message));
        PluginDispatch::Handled
    }

    fn cmd_diff(&self, args: &[String], ctx: &mut PluginContext<'_>) -> PluginDispatch {
        let Some(target_uri) = self.resolve_target_uri(args.first(), ctx) else {
            return PluginDispatch::Handled;
        };
        let local_text = buffer_text_for_uri(ctx, &target_uri);

        let mut need_read = false;
        {
            let mut guard = self.lock_state();
            if let Some(active) = guard.active_conflict.as_mut()
                && active.uri == target_uri
            {
                if let Some(text) = local_text {
                    active.local_text = text;
                }
                if let Some(remote) = active.remote_text.as_deref() {
                    active.diff = compute_line_diff(&active.local_text, remote);
                } else if active.exists_on_disk && !active.loading_remote {
                    active.loading_remote = true;
                    need_read = true;
                }
            } else {
                let flag_opt = guard
                    .external_changes
                    .iter()
                    .find(|f| f.uri == target_uri)
                    .cloned();
                let current_local = local_text.unwrap_or_default();
                let buf_base = buffer_base_for_uri(ctx, &target_uri);

                let (exists_on_disk, current_base, remote_text, message) = match flag_opt {
                    Some(flag) => (
                        flag.kind != ExternalChangeKind::Removed,
                        flag.remote_base,
                        flag.remote_text,
                        flag.message,
                    ),
                    None => (
                        true,
                        buf_base.clone(),
                        None,
                        "Inspecting disk changes".to_owned(),
                    ),
                };

                let diff = match remote_text.as_deref() {
                    Some(remote) => compute_line_diff(&current_local, remote),
                    None if !exists_on_disk => compute_line_diff(&current_local, ""),
                    None => DiffSummary::default(),
                };
                need_read = exists_on_disk && remote_text.is_none();

                guard.active_conflict = Some(ConflictModalState {
                    uri: target_uri.clone(),
                    source: ConflictSource::ExternalWatch,
                    exists_on_disk,
                    loading_remote: need_read,
                    message,
                    expected_base: buf_base,
                    current_base,
                    local_text: current_local,
                    remote_text,
                    diff,
                    modal_error: None,
                });
            }
        }

        if need_read {
            let req_id = ctx.send_system_request(SystemRequest::Read {
                uri: target_uri.clone(),
            });
            self.lock_state()
                .pending_requests
                .insert(req_id, PendingRequest::ConflictRemote { uri: target_uri });
        }
        PluginDispatch::Handled
    }

    fn cmd_keep_local(&self, args: &[String], ctx: &mut PluginContext<'_>) -> PluginDispatch {
        let Some(target_uri) = self.resolve_target_uri(args.first(), ctx) else {
            return PluginDispatch::Handled;
        };

        let (expected_base, local_text) = {
            let guard = self.lock_state();
            let buf_text = buffer_text_for_uri(ctx, &target_uri);
            let buf_base = buffer_base_for_uri(ctx, &target_uri);
            if let Some(active) = guard.active_conflict.as_ref().filter(|c| c.uri == target_uri) {
                let expected = if active.exists_on_disk {
                    active.current_base.clone()
                } else {
                    None
                };
                (expected, buf_text.unwrap_or_else(|| active.local_text.clone()))
            } else if let Some(flag) = guard.external_changes.iter().find(|f| f.uri == target_uri) {
                let expected = if flag.kind == ExternalChangeKind::Removed {
                    None
                } else {
                    flag.remote_base.clone().or(buf_base)
                };
                (expected, buf_text.unwrap_or_default())
            } else {
                (buf_base, buf_text.unwrap_or_default())
            }
        };

        let req_id = ctx.send_system_request(SystemRequest::WriteCas {
            uri: target_uri.clone(),
            expected_base,
            content: local_text,
        });
        self.lock_state()
            .pending_requests
            .insert(req_id, PendingRequest::KeepLocal { uri: target_uri });
        PluginDispatch::Handled
    }

    fn cmd_adopt_remote(&self, args: &[String], ctx: &mut PluginContext<'_>) -> PluginDispatch {
        let Some(target_uri) = self.resolve_target_uri(args.first(), ctx) else {
            return PluginDispatch::Handled;
        };

        let cached = {
            let guard = self.lock_state();
            if let Some(active) = guard.active_conflict.as_ref().filter(|c| c.uri == target_uri) {
                if !active.exists_on_disk {
                    None
                } else {
                    active
                        .remote_text
                        .as_ref()
                        .map(|text| (text.clone(), active.current_base.clone()))
                }
            } else {
                guard
                    .external_changes
                    .iter()
                    .find(|f| f.uri == target_uri && f.kind != ExternalChangeKind::Removed)
                    .and_then(|f| {
                        f.remote_text
                            .as_ref()
                            .map(|text| (text.clone(), f.remote_base.clone()))
                    })
            }
        };

        if let Some((remote_text, remote_base)) = cached {
            self.apply_adopt_remote(&target_uri, remote_text, remote_base, ctx);
        } else {
            let req_id = ctx.send_system_request(SystemRequest::Read {
                uri: target_uri.clone(),
            });
            self.lock_state()
                .pending_requests
                .insert(req_id, PendingRequest::AdoptRemote { uri: target_uri });
        }
        PluginDispatch::Handled
    }

    fn cmd_save_as(&self, args: &[String], ctx: &mut PluginContext<'_>) -> PluginDispatch {
        let (source_arg, dest_raw) = match (args.first(), args.get(1)) {
            (Some(src), Some(dst)) => (Some(src), dst),
            (Some(dst), None) => (None, dst),
            _ => return PluginDispatch::Handled,
        };

        let Some(source_uri) = self.resolve_target_uri(source_arg, ctx) else {
            return PluginDispatch::Handled;
        };

        let dest_uri = match resolve_path_to_uri(dest_raw, Some(&source_uri), None) {
            Ok(uri) if uri.is_file() => uri,
            Ok(_) => {
                let mut guard = self.lock_state();
                let msg = "Save As requires a file:// destination URI".to_owned();
                if let Some(active) = guard
                    .active_conflict
                    .as_mut()
                    .filter(|c| c.uri == source_uri)
                {
                    active.modal_error = Some(msg.clone());
                }
                guard.push_notice(ErrorCode::InvalidRequest, msg, Some(source_uri));
                return PluginDispatch::Handled;
            }
            Err(err) => {
                let mut guard = self.lock_state();
                if let Some(active) = guard
                    .active_conflict
                    .as_mut()
                    .filter(|c| c.uri == source_uri)
                {
                    active.modal_error = Some(err.clone());
                }
                guard.push_notice(ErrorCode::InvalidRequest, err, Some(source_uri));
                return PluginDispatch::Handled;
            }
        };

        let content = buffer_text_for_uri(ctx, &source_uri).unwrap_or_else(|| {
            let guard = self.lock_state();
            guard
                .active_conflict
                .as_ref()
                .filter(|c| c.uri == source_uri)
                .map(|c| c.local_text.clone())
                .unwrap_or_default()
        });

        {
            let mut guard = self.lock_state();
            if let Some(active) = guard
                .active_conflict
                .as_mut()
                .filter(|c| c.uri == source_uri)
            {
                active.modal_error = None;
            }
        }

        let req_id = ctx.send_system_request(SystemRequest::WriteCas {
            uri: dest_uri.clone(),
            expected_base: None,
            content: content.clone(),
        });
        self.lock_state().pending_requests.insert(
            req_id,
            PendingRequest::SaveAs {
                source_uri,
                target_uri: dest_uri,
                content,
            },
        );
        PluginDispatch::Handled
    }

    fn apply_adopt_remote(
        &self,
        uri: &Uri,
        remote_text: String,
        remote_base: Option<BaseRevision>,
        ctx: &mut PluginContext<'_>,
    ) {
        if let Some((buf_id, len_bytes)) = buffer_id_and_len_for_uri(ctx, uri) {
            let mut builder = Transaction::builder(buf_id)
                .origin(EditOrigin::System)
                .replace(0, len_bytes, remote_text)
                .set_selections(SelectionSet::default())
                .base_revision(remote_base)
                .mark_dirty(false)
                .record_undo(false);
            if let Some(view) = ctx.active_view()
                && view.buffer_id == buf_id
            {
                builder = builder.target_view(view.id);
            }
            ctx.queue_transaction(builder.build());
        }

        let mut guard = self.lock_state();
        if guard
            .active_conflict
            .as_ref()
            .is_some_and(|c| &c.uri == uri)
        {
            guard.active_conflict = None;
        }
        guard.clear_external_for(uri);
        guard.queue_wal_clear(uri.clone());
        ctx.set_status_message(Some(format!("Adopted disk version for {uri}")));
    }

    fn handle_write_cas_conflict(&self, info: &ConflictInfo, ctx: &mut PluginContext<'_>) {
        let local_text = buffer_text_for_uri(ctx, &info.uri).unwrap_or_else(|| {
            let guard = self.lock_state();
            guard
                .active_conflict
                .as_ref()
                .filter(|c| c.uri == info.uri)
                .map(|c| c.local_text.clone())
                .unwrap_or_default()
        });

        let diff = if info.exists {
            DiffSummary::default()
        } else {
            compute_line_diff(&local_text, "")
        };

        {
            let mut guard = self.lock_state();
            guard.active_conflict = Some(ConflictModalState {
                uri: info.uri.clone(),
                source: ConflictSource::WriteCas,
                exists_on_disk: info.exists,
                loading_remote: info.exists,
                message: info.message.clone(),
                expected_base: info.expected_base.clone(),
                current_base: info.current_base.clone(),
                local_text,
                remote_text: None,
                diff,
                modal_error: None,
            });
        }

        if info.exists {
            let req_id = ctx.send_system_request(SystemRequest::Read {
                uri: info.uri.clone(),
            });
            self.lock_state().pending_requests.insert(
                req_id,
                PendingRequest::ConflictRemote {
                    uri: info.uri.clone(),
                },
            );
        }
    }

    fn handle_watch_event(&self, event: &WatchEvent, ctx: &mut PluginContext<'_>) {
        match event {
            WatchEvent::Created { uri, metadata } | WatchEvent::Modified { uri, metadata } => {
                if !uri.is_file() {
                    return;
                }
                if metadata.as_ref().is_some_and(|m| m.is_dir) {
                    return;
                }
                let Some(buf_id) = ctx.workspace().buffer_id_for_uri(uri) else {
                    return;
                };
                let Some(buf) = ctx.workspace().buffer(buf_id) else {
                    return;
                };

                let remote_base = metadata.as_ref().and_then(|m| m.base_revision.clone());
                if let Some(ref rev) = remote_base
                    && buf.base_revision() == Some(rev)
                {
                    let mut guard = self.lock_state();
                    guard.clear_external_for(uri);
                    return;
                }

                if !buf.is_dirty() {
                    let req_id = ctx.send_system_request(SystemRequest::Read { uri: uri.clone() });
                    self.lock_state()
                        .pending_requests
                        .insert(req_id, PendingRequest::WatchCleanReload { uri: uri.clone() });
                    return;
                }

                let mut guard = self.lock_state();
                guard.upsert_external(ExternalChangeFlag {
                    uri: uri.clone(),
                    kind: ExternalChangeKind::Modified,
                    remote_base,
                    remote_text: None,
                    message: format!("External modification detected on disk for {uri}"),
                });
            }
            WatchEvent::Removed { uri } => {
                if !uri.is_file() || ctx.workspace().buffer_id_for_uri(uri).is_none() {
                    return;
                }
                let mut guard = self.lock_state();
                guard.upsert_external(ExternalChangeFlag {
                    uri: uri.clone(),
                    kind: ExternalChangeKind::Removed,
                    remote_base: None,
                    remote_text: None,
                    message: format!("File was removed on disk: {uri}"),
                });
            }
        }
    }

    fn handle_protocol_error(
        &self,
        pending: Option<PendingRequest>,
        err: &ProtocolError,
        ctx: &mut PluginContext<'_>,
    ) {
        let (uri, modal_err) = match pending {
            Some(PendingRequest::SaveAs {
                source_uri,
                target_uri,
                ..
            }) => (
                Some(target_uri.clone()),
                Some((
                    source_uri,
                    format!("Save As failed for {target_uri}: {}", err.message),
                )),
            ),
            Some(PendingRequest::OpenFile { uri, .. })
            | Some(PendingRequest::Save { uri }) => (Some(uri), None),
            Some(
                PendingRequest::ConflictRemote { uri }
                | PendingRequest::KeepLocal { uri }
                | PendingRequest::AdoptRemote { uri },
            ) => (Some(uri.clone()), Some((uri, err.message.clone()))),
            Some(PendingRequest::WatchCleanReload { uri }) => (Some(uri), None),
            None => (None, None),
        };

        let mut guard = self.lock_state();
        if let Some((conflict_uri, msg)) = modal_err
            && let Some(active) = guard.active_conflict.as_mut()
            && active.uri == conflict_uri
        {
            active.loading_remote = false;
            active.modal_error = Some(msg);
        }

        if matches!(
            err.code,
            ErrorCode::BinaryFile | ErrorCode::FileTooLarge | ErrorCode::PathOutsideRoot
        ) || uri.is_some()
        {
            guard.push_notice(err.code, err.message.clone(), uri);
            ctx.set_status_message(Some(err.message.clone()));
        }
    }
}

impl Plugin for ConflictPlugin {
    fn id(&self) -> &'static str {
        "conflict"
    }

    fn commands(&self) -> Vec<CommandDescriptor> {
        vec![
            CommandDescriptor {
                id: "conflict.save".to_owned(),
                title: "Save Active Buffer (CAS)".to_owned(),
                category: "File".to_owned(),
            },
            CommandDescriptor {
                id: "conflict.diff".to_owned(),
                title: "Diff Active Conflict".to_owned(),
                category: "Conflict".to_owned(),
            },
            CommandDescriptor {
                id: "conflict.keep_local".to_owned(),
                title: "Keep Local Version".to_owned(),
                category: "Conflict".to_owned(),
            },
            CommandDescriptor {
                id: "conflict.adopt_remote".to_owned(),
                title: "Adopt Remote Version".to_owned(),
                category: "Conflict".to_owned(),
            },
        ]
    }

    fn handle_command(
        &mut self,
        name: &str,
        args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match name {
            "conflict.open_file" => self.cmd_open_file(args, ctx),
            "conflict.save" => self.cmd_save(args, ctx),
            "conflict.report_error" => self.cmd_report_error(args, ctx),
            "conflict.diff" => self.cmd_diff(args, ctx),
            "conflict.keep_local" => self.cmd_keep_local(args, ctx),
            "conflict.adopt_remote" => self.cmd_adopt_remote(args, ctx),
            "conflict.save_as" => self.cmd_save_as(args, ctx),
            "conflict.dismiss" => {
                self.lock_state().active_conflict = None;
                PluginDispatch::Handled
            }
            "conflict.dismiss_external" => {
                if let Some(uri) = self.resolve_target_uri(args.first(), ctx) {
                    self.lock_state().clear_external_for(&uri);
                } else {
                    self.lock_state().external_changes.clear();
                }
                PluginDispatch::Handled
            }
            "conflict.dismiss_notice" => {
                let mut guard = self.lock_state();
                if let Some(id_str) = args.first()
                    && let Ok(id) = id_str.parse::<u64>()
                {
                    guard.notices.retain(|n| n.id != id);
                } else {
                    guard.notices.clear();
                }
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
        let pending = id.and_then(|req_id| self.lock_state().pending_requests.remove(req_id));

        match response {
            SystemResponse::Read {
                uri,
                content,
                base_revision,
                ..
            } => match pending {
                Some(PendingRequest::OpenFile { language_id, .. }) => {
                    if let Some((buf_id, len_bytes)) = buffer_id_and_len_for_uri(ctx, uri) {
                        let is_dirty = ctx
                            .workspace()
                            .buffer(buf_id)
                            .is_some_and(slimvim_core::Buffer::is_dirty);
                        if !is_dirty {
                            let tx = Transaction::builder(buf_id)
                                .origin(EditOrigin::System)
                                .replace(0, len_bytes, content.clone())
                                .base_revision(Some(base_revision.clone()))
                                .mark_dirty(false)
                                .record_undo(false)
                                .build();
                            ctx.queue_transaction(tx);
                        }
                    }
                    ctx.queue_view_action(ViewAction::Open {
                        uri: uri.clone(),
                        text: content.clone(),
                        base_revision: Some(base_revision.clone()),
                        language_id,
                    });
                    let mut guard = self.lock_state();
                    guard.clear_external_for(uri);
                }
                Some(PendingRequest::ConflictRemote { .. }) => {
                    let live_local = buffer_text_for_uri(ctx, uri);
                    let mut guard = self.lock_state();
                    if let Some(active) = guard.active_conflict.as_mut()
                        && &active.uri == uri
                    {
                        if let Some(local) = live_local {
                            active.local_text = local;
                        }
                        active.loading_remote = false;
                        active.exists_on_disk = true;
                        active.current_base = Some(base_revision.clone());
                        active.remote_text = Some(content.clone());
                        active.diff = compute_line_diff(&active.local_text, content);
                    }
                    if let Some(flag) = guard
                        .external_changes
                        .iter_mut()
                        .find(|f| &f.uri == uri)
                    {
                        flag.remote_base = Some(base_revision.clone());
                        flag.remote_text = Some(content.clone());
                    }
                }
                Some(PendingRequest::WatchCleanReload { .. }) => {
                    let is_dirty = ctx
                        .workspace()
                        .buffer_id_for_uri(uri)
                        .and_then(|id| ctx.workspace().buffer(id))
                        .is_some_and(slimvim_core::Buffer::is_dirty);

                    if is_dirty {
                        let mut guard = self.lock_state();
                        guard.upsert_external(ExternalChangeFlag {
                            uri: uri.clone(),
                            kind: ExternalChangeKind::Modified,
                            remote_base: Some(base_revision.clone()),
                            remote_text: Some(content.clone()),
                            message: format!("External modification detected on disk for {uri}"),
                        });
                    } else if let Some((buf_id, len_bytes)) = buffer_id_and_len_for_uri(ctx, uri) {
                        let mut builder = Transaction::builder(buf_id)
                            .origin(EditOrigin::System)
                            .replace(0, len_bytes, content.clone())
                            .set_selections(SelectionSet::default())
                            .base_revision(Some(base_revision.clone()))
                            .mark_dirty(false)
                            .record_undo(false);
                        if let Some(view) = ctx.active_view()
                            && view.buffer_id == buf_id
                        {
                            builder = builder.target_view(view.id);
                        }
                        ctx.queue_transaction(builder.build());
                        let mut guard = self.lock_state();
                        guard.clear_external_for(uri);
                        guard.queue_wal_clear(uri.clone());
                        ctx.set_status_message(Some(format!("Reloaded {uri} from disk")));
                    }
                }
                Some(PendingRequest::AdoptRemote { .. }) => {
                    self.apply_adopt_remote(uri, content.clone(), Some(base_revision.clone()), ctx);
                }
                _ => {}
            },
            SystemResponse::WriteCasOk {
                uri, base_revision, ..
            } => match pending {
                Some(PendingRequest::SaveAs {
                    source_uri,
                    content,
                    ..
                }) => {
                    if let Some((buf_id, len_bytes)) = buffer_id_and_len_for_uri(ctx, uri) {
                        let tx = Transaction::builder(buf_id)
                            .origin(EditOrigin::System)
                            .replace(0, len_bytes, content.clone())
                            .base_revision(Some(base_revision.clone()))
                            .mark_dirty(false)
                            .record_undo(false)
                            .build();
                        ctx.queue_transaction(tx);
                    }
                    ctx.queue_view_action(ViewAction::Open {
                        uri: uri.clone(),
                        text: content,
                        base_revision: Some(base_revision.clone()),
                        language_id: infer_language_id(uri.path()).map(str::to_owned),
                    });
                    if source_uri != *uri
                        && let Some((src_id, _)) = buffer_id_and_len_for_uri(ctx, &source_uri)
                    {
                        let clear_src_tx = Transaction::builder(src_id)
                            .origin(EditOrigin::System)
                            .mark_dirty(false)
                            .record_undo(false)
                            .build();
                        ctx.queue_transaction(clear_src_tx);
                    }
                    let mut guard = self.lock_state();
                    if guard
                        .active_conflict
                        .as_ref()
                        .is_some_and(|c| c.uri == source_uri || c.uri == *uri)
                    {
                        guard.active_conflict = None;
                    }
                    guard.clear_external_for(&source_uri);
                    guard.clear_external_for(uri);
                    guard.queue_wal_clear(source_uri);
                    guard.queue_wal_clear(uri.clone());
                    ctx.set_status_message(Some(format!("Saved copy to {uri}")));
                }
                _ => {
                    if let Some((buf_id, _)) = buffer_id_and_len_for_uri(ctx, uri) {
                        let tx = Transaction::builder(buf_id)
                            .origin(EditOrigin::System)
                            .base_revision(Some(base_revision.clone()))
                            .mark_dirty(false)
                            .record_undo(false)
                            .build();
                        ctx.queue_transaction(tx);
                    }
                    let mut guard = self.lock_state();
                    if guard
                        .active_conflict
                        .as_ref()
                        .is_some_and(|c| &c.uri == uri)
                    {
                        guard.active_conflict = None;
                    }
                    guard.clear_external_for(uri);
                    guard.queue_wal_clear(uri.clone());
                    ctx.set_status_message(Some(format!("Saved {uri}")));
                }
            },
            SystemResponse::WriteCasConflict(info) => match pending {
                Some(PendingRequest::SaveAs { source_uri, .. }) => {
                    let mut guard = self.lock_state();
                    if let Some(active) = guard.active_conflict.as_mut()
                        && active.uri == source_uri
                    {
                        active.modal_error = Some(format!(
                            "Cannot save as {}: {}",
                            info.uri, info.message
                        ));
                    }
                    guard.push_notice(
                        ErrorCode::Conflict,
                        format!("Save As conflict for {}: {}", info.uri, info.message),
                        Some(info.uri.clone()),
                    );
                }
                _ => {
                    self.handle_write_cas_conflict(info, ctx);
                }
            },
            SystemResponse::WatchEvent(event) => {
                self.handle_watch_event(event, ctx);
            }
            SystemResponse::Error(err) => {
                self.handle_protocol_error(pending, err, ctx);
            }
            _ => {}
        }
    }
}

fn buffer_id_and_len_for_uri(ctx: &PluginContext<'_>, uri: &Uri) -> Option<(BufferId, usize)> {
    let id = ctx.workspace().buffer_id_for_uri(uri)?;
    let len = ctx.workspace().buffer(id)?.len_bytes();
    Some((id, len))
}

fn buffer_text_for_uri(ctx: &PluginContext<'_>, uri: &Uri) -> Option<String> {
    let id = ctx.workspace().buffer_id_for_uri(uri)?;
    ctx.workspace().buffer(id).map(slimvim_core::Buffer::text)
}

fn buffer_base_for_uri(ctx: &PluginContext<'_>, uri: &Uri) -> Option<BaseRevision> {
    let id = ctx.workspace().buffer_id_for_uri(uri)?;
    ctx.workspace()
        .buffer(id)
        .and_then(|b| b.base_revision().cloned())
}

const fn notice_title(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::BinaryFile => "Binary file cannot be opened",
        ErrorCode::FileTooLarge => "File exceeds size limit",
        ErrorCode::PathOutsideRoot => "Path outside workspace root",
        ErrorCode::Conflict => "Save conflict",
        ErrorCode::NotFound => "File not found",
        ErrorCode::PermissionDenied => "Permission denied",
        ErrorCode::InvalidRequest => "Invalid file request",
        ErrorCode::Canceled => "Request canceled",
        ErrorCode::IoError => "Filesystem I/O error",
        ErrorCode::Internal => "Internal daemon error",
    }
}

fn parse_error_code(raw: &str) -> ErrorCode {
    match raw {
        "invalid_request" => ErrorCode::InvalidRequest,
        "not_found" => ErrorCode::NotFound,
        "permission_denied" => ErrorCode::PermissionDenied,
        "conflict" => ErrorCode::Conflict,
        "path_outside_root" => ErrorCode::PathOutsideRoot,
        "binary_file" => ErrorCode::BinaryFile,
        "file_too_large" => ErrorCode::FileTooLarge,
        "canceled" => ErrorCode::Canceled,
        "internal" => ErrorCode::Internal,
        _ => ErrorCode::IoError,
    }
}

pub(crate) fn split_lines_lossless(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    if text.ends_with('\n') {
        lines.pop();
    }
    lines
}

/// Compute a panic-free line-level diff between `local_text` and `remote_text`.
#[must_use]
pub fn compute_line_diff(local_text: &str, remote_text: &str) -> DiffSummary {
    let local_lines = split_lines_lossless(local_text);
    let remote_lines = split_lines_lossless(remote_text);
    let n = local_lines.len();
    let m = remote_lines.len();

    let mut summary = DiffSummary::default();

    // Trim shared prefix and suffix first to shrink DP table and speed up common edits.
    let mut prefix = 0usize;
    while prefix < n
        && prefix < m
        && local_lines.get(prefix) == remote_lines.get(prefix)
    {
        if let Some(line) = local_lines.get(prefix) {
            summary.unchanged_lines = summary.unchanged_lines.saturating_add(1);
            summary.lines.push(DiffLine {
                kind: DiffLineKind::Context,
                local_line: Some(prefix.saturating_add(1)),
                remote_line: Some(prefix.saturating_add(1)),
                text: (*line).to_owned(),
            });
        }
        prefix = prefix.saturating_add(1);
    }

    let mut suffix = 0usize;
    while suffix < n.saturating_sub(prefix)
        && suffix < m.saturating_sub(prefix)
        && local_lines.get(n.saturating_sub(1).saturating_sub(suffix))
            == remote_lines.get(m.saturating_sub(1).saturating_sub(suffix))
    {
        suffix = suffix.saturating_add(1);
    }

    let mid_n = n.saturating_sub(prefix).saturating_sub(suffix);
    let mid_m = m.saturating_sub(prefix).saturating_sub(suffix);

    if mid_n.saturating_mul(mid_m) > MAX_DIFF_CELLS {
        for idx in 0..mid_n {
            let l_idx = prefix.saturating_add(idx);
            if let Some(line) = local_lines.get(l_idx) {
                summary.local_only_lines = summary.local_only_lines.saturating_add(1);
                summary.lines.push(DiffLine {
                    kind: DiffLineKind::LocalOnly,
                    local_line: Some(l_idx.saturating_add(1)),
                    remote_line: None,
                    text: (*line).to_owned(),
                });
            }
        }
        for idx in 0..mid_m {
            let r_idx = prefix.saturating_add(idx);
            if let Some(line) = remote_lines.get(r_idx) {
                summary.remote_only_lines = summary.remote_only_lines.saturating_add(1);
                summary.lines.push(DiffLine {
                    kind: DiffLineKind::RemoteOnly,
                    local_line: None,
                    remote_line: Some(r_idx.saturating_add(1)),
                    text: (*line).to_owned(),
                });
            }
        }
    } else if mid_n > 0 || mid_m > 0 {
        let cols = mid_m.saturating_add(1);
        let mut dp = vec![0usize; mid_n.saturating_add(1).saturating_mul(cols)];

        for i in (0..mid_n).rev() {
            for j in (0..mid_m).rev() {
                let l_line = local_lines.get(prefix.saturating_add(i));
                let r_line = remote_lines.get(prefix.saturating_add(j));
                let val = if l_line == r_line {
                    dp.get(i.saturating_add(1).saturating_mul(cols).saturating_add(j + 1))
                        .copied()
                        .unwrap_or(0)
                        .saturating_add(1)
                } else {
                    let down = dp
                        .get(i.saturating_add(1).saturating_mul(cols).saturating_add(j))
                        .copied()
                        .unwrap_or(0);
                    let right = dp
                        .get(i.saturating_mul(cols).saturating_add(j + 1))
                        .copied()
                        .unwrap_or(0);
                    down.max(right)
                };
                if let Some(slot) = dp.get_mut(i.saturating_mul(cols).saturating_add(j)) {
                    *slot = val;
                }
            }
        }

        let mut i = 0usize;
        let mut j = 0usize;
        while i < mid_n || j < mid_m {
            let l_idx = prefix.saturating_add(i);
            let r_idx = prefix.saturating_add(j);
            if i < mid_n
                && j < mid_m
                && local_lines.get(l_idx) == remote_lines.get(r_idx)
            {
                if let Some(line) = local_lines.get(l_idx) {
                    summary.unchanged_lines = summary.unchanged_lines.saturating_add(1);
                    summary.lines.push(DiffLine {
                        kind: DiffLineKind::Context,
                        local_line: Some(l_idx.saturating_add(1)),
                        remote_line: Some(r_idx.saturating_add(1)),
                        text: (*line).to_owned(),
                    });
                }
                i = i.saturating_add(1);
                j = j.saturating_add(1);
            } else {
                let down = if i < mid_n {
                    dp.get(i.saturating_add(1).saturating_mul(cols).saturating_add(j))
                        .copied()
                        .unwrap_or(0)
                } else {
                    0
                };
                let right = if j < mid_m {
                    dp.get(i.saturating_mul(cols).saturating_add(j.saturating_add(1)))
                        .copied()
                        .unwrap_or(0)
                } else {
                    0
                };
                if i < mid_n && (j >= mid_m || down >= right) {
                    if let Some(line) = local_lines.get(l_idx) {
                        summary.local_only_lines = summary.local_only_lines.saturating_add(1);
                        summary.lines.push(DiffLine {
                            kind: DiffLineKind::LocalOnly,
                            local_line: Some(l_idx.saturating_add(1)),
                            remote_line: None,
                            text: (*line).to_owned(),
                        });
                    }
                    i = i.saturating_add(1);
                } else if j < mid_m {
                    if let Some(line) = remote_lines.get(r_idx) {
                        summary.remote_only_lines = summary.remote_only_lines.saturating_add(1);
                        summary.lines.push(DiffLine {
                            kind: DiffLineKind::RemoteOnly,
                            local_line: None,
                            remote_line: Some(r_idx.saturating_add(1)),
                            text: (*line).to_owned(),
                        });
                    }
                    j = j.saturating_add(1);
                }
            }
        }
    }

    let suffix_local_start = n.saturating_sub(suffix);
    let suffix_remote_start = m.saturating_sub(suffix);
    for idx in 0..suffix {
        let l_idx = suffix_local_start.saturating_add(idx);
        let r_idx = suffix_remote_start.saturating_add(idx);
        if let Some(line) = local_lines.get(l_idx) {
            summary.unchanged_lines = summary.unchanged_lines.saturating_add(1);
            summary.lines.push(DiffLine {
                kind: DiffLineKind::Context,
                local_line: Some(l_idx.saturating_add(1)),
                remote_line: Some(r_idx.saturating_add(1)),
                text: (*line).to_owned(),
            });
        }
    }

    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HostBootstrap;
    use slimvim_core::{EditIntent, SelectionSet, Transaction, Workspace};
    use slimvim_protocol::{FileMetadata, SystemResponseEnvelope};

    fn make_host_with_file(
        uri_str: &str,
        text: &str,
        rev: BaseRevision,
    ) -> (HostBootstrap, ConflictHandle) {
        let mut ws = Workspace::new();
        let uri = Uri::parse(uri_str).unwrap_or_else(|e| panic!("uri: {e}"));
        ws.open_buffer(uri, text, Some(rev), None)
            .unwrap_or_else(|e| panic!("open: {e}"));
        let mut host = HostBootstrap::new(ws);
        let plugin = ConflictPlugin::new();
        let handle = plugin.handle();
        host.register_plugin(Box::new(plugin), 0)
            .unwrap_or_else(|e| panic!("register: {e}"));
        (host, handle)
    }

    fn dirty_buffer(host: &mut HostBootstrap, uri_str: &str, new_text: &str) {
        let uri = Uri::parse(uri_str).unwrap_or_else(|e| panic!("uri: {e}"));
        let buf_id = host
            .workspace()
            .buffer_id_for_uri(&uri)
            .unwrap_or_else(|| panic!("missing buffer"));
        let len = host
            .workspace()
            .buffer(buf_id)
            .map_or(0, slimvim_core::Buffer::len_bytes);
        let tx = Transaction::builder(buf_id)
            .replace(0, len, new_text)
            .set_selections(SelectionSet::default())
            .mark_dirty(true)
            .build();
        host.workspace_mut()
            .apply_transaction(tx)
            .unwrap_or_else(|e| panic!("tx: {e}"));
    }

    #[test]
    fn write_cas_conflict_fetches_remote_and_computes_line_diff() {
        let uri_str = "file:///ws/note.txt";
        let rev0 = BaseRevision::new(6, "sha0");
        let rev1 = BaseRevision::new(12, "sha1");
        let (mut host, handle) = make_host_with_file(uri_str, "line1\nline2\n", rev0.clone());
        dirty_buffer(&mut host, uri_str, "line1\nlocal edit\n");

        let uri = Uri::parse(uri_str).unwrap_or_else(|e| panic!("uri: {e}"));
        let conflict = ConflictInfo {
            uri: uri.clone(),
            expected_base: Some(rev0),
            current_base: Some(rev1.clone()),
            exists: true,
            message: "file revision mismatch on disk".to_owned(),
        };
        host.handle_system_response(
            SystemResponseEnvelope::new(
                Some(RequestId::Number(99)),
                SystemResponse::WriteCasConflict(conflict),
            ),
            1,
        )
        .unwrap_or_else(|e| panic!("resp: {e}"));

        let snap = handle.snapshot();
        let active = snap
            .active_conflict
            .as_ref()
            .unwrap_or_else(|| panic!("expected active conflict"));
        assert!(active.loading_remote);
        assert!(active.exists_on_disk);

        let reqs = host.drain_system_requests();
        assert_eq!(reqs.len(), 1);
        let read_req = reqs.first().unwrap_or_else(|| panic!("missing req"));
        assert_eq!(read_req.request, SystemRequest::Read { uri: uri.clone() });

        let remote_text = "line1\nremote edit\n".to_owned();
        let meta = FileMetadata {
            uri: uri.clone(),
            byte_len: remote_text.len() as u64,
            modified_unix_ms: None,
            base_revision: Some(rev1.clone()),
            is_dir: false,
            readonly: false,
        };
        host.handle_system_response(
            SystemResponseEnvelope::new(
                Some(read_req.id.clone()),
                SystemResponse::Read {
                    uri,
                    content: remote_text.clone(),
                    base_revision: rev1,
                    metadata: meta,
                },
            ),
            2,
        )
        .unwrap_or_else(|e| panic!("read resp: {e}"));

        let snap = handle.snapshot();
        let active = snap
            .active_conflict
            .as_ref()
            .unwrap_or_else(|| panic!("expected active conflict"));
        assert!(!active.loading_remote);
        assert_eq!(active.remote_text.as_deref(), Some(remote_text.as_str()));
        assert_eq!(active.diff.unchanged_lines, 1);
        assert_eq!(active.diff.local_only_lines, 1);
        assert_eq!(active.diff.remote_only_lines, 1);
    }

    #[test]
    fn write_cas_conflict_deleted_on_disk_skips_read_and_keep_local_uses_none_base() {
        let uri_str = "file:///ws/deleted.txt";
        let rev0 = BaseRevision::new(5, "sha0");
        let (mut host, handle) = make_host_with_file(uri_str, "hello", rev0.clone());
        dirty_buffer(&mut host, uri_str, "local unsaved");

        let uri = Uri::parse(uri_str).unwrap_or_else(|e| panic!("uri: {e}"));
        host.handle_system_response(
            SystemResponseEnvelope::new(
                None,
                SystemResponse::WriteCasConflict(ConflictInfo {
                    uri: uri.clone(),
                    expected_base: Some(rev0),
                    current_base: None,
                    exists: false,
                    message: "file does not exist on disk".to_owned(),
                }),
            ),
            1,
        )
        .unwrap_or_else(|e| panic!("resp: {e}"));

        assert!(host.drain_system_requests().is_empty());
        let snap = handle.snapshot();
        let active = snap
            .active_conflict
            .as_ref()
            .unwrap_or_else(|| panic!("expected conflict"));
        assert!(!active.exists_on_disk);
        assert!(!active.loading_remote);

        host.dispatch_command("conflict.keep_local", &[], 2)
            .unwrap_or_else(|e| panic!("cmd: {e}"));
        let reqs = host.drain_system_requests();
        assert_eq!(reqs.len(), 1);
        let write_req = reqs.first().unwrap_or_else(|| panic!("req"));
        assert_eq!(
            write_req.request,
            SystemRequest::WriteCas {
                uri: uri.clone(),
                expected_base: None,
                content: "local unsaved".to_owned(),
            }
        );

        let rev2 = BaseRevision::new(13, "sha2");
        host.handle_system_response(
            SystemResponseEnvelope::new(
                Some(write_req.id.clone()),
                SystemResponse::WriteCasOk {
                    uri: uri.clone(),
                    base_revision: rev2.clone(),
                    metadata: FileMetadata {
                        uri: uri.clone(),
                        byte_len: 13,
                        modified_unix_ms: None,
                        base_revision: Some(rev2.clone()),
                        is_dir: false,
                        readonly: false,
                    },
                },
            ),
            3,
        )
        .unwrap_or_else(|e| panic!("write ok: {e}"));

        assert!(handle.snapshot().active_conflict.is_none());
        let buf_id = host
            .workspace()
            .buffer_id_for_uri(&uri)
            .unwrap_or_else(|| panic!("buf"));
        let buf = host
            .workspace()
            .buffer(buf_id)
            .unwrap_or_else(|| panic!("buf"));
        assert!(!buf.is_dirty());
        assert_eq!(buf.base_revision(), Some(&rev2));
        assert_eq!(handle.take_wal_clear_uris(), vec![uri]);
    }

    #[test]
    fn keep_local_reenters_conflict_if_disk_changed_again_in_between() {
        let uri_str = "file:///ws/race.txt";
        let rev0 = BaseRevision::new(1, "sha0");
        let rev1 = BaseRevision::new(1, "sha1");
        let rev2 = BaseRevision::new(1, "sha2");
        let (mut host, handle) = make_host_with_file(uri_str, "a", rev0.clone());
        dirty_buffer(&mut host, uri_str, "local");
        let uri = Uri::parse(uri_str).unwrap_or_else(|e| panic!("uri: {e}"));

        host.handle_system_response(
            SystemResponseEnvelope::new(
                None,
                SystemResponse::WriteCasConflict(ConflictInfo {
                    uri: uri.clone(),
                    expected_base: Some(rev0),
                    current_base: Some(rev1.clone()),
                    exists: true,
                    message: "mismatch 1".to_owned(),
                }),
            ),
            1,
        )
        .unwrap_or_else(|e| panic!("conflict 1: {e}"));
        let _ = host.drain_system_requests();

        host.dispatch_command("conflict.keep_local", &[], 2)
            .unwrap_or_else(|e| panic!("keep local: {e}"));
        let write_req = host
            .drain_system_requests()
            .pop()
            .unwrap_or_else(|| panic!("write req"));

        host.handle_system_response(
            SystemResponseEnvelope::new(
                Some(write_req.id),
                SystemResponse::WriteCasConflict(ConflictInfo {
                    uri: uri.clone(),
                    expected_base: Some(rev1),
                    current_base: Some(rev2.clone()),
                    exists: true,
                    message: "mismatch 2".to_owned(),
                }),
            ),
            3,
        )
        .unwrap_or_else(|e| panic!("conflict 2: {e}"));

        let snap = handle.snapshot();
        let active = snap
            .active_conflict
            .as_ref()
            .unwrap_or_else(|| panic!("expected re-entered conflict"));
        assert_eq!(active.current_base, Some(rev2));
        assert!(active.loading_remote);
        assert_eq!(host.drain_system_requests().len(), 1);
    }

    #[test]
    fn adopt_remote_replaces_buffer_atomically_and_clears_wal() {
        let uri_str = "file:///ws/adopt.txt";
        let rev0 = BaseRevision::new(4, "sha0");
        let rev1 = BaseRevision::new(6, "sha1");
        let (mut host, handle) = make_host_with_file(uri_str, "init", rev0.clone());
        dirty_buffer(&mut host, uri_str, "dirty local");

        let uri = Uri::parse(uri_str).unwrap_or_else(|e| panic!("uri: {e}"));
        host.handle_system_response(
            SystemResponseEnvelope::new(
                None,
                SystemResponse::WriteCasConflict(ConflictInfo {
                    uri: uri.clone(),
                    expected_base: Some(rev0),
                    current_base: Some(rev1.clone()),
                    exists: true,
                    message: "mismatch".to_owned(),
                }),
            ),
            1,
        )
        .unwrap_or_else(|e| panic!("conflict: {e}"));

        let req = host
            .drain_system_requests()
            .pop()
            .unwrap_or_else(|| panic!("req"));
        host.handle_system_response(
            SystemResponseEnvelope::new(
                Some(req.id),
                SystemResponse::Read {
                    uri: uri.clone(),
                    content: "remote".to_owned(),
                    base_revision: rev1.clone(),
                    metadata: FileMetadata {
                        uri: uri.clone(),
                        byte_len: 6,
                        modified_unix_ms: None,
                        base_revision: Some(rev1.clone()),
                        is_dir: false,
                        readonly: false,
                    },
                },
            ),
            2,
        )
        .unwrap_or_else(|e| panic!("read: {e}"));

        host.dispatch_command("conflict.adopt_remote", &[], 3)
            .unwrap_or_else(|e| panic!("adopt: {e}"));

        let buf_id = host
            .workspace()
            .buffer_id_for_uri(&uri)
            .unwrap_or_else(|| panic!("buf"));
        let buf = host
            .workspace()
            .buffer(buf_id)
            .unwrap_or_else(|| panic!("buf"));
        assert_eq!(buf.text(), "remote");
        assert!(!buf.is_dirty());
        assert_eq!(buf.base_revision(), Some(&rev1));
        assert!(handle.snapshot().active_conflict.is_none());
        assert_eq!(handle.take_wal_clear_uris(), vec![uri]);
    }

    #[test]
    fn save_as_writes_new_uri_and_reanchors_buffer_and_rejects_outside_root() {
        let uri_str = "file:///ws/orig.txt";
        let rev0 = BaseRevision::new(4, "sha0");
        let rev1 = BaseRevision::new(4, "sha1");
        let (mut host, handle) = make_host_with_file(uri_str, "orig", rev0.clone());
        dirty_buffer(&mut host, uri_str, "my local copy");

        let uri = Uri::parse(uri_str).unwrap_or_else(|e| panic!("uri: {e}"));
        host.handle_system_response(
            SystemResponseEnvelope::new(
                None,
                SystemResponse::WriteCasConflict(ConflictInfo {
                    uri: uri.clone(),
                    expected_base: Some(rev0),
                    current_base: Some(rev1),
                    exists: true,
                    message: "mismatch".to_owned(),
                }),
            ),
            1,
        )
        .unwrap_or_else(|e| panic!("conflict: {e}"));
        let _ = host.drain_system_requests();

        host.dispatch_command(
            "conflict.save_as",
            &["file:///outside/evil.txt".to_owned()],
            2,
        )
        .unwrap_or_else(|e| panic!("save_as: {e}"));
        let bad_req = host
            .drain_system_requests()
            .pop()
            .unwrap_or_else(|| panic!("req"));
        host.handle_system_response(
            SystemResponseEnvelope::new(
                Some(bad_req.id),
                SystemResponse::Error(ProtocolError {
                    code: ErrorCode::PathOutsideRoot,
                    message: "path resolves outside workspace root".to_owned(),
                    retryable: false,
                }),
            ),
            3,
        )
        .unwrap_or_else(|e| panic!("err: {e}"));

        let snap = handle.snapshot();
        let active = snap
            .active_conflict
            .as_ref()
            .unwrap_or_else(|| panic!("modal kept open"));
        assert!(active.modal_error.is_some());
        assert_eq!(snap.notices.len(), 1);

        let copy_uri_str = "file:///ws/orig-copy.txt";
        let copy_uri = Uri::parse(copy_uri_str).unwrap_or_else(|e| panic!("copy uri: {e}"));
        host.dispatch_command("conflict.save_as", &[copy_uri_str.to_owned()], 4)
            .unwrap_or_else(|e| panic!("save_as: {e}"));
        let ok_req = host
            .drain_system_requests()
            .pop()
            .unwrap_or_else(|| panic!("req"));
        assert_eq!(
            ok_req.request,
            SystemRequest::WriteCas {
                uri: copy_uri.clone(),
                expected_base: None,
                content: "my local copy".to_owned(),
            }
        );

        let copy_rev = BaseRevision::new(13, "sha_copy");
        host.handle_system_response(
            SystemResponseEnvelope::new(
                Some(ok_req.id),
                SystemResponse::WriteCasOk {
                    uri: copy_uri.clone(),
                    base_revision: copy_rev.clone(),
                    metadata: FileMetadata {
                        uri: copy_uri.clone(),
                        byte_len: 13,
                        modified_unix_ms: None,
                        base_revision: Some(copy_rev.clone()),
                        is_dir: false,
                        readonly: false,
                    },
                },
            ),
            5,
        )
        .unwrap_or_else(|e| panic!("ok: {e}"));

        assert!(handle.snapshot().active_conflict.is_none());
        let active_buf_id = host
            .workspace()
            .active_view()
            .map(|v| v.buffer_id)
            .unwrap_or_else(|| panic!("active view"));
        let active_buf = host
            .workspace()
            .buffer(active_buf_id)
            .unwrap_or_else(|| panic!("buf"));
        assert_eq!(active_buf.uri(), &copy_uri);
        assert_eq!(active_buf.text(), "my local copy");
        assert!(!active_buf.is_dirty());
        assert_eq!(active_buf.base_revision(), Some(&copy_rev));
        let cleared = handle.take_wal_clear_uris();
        assert!(cleared.contains(&uri));
        assert!(cleared.contains(&copy_uri));
    }

    #[test]
    fn watch_event_skips_matching_hash_reloads_clean_and_flags_dirty_or_removed() {
        let uri_str = "file:///ws/watched.txt";
        let rev0 = BaseRevision::new(5, "sha0");
        let rev1 = BaseRevision::new(7, "sha1");
        let (mut host, handle) = make_host_with_file(uri_str, "clean", rev0.clone());
        let uri = Uri::parse(uri_str).unwrap_or_else(|e| panic!("uri: {e}"));

        host.handle_system_response(
            SystemResponseEnvelope::new(
                None,
                SystemResponse::WatchEvent(WatchEvent::Modified {
                    uri: uri.clone(),
                    metadata: Some(FileMetadata {
                        uri: uri.clone(),
                        byte_len: 5,
                        modified_unix_ms: None,
                        base_revision: Some(rev0),
                        is_dir: false,
                        readonly: false,
                    }),
                }),
            ),
            1,
        )
        .unwrap_or_else(|e| panic!("watch: {e}"));
        assert!(host.drain_system_requests().is_empty());
        assert!(handle.snapshot().external_changes.is_empty());

        host.handle_system_response(
            SystemResponseEnvelope::new(
                None,
                SystemResponse::WatchEvent(WatchEvent::Modified {
                    uri: uri.clone(),
                    metadata: Some(FileMetadata {
                        uri: uri.clone(),
                        byte_len: 7,
                        modified_unix_ms: None,
                        base_revision: Some(rev1.clone()),
                        is_dir: false,
                        readonly: false,
                    }),
                }),
            ),
            2,
        )
        .unwrap_or_else(|e| panic!("watch: {e}"));
        let req = host
            .drain_system_requests()
            .pop()
            .unwrap_or_else(|| panic!("read req"));
        host.handle_system_response(
            SystemResponseEnvelope::new(
                Some(req.id),
                SystemResponse::Read {
                    uri: uri.clone(),
                    content: "updated".to_owned(),
                    base_revision: rev1.clone(),
                    metadata: FileMetadata {
                        uri: uri.clone(),
                        byte_len: 7,
                        modified_unix_ms: None,
                        base_revision: Some(rev1.clone()),
                        is_dir: false,
                        readonly: false,
                    },
                },
            ),
            3,
        )
        .unwrap_or_else(|e| panic!("read: {e}"));

        let buf_id = host
            .workspace()
            .buffer_id_for_uri(&uri)
            .unwrap_or_else(|| panic!("buf"));
        let buf = host
            .workspace()
            .buffer(buf_id)
            .unwrap_or_else(|| panic!("buf"));
        assert_eq!(buf.text(), "updated");
        assert!(!buf.is_dirty());
        assert_eq!(buf.base_revision(), Some(&rev1));

        dirty_buffer(&mut host, uri_str, "unsaved local");
        let rev2 = BaseRevision::new(11, "sha2");
        host.handle_system_response(
            SystemResponseEnvelope::new(
                None,
                SystemResponse::WatchEvent(WatchEvent::Modified {
                    uri: uri.clone(),
                    metadata: Some(FileMetadata {
                        uri: uri.clone(),
                        byte_len: 11,
                        modified_unix_ms: None,
                        base_revision: Some(rev2),
                        is_dir: false,
                        readonly: false,
                    }),
                }),
            ),
            4,
        )
        .unwrap_or_else(|e| panic!("watch: {e}"));
        assert!(host.drain_system_requests().is_empty());
        let buf = host
            .workspace()
            .buffer(buf_id)
            .unwrap_or_else(|| panic!("buf"));
        assert_eq!(buf.text(), "unsaved local");
        let snap = handle.snapshot();
        assert_eq!(snap.external_changes.len(), 1);
        assert_eq!(
            snap.external_changes.first().map(|c| c.kind),
            Some(ExternalChangeKind::Modified)
        );

        host.handle_system_response(
            SystemResponseEnvelope::new(
                None,
                SystemResponse::WatchEvent(WatchEvent::Removed { uri: uri.clone() }),
            ),
            5,
        )
        .unwrap_or_else(|e| panic!("watch removed: {e}"));
        let buf = host
            .workspace()
            .buffer(buf_id)
            .unwrap_or_else(|| panic!("buf"));
        assert_eq!(buf.text(), "unsaved local");
        let snap = handle.snapshot();
        assert_eq!(
            snap.external_changes.first().map(|c| c.kind),
            Some(ExternalChangeKind::Removed)
        );
    }

    #[test]
    fn watch_clean_reload_aborts_overwrite_if_buffer_became_dirty_in_flight() {
        let uri_str = "file:///ws/inflight.txt";
        let rev0 = BaseRevision::new(5, "sha0");
        let rev1 = BaseRevision::new(6, "sha1");
        let (mut host, handle) = make_host_with_file(uri_str, "clean", rev0);
        let uri = Uri::parse(uri_str).unwrap_or_else(|e| panic!("uri: {e}"));

        host.handle_system_response(
            SystemResponseEnvelope::new(
                None,
                SystemResponse::WatchEvent(WatchEvent::Created {
                    uri: uri.clone(),
                    metadata: Some(FileMetadata {
                        uri: uri.clone(),
                        byte_len: 6,
                        modified_unix_ms: None,
                        base_revision: Some(rev1.clone()),
                        is_dir: false,
                        readonly: false,
                    }),
                }),
            ),
            1,
        )
        .unwrap_or_else(|e| panic!("watch: {e}"));
        let read_req = host
            .drain_system_requests()
            .pop()
            .unwrap_or_else(|| panic!("req"));

        // User edits buffer before Read response arrives
        dirty_buffer(&mut host, uri_str, "local edit while reading");

        host.handle_system_response(
            SystemResponseEnvelope::new(
                Some(read_req.id),
                SystemResponse::Read {
                    uri: uri.clone(),
                    content: "remote".to_owned(),
                    base_revision: rev1,
                    metadata: FileMetadata {
                        uri: uri.clone(),
                        byte_len: 6,
                        modified_unix_ms: None,
                        base_revision: None,
                        is_dir: false,
                        readonly: false,
                    },
                },
            ),
            2,
        )
        .unwrap_or_else(|e| panic!("read: {e}"));

        let buf_id = host
            .workspace()
            .buffer_id_for_uri(&uri)
            .unwrap_or_else(|| panic!("buf"));
        let buf = host
            .workspace()
            .buffer(buf_id)
            .unwrap_or_else(|| panic!("buf"));
        assert_eq!(buf.text(), "local edit while reading");
        assert!(buf.is_dirty());
        let snap = handle.snapshot();
        assert_eq!(snap.external_changes.len(), 1);
        assert_eq!(
            snap.external_changes.first().and_then(|f| f.remote_text.as_deref()),
            Some("remote")
        );

        // User clicks Diff from banner -> opens modal immediately with cached remote_text
        host.dispatch_command("conflict.diff", &[], 3)
            .unwrap_or_else(|e| panic!("diff: {e}"));
        let active = handle
            .snapshot()
            .active_conflict
            .unwrap_or_else(|| panic!("active conflict"));
        assert!(!active.loading_remote);
        assert_eq!(active.diff.local_only_lines, 1);
        assert_eq!(active.diff.remote_only_lines, 1);
    }

    #[test]
    fn binary_and_oversize_errors_surface_dismissible_notices_without_corrupting_buffer() {
        let uri_str = "file:///ws/good.txt";
        let rev0 = BaseRevision::new(4, "sha0");
        let (mut host, handle) = make_host_with_file(uri_str, "good", rev0);

        host.dispatch_intent(
            EditIntent::Command {
                name: "conflict.open_file".to_owned(),
                args: vec!["file:///ws/bin.dat".to_owned()],
            },
            1,
        )
        .unwrap_or_else(|e| panic!("open: {e}"));
        let req1 = host
            .drain_system_requests()
            .pop()
            .unwrap_or_else(|| panic!("req"));
        host.handle_system_response(
            SystemResponseEnvelope::new(
                Some(req1.id),
                SystemResponse::Error(ProtocolError {
                    code: ErrorCode::BinaryFile,
                    message: "file is not valid UTF-8".to_owned(),
                    retryable: false,
                }),
            ),
            2,
        )
        .unwrap_or_else(|e| panic!("err: {e}"));

        host.dispatch_intent(
            EditIntent::Command {
                name: "conflict.open_file".to_owned(),
                args: vec!["file:///ws/huge.txt".to_owned()],
            },
            3,
        )
        .unwrap_or_else(|e| panic!("open: {e}"));
        let req2 = host
            .drain_system_requests()
            .pop()
            .unwrap_or_else(|| panic!("req"));
        host.handle_system_response(
            SystemResponseEnvelope::new(
                Some(req2.id),
                SystemResponse::Error(ProtocolError {
                    code: ErrorCode::FileTooLarge,
                    message: "file size exceeds limit".to_owned(),
                    retryable: false,
                }),
            ),
            4,
        )
        .unwrap_or_else(|e| panic!("err: {e}"));

        let active_id = host
            .workspace()
            .active_view()
            .map(|v| v.buffer_id)
            .unwrap_or_else(|| panic!("view"));
        let active_buf = host
            .workspace()
            .buffer(active_id)
            .unwrap_or_else(|| panic!("buf"));
        assert_eq!(active_buf.text(), "good");

        let snap = handle.snapshot();
        assert_eq!(snap.notices.len(), 2);
        assert_eq!(
            snap.notices.first().map(|n| n.code),
            Some(ErrorCode::BinaryFile)
        );
        assert_eq!(
            snap.notices.get(1).map(|n| n.code),
            Some(ErrorCode::FileTooLarge)
        );

        let first_id = snap.notices.first().map(|n| n.id).unwrap_or(0);
        host.dispatch_command("conflict.dismiss_notice", &[first_id.to_string()], 5)
            .unwrap_or_else(|e| panic!("dismiss: {e}"));
        assert_eq!(handle.snapshot().notices.len(), 1);
    }

    #[test]
    fn save_surfaces_permission_denied_and_io_error_notices_and_status_feedback() {
        let uri_str = "file:///ws/readonly.txt";
        let rev0 = BaseRevision::new(4, "sha0");
        let (mut host, handle) = make_host_with_file(uri_str, "init", rev0);
        dirty_buffer(&mut host, uri_str, "edited");
        let uri = Uri::parse(uri_str).unwrap_or_else(|e| panic!("uri: {e}"));

        host.dispatch_command("conflict.save", &[uri_str.to_owned()], 1)
            .unwrap_or_else(|e| panic!("save: {e}"));
        let req1 = host
            .drain_system_requests()
            .pop()
            .unwrap_or_else(|| panic!("expected WriteCas request"));
        assert!(matches!(req1.request, SystemRequest::WriteCas { .. }));

        host.handle_system_response(
            SystemResponseEnvelope::new(
                Some(req1.id),
                SystemResponse::Error(ProtocolError {
                    code: ErrorCode::PermissionDenied,
                    message: "permission denied".to_owned(),
                    retryable: false,
                }),
            ),
            2,
        )
        .unwrap_or_else(|e| panic!("err resp: {e}"));

        let snap = handle.snapshot();
        assert_eq!(snap.notices.len(), 1);
        let notice = snap.notices.first().unwrap_or_else(|| panic!("notice"));
        assert_eq!(notice.code, ErrorCode::PermissionDenied);
        assert_eq!(notice.uri.as_ref(), Some(&uri));
        assert_eq!(notice.message, "permission denied");
        assert_eq!(host.status_message(), Some("permission denied"));

        host.dispatch_command("conflict.save", &[], 3)
            .unwrap_or_else(|e| panic!("save 2: {e}"));
        let req2 = host
            .drain_system_requests()
            .pop()
            .unwrap_or_else(|| panic!("expected WriteCas request 2"));
        host.handle_system_response(
            SystemResponseEnvelope::new(
                Some(req2.id),
                SystemResponse::Error(ProtocolError {
                    code: ErrorCode::IoError,
                    message: "disk full".to_owned(),
                    retryable: true,
                }),
            ),
            4,
        )
        .unwrap_or_else(|e| panic!("err resp 2: {e}"));

        let snap2 = handle.snapshot();
        assert_eq!(snap2.notices.len(), 2);
        assert_eq!(snap2.notices.get(1).map(|n| n.code), Some(ErrorCode::IoError));
        assert_eq!(host.status_message(), Some("disk full"));

        host.dispatch_command(
            "conflict.report_error",
            &[
                "io_error".to_owned(),
                "reported write failure".to_owned(),
                uri_str.to_owned(),
            ],
            5,
        )
        .unwrap_or_else(|e| panic!("report_error: {e}"));
        let snap3 = handle.snapshot();
        assert_eq!(snap3.notices.len(), 3);
        assert_eq!(
            snap3.notices.get(2).map(|n| n.message.as_str()),
            Some("reported write failure")
        );
        assert_eq!(host.status_message(), Some("reported write failure"));
    }

    #[test]
    fn save_as_fallback_ignores_active_conflict_from_different_uri() {
        let conflict_uri_str = "file:///ws/conflict.txt";
        let other_uri_str = "file:///ws/other.txt";
        let copy_uri_str = "file:///ws/copy.txt";
        let rev0 = BaseRevision::new(4, "sha0");
        let rev1 = BaseRevision::new(4, "sha1");
        let (mut host, handle) = make_host_with_file(conflict_uri_str, "orig", rev0.clone());
        dirty_buffer(&mut host, conflict_uri_str, "conflict-local-secret");

        let conflict_uri = Uri::parse(conflict_uri_str).unwrap_or_else(|e| panic!("uri: {e}"));
        let copy_uri = Uri::parse(copy_uri_str).unwrap_or_else(|e| panic!("uri: {e}"));
        host.handle_system_response(
            SystemResponseEnvelope::new(
                None,
                SystemResponse::WriteCasConflict(ConflictInfo {
                    uri: conflict_uri,
                    expected_base: Some(rev0),
                    current_base: Some(rev1),
                    exists: true,
                    message: "mismatch".to_owned(),
                }),
            ),
            1,
        )
        .unwrap_or_else(|e| panic!("conflict: {e}"));
        let _ = host.drain_system_requests();

        // other_uri_str has no open buffer; save_as fallback must NOT leak conflict_uri's local_text
        host.dispatch_command(
            "conflict.save_as",
            &[other_uri_str.to_owned(), copy_uri_str.to_owned()],
            2,
        )
        .unwrap_or_else(|e| panic!("save_as: {e}"));
        let req = host
            .drain_system_requests()
            .pop()
            .unwrap_or_else(|| panic!("expected WriteCas"));
        assert_eq!(
            req.request,
            SystemRequest::WriteCas {
                uri: copy_uri,
                expected_base: None,
                content: String::new(),
            }
        );
        assert!(handle.snapshot().active_conflict.is_some());
    }
}
