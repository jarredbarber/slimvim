use crate::context::{OverlayItem, OverlayKind, OverlaySpec, PluginContext, ViewAction};
use crate::host::FocusTarget;
use crate::plugin::{CommandDescriptor, Plugin, PluginDispatch, parent_dir_uri};
use ropey::Rope;
use serde::{Deserialize, Serialize};
use slimvim_core::{
    Buffer, BufferId, BufferRevision, Decoration, DecorationId, DecorationKind, DecorationOp,
    EditIntent, EditOrigin, KeyCode, MappingBias, Selection, SelectionSet, StaleRevisionError,
    Transaction, TransactionReceipt, clamp_byte_to_char_boundary, line_col_utf8_to_utf8_byte,
    line_col_utf16_to_utf8_byte, utf8_byte_to_line_col_utf8, utf8_byte_to_line_col_utf16,
};
use slimvim_protocol::{
    KeymapBinding, LspStreamCancel, LspStreamChunk, LspStreamStart, RequestId, SystemRequest,
    SystemResponse, Uri,
};
use std::collections::{BTreeMap, VecDeque};
use thiserror::Error;

const PLUGIN_ID: &str = "lsp_client";
const LSP_DIAGNOSTICS_NAMESPACE: &str = "lsp_diagnostics";
const HOVER_OVERLAY_ID: &str = "lsp_client.hover";
const COMPLETION_OVERLAY_ID: &str = "lsp_client.completion";
const MAX_VERSION_SNAPSHOTS: usize = 256;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_CONTENT_LENGTH_BYTES: usize = 32 * 1024 * 1024;

/// Negotiated LSP character offset encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PositionEncoding {
    Utf8,
    #[default]
    Utf16,
}

/// Errors produced by `LspFramer` when decoding `Content-Length` stdio frames.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LspFrameError {
    #[error("LSP frame header exceeded maximum length")]
    HeaderTooLarge,
    #[error("missing Content-Length header in LSP frame")]
    MissingContentLength,
    #[error("invalid Content-Length header value: {0}")]
    InvalidContentLength(String),
    #[error("LSP frame body length {0} exceeds maximum allowed")]
    BodyTooLarge(usize),
    #[error("LSP frame body is not valid UTF-8")]
    InvalidUtf8,
}

/// Incremental `Content-Length` JSON-RPC stdio framer/parser.
#[derive(Debug, Default)]
pub struct LspFramer {
    buf: Vec<u8>,
}

impl LspFramer {
    #[must_use]
    pub const fn new() -> Self {
        Self { buf: Vec::new() }
    }

    #[must_use]
    pub fn encode_message(json_body: &str) -> String {
        format!("Content-Length: {}\r\n\r\n{}", json_body.len(), json_body)
    }

    pub fn push_str(&mut self, chunk: &str) {
        self.buf.extend_from_slice(chunk.as_bytes());
    }

    pub fn drain_messages(&mut self, chunk: &str) -> Vec<Result<String, LspFrameError>> {
        self.push_str(chunk);
        let mut out = Vec::new();
        loop {
            match self.next_message() {
                Ok(Some(msg)) => out.push(Ok(msg)),
                Ok(None) => break,
                Err(err) => out.push(Err(err)),
            }
        }
        out
    }

    pub fn next_message(&mut self) -> Result<Option<String>, LspFrameError> {
        let Some((header_end, sep_len)) = find_header_end(&self.buf) else {
            if self.buf.len() > MAX_HEADER_BYTES {
                self.buf.clear();
                return Err(LspFrameError::HeaderTooLarge);
            }
            return Ok(None);
        };

        let body_start = header_end.saturating_add(sep_len);
        let header_bytes = self.buf.get(..header_end).unwrap_or(&[]);
        let header_str = match std::str::from_utf8(header_bytes) {
            Ok(s) => s,
            Err(_) => {
                self.resync_after_header_error(body_start);
                return Err(LspFrameError::InvalidUtf8);
            }
        };

        let content_len = match parse_content_length(header_str) {
            Ok(len) => len,
            Err(err) => {
                self.resync_after_header_error(body_start);
                return Err(err);
            }
        };

        if content_len > MAX_CONTENT_LENGTH_BYTES {
            self.resync_after_header_error(body_start);
            return Err(LspFrameError::BodyTooLarge(content_len));
        }

        let total_needed = body_start.saturating_add(content_len);
        if self.buf.len() < total_needed {
            return Ok(None);
        }

        let body_slice = self.buf.get(body_start..total_needed).unwrap_or(&[]);
        let body = match std::str::from_utf8(body_slice) {
            Ok(s) => s.to_owned(),
            Err(_) => {
                self.buf.drain(..total_needed);
                return Err(LspFrameError::InvalidUtf8);
            }
        };
        self.buf.drain(..total_needed);
        Ok(Some(body))
    }

    fn resync_after_header_error(&mut self, body_start: usize) {
        let Some(tail) = self.buf.get(body_start..) else {
            self.buf.clear();
            return;
        };
        const PREFIX: &[u8] = b"content-length:";
        if let Some(rel) = tail
            .windows(PREFIX.len())
            .position(|w| w.eq_ignore_ascii_case(PREFIX))
        {
            self.buf.drain(..body_start.saturating_add(rel));
        } else {
            self.buf.clear();
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    let crlfcrlf = buf.windows(4).position(|w| w == b"\r\n\r\n");
    let lflf = buf.windows(2).position(|w| w == b"\n\n");
    match (crlfcrlf, lflf) {
        (Some(a), Some(b)) => {
            if a <= b {
                Some((a, 4))
            } else {
                Some((b, 2))
            }
        }
        (Some(a), None) => Some((a, 4)),
        (None, Some(b)) => Some((b, 2)),
        (None, None) => None,
    }
}

fn parse_content_length(header: &str) -> Result<usize, LspFrameError> {
    for line in header.lines() {
        let trimmed = line.trim();
        if let Some((name, value)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            let val_trimmed = value.trim();
            return val_trimmed
                .parse::<usize>()
                .map_err(|_| LspFrameError::InvalidContentLength(val_trimmed.to_owned()));
        }
    }
    Err(LspFrameError::MissingContentLength)
}

/// Per-language server configuration extracted from `plugin_settings["lsp_client"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspServerConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub root_uri: Option<Uri>,
    #[serde(default)]
    pub initialization_options: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct LspPosition {
    line: u32,
    character: u32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct LspRange {
    start: LspPosition,
    end: LspPosition,
}

#[derive(Debug, Clone, Deserialize)]
struct LspLocation {
    uri: String,
    range: LspRange,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LspLocationLink {
    target_uri: String,
    target_selection_range: LspRange,
}

#[derive(Debug, Clone, Deserialize)]
struct LspDiagnostic {
    range: LspRange,
    #[serde(default)]
    severity: Option<u32>,
    message: String,
}

#[derive(Debug, Clone, Deserialize)]
struct LspPublishDiagnosticsParams {
    uri: String,
    #[serde(default)]
    version: Option<i64>,
    diagnostics: Vec<LspDiagnostic>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LspCompletionItem {
    label: String,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    insert_text: Option<String>,
    #[serde(default)]
    text_edit: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServerPhase {
    Starting,
    Initializing { init_rpc_id: i64 },
    Ready,
}

struct ServerState {
    stream_id: u64,
    config: LspServerConfig,
    effective_root_uri: Option<Uri>,
    phase: ServerPhase,
    encoding: PositionEncoding,
    framer: LspFramer,
    next_rpc_id: i64,
    pending_requests: BTreeMap<i64, PendingLspRequest>,
}

impl ServerState {
    fn alloc_rpc_id(&mut self) -> i64 {
        let id = self.next_rpc_id;
        self.next_rpc_id = self.next_rpc_id.saturating_add(1);
        id
    }
}

enum PendingLspRequest {
    Hover {
        buffer_id: BufferId,
        rev: BufferRevision,
        cursor_byte: usize,
    },
    Completion {
        buffer_id: BufferId,
        trigger_rev: BufferRevision,
        trigger_rope: Rope,
        trigger_byte: usize,
    },
    Definition {
        buffer_id: BufferId,
        rev: BufferRevision,
        request_rope: Rope,
    },
}

struct DocSnapshot {
    lsp_version: i64,
    rev: BufferRevision,
    rope: Rope,
}

struct DocumentSyncState {
    uri: Uri,
    language_id: String,
    lsp_version: i64,
    last_sent_rev: BufferRevision,
    last_sent_rope: Rope,
    last_saved_rev: Option<BufferRevision>,
    opened_on_server: bool,
    snapshots: VecDeque<DocSnapshot>,
}

impl DocumentSyncState {
    fn record_snapshot(&mut self, lsp_version: i64, rev: BufferRevision, rope: Rope) {
        if self.snapshots.len() >= MAX_VERSION_SNAPSHOTS {
            self.snapshots.pop_front();
        }
        self.snapshots.push_back(DocSnapshot {
            lsp_version,
            rev,
            rope,
        });
    }

    fn snapshot_for_version(&self, lsp_version: i64) -> Option<&DocSnapshot> {
        self.snapshots
            .iter()
            .rev()
            .find(|snap| snap.lsp_version == lsp_version)
    }
}

#[derive(Debug, Clone)]
struct ResolvedCompletionItem {
    label: String,
    detail: Option<String>,
    start_byte: usize,
    end_byte: usize,
    new_text: String,
}

struct ActiveCompletion {
    buffer_id: BufferId,
    base_rev: BufferRevision,
    items: Vec<ResolvedCompletionItem>,
    selected_index: usize,
}

/// Toggleable LSP client plugin negotiating UTF-8/UTF-16 positions, managing
/// document sync, `DeltaRing`-mapped diagnostics, hover, completion, and go-to-definition.
pub struct LspClientPlugin {
    configs: BTreeMap<String, LspServerConfig>,
    servers_by_lang: BTreeMap<String, ServerState>,
    lang_by_stream: BTreeMap<u64, String>,
    pending_stream_starts: BTreeMap<RequestId, u64>,
    docs: BTreeMap<BufferId, DocumentSyncState>,
    active_completion: Option<ActiveCompletion>,
    pending_reads: BTreeMap<RequestId, Uri>,
    pending_jumps: BTreeMap<Uri, (PositionEncoding, LspPosition)>,
    next_stream_id: u64,
    next_decoration_id: u64,
}

impl Default for LspClientPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl LspClientPlugin {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            configs: BTreeMap::new(),
            servers_by_lang: BTreeMap::new(),
            lang_by_stream: BTreeMap::new(),
            pending_stream_starts: BTreeMap::new(),
            docs: BTreeMap::new(),
            active_completion: None,
            pending_reads: BTreeMap::new(),
            pending_jumps: BTreeMap::new(),
            next_stream_id: 1,
            next_decoration_id: 1,
        }
    }

    fn alloc_stream_id(&mut self) -> u64 {
        let id = self.next_stream_id;
        self.next_stream_id = self.next_stream_id.saturating_add(1);
        id
    }

    fn sync_existing_workspace_buffers(&mut self, ctx: &mut PluginContext<'_>) {
        let ids = ctx.workspace().buffer_ids();
        for buffer_id in ids {
            self.ensure_buffer_tracked(buffer_id, ctx);
        }
    }

    fn ensure_buffer_tracked(&mut self, buffer_id: BufferId, ctx: &mut PluginContext<'_>) {
        let Some(buf) = ctx.workspace().buffer(buffer_id) else {
            return;
        };
        if !buf.uri().is_file() {
            return;
        }
        let Some(language_id) = infer_language_id(buf) else {
            return;
        };
        if !self.configs.contains_key(&language_id) {
            return;
        }
        let buf_uri = buf.uri().clone();

        self.docs.entry(buffer_id).or_insert_with(|| {
            let rev = buf.revision();
            let rope = buf.rope().clone();
            let mut state = DocumentSyncState {
                uri: buf_uri.clone(),
                language_id: language_id.clone(),
                lsp_version: 1,
                last_sent_rev: rev,
                last_sent_rope: rope.clone(),
                last_saved_rev: None,
                opened_on_server: false,
                snapshots: VecDeque::new(),
            };
            state.record_snapshot(1, rev, rope);
            state
        });

        self.ensure_server_started(&language_id, &buf_uri, ctx);
        self.flush_did_open_for_buffer(buffer_id, ctx);
    }

    fn ensure_server_started(
        &mut self,
        language_id: &str,
        trigger_uri: &Uri,
        ctx: &mut PluginContext<'_>,
    ) {
        if self.servers_by_lang.contains_key(language_id) {
            return;
        }
        let Some(cfg) = self.configs.get(language_id).cloned() else {
            return;
        };
        if cfg.command.trim().is_empty() {
            return;
        }
        let stream_id = self.alloc_stream_id();
        let effective_root_uri = cfg.root_uri.clone().or_else(|| parent_dir_uri(trigger_uri));
        let start_req = LspStreamStart {
            stream_id,
            language_id: language_id.to_owned(),
            command: cfg.command.clone(),
            args: cfg.args.clone(),
            root_uri: cfg.root_uri.clone(),
        };
        let req_id = ctx.send_system_request(SystemRequest::LspStreamStart(start_req));
        self.pending_stream_starts.insert(req_id, stream_id);
        self.lang_by_stream
            .insert(stream_id, language_id.to_owned());
        self.servers_by_lang.insert(
            language_id.to_owned(),
            ServerState {
                stream_id,
                config: cfg,
                effective_root_uri,
                phase: ServerPhase::Starting,
                encoding: PositionEncoding::Utf16,
                framer: LspFramer::new(),
                next_rpc_id: 1,
                pending_requests: BTreeMap::new(),
            },
        );
    }

    fn flush_did_open_for_buffer(&mut self, buffer_id: BufferId, ctx: &mut PluginContext<'_>) {
        let Some(buf) = ctx.workspace().buffer(buffer_id) else {
            return;
        };
        let Some(doc) = self.docs.get_mut(&buffer_id) else {
            return;
        };
        if doc.opened_on_server {
            return;
        }
        let Some(server) = self.servers_by_lang.get(&doc.language_id) else {
            return;
        };
        if server.phase != ServerPhase::Ready {
            return;
        }

        let stream_id = server.stream_id;
        let rev = buf.revision();
        let rope = buf.rope().clone();
        doc.last_sent_rev = rev;
        doc.last_sent_rope = rope.clone();
        doc.snapshots.clear();
        doc.record_snapshot(doc.lsp_version, rev, rope);
        doc.opened_on_server = true;

        let msg = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": doc.uri.as_str(),
                    "languageId": doc.language_id,
                    "version": doc.lsp_version,
                    "text": buf.text(),
                }
            }
        });
        send_lsp_json(stream_id, &msg, ctx);
    }

    fn flush_all_pending_opens(&mut self, language_id: &str, ctx: &mut PluginContext<'_>) {
        let buf_ids: Vec<BufferId> = self
            .docs
            .iter()
            .filter_map(|(id, doc)| (doc.language_id == language_id && !doc.opened_on_server).then_some(*id))
            .collect();
        for buf_id in buf_ids {
            self.flush_did_open_for_buffer(buf_id, ctx);
        }
    }

    fn send_initialize(&mut self, stream_id: u64, ctx: &mut PluginContext<'_>) {
        let Some(lang) = self.lang_by_stream.get(&stream_id).cloned() else {
            return;
        };
        let Some(server) = self.servers_by_lang.get_mut(&lang) else {
            return;
        };
        let init_rpc_id = server.alloc_rpc_id();
        server.phase = ServerPhase::Initializing { init_rpc_id };

        let root_uri_val = server
            .effective_root_uri
            .as_ref()
            .map_or(serde_json::Value::Null, |u| serde_json::Value::String(u.as_str().to_owned()));

        let mut params = serde_json::json!({
            "processId": serde_json::Value::Null,
            "rootUri": root_uri_val,
            "capabilities": {
                "general": {
                    "positionEncodings": ["utf-8", "utf-16"]
                },
                "textDocument": {
                    "synchronization": {
                        "didSave": true,
                        "willSave": false,
                        "willSaveWaitUntil": false
                    },
                    "hover": {
                        "contentFormat": ["markdown", "plaintext"]
                    },
                    "completion": {
                        "completionItem": {
                            "snippetSupport": false
                        }
                    },
                    "definition": {
                        "linkSupport": true
                    },
                    "publishDiagnostics": {
                        "versionSupport": true
                    }
                }
            }
        });

        if let Some(init_opts) = &server.config.initialization_options
            && let Some(obj) = params.as_object_mut()
        {
            obj.insert("initializationOptions".to_owned(), init_opts.clone());
        }

        let msg = serde_json::json!({
            "jsonrpc": "2.0",
            "id": init_rpc_id,
            "method": "initialize",
            "params": params,
        });
        send_lsp_json(stream_id, &msg, ctx);
    }

    fn handle_lsp_chunk(&mut self, chunk: &LspStreamChunk, ctx: &mut PluginContext<'_>) {
        if chunk.is_stderr {
            return;
        }
        let Some(lang) = self.lang_by_stream.get(&chunk.stream_id).cloned() else {
            return;
        };
        let messages = {
            let Some(server) = self.servers_by_lang.get_mut(&lang) else {
                return;
            };
            server.framer.drain_messages(&chunk.payload)
        };

        for res in messages {
            match res {
                Ok(raw_json) => self.handle_lsp_json_message(&lang, &raw_json, ctx),
                Err(err) => {
                    ctx.set_status_message(Some(format!("LSP framing error: {err}")));
                }
            }
        }
    }

    fn handle_lsp_json_message(
        &mut self,
        lang: &str,
        raw_json: &str,
        ctx: &mut PluginContext<'_>,
    ) {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json) else {
            return;
        };

        if let Some(method) = val.get("method").and_then(serde_json::Value::as_str) {
            if method == "textDocument/publishDiagnostics"
                && let Some(params) = val.get("params")
            {
                self.handle_publish_diagnostics(lang, params, ctx);
            }
            return;
        }

        let Some(rpc_id) = val.get("id").and_then(serde_json::Value::as_i64) else {
            return;
        };

        let is_init_response = self
            .servers_by_lang
            .get(lang)
            .is_some_and(|s| matches!(s.phase, ServerPhase::Initializing { init_rpc_id } if init_rpc_id == rpc_id));

        if is_init_response {
            self.handle_initialize_response(lang, &val, ctx);
            return;
        }

        let pending = self
            .servers_by_lang
            .get_mut(lang)
            .and_then(|s| s.pending_requests.remove(&rpc_id));
        let Some(req) = pending else {
            return;
        };

        let encoding = self
            .servers_by_lang
            .get(lang)
            .map_or(PositionEncoding::Utf16, |s| s.encoding);

        if val.get("error").is_some() {
            return;
        }
        let result = val.get("result").unwrap_or(&serde_json::Value::Null);

        match req {
            PendingLspRequest::Hover {
                buffer_id,
                rev,
                cursor_byte,
            } => self.handle_hover_response(buffer_id, rev, cursor_byte, result, ctx),
            PendingLspRequest::Completion {
                buffer_id,
                trigger_rev,
                trigger_rope,
                trigger_byte,
            } => self.handle_completion_response(
                buffer_id,
                trigger_rev,
                &trigger_rope,
                trigger_byte,
                encoding,
                result,
                ctx,
            ),
            PendingLspRequest::Definition {
                buffer_id,
                rev,
                request_rope,
            } => self.handle_definition_response(buffer_id, rev, &request_rope, encoding, result, ctx),
        }
    }

    fn handle_initialize_response(
        &mut self,
        lang: &str,
        msg: &serde_json::Value,
        ctx: &mut PluginContext<'_>,
    ) {
        if let Some(err_val) = msg.get("error")
            && !err_val.is_null()
        {
            let err_msg = err_val
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("initialize request failed");
            if let Some(stream_id) = self.servers_by_lang.get(lang).map(|s| s.stream_id) {
                self.cleanup_terminated_stream(stream_id);
                ctx.send_system_request(SystemRequest::LspStreamCancel(LspStreamCancel {
                    stream_id,
                }));
            }
            ctx.set_status_message(Some(format!("LSP initialize failed ({lang}): {err_msg}")));
            return;
        }

        let negotiated = msg
            .pointer("/result/capabilities/positionEncoding")
            .and_then(serde_json::Value::as_str);
        let encoding = match negotiated {
            Some("utf-8") => PositionEncoding::Utf8,
            _ => PositionEncoding::Utf16,
        };

        let Some(stream_id) = self.servers_by_lang.get_mut(lang).map(|s| {
            s.encoding = encoding;
            s.phase = ServerPhase::Ready;
            s.stream_id
        }) else {
            return;
        };

        let initialized = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {},
        });
        send_lsp_json(stream_id, &initialized, ctx);
        self.flush_all_pending_opens(lang, ctx);
    }

    fn handle_publish_diagnostics(
        &mut self,
        lang: &str,
        params_val: &serde_json::Value,
        ctx: &mut PluginContext<'_>,
    ) {
        let Ok(params) = serde_json::from_value::<LspPublishDiagnosticsParams>(params_val.clone())
        else {
            return;
        };
        let Ok(uri) = Uri::parse(&params.uri) else {
            return;
        };
        let Some(buffer_id) = ctx.workspace().buffer_id_for_uri(&uri) else {
            return;
        };
        let Some(buf) = ctx.workspace().buffer(buffer_id) else {
            return;
        };
        let encoding = self
            .servers_by_lang
            .get(lang)
            .map_or(PositionEncoding::Utf16, |s| s.encoding);

        let Some(doc) = self.docs.get(&buffer_id) else {
            return;
        };

        enum MappingStrategy<'a> {
            Exact {
                from_rev: BufferRevision,
                source_rope: &'a Rope,
                matches_latest_sent: bool,
            },
            BestEffort {
                from_rev: BufferRevision,
                source_rope: &'a Rope,
            },
        }

        let strategy = if let Some(version) = params.version {
            let Some(snap) = doc.snapshot_for_version(version) else {
                return;
            };
            MappingStrategy::Exact {
                from_rev: snap.rev,
                source_rope: &snap.rope,
                matches_latest_sent: version == doc.lsp_version,
            }
        } else {
            MappingStrategy::BestEffort {
                from_rev: doc.last_sent_rev,
                source_rope: &doc.last_sent_rope,
            }
        };

        let mut next_dec_id = self.next_decoration_id;
        let mut mapped_decorations = Vec::with_capacity(params.diagnostics.len());
        for diag in params.diagnostics {
            let orig_start = lsp_pos_to_rope_byte(
                match &strategy {
                    MappingStrategy::Exact { source_rope, .. }
                    | MappingStrategy::BestEffort { source_rope, .. } => source_rope,
                },
                &diag.range.start,
                encoding,
            );
            let orig_end = lsp_pos_to_rope_byte(
                match &strategy {
                    MappingStrategy::Exact { source_rope, .. }
                    | MappingStrategy::BestEffort { source_rope, .. } => source_rope,
                },
                &diag.range.end,
                encoding,
            )
            .max(orig_start);

            let (start_byte, end_byte) = match strategy {
                MappingStrategy::Exact {
                    from_rev,
                    matches_latest_sent,
                    ..
                } => match buf.map_range_from_revision(
                    from_rev,
                    orig_start,
                    orig_end,
                    MappingBias::Left,
                    MappingBias::Right,
                ) {
                    Ok(mapped) => mapped,
                    Err(StaleRevisionError::Stale { .. }) if matches_latest_sent => {
                        let s = clamp_byte_to_char_boundary(buf.rope(), orig_start);
                        let e = clamp_byte_to_char_boundary(buf.rope(), orig_end).max(s);
                        (s, e)
                    }
                    Err(StaleRevisionError::Stale { .. } | StaleRevisionError::Future { .. }) => {
                        // Discard stale diagnostics entirely.
                        return;
                    }
                },
                MappingStrategy::BestEffort { from_rev, .. } => {
                    match buf.map_range_from_revision(
                        from_rev,
                        orig_start,
                        orig_end,
                        MappingBias::Left,
                        MappingBias::Right,
                    ) {
                        Ok(mapped) => mapped,
                        Err(_) => {
                            let s = lsp_pos_to_rope_byte(buf.rope(), &diag.range.start, encoding);
                            let e = lsp_pos_to_rope_byte(buf.rope(), &diag.range.end, encoding)
                                .max(s);
                            (s, e)
                        }
                    }
                }
            };

            let severity_token = severity_to_token(diag.severity);

            let dec_id = DecorationId(next_dec_id);
            next_dec_id = next_dec_id.saturating_add(1);
            mapped_decorations.push(Decoration {
                id: dec_id,
                namespace: LSP_DIAGNOSTICS_NAMESPACE.to_owned(),
                kind: DecorationKind::Diagnostic,
                start_byte,
                end_byte,
                start_bias: MappingBias::Left,
                end_bias: MappingBias::Right,
                label: Some(diag.message),
                style_token: Some(severity_token.to_owned()),
            });
        }
        self.next_decoration_id = next_dec_id;

        let mut builder = Transaction::builder(buffer_id)
            .origin(EditOrigin::Lsp)
            .record_undo(false)
            .decoration_op(DecorationOp::ClearNamespace(
                LSP_DIAGNOSTICS_NAMESPACE.to_owned(),
            ));
        for dec in mapped_decorations {
            builder = builder.add_decoration(dec);
        }
        ctx.queue_transaction(builder.build());
    }

    fn handle_hover_response(
        &self,
        buffer_id: BufferId,
        rev: BufferRevision,
        cursor_byte: usize,
        result: &serde_json::Value,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(buf) = ctx.workspace().buffer(buffer_id) else {
            return;
        };
        if buf
            .map_byte_from_revision(rev, cursor_byte, MappingBias::Left)
            .is_err()
        {
            return;
        }
        if result.is_null() {
            ctx.set_status_message(Some("No hover information".to_owned()));
            return;
        }
        let hover_text = extract_hover_text(result);
        if hover_text.trim().is_empty() {
            ctx.set_status_message(Some("No hover information".to_owned()));
            return;
        }

        let items = hover_text
            .lines()
            .enumerate()
            .map(|(idx, line)| OverlayItem {
                id: idx.to_string(),
                label: line.to_owned(),
                detail: None,
            })
            .collect();

        ctx.set_overlay(OverlaySpec {
            id: HOVER_OVERLAY_ID.to_owned(),
            kind: OverlayKind::Popup,
            title: "Hover".to_owned(),
            prompt: String::new(),
            input: hover_text,
            items,
            selected_index: 0,
            captures_focus: true,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_completion_response(
        &mut self,
        buffer_id: BufferId,
        trigger_rev: BufferRevision,
        trigger_rope: &Rope,
        trigger_byte: usize,
        encoding: PositionEncoding,
        result: &serde_json::Value,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(buf) = ctx.workspace().buffer(buffer_id) else {
            return;
        };
        let Ok(mapped_cursor) =
            buf.map_byte_from_revision(trigger_rev, trigger_byte, MappingBias::Right)
        else {
            return;
        };
        if result.is_null() {
            return;
        }

        let raw_items: Vec<LspCompletionItem> = if let Some(arr) = result.as_array() {
            serde_json::from_value(serde_json::Value::Array(arr.clone())).unwrap_or_default()
        } else if let Some(items_val) = result.get("items") {
            serde_json::from_value(items_val.clone()).unwrap_or_default()
        } else {
            Vec::new()
        };

        if raw_items.is_empty() {
            return;
        }

        let mut resolved_items = Vec::with_capacity(raw_items.len());
        for item in raw_items {
            let (orig_start, orig_end, new_text) = if let Some(te) = &item.text_edit
                && let Some((range, text)) = parse_text_edit(te)
            {
                let s = lsp_pos_to_rope_byte(trigger_rope, &range.start, encoding);
                let e = lsp_pos_to_rope_byte(trigger_rope, &range.end, encoding).max(s);
                (s, e, text)
            } else {
                let txt = item.insert_text.unwrap_or_else(|| item.label.clone());
                (trigger_byte, trigger_byte, txt)
            };

            let (start_byte, end_byte) = if item.text_edit.is_some() {
                let Ok(mapped) = buf.map_range_from_revision(
                    trigger_rev,
                    orig_start,
                    orig_end,
                    MappingBias::Left,
                    MappingBias::Right,
                ) else {
                    return;
                };
                mapped
            } else {
                (mapped_cursor, mapped_cursor)
            };

            resolved_items.push(ResolvedCompletionItem {
                label: item.label,
                detail: item.detail,
                start_byte,
                end_byte,
                new_text,
            });
        }

        if resolved_items.is_empty() {
            return;
        }

        let base_rev = buf.revision();
        let overlay = build_completion_overlay(&resolved_items, 0);
        self.active_completion = Some(ActiveCompletion {
            buffer_id,
            base_rev,
            items: resolved_items,
            selected_index: 0,
        });
        ctx.set_overlay(overlay);
    }

    fn handle_definition_response(
        &mut self,
        buffer_id: BufferId,
        rev: BufferRevision,
        request_rope: &Rope,
        encoding: PositionEncoding,
        result: &serde_json::Value,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some((target_uri_str, target_range)) = parse_definition_location(result) else {
            ctx.set_status_message(Some("No definition found".to_owned()));
            return;
        };
        let Ok(target_uri) = Uri::parse(&target_uri_str) else {
            return;
        };

        if let Some(origin_buf) = ctx.workspace().buffer(buffer_id)
            && origin_buf.uri() == &target_uri
        {
            let orig_byte = lsp_pos_to_rope_byte(request_rope, &target_range.start, encoding);
            let Ok(mapped_byte) =
                origin_buf.map_byte_from_revision(rev, orig_byte, MappingBias::Left)
            else {
                return;
            };
            let mut tx = Transaction::builder(buffer_id)
                .origin(EditOrigin::Lsp)
                .record_undo(false)
                .set_selections(SelectionSet::single(Selection::cursor(mapped_byte)));
            if let Some(view) = ctx.active_view()
                && view.buffer_id == buffer_id
            {
                tx = tx.target_view(view.id);
            }
            ctx.queue_transaction(tx.build());
            return;
        }

        if let Some(target_buf_id) = ctx.workspace().buffer_id_for_uri(&target_uri)
            && let Some(target_buf) = ctx.workspace().buffer(target_buf_id)
        {
            self.pending_jumps
                .insert(target_uri.clone(), (encoding, target_range.start));
            ctx.queue_view_action(ViewAction::Open {
                uri: target_uri,
                text: target_buf.text(),
                base_revision: target_buf.base_revision().cloned(),
                language_id: target_buf.syntax().map(|s| s.language().id().to_owned()),
            });
            return;
        }

        if target_uri.is_file() {
            self.pending_jumps
                .insert(target_uri.clone(), (encoding, target_range.start));
            let req_id = ctx.send_system_request(SystemRequest::Read { uri: target_uri.clone() });
            self.pending_reads.insert(req_id, target_uri);
        }
    }

    fn apply_selected_completion(&mut self, ctx: &mut PluginContext<'_>) -> PluginDispatch {
        let Some(comp) = self.active_completion.take() else {
            return PluginDispatch::Pass;
        };
        let Some(item) = comp.items.get(comp.selected_index) else {
            ctx.clear_overlay();
            return PluginDispatch::Handled;
        };
        let Some(buf) = ctx.workspace().buffer(comp.buffer_id) else {
            ctx.clear_overlay();
            return PluginDispatch::Handled;
        };
        let Ok((start_byte, end_byte)) = buf.map_range_from_revision(
            comp.base_rev,
            item.start_byte,
            item.end_byte,
            MappingBias::Left,
            MappingBias::Right,
        ) else {
            ctx.clear_overlay();
            return PluginDispatch::Handled;
        };

        let next_cursor = start_byte.saturating_add(item.new_text.len());
        let mut tx = Transaction::builder(comp.buffer_id)
            .origin(EditOrigin::Lsp)
            .record_undo(true)
            .replace(start_byte, end_byte, item.new_text.clone())
            .set_selections(SelectionSet::single(Selection::cursor(next_cursor)));
        if let Some(view) = ctx.active_view()
            && view.buffer_id == comp.buffer_id
        {
            tx = tx.target_view(view.id);
        }
        ctx.queue_transaction(tx.build());
        ctx.clear_overlay();
        PluginDispatch::Handled
    }

    fn move_completion_selection(
        &mut self,
        dir: CompletionMove,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        if let Some(comp) = self.active_completion.as_mut()
            && !comp.items.is_empty()
        {
            let len = comp.items.len();
            comp.selected_index = match dir {
                CompletionMove::Next => (comp.selected_index + 1) % len,
                CompletionMove::Prev => comp
                    .selected_index
                    .checked_sub(1)
                    .unwrap_or(len.saturating_sub(1)),
            };
            ctx.set_overlay(build_completion_overlay(&comp.items, comp.selected_index));
        }
        PluginDispatch::Handled
    }

    fn cleanup_terminated_stream(&mut self, stream_id: u64) {
        self.pending_stream_starts.retain(|_, sid| *sid != stream_id);
        if let Some(lang) = self.lang_by_stream.remove(&stream_id) {
            self.servers_by_lang.remove(&lang);
            for doc in self.docs.values_mut() {
                if doc.language_id == lang {
                    doc.opened_on_server = false;
                }
            }
        }
    }

    fn trigger_buffer_request(&mut self, kind: LspRequestKind, ctx: &mut PluginContext<'_>) -> PluginDispatch {
        let Some(buffer_id) = ctx.active_buffer().map(Buffer::id) else {
            return PluginDispatch::Pass;
        };
        self.ensure_buffer_tracked(buffer_id, ctx);

        let Some(buf) = ctx.workspace().buffer(buffer_id) else {
            return PluginDispatch::Pass;
        };
        let Some(view) = ctx.active_view() else {
            return PluginDispatch::Pass;
        };
        let Some(doc) = self.docs.get(&buffer_id) else {
            return PluginDispatch::Pass;
        };
        let uri = doc.uri.clone();
        let lang = doc.language_id.clone();

        let Some(server) = self.servers_by_lang.get_mut(&lang) else {
            return PluginDispatch::Pass;
        };
        if server.phase != ServerPhase::Ready {
            ctx.set_status_message(Some("LSP server is still initializing".to_owned()));
            return PluginDispatch::Handled;
        }

        let stream_id = server.stream_id;
        let encoding = server.encoding;
        let cursor_byte = view.selections().primary().head.min(buf.len_bytes());
        let pos = rope_byte_to_lsp_pos(buf.rope(), cursor_byte, encoding);
        let rpc_id = server.alloc_rpc_id();
        let rev = buf.revision();

        let (method, pending) = match kind {
            LspRequestKind::Hover => (
                "textDocument/hover",
                PendingLspRequest::Hover {
                    buffer_id,
                    rev,
                    cursor_byte,
                },
            ),
            LspRequestKind::Completion => (
                "textDocument/completion",
                PendingLspRequest::Completion {
                    buffer_id,
                    trigger_rev: rev,
                    trigger_rope: buf.rope().clone(),
                    trigger_byte: cursor_byte,
                },
            ),
            LspRequestKind::Definition => (
                "textDocument/definition",
                PendingLspRequest::Definition {
                    buffer_id,
                    rev,
                    request_rope: buf.rope().clone(),
                },
            ),
        };
        server.pending_requests.insert(rpc_id, pending);

        let msg = serde_json::json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "method": method,
            "params": {
                "textDocument": { "uri": uri.as_str() },
                "position": pos,
            }
        });
        send_lsp_json(stream_id, &msg, ctx);
        PluginDispatch::Handled
    }
}

#[derive(Debug, Clone, Copy)]
enum CompletionMove {
    Next,
    Prev,
}

#[derive(Debug, Clone, Copy)]
enum LspRequestKind {
    Hover,
    Completion,
    Definition,
}

impl Plugin for LspClientPlugin {
    fn id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn default_enabled(&self) -> bool {
        true
    }

    fn default_keymaps(&self) -> Vec<KeymapBinding> {
        vec![
            KeymapBinding {
                mode: "insert".to_owned(),
                sequence: "<C-Space>".to_owned(),
                command: "lsp.completion".to_owned(),
                args: Vec::new(),
            },
            KeymapBinding {
                mode: "normal".to_owned(),
                sequence: "<C-Space>".to_owned(),
                command: "lsp.completion".to_owned(),
                args: Vec::new(),
            },
        ]
    }

    fn commands(&self) -> Vec<CommandDescriptor> {
        vec![
            CommandDescriptor {
                id: "lsp.hover".to_owned(),
                title: "Hover Symbol".to_owned(),
                category: "LSP".to_owned(),
            },
            CommandDescriptor {
                id: "lsp.goto_definition".to_owned(),
                title: "Go to Definition".to_owned(),
                category: "LSP".to_owned(),
            },
            CommandDescriptor {
                id: "lsp.completion".to_owned(),
                title: "Trigger Completion".to_owned(),
                category: "LSP".to_owned(),
            },
        ]
    }

    fn on_enable(&mut self, ctx: &mut PluginContext<'_>) {
        self.configs = parse_lsp_configs(ctx.settings());
        self.sync_existing_workspace_buffers(ctx);
    }

    fn on_disable(&mut self, ctx: &mut PluginContext<'_>) {
        for buffer_id in ctx.workspace().buffer_ids() {
            let tx = Transaction::builder(buffer_id)
                .origin(EditOrigin::Lsp)
                .record_undo(false)
                .decoration_op(DecorationOp::ClearNamespace(
                    LSP_DIAGNOSTICS_NAMESPACE.to_owned(),
                ))
                .build();
            ctx.queue_transaction(tx);
        }

        let stream_ids: Vec<u64> = self.servers_by_lang.values().map(|s| s.stream_id).collect();
        for stream_id in stream_ids {
            ctx.send_system_request(SystemRequest::LspStreamCancel(LspStreamCancel { stream_id }));
        }

        if let Some(overlay) = ctx.active_overlay()
            && (overlay.id == HOVER_OVERLAY_ID || overlay.id == COMPLETION_OVERLAY_ID)
        {
            ctx.clear_overlay();
        }

        self.servers_by_lang.clear();
        self.lang_by_stream.clear();
        self.pending_stream_starts.clear();
        self.docs.clear();
        self.active_completion = None;
        self.pending_reads.clear();
        self.pending_jumps.clear();
    }

    fn on_config_change(
        &mut self,
        settings: Option<&serde_json::Value>,
        ctx: &mut PluginContext<'_>,
    ) {
        let new_configs = parse_lsp_configs(settings);
        let removed_or_changed: Vec<String> = self
            .servers_by_lang
            .iter()
            .filter_map(|(lang, server)| {
                let changed = new_configs.get(lang) != Some(&server.config);
                changed.then(|| lang.clone())
            })
            .collect();

        for lang in removed_or_changed {
            if let Some(stream_id) = self.servers_by_lang.get(&lang).map(|s| s.stream_id) {
                self.cleanup_terminated_stream(stream_id);
                ctx.send_system_request(SystemRequest::LspStreamCancel(LspStreamCancel {
                    stream_id,
                }));
            }
        }

        self.configs = new_configs;
        self.sync_existing_workspace_buffers(ctx);
    }

    fn on_buffer_open(&mut self, buffer_id: BufferId, ctx: &mut PluginContext<'_>) {
        if let Some(buf) = ctx.workspace().buffer(buffer_id)
            && let Some((encoding, pos)) = self.pending_jumps.remove(buf.uri())
        {
            let target_byte = lsp_pos_to_rope_byte(buf.rope(), &pos, encoding);
            let mut tx = Transaction::builder(buffer_id)
                .origin(EditOrigin::Lsp)
                .record_undo(false)
                .set_selections(SelectionSet::single(Selection::cursor(target_byte)));
            if let Some(view) = ctx.active_view()
                && view.buffer_id == buffer_id
            {
                tx = tx.target_view(view.id);
            }
            ctx.queue_transaction(tx.build());
        }
        self.ensure_buffer_tracked(buffer_id, ctx);
    }

    fn on_buffer_save(&mut self, buffer_id: BufferId, ctx: &mut PluginContext<'_>) {
        let Some(buf) = ctx.workspace().buffer(buffer_id) else {
            return;
        };
        let rev = buf.revision();
        let Some(doc) = self.docs.get_mut(&buffer_id) else {
            return;
        };
        if !doc.opened_on_server || doc.last_saved_rev == Some(rev) {
            return;
        }
        let Some(server) = self.servers_by_lang.get(&doc.language_id) else {
            return;
        };
        if server.phase != ServerPhase::Ready {
            return;
        }
        doc.last_saved_rev = Some(rev);
        let msg = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didSave",
            "params": {
                "textDocument": { "uri": doc.uri.as_str() },
                "text": buf.text(),
            }
        });
        send_lsp_json(server.stream_id, &msg, ctx);
    }

    fn on_buffer_close(
        &mut self,
        buffer_id: BufferId,
        _uri: &Uri,
        ctx: &mut PluginContext<'_>,
    ) {
        if self
            .active_completion
            .as_ref()
            .is_some_and(|comp| comp.buffer_id == buffer_id)
        {
            self.active_completion = None;
            if ctx
                .active_overlay()
                .is_some_and(|overlay| overlay.id == COMPLETION_OVERLAY_ID)
            {
                ctx.clear_overlay();
            }
        }

        let Some(doc) = self.docs.remove(&buffer_id) else {
            return;
        };
        if !doc.opened_on_server {
            return;
        }
        let Some(server) = self.servers_by_lang.get(&doc.language_id) else {
            return;
        };
        if server.phase != ServerPhase::Ready {
            return;
        }
        let msg = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didClose",
            "params": {
                "textDocument": { "uri": doc.uri.as_str() }
            }
        });
        send_lsp_json(server.stream_id, &msg, ctx);
    }

    fn on_transaction(&mut self, receipt: &TransactionReceipt, ctx: &mut PluginContext<'_>) {
        if !receipt.text_changed {
            return;
        }
        let buffer_id = receipt.buffer_id;
        let Some(buf) = ctx.workspace().buffer(buffer_id) else {
            return;
        };
        let Some(doc) = self.docs.get_mut(&buffer_id) else {
            return;
        };

        doc.lsp_version = doc.lsp_version.saturating_add(1);
        doc.last_sent_rev = receipt.to_rev;
        let rope = buf.rope().clone();
        doc.last_sent_rope = rope.clone();
        doc.record_snapshot(doc.lsp_version, receipt.to_rev, rope);

        if !doc.opened_on_server {
            return;
        }
        let Some(server) = self.servers_by_lang.get(&doc.language_id) else {
            return;
        };
        if server.phase != ServerPhase::Ready {
            return;
        }

        let msg = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": {
                    "uri": doc.uri.as_str(),
                    "version": doc.lsp_version,
                },
                "contentChanges": [{
                    "text": buf.text(),
                }]
            }
        });
        send_lsp_json(server.stream_id, &msg, ctx);
    }

    fn handle_intent(&mut self, intent: &EditIntent, ctx: &mut PluginContext<'_>) -> PluginDispatch {
        match (ctx.focus_target(), intent) {
            (FocusTarget::Overlay(id), EditIntent::KeyChord(chord)) if id == HOVER_OVERLAY_ID => {
                if matches!(
                    chord.key,
                    KeyCode::Escape | KeyCode::Enter | KeyCode::Char('q')
                ) {
                    ctx.clear_overlay();
                    return PluginDispatch::Handled;
                }
                PluginDispatch::Pass
            }
            (FocusTarget::Overlay(id), EditIntent::KeyChord(chord))
                if id == COMPLETION_OVERLAY_ID =>
            {
                match chord.key {
                    KeyCode::Escape => {
                        self.active_completion = None;
                        ctx.clear_overlay();
                        PluginDispatch::Handled
                    }
                    KeyCode::Down => self.move_completion_selection(CompletionMove::Next, ctx),
                    KeyCode::Char('n') if chord.modifiers.ctrl => {
                        self.move_completion_selection(CompletionMove::Next, ctx)
                    }
                    KeyCode::Up => self.move_completion_selection(CompletionMove::Prev, ctx),
                    KeyCode::Char('p') if chord.modifiers.ctrl => {
                        self.move_completion_selection(CompletionMove::Prev, ctx)
                    }
                    KeyCode::Enter | KeyCode::Tab => self.apply_selected_completion(ctx),
                    _ => PluginDispatch::Pass,
                }
            }
            _ => PluginDispatch::Pass,
        }
    }

    fn handle_command(
        &mut self,
        name: &str,
        args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match name {
            "lsp.hover" | "hover" => self.trigger_buffer_request(LspRequestKind::Hover, ctx),
            "lsp.completion" | "lsp.complete" | "completion" => {
                self.trigger_buffer_request(LspRequestKind::Completion, ctx)
            }
            "lsp.definition" | "lsp.goto_definition" | "definition" => {
                self.trigger_buffer_request(LspRequestKind::Definition, ctx)
            }
            "lsp.completion_select" => {
                if let Some(idx_str) = args.first()
                    && let Ok(idx) = idx_str.parse::<usize>()
                    && let Some(comp) = self.active_completion.as_mut()
                    && idx < comp.items.len()
                {
                    comp.selected_index = idx;
                    ctx.set_overlay(build_completion_overlay(&comp.items, idx));
                }
                PluginDispatch::Handled
            }
            "lsp.completion_accept" | "lsp.confirm" => self.apply_selected_completion(ctx),
            "lsp.dismiss" => {
                self.active_completion = None;
                ctx.clear_overlay();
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
            SystemResponse::LspStreamStarted { stream_id } => {
                if let Some(rid) = id {
                    self.pending_stream_starts.remove(rid);
                }
                self.send_initialize(*stream_id, ctx);
            }
            SystemResponse::LspStreamChunk(chunk) => {
                if id.is_none() {
                    self.handle_lsp_chunk(chunk, ctx);
                }
            }
            SystemResponse::LspStreamExit(exit) => {
                self.cleanup_terminated_stream(exit.stream_id);
            }
            SystemResponse::LspStreamCanceled { stream_id } => {
                self.cleanup_terminated_stream(*stream_id);
            }
            SystemResponse::WriteCasOk { uri, .. } => {
                if let Some(buf_id) = ctx.workspace().buffer_id_for_uri(uri) {
                    self.on_buffer_save(buf_id, ctx);
                }
            }
            SystemResponse::Read {
                uri,
                content,
                base_revision,
                ..
            } => {
                let Some(rid) = id else {
                    return;
                };
                if self.pending_reads.remove(rid).is_none() {
                    return;
                }
                let lang_id = crate::plugin::infer_language_id(uri.path()).map(str::to_owned);
                ctx.queue_view_action(ViewAction::Open {
                    uri: uri.clone(),
                    text: content.clone(),
                    base_revision: Some(base_revision.clone()),
                    language_id: lang_id,
                });
            }
            SystemResponse::Error(err) => {
                if let Some(rid) = id {
                    if let Some(stream_id) = self.pending_stream_starts.remove(rid)
                        && self.lang_by_stream.contains_key(&stream_id)
                    {
                        self.cleanup_terminated_stream(stream_id);
                        ctx.set_status_message(Some(format!(
                            "LSP start failed: {}",
                            err.message
                        )));
                    } else if let Some(uri) = self.pending_reads.remove(rid) {
                        self.pending_jumps.remove(&uri);
                        ctx.set_status_message(Some(format!(
                            "LSP definition open failed: {}",
                            err.message
                        )));
                    }
                }
            }
            _ => {}
        }
    }
}

fn send_lsp_json(stream_id: u64, msg: &serde_json::Value, ctx: &mut PluginContext<'_>) {
    if let Ok(body) = serde_json::to_string(msg) {
        let payload = LspFramer::encode_message(&body);
        ctx.send_system_request(SystemRequest::LspStreamChunk(LspStreamChunk {
            stream_id,
            payload,
            is_stderr: false,
        }));
    }
}

fn build_completion_overlay(items: &[ResolvedCompletionItem], selected_index: usize) -> OverlaySpec {
    let overlay_items = items
        .iter()
        .enumerate()
        .map(|(idx, item)| OverlayItem {
            id: idx.to_string(),
            label: item.label.clone(),
            detail: item.detail.clone(),
        })
        .collect();
    OverlaySpec {
        id: COMPLETION_OVERLAY_ID.to_owned(),
        kind: OverlayKind::Picker,
        title: "Completion".to_owned(),
        prompt: String::new(),
        input: String::new(),
        items: overlay_items,
        selected_index,
        captures_focus: true,
    }
}

fn parse_lsp_configs(settings: Option<&serde_json::Value>) -> BTreeMap<String, LspServerConfig> {
    let mut out = BTreeMap::new();
    let Some(obj) = settings.and_then(serde_json::Value::as_object) else {
        return out;
    };

    let map_source = obj
        .get("servers")
        .and_then(serde_json::Value::as_object)
        .unwrap_or(obj);

    for (lang, val) in map_source {
        if let Ok(cfg) = serde_json::from_value::<LspServerConfig>(val.clone())
            && !cfg.command.trim().is_empty()
        {
            out.insert(lang.clone(), cfg);
        }
    }
    out
}

fn infer_language_id(buf: &Buffer) -> Option<String> {
    if let Some(syntax) = buf.syntax() {
        return Some(syntax.language().id().to_owned());
    }
    crate::plugin::infer_language_id(buf.uri().path()).map(str::to_owned)
}

fn rope_byte_to_lsp_pos(
    rope: &Rope,
    byte_offset: usize,
    encoding: PositionEncoding,
) -> LspPosition {
    let (line, col) = match encoding {
        PositionEncoding::Utf8 => utf8_byte_to_line_col_utf8(rope, byte_offset),
        PositionEncoding::Utf16 => utf8_byte_to_line_col_utf16(rope, byte_offset),
    };
    LspPosition {
        line: u32::try_from(line).unwrap_or(u32::MAX),
        character: u32::try_from(col).unwrap_or(u32::MAX),
    }
}

fn lsp_pos_to_rope_byte(rope: &Rope, pos: &LspPosition, encoding: PositionEncoding) -> usize {
    let line = pos.line as usize;
    let col = pos.character as usize;
    match encoding {
        PositionEncoding::Utf8 => line_col_utf8_to_utf8_byte(rope, line, col),
        PositionEncoding::Utf16 => line_col_utf16_to_utf8_byte(rope, line, col),
    }
}

fn severity_to_token(severity: Option<u32>) -> &'static str {
    match severity {
        Some(2) => "warning",
        Some(3) => "info",
        Some(4) => "hint",
        _ => "error",
    }
}

fn extract_hover_text(result: &serde_json::Value) -> String {
    let Some(contents) = result.get("contents") else {
        return String::new();
    };
    extract_markup_or_marked(contents)
}

fn extract_markup_or_marked(val: &serde_json::Value) -> String {
    if let Some(s) = val.as_str() {
        return s.to_owned();
    }
    if let Some(arr) = val.as_array() {
        let parts: Vec<String> = arr
            .iter()
            .map(extract_markup_or_marked)
            .filter(|s| !s.trim().is_empty())
            .collect();
        return parts.join("\n\n");
    }
    if let Some(obj) = val.as_object()
        && let Some(value) = obj.get("value").and_then(serde_json::Value::as_str)
    {
        return value.to_owned();
    }
    String::new()
}

fn parse_text_edit(val: &serde_json::Value) -> Option<(LspRange, String)> {
    let new_text = val.get("newText")?.as_str()?.to_owned();
    let range_val = val.get("range").or_else(|| val.get("replace"))?;
    let range = serde_json::from_value::<LspRange>(range_val.clone()).ok()?;
    Some((range, new_text))
}

fn parse_definition_location(result: &serde_json::Value) -> Option<(String, LspRange)> {
    if result.is_null() {
        return None;
    }
    if let Some(arr) = result.as_array() {
        let first = arr.first()?;
        return parse_single_location(first);
    }
    parse_single_location(result)
}

fn parse_single_location(val: &serde_json::Value) -> Option<(String, LspRange)> {
    if let Ok(loc) = serde_json::from_value::<LspLocation>(val.clone()) {
        return Some((loc.uri, loc.range));
    }
    if let Ok(link) = serde_json::from_value::<LspLocationLink>(val.clone()) {
        return Some((link.target_uri, link.target_selection_range));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use slimvim_core::Workspace;

    #[test]
    fn lsp_framer_recovers_from_invalid_utf8_header_bytes() {
        let mut framer = LspFramer::new();
        let valid_body = r#"{"jsonrpc":"2.0","id":9,"result":null}"#;
        let valid_frame = LspFramer::encode_message(valid_body);

        framer
            .buf
            .extend_from_slice(b"X-Bad: \xff\xfe\r\n\r\n{\"orphan\":1}");
        assert_eq!(framer.next_message(), Err(LspFrameError::InvalidUtf8));
        assert!(framer.buf.is_empty());
        assert_eq!(
            framer.drain_messages(&valid_frame),
            vec![Ok(valid_body.to_owned())]
        );
    }

    #[test]
    fn lsp_client_removes_pending_stream_starts_on_config_change() {
        use crate::context::PluginContext;
        use crate::host::FocusTarget;
        use crate::theme::ResolvedTheme;

        let uri = Uri::file("/repo/main.rs").unwrap_or_else(|e| panic!("uri: {e}"));
        let mut ws = Workspace::new();
        ws.open_buffer_with_language_id(uri, "fn main() {}\n", None, Some("rust"))
            .unwrap_or_else(|e| panic!("open: {e}"));

        let theme = ResolvedTheme::default();
        let config_file = slimvim_protocol::ConfigFile::default();
        let focus = FocusTarget::None;
        let mut next_id = 1u64;
        let cfg1 = json!({ "servers": { "rust": { "command": "rust-analyzer", "args": [] } } });
        let cfg2 = json!({ "servers": { "rust": { "command": "rust-analyzer", "args": ["--v2"] } } });

        let mut plugin = LspClientPlugin::new();
        {
            let mut ctx = PluginContext::new(
                PLUGIN_ID,
                &ws,
                "normal",
                "",
                &theme,
                &config_file,
                &[],
                &[],
                &[],
                &focus,
                None,
                None,
                Some(&cfg1),
                &mut next_id,
            );
            plugin.on_enable(&mut ctx);
        }
        assert_eq!(plugin.pending_stream_starts.len(), 1);
        let first_req_id = plugin
            .pending_stream_starts
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| panic!("expected first pending start"));

        {
            let mut ctx = PluginContext::new(
                PLUGIN_ID,
                &ws,
                "normal",
                "",
                &theme,
                &config_file,
                &[],
                &[],
                &[],
                &focus,
                None,
                None,
                Some(&cfg2),
                &mut next_id,
            );
            plugin.on_config_change(Some(&cfg2), &mut ctx);
        }
        assert!(!plugin.pending_stream_starts.contains_key(&first_req_id));
        assert_eq!(plugin.pending_stream_starts.len(), 1);
    }
}
