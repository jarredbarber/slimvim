#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use serde_json::json;
use slimvim_core::{
    DecorationKind, EditIntent, KeyChord, KeyCode, KeyModifiers, Selection,
    SelectionSet, Transaction, Workspace,
};
use slimvim_plugins::{
    HostBootstrap, LspClientPlugin, LspFrameError, LspFramer, OverlayKind, PluginDispatch,
};
use slimvim_protocol::{
    BaseRevision, ConfigFile, FileMetadata, LspStreamChunk, ProtocolError, RequestId,
    SystemRequest, SystemRequestEnvelope, SystemResponse, SystemResponseEnvelope, Uri,
};

fn file_uri(path: &str) -> Uri {
    Uri::file(path).unwrap_or_else(|e| panic!("uri {path}: {e}"))
}

fn lsp_config_for_rust() -> ConfigFile {
    let mut plugin_settings = serde_json::Map::new();
    plugin_settings.insert(
        "lsp_client".to_owned(),
        json!({
            "servers": {
                "rust": {
                    "command": "rust-analyzer",
                    "args": ["--stdio"]
                }
            }
        }),
    );
    ConfigFile {
        enabled_plugins: vec!["lsp_client".to_owned()],
        plugin_settings,
        ..ConfigFile::default()
    }
}

fn decode_client_lsp_messages(reqs: &[SystemRequestEnvelope]) -> Vec<(u64, serde_json::Value)> {
    let mut framers: std::collections::BTreeMap<u64, LspFramer> = std::collections::BTreeMap::new();
    let mut out = Vec::new();
    for env in reqs {
        if let SystemRequest::LspStreamChunk(chunk) = &env.request
            && !chunk.is_stderr
        {
            let framer = framers.entry(chunk.stream_id).or_default();
            for res in framer.drain_messages(&chunk.payload) {
                let body = res.unwrap_or_else(|e| panic!("decode client lsp frame: {e}"));
                let val: serde_json::Value = serde_json::from_str(&body)
                    .unwrap_or_else(|e| panic!("parse client lsp json: {e}"));
                out.push((chunk.stream_id, val));
            }
        }
    }
    out
}

fn encode_server_chunk(stream_id: u64, msg: &serde_json::Value) -> SystemResponseEnvelope {
    let body = serde_json::to_string(msg).unwrap_or_else(|e| panic!("serialize lsp msg: {e}"));
    let payload = LspFramer::encode_message(&body);
    SystemResponseEnvelope::new(
        None,
        SystemResponse::LspStreamChunk(LspStreamChunk {
            stream_id,
            payload,
            is_stderr: false,
        }),
    )
}

fn setup_initialized_host(
    uri_str: &str,
    initial_text: &str,
    negotiated_encoding: Option<&str>,
) -> (HostBootstrap, u64) {
    let mut ws = Workspace::new();
    ws.open_buffer_with_language_id(file_uri(uri_str), initial_text, None, Some("rust"))
        .unwrap_or_else(|e| panic!("open_buffer: {e}"));

    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(LspClientPlugin::new()), 1)
        .unwrap_or_else(|e| panic!("register lsp_client: {e}"));
    host.apply_config(lsp_config_for_rust(), 2)
        .unwrap_or_else(|e| panic!("apply_config: {e}"));

    let reqs = host.drain_system_requests();
    let start_env = reqs
        .iter()
        .find(|r| matches!(r.request, SystemRequest::LspStreamStart(_)))
        .unwrap_or_else(|| panic!("expected LspStreamStart, got {reqs:?}"));
    let stream_id = match &start_env.request {
        SystemRequest::LspStreamStart(s) => s.stream_id,
        _ => unreachable!(),
    };

    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(start_env.id.clone()),
            SystemResponse::LspStreamStarted { stream_id },
        ),
        3,
    )
    .unwrap_or_else(|e| panic!("handle LspStreamStarted: {e}"));

    let init_reqs = host.drain_system_requests();
    let init_msgs = decode_client_lsp_messages(&init_reqs);
    let init_msg = init_msgs
        .iter()
        .find(|(_, v)| v.get("method").and_then(|m| m.as_str()) == Some("initialize"))
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| panic!("expected initialize request, got {init_msgs:?}"));

    assert_eq!(
        init_msg.pointer("/params/capabilities/general/positionEncodings"),
        Some(&json!(["utf-8", "utf-16"]))
    );

    let init_id = init_msg
        .get("id")
        .cloned()
        .unwrap_or_else(|| panic!("missing initialize id"));

    let mut caps = json!({
        "hoverProvider": true,
        "completionProvider": {},
        "definitionProvider": true,
        "textDocumentSync": 2
    });
    if let Some(enc) = negotiated_encoding
        && let Some(obj) = caps.as_object_mut()
    {
        obj.insert("positionEncoding".to_owned(), json!(enc));
    }

    host.handle_system_response(
        encode_server_chunk(
            stream_id,
            &json!({
                "jsonrpc": "2.0",
                "id": init_id,
                "result": { "capabilities": caps }
            }),
        ),
        4,
    )
    .unwrap_or_else(|e| panic!("handle initialize response: {e}"));

    // Drain initialized + didOpen
    let after_init = decode_client_lsp_messages(&host.drain_system_requests());
    assert!(
        after_init
            .iter()
            .any(|(_, v)| v.get("method").and_then(|m| m.as_str()) == Some("initialized"))
    );
    assert!(
        after_init
            .iter()
            .any(|(_, v)| v.get("method").and_then(|m| m.as_str()) == Some("textDocument/didOpen"))
    );

    (host, stream_id)
}

#[test]
fn lsp_framer_handles_partial_headers_split_utf8_and_coalesced_messages() {
    let body1 = r#"{"jsonrpc":"2.0","method":"test","params":{"text":"🦀"}}"#;
    let body2 = r#"{"jsonrpc":"2.0","id":2,"result":null}"#;
    let wire = format!(
        "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\ncontent-length: {}\r\n\r\n{}Content-Length: {}\r\n\r\n{}",
        body1.len(),
        body1,
        body2.len(),
        body2
    );

    let mut framer = LspFramer::new();
    let mut collected = Vec::new();
    // Feed in small arbitrary UTF-8 slices to exercise partial header & partial multi-byte body.
    let mut idx = 0;
    for ch in wire.chars() {
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        idx += s.len();
        for res in framer.drain_messages(s) {
            collected.push(res.unwrap_or_else(|e| panic!("frame error at {idx}: {e}")));
        }
    }
    assert_eq!(collected, vec![body1.to_owned(), body2.to_owned()]);
}

#[test]
fn lsp_client_negotiates_position_encoding_utf8_preferred_with_utf16_fallback() {
    // Line 0: "let 🦀 = x;"
    // Bytes: "let " (4) + "🦀" (4) + " = " (3) -> byte col 11 for 'x'
    // UTF-16: "let " (4) + "🦀" (2) + " = " (3) -> utf16 col 9 for 'x'
    let text = "let 🦀 = x;\n";

    // 1. Server supports utf-8
    let (mut host_utf8, stream_utf8) =
        setup_initialized_host("/repo/utf8.rs", text, Some("utf-8"));
    let buf_id_8 = host_utf8
        .workspace()
        .buffer_id_for_uri(&file_uri("/repo/utf8.rs"))
        .unwrap_or_else(|| panic!("buf_id"));
    let view_id_8 = host_utf8.workspace().active_view_id().unwrap_or_else(|| panic!("view_id"));
    host_utf8
        .apply_transaction(
            Transaction::builder(buf_id_8)
                .target_view(view_id_8)
                .record_undo(false)
                .set_selections(SelectionSet::single(Selection::cursor(11)))
                .build(),
            5,
        )
        .unwrap_or_else(|e| panic!("move cursor: {e}"));

    let report = host_utf8
        .dispatch_command("lsp.hover", &[], 6)
        .unwrap_or_else(|e| panic!("hover: {e}"));
    assert_eq!(report.dispatch, PluginDispatch::Handled);

    let hover_msgs_8 = decode_client_lsp_messages(&host_utf8.drain_system_requests());
    let hover_pos_8 = hover_msgs_8
        .iter()
        .find(|(sid, v)| {
            *sid == stream_utf8
                && v.get("method").and_then(|m| m.as_str()) == Some("textDocument/hover")
        })
        .and_then(|(_, v)| v.pointer("/params/position"))
        .cloned()
        .unwrap_or_else(|| panic!("missing hover position: {hover_msgs_8:?}"));
    assert_eq!(hover_pos_8, json!({ "line": 0, "character": 11 }));

    // 2. Server omits positionEncoding -> falls back to utf-16
    let (mut host_utf16, stream_utf16) = setup_initialized_host("/repo/utf16.rs", text, None);
    let buf_id_16 = host_utf16
        .workspace()
        .buffer_id_for_uri(&file_uri("/repo/utf16.rs"))
        .unwrap_or_else(|| panic!("buf_id"));
    let view_id_16 = host_utf16
        .workspace()
        .active_view_id()
        .unwrap_or_else(|| panic!("view_id"));
    host_utf16
        .apply_transaction(
            Transaction::builder(buf_id_16)
                .target_view(view_id_16)
                .record_undo(false)
                .set_selections(SelectionSet::single(Selection::cursor(11)))
                .build(),
            5,
        )
        .unwrap_or_else(|e| panic!("move cursor: {e}"));

    host_utf16
        .dispatch_command("lsp.hover", &[], 6)
        .unwrap_or_else(|e| panic!("hover: {e}"));

    let hover_msgs_16 = decode_client_lsp_messages(&host_utf16.drain_system_requests());
    let hover_pos_16 = hover_msgs_16
        .iter()
        .find(|(sid, v)| {
            *sid == stream_utf16
                && v.get("method").and_then(|m| m.as_str()) == Some("textDocument/hover")
        })
        .and_then(|(_, v)| v.pointer("/params/position"))
        .cloned()
        .unwrap_or_else(|| panic!("missing hover position: {hover_msgs_16:?}"));
    assert_eq!(hover_pos_16, json!({ "line": 0, "character": 9 }));
}

#[test]
fn lsp_client_maps_versioned_diagnostics_via_delta_ring_discards_stale_and_handles_unversioned() {
    let initial = "fn main() {\n    let target = 1;\n}\n";
    let (mut host, stream_id) = setup_initialized_host("/repo/diag.rs", initial, Some("utf-8"));
    let buf_id = host
        .workspace()
        .buffer_id_for_uri(&file_uri("/repo/diag.rs"))
        .unwrap_or_else(|| panic!("buf_id"));

    // Edit at byte 0: insert "// hdr\n" (9 bytes) -> version becomes 2, "target" moves down by 9 bytes.
    let header = "// hdr\n";
    host.apply_transaction(
        Transaction::builder(buf_id).replace(0, 0, header).build(),
        10,
    )
    .unwrap_or_else(|e| panic!("insert header: {e}"));
    let _ = host.drain_system_requests();

    // Server publishes diagnostics for version 1: range on line 1 cols 8..14 ("target").
    host.handle_system_response(
        encode_server_chunk(
            stream_id,
            &json!({
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {
                    "uri": "file:///repo/diag.rs",
                    "version": 1,
                    "diagnostics": [{
                        "range": {
                            "start": { "line": 1, "character": 8 },
                            "end": { "line": 1, "character": 14 }
                        },
                        "severity": 1,
                        "message": "unused variable: target"
                    }]
                }
            }),
        ),
        11,
    )
    .unwrap_or_else(|e| panic!("publishDiagnostics v1: {e}"));

    let buf = host.workspace().buffer(buf_id).unwrap_or_else(|| panic!("buf"));
    assert_eq!(buf.decorations().len(), 1);
    let dec = buf.decorations().first().unwrap_or_else(|| panic!("dec"));
    assert_eq!(dec.kind, DecorationKind::Diagnostic);
    assert_eq!(dec.namespace, "lsp_diagnostics");
    assert_eq!(dec.style_token.as_deref(), Some("error"));
    assert_eq!(dec.label.as_deref(), Some("unused variable: target"));
    assert_eq!(
        buf.text().get(dec.start_byte..dec.end_byte),
        Some("target")
    );

    // Push >260 edits so version 1 falls past DeltaRing capacity (256).
    for i in 0..265 {
        host.apply_transaction(
            Transaction::builder(buf_id)
                .replace(0, 0, if i % 2 == 0 { "a" } else { "b" })
                .build(),
            20 + i,
        )
        .unwrap_or_else(|e| panic!("push edit {i}: {e}"));
    }
    let _ = host.drain_system_requests();

    // Send stale version 1 diagnostic -> must be discarded without clearing existing mapped diagnostic.
    host.handle_system_response(
        encode_server_chunk(
            stream_id,
            &json!({
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {
                    "uri": "file:///repo/diag.rs",
                    "version": 1,
                    "diagnostics": [{
                        "range": {
                            "start": { "line": 0, "character": 0 },
                            "end": { "line": 0, "character": 2 }
                        },
                        "severity": 2,
                        "message": "stale warning"
                    }]
                }
            }),
        ),
        300,
    )
    .unwrap_or_else(|e| panic!("stale publishDiagnostics: {e}"));

    let buf_after_stale = host.workspace().buffer(buf_id).unwrap_or_else(|| panic!("buf"));
    assert_eq!(buf_after_stale.decorations().len(), 1);
    assert_eq!(
        buf_after_stale
            .decorations()
            .first()
            .and_then(|d| d.label.as_deref()),
        Some("unused variable: target")
    );

    // Unversioned diagnostic (version omitted) applies best-effort against last sent revision and clamps cleanly.
    host.handle_system_response(
        encode_server_chunk(
            stream_id,
            &json!({
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {
                    "uri": "file:///repo/diag.rs",
                    "diagnostics": [{
                        "range": {
                            "start": { "line": 0, "character": 0 },
                            "end": { "line": 999, "character": 999 }
                        },
                        "severity": 2,
                        "message": "unversioned warning"
                    }]
                }
            }),
        ),
        301,
    )
    .unwrap_or_else(|e| panic!("unversioned publishDiagnostics: {e}"));

    let buf_unv = host.workspace().buffer(buf_id).unwrap_or_else(|| panic!("buf"));
    assert_eq!(buf_unv.decorations().len(), 1);
    let dec_unv = buf_unv.decorations().first().unwrap_or_else(|| panic!("dec"));
    assert_eq!(dec_unv.style_token.as_deref(), Some("warning"));
    assert_eq!(dec_unv.label.as_deref(), Some("unversioned warning"));
    assert_eq!(dec_unv.end_byte, buf_unv.len_bytes());
}

#[test]
fn lsp_client_hover_completion_and_definition_with_stale_discard_and_cross_file_read() {
    let initial = "fn main() {\n    let val = hel;\n}\n";
    let (mut host, stream_id) = setup_initialized_host("/repo/main.rs", initial, Some("utf-8"));
    let buf_id = host
        .workspace()
        .buffer_id_for_uri(&file_uri("/repo/main.rs"))
        .unwrap_or_else(|| panic!("buf_id"));
    let view_id = host.workspace().active_view_id().unwrap_or_else(|| panic!("view_id"));

    // Place cursor after "hel" (byte 29)
    let cursor_after_hel = initial.find("hel;").unwrap_or(0) + 3;
    host.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .record_undo(false)
            .set_selections(SelectionSet::single(Selection::cursor(cursor_after_hel)))
            .build(),
        10,
    )
    .unwrap_or_else(|e| panic!("cursor: {e}"));

    // 1. Hover request & response
    host.dispatch_command("lsp.hover", &[], 11)
        .unwrap_or_else(|e| panic!("hover: {e}"));
    let hover_reqs = decode_client_lsp_messages(&host.drain_system_requests());
    let hover_id = hover_reqs
        .iter()
        .find(|(_, v)| v.get("method").and_then(|m| m.as_str()) == Some("textDocument/hover"))
        .and_then(|(_, v)| v.get("id"))
        .cloned()
        .unwrap_or_else(|| panic!("hover req missing"));

    host.handle_system_response(
        encode_server_chunk(
            stream_id,
            &json!({
                "jsonrpc": "2.0",
                "id": hover_id,
                "result": {
                    "contents": { "kind": "markdown", "value": "fn helper() -> i32" }
                }
            }),
        ),
        12,
    )
    .unwrap_or_else(|e| panic!("hover resp: {e}"));

    let hover_overlay = host
        .active_overlay()
        .unwrap_or_else(|| panic!("expected hover overlay"));
    assert_eq!(hover_overlay.kind, OverlayKind::Popup);
    assert!(hover_overlay.input.contains("fn helper() -> i32"));

    // Escape dismisses hover popup
    host.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::Escape,
            modifiers: KeyModifiers::default(),
        }),
        13,
    )
    .unwrap_or_else(|e| panic!("dismiss hover: {e}"));
    assert!(host.active_overlay().is_none());

    // 2. Completion with in-flight edit mapped via DeltaRing and applied with record_undo(true)
    host.dispatch_command("lsp.completion", &[], 14)
        .unwrap_or_else(|e| panic!("completion: {e}"));
    let comp_reqs = decode_client_lsp_messages(&host.drain_system_requests());
    let comp_id = comp_reqs
        .iter()
        .find(|(_, v)| v.get("method").and_then(|m| m.as_str()) == Some("textDocument/completion"))
        .and_then(|(_, v)| v.get("id"))
        .cloned()
        .unwrap_or_else(|| panic!("completion req missing"));

    // Insert "// prefix\n" at byte 0 while completion is in flight!
    host.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .replace(0, 0, "// prefix\n")
            .build(),
        15,
    )
    .unwrap_or_else(|e| panic!("edit before completion resp: {e}"));
    let _ = host.drain_system_requests();

    // Server responds with textEdit replacing line 1 chars 14..17 ("hel") -> "helper()"
    let hel_col = "    let val = ".len();
    host.handle_system_response(
        encode_server_chunk(
            stream_id,
            &json!({
                "jsonrpc": "2.0",
                "id": comp_id,
                "result": {
                    "isIncomplete": false,
                    "items": [
                        {
                            "label": "helper_other",
                            "detail": "fn()",
                            "insertText": "helper_other()"
                        },
                        {
                            "label": "helper()",
                            "detail": "fn() -> i32",
                            "textEdit": {
                                "range": {
                                    "start": { "line": 1, "character": hel_col },
                                    "end": { "line": 1, "character": hel_col + 3 }
                                },
                                "newText": "helper()"
                            }
                        }
                    ]
                }
            }),
        ),
        16,
    )
    .unwrap_or_else(|e| panic!("completion resp: {e}"));

    let comp_overlay = host
        .active_overlay()
        .unwrap_or_else(|| panic!("expected completion picker overlay"));
    assert_eq!(comp_overlay.kind, OverlayKind::Picker);
    assert_eq!(comp_overlay.items.len(), 2);

    // Move selection down to item 1 ("helper()") and press Enter
    host.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::Down,
            modifiers: KeyModifiers::default(),
        }),
        17,
    )
    .unwrap_or_else(|e| panic!("down: {e}"));
    host.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::Enter,
            modifiers: KeyModifiers::default(),
        }),
        18,
    )
    .unwrap_or_else(|e| panic!("enter: {e}"));

    assert!(host.active_overlay().is_none());
    let text_after_comp = host
        .workspace()
        .buffer(buf_id)
        .map(|b| b.text())
        .unwrap_or_default();
    assert_eq!(
        text_after_comp,
        "// prefix\nfn main() {\n    let val = helper();\n}\n"
    );

    // Completion edit recorded undo: undo reverts completion
    let undo_receipt = host
        .undo(view_id, 19)
        .unwrap_or_else(|e| panic!("undo: {e}"));
    assert!(undo_receipt.is_some());
    assert_eq!(
        host.workspace().buffer(buf_id).map(|b| b.text()).as_deref(),
        Some("// prefix\nfn main() {\n    let val = hel;\n}\n")
    );

    // 3. Cross-file go-to-definition via SystemRequest::Read -> opens lib.rs and jumps cursor
    host.dispatch_command("lsp.definition", &[], 20)
        .unwrap_or_else(|e| panic!("definition: {e}"));
    let def_reqs = decode_client_lsp_messages(&host.drain_system_requests());
    let def_id = def_reqs
        .iter()
        .find(|(_, v)| v.get("method").and_then(|m| m.as_str()) == Some("textDocument/definition"))
        .and_then(|(_, v)| v.get("id"))
        .cloned()
        .unwrap_or_else(|| panic!("definition req missing"));

    let lib_uri = file_uri("/repo/lib.rs");
    host.handle_system_response(
        encode_server_chunk(
            stream_id,
            &json!({
                "jsonrpc": "2.0",
                "id": def_id,
                "result": [{
                    "uri": lib_uri.as_str(),
                    "range": {
                        "start": { "line": 1, "character": 7 },
                        "end": { "line": 1, "character": 13 }
                    }
                }]
            }),
        ),
        21,
    )
    .unwrap_or_else(|e| panic!("definition resp: {e}"));

    let read_reqs = host.drain_system_requests();
    let read_env = read_reqs
        .iter()
        .find(|r| matches!(&r.request, SystemRequest::Read { uri } if uri == &lib_uri))
        .unwrap_or_else(|| panic!("expected SystemRequest::Read for lib.rs, got {read_reqs:?}"));

    let lib_content = "// lib\npub fn helper() -> i32 { 42 }\n";
    let base_rev = BaseRevision::new(lib_content.len() as u64, "abc123");
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_env.id.clone()),
            SystemResponse::Read {
                uri: lib_uri.clone(),
                content: lib_content.to_owned(),
                base_revision: base_rev.clone(),
                metadata: FileMetadata {
                    uri: lib_uri.clone(),
                    byte_len: lib_content.len() as u64,
                    modified_unix_ms: None,
                    base_revision: Some(base_rev),
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        22,
    )
    .unwrap_or_else(|e| panic!("handle Read resp: {e}"));

    // Active view should now point to lib.rs with cursor at line 1, col 7 ("helper")
    let active_view = host.workspace().active_view().unwrap_or_else(|| panic!("active view"));
    let lib_buf_id = host
        .workspace()
        .buffer_id_for_uri(&lib_uri)
        .unwrap_or_else(|| panic!("lib.rs should be open"));
    assert_eq!(active_view.buffer_id, lib_buf_id);
    assert_eq!(
        active_view.selections().primary().head,
        "// lib\npub fn ".len()
    );

    // didOpen should have been sent for lib.rs too
    let after_open = decode_client_lsp_messages(&host.drain_system_requests());
    assert!(after_open.iter().any(|(_, v)| {
        v.get("method").and_then(|m| m.as_str()) == Some("textDocument/didOpen")
            && v.pointer("/params/textDocument/uri") == Some(&json!(lib_uri.as_str()))
    }));
}

#[test]
fn lsp_client_discards_stale_hover_completion_definition_past_delta_ring_floor() {
    let initial = "fn main() {\n    let x = 1;\n}\n";
    let (mut host, stream_id) = setup_initialized_host("/repo/stale.rs", initial, Some("utf-8"));
    let buf_id = host
        .workspace()
        .buffer_id_for_uri(&file_uri("/repo/stale.rs"))
        .unwrap_or_else(|| panic!("buf_id"));
    let view_id = host.workspace().active_view_id().unwrap_or_else(|| panic!("view_id"));

    host.dispatch_command("lsp.hover", &[], 10)
        .unwrap_or_else(|e| panic!("hover: {e}"));
    host.dispatch_command("lsp.completion", &[], 11)
        .unwrap_or_else(|e| panic!("completion: {e}"));
    host.dispatch_command("lsp.definition", &[], 12)
        .unwrap_or_else(|e| panic!("definition: {e}"));

    let reqs = decode_client_lsp_messages(&host.drain_system_requests());
    let find_id = |method: &str| {
        reqs.iter()
            .find(|(_, v)| v.get("method").and_then(|m| m.as_str()) == Some(method))
            .and_then(|(_, v)| v.get("id"))
            .cloned()
            .unwrap_or_else(|| panic!("missing {method}"))
    };
    let hover_id = find_id("textDocument/hover");
    let comp_id = find_id("textDocument/completion");
    let def_id = find_id("textDocument/definition");

    // Push >260 edits so request revisions fall off DeltaRing
    for i in 0..265 {
        host.apply_transaction(
            Transaction::builder(buf_id).replace(0, 0, "x").build(),
            20 + i,
        )
        .unwrap_or_else(|e| panic!("edit {i}: {e}"));
    }
    let _ = host.drain_system_requests();

    // All three stale responses must be discarded cleanly
    host.handle_system_response(
        encode_server_chunk(
            stream_id,
            &json!({ "jsonrpc": "2.0", "id": hover_id, "result": { "contents": "stale" } }),
        ),
        300,
    )
    .unwrap_or_else(|e| panic!("stale hover: {e}"));
    assert!(host.active_overlay().is_none());

    host.handle_system_response(
        encode_server_chunk(
            stream_id,
            &json!({
                "jsonrpc": "2.0",
                "id": comp_id,
                "result": [{ "label": "stale_item", "insertText": "stale_item" }]
            }),
        ),
        301,
    )
    .unwrap_or_else(|e| panic!("stale comp: {e}"));
    assert!(host.active_overlay().is_none());

    let cursor_before_def = host
        .workspace()
        .view(view_id)
        .map(|v| v.selections().primary().head)
        .unwrap_or(0);
    host.handle_system_response(
        encode_server_chunk(
            stream_id,
            &json!({
                "jsonrpc": "2.0",
                "id": def_id,
                "result": {
                    "uri": "file:///repo/stale.rs",
                    "range": {
                        "start": { "line": 1, "character": 8 },
                        "end": { "line": 1, "character": 9 }
                    }
                }
            }),
        ),
        302,
    )
    .unwrap_or_else(|e| panic!("stale def: {e}"));
    assert_eq!(
        host.workspace()
            .view(view_id)
            .map(|v| v.selections().primary().head),
        Some(cursor_before_def)
    );
}

#[test]
fn lsp_client_on_disable_clears_diagnostics_and_cancels_active_streams() {
    let initial = "fn main() {}\n";
    let (mut host, stream_id) = setup_initialized_host("/repo/disable.rs", initial, Some("utf-8"));
    let buf_id = host
        .workspace()
        .buffer_id_for_uri(&file_uri("/repo/disable.rs"))
        .unwrap_or_else(|| panic!("buf_id"));

    // Apply diagnostic first
    host.handle_system_response(
        encode_server_chunk(
            stream_id,
            &json!({
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {
                    "uri": "file:///repo/disable.rs",
                    "version": 1,
                    "diagnostics": [{
                        "range": {
                            "start": { "line": 0, "character": 0 },
                            "end": { "line": 0, "character": 2 }
                        },
                        "severity": 1,
                        "message": "err"
                    }]
                }
            }),
        ),
        10,
    )
    .unwrap_or_else(|e| panic!("diag: {e}"));
    assert_eq!(
        host.workspace()
            .buffer(buf_id)
            .map(|b| b.decorations().len()),
        Some(1)
    );

    // Disable plugin -> clears lsp_diagnostics and cancels stream
    host.disable_plugin("lsp_client", 11)
        .unwrap_or_else(|e| panic!("disable: {e}"));
    assert_eq!(
        host.workspace()
            .buffer(buf_id)
            .map(|b| b.decorations().len()),
        Some(0)
    );
    let cancel_reqs = host.drain_system_requests();
    assert!(cancel_reqs.iter().any(|r| {
        matches!(
            &r.request,
            SystemRequest::LspStreamCancel(c) if c.stream_id == stream_id
        )
    }));
}

#[test]
fn lsp_client_handles_did_save_and_did_close_and_view_reuse_open() {
    let initial = "fn one() {}\n";
    let (mut host, stream_id) = setup_initialized_host("/repo/one.rs", initial, Some("utf-8"));
    let buf1 = host
        .workspace()
        .buffer_id_for_uri(&file_uri("/repo/one.rs"))
        .unwrap_or_else(|| panic!("buf1"));

    // Save buffer 1 -> sends textDocument/didSave
    host.notify_buffer_saved(buf1, 10)
        .unwrap_or_else(|e| panic!("save: {e}"));
    let save_msgs = decode_client_lsp_messages(&host.drain_system_requests());
    assert!(save_msgs.iter().any(|(sid, v)| {
        *sid == stream_id
            && v.get("method").and_then(|m| m.as_str()) == Some("textDocument/didSave")
    }));

    // Open second file via HostBootstrap::open_buffer (reusing existing ViewId) -> sends didOpen
    let uri2 = file_uri("/repo/two.rs");
    let (buf2, _) = host
        .open_buffer(uri2.clone(), "fn two() {}\n", None, Some("rust"), 11)
        .unwrap_or_else(|e| panic!("open two.rs: {e}"));
    let open_msgs = decode_client_lsp_messages(&host.drain_system_requests());
    assert!(open_msgs.iter().any(|(sid, v)| {
        *sid == stream_id
            && v.get("method").and_then(|m| m.as_str()) == Some("textDocument/didOpen")
            && v.pointer("/params/textDocument/uri") == Some(&json!(uri2.as_str()))
    }));

    // Close buffer 2 -> sends didClose
    host.notify_buffer_closed(buf2, &uri2, 12)
        .unwrap_or_else(|e| panic!("close two.rs: {e}"));
    let close_msgs = decode_client_lsp_messages(&host.drain_system_requests());
    assert!(close_msgs.iter().any(|(sid, v)| {
        *sid == stream_id
            && v.get("method").and_then(|m| m.as_str()) == Some("textDocument/didClose")
            && v.pointer("/params/textDocument/uri") == Some(&json!(uri2.as_str()))
    }));

    // Also verify HostBootstrap::handle_system_response works cleanly with RequestId::Number
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(RequestId::Number(999)),
            SystemResponse::LspStreamCanceled { stream_id },
        ),
        13,
    )
    .unwrap_or_else(|e| panic!("canceled resp: {e}"));
}

#[test]
fn lsp_client_same_buffer_definition_maps_forward_across_inflight_edit() {
    let initial = "fn target_fn() {}\nfn main() {\n    target_fn();\n}\n";
    let (mut host, stream_id) = setup_initialized_host("/repo/same.rs", initial, Some("utf-8"));
    let buf_id = host
        .workspace()
        .buffer_id_for_uri(&file_uri("/repo/same.rs"))
        .unwrap_or_else(|| panic!("buf_id"));
    let view_id = host.workspace().active_view_id().unwrap_or_else(|| panic!("view_id"));

    let call_offset = initial.find("target_fn();").unwrap_or(0);
    host.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .record_undo(false)
            .set_selections(SelectionSet::single(Selection::cursor(call_offset)))
            .build(),
        10,
    )
    .unwrap_or_else(|e| panic!("cursor: {e}"));

    host.dispatch_command("lsp.definition", &[], 11)
        .unwrap_or_else(|e| panic!("definition: {e}"));
    let def_reqs = decode_client_lsp_messages(&host.drain_system_requests());
    let def_id = def_reqs
        .iter()
        .find(|(_, v)| v.get("method").and_then(|m| m.as_str()) == Some("textDocument/definition"))
        .and_then(|(_, v)| v.get("id"))
        .cloned()
        .unwrap_or_else(|| panic!("def id"));

    // Insert "// added line\n" at byte 0 while definition request is in flight!
    let prefix = "// added line\n";
    host.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .replace(0, 0, prefix)
            .build(),
        12,
    )
    .unwrap_or_else(|e| panic!("inflight edit: {e}"));
    let _ = host.drain_system_requests();

    // Server responds with old line 0 col 3 ("target_fn")
    host.handle_system_response(
        encode_server_chunk(
            stream_id,
            &json!({
                "jsonrpc": "2.0",
                "id": def_id,
                "result": {
                    "uri": "file:///repo/same.rs",
                    "range": {
                        "start": { "line": 0, "character": 3 },
                        "end": { "line": 0, "character": 12 }
                    }
                }
            }),
        ),
        13,
    )
    .unwrap_or_else(|e| panic!("def resp: {e}"));

    let head = host
        .workspace()
        .view(view_id)
        .map(|v| v.selections().primary().head)
        .unwrap_or(0);
    assert_eq!(head, prefix.len() + 3);
}

#[test]
fn lsp_client_config_reapply_with_inferred_root_uri_does_not_restart_server() {
    let (mut host, stream_id) =
        setup_initialized_host("/repo/main.rs", "fn main() {}\n", Some("utf-8"));
    let _ = host.drain_system_requests();

    // Re-applying identical config where root_uri is None must NOT treat the
    // inferred effective_root_uri as config drift or restart the server.
    host.apply_config(lsp_config_for_rust(), 20)
        .unwrap_or_else(|e| panic!("reapply identical config: {e}"));
    let reqs = host.drain_system_requests();
    assert!(
        !reqs
            .iter()
            .any(|r| matches!(
                r.request,
                SystemRequest::LspStreamCancel(_) | SystemRequest::LspStreamStart(_)
            )),
        "expected no server cancel/restart on identical config, got {reqs:?}"
    );

    // Server stream remains ready and accepts requests.
    host.dispatch_command("lsp.hover", &[], 21)
        .unwrap_or_else(|e| panic!("hover after config reapply: {e}"));
    let hover_msgs = decode_client_lsp_messages(&host.drain_system_requests());
    assert!(
        hover_msgs.iter().any(|(sid, v)| {
            *sid == stream_id
                && v.get("method").and_then(|m| m.as_str()) == Some("textDocument/hover")
        }),
        "expected hover on existing stream {stream_id}, got {hover_msgs:?}"
    );

    // Genuinely modifying server config DOES cancel and restart.
    let mut changed_cfg = lsp_config_for_rust();
    changed_cfg.plugin_settings.insert(
        "lsp_client".to_owned(),
        json!({
            "servers": {
                "rust": {
                    "command": "rust-analyzer",
                    "args": ["--stdio", "--log-file=/tmp/ra.log"]
                }
            }
        }),
    );
    host.apply_config(changed_cfg, 22)
        .unwrap_or_else(|e| panic!("apply modified config: {e}"));
    let restart_reqs = host.drain_system_requests();
    assert!(
        restart_reqs.iter().any(
            |r| matches!(&r.request, SystemRequest::LspStreamCancel(c) if c.stream_id == stream_id)
        ),
        "expected LspStreamCancel for stream {stream_id}, got {restart_reqs:?}"
    );
    assert!(
        restart_reqs
            .iter()
            .any(|r| matches!(&r.request, SystemRequest::LspStreamStart(s) if s.stream_id != stream_id)),
        "expected new LspStreamStart after config change, got {restart_reqs:?}"
    );
}

#[test]
fn lsp_client_treats_initialize_error_as_startup_failure() {
    let mut ws = Workspace::new();
    ws.open_buffer_with_language_id(file_uri("/repo/main.rs"), "fn main() {}\n", None, Some("rust"))
        .unwrap_or_else(|e| panic!("open_buffer: {e}"));

    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(LspClientPlugin::new()), 1)
        .unwrap_or_else(|e| panic!("register lsp_client: {e}"));
    host.apply_config(lsp_config_for_rust(), 2)
        .unwrap_or_else(|e| panic!("apply_config: {e}"));

    let reqs = host.drain_system_requests();
    let start_env = reqs
        .iter()
        .find(|r| matches!(r.request, SystemRequest::LspStreamStart(_)))
        .unwrap_or_else(|| panic!("expected LspStreamStart"));
    let stream_id = match &start_env.request {
        SystemRequest::LspStreamStart(s) => s.stream_id,
        _ => unreachable!(),
    };

    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(start_env.id.clone()),
            SystemResponse::LspStreamStarted { stream_id },
        ),
        3,
    )
    .unwrap_or_else(|e| panic!("LspStreamStarted: {e}"));

    let init_msgs = decode_client_lsp_messages(&host.drain_system_requests());
    let init_id = init_msgs
        .iter()
        .find(|(_, v)| v.get("method").and_then(|m| m.as_str()) == Some("initialize"))
        .and_then(|(_, v)| v.get("id"))
        .cloned()
        .unwrap_or_else(|| panic!("missing initialize id"));

    host.handle_system_response(
        encode_server_chunk(
            stream_id,
            &json!({
                "jsonrpc": "2.0",
                "id": init_id,
                "error": { "code": -32600, "message": "init rejected" }
            }),
        ),
        4,
    )
    .unwrap_or_else(|e| panic!("initialize error response: {e}"));

    let after_reqs = host.drain_system_requests();
    let after_lsp = decode_client_lsp_messages(&after_reqs);
    assert!(
        !after_lsp
            .iter()
            .any(|(_, v)| v.get("method").and_then(|m| m.as_str()) == Some("initialized")),
        "must not send initialized after initialize error: {after_lsp:?}"
    );
    assert!(
        !after_lsp
            .iter()
            .any(|(_, v)| v.get("method").and_then(|m| m.as_str()) == Some("textDocument/didOpen")),
        "must not flush didOpen after initialize error: {after_lsp:?}"
    );
    assert!(
        after_reqs.iter().any(
            |r| matches!(&r.request, SystemRequest::LspStreamCancel(c) if c.stream_id == stream_id)
        ),
        "expected LspStreamCancel after initialize error, got {after_reqs:?}"
    );
    let status = host.status_message().unwrap_or("");
    assert!(
        status.contains("init rejected"),
        "expected status message with initialize error, got {status:?}"
    );

    // Editing after initialize failure must not send didChange on the failed stream.
    let buf_id = host
        .workspace()
        .buffer_id_for_uri(&file_uri("/repo/main.rs"))
        .unwrap_or_else(|| panic!("buf_id"));
    host.apply_transaction(Transaction::builder(buf_id).replace(0, 0, "// x\n").build(), 5)
        .unwrap_or_else(|e| panic!("edit: {e}"));
    let edit_lsp = decode_client_lsp_messages(&host.drain_system_requests());
    assert!(
        edit_lsp.is_empty(),
        "must not send didChange after initialize error: {edit_lsp:?}"
    );

    // Hover must not send textDocument/hover to the failed stream.
    host.dispatch_command("lsp.hover", &[], 6)
        .unwrap_or_else(|e| panic!("hover: {e}"));
    let hover_lsp = decode_client_lsp_messages(&host.drain_system_requests());
    assert!(
        !hover_lsp
            .iter()
            .any(|(sid, v)| *sid == stream_id
                && v.get("method").and_then(|m| m.as_str()) == Some("textDocument/hover")),
        "must not send hover to failed stream {stream_id}: {hover_lsp:?}"
    );
}

#[test]
fn lsp_framer_recovers_cleanly_on_body_too_large_and_malformed_headers() {
    let valid_body = r#"{"jsonrpc":"2.0","id":7,"result":null}"#;
    let valid_frame = LspFramer::encode_message(valid_body);

    // 1. MissingContentLength followed by body with \r\n\r\n, then next valid chunk.
    let mut framer = LspFramer::new();
    let errs = framer.drain_messages("X-Custom: foo\r\n\r\n{\"bad\":true}\r\n\r\n{\"part\":2}");
    assert_eq!(errs, vec![Err(LspFrameError::MissingContentLength)]);
    let recovered = framer.drain_messages(&valid_frame);
    assert_eq!(recovered, vec![Ok(valid_body.to_owned())]);

    // 2. InvalidContentLength followed by body and subsequent valid chunk.
    let errs2 = framer.drain_messages("Content-Length: nope\r\n\r\n{\"broken\":1}");
    assert_eq!(
        errs2,
        vec![Err(LspFrameError::InvalidContentLength("nope".to_owned()))]
    );
    let recovered2 = framer.drain_messages(&valid_frame);
    assert_eq!(recovered2, vec![Ok(valid_body.to_owned())]);

    // 3. BodyTooLarge followed by body bytes and coalesced valid frame.
    let huge_plus_valid = format!(
        "Content-Length: 999999999\r\n\r\n{{\"huge\":1}}{}",
        valid_frame
    );
    let res3 = framer.drain_messages(&huge_plus_valid);
    assert_eq!(
        res3,
        vec![
            Err(LspFrameError::BodyTooLarge(999_999_999)),
            Ok(valid_body.to_owned()),
        ]
    );

    // 4. BodyTooLarge without a trailing frame leaves buffer clean for the next chunk.
    let res4 = framer.drain_messages("Content-Length: 999999999\r\n\r\n{\"huge\":1}");
    assert_eq!(res4, vec![Err(LspFrameError::BodyTooLarge(999_999_999))]);
    assert_eq!(
        framer.drain_messages(&valid_frame),
        vec![Ok(valid_body.to_owned())]
    );
}

#[test]
fn lsp_client_cleans_active_completion_on_buffer_close_and_reopens_after_stream_canceled() {
    let (mut host, stream_id) =
        setup_initialized_host("/repo/one.rs", "fn main() {\n    he\n}\n", Some("utf-8"));
    let buf1 = host
        .workspace()
        .buffer_id_for_uri(&file_uri("/repo/one.rs"))
        .unwrap_or_else(|| panic!("buf1"));
    let view_id = host.workspace().active_view_id().unwrap_or_else(|| panic!("view_id"));

    // Open a second Rust buffer so buf2 is on the active view, while buf1 remains open.
    let uri2 = file_uri("/repo/two.rs");
    let (buf2, _) = host
        .open_buffer(uri2.clone(), "fn two() {\n    he\n}\n", None, Some("rust"), 10)
        .unwrap_or_else(|e| panic!("open two.rs: {e}"));
    let _ = host.drain_system_requests();

    // Trigger completion on buf2.
    let cursor = "fn two() {\n    he".len();
    host.apply_transaction(
        Transaction::builder(buf2)
            .target_view(view_id)
            .record_undo(false)
            .set_selections(SelectionSet::single(Selection::cursor(cursor)))
            .build(),
        11,
    )
    .unwrap_or_else(|e| panic!("move cursor: {e}"));

    host.dispatch_command("lsp.completion", &[], 12)
        .unwrap_or_else(|e| panic!("completion: {e}"));
    let comp_reqs = decode_client_lsp_messages(&host.drain_system_requests());
    let comp_id = comp_reqs
        .iter()
        .find(|(_, v)| v.get("method").and_then(|m| m.as_str()) == Some("textDocument/completion"))
        .and_then(|(_, v)| v.get("id"))
        .cloned()
        .unwrap_or_else(|| panic!("missing completion id"));

    host.handle_system_response(
        encode_server_chunk(
            stream_id,
            &json!({
                "jsonrpc": "2.0",
                "id": comp_id,
                "result": [
                    { "label": "hello", "insertText": "hello()" },
                    { "label": "help", "insertText": "help()" }
                ]
            }),
        ),
        13,
    )
    .unwrap_or_else(|e| panic!("completion resp: {e}"));

    assert!(host.active_overlay().is_some());

    // Exercise Ctrl-n / Ctrl-p navigation while overlay is open.
    host.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::Char('n'),
            modifiers: KeyModifiers {
                ctrl: true,
                ..KeyModifiers::default()
            },
        }),
        14,
    )
    .unwrap_or_else(|e| panic!("ctrl-n: {e}"));
    assert_eq!(host.active_overlay().map(|o| o.selected_index), Some(1));
    host.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::Char('p'),
            modifiers: KeyModifiers {
                ctrl: true,
                ..KeyModifiers::default()
            },
        }),
        15,
    )
    .unwrap_or_else(|e| panic!("ctrl-p: {e}"));
    assert_eq!(host.active_overlay().map(|o| o.selected_index), Some(0));

    // Closing unrelated buffer buf1 must keep buf2's completion overlay intact.
    host.notify_buffer_closed(buf1, &file_uri("/repo/one.rs"), 16)
        .unwrap_or_else(|e| panic!("close buf1: {e}"));
    assert!(
        host.active_overlay().is_some(),
        "closing unrelated buffer should not clear completion overlay"
    );

    // Closing buf2 (which owns the active completion) must clear active_completion + overlay.
    host.notify_buffer_closed(buf2, &uri2, 17)
        .unwrap_or_else(|e| panic!("close buf2: {e}"));
    assert!(
        host.active_overlay().is_none(),
        "closing owning buffer should clear completion overlay"
    );

    // Reopen buf2, cancel the stream via LspStreamCanceled, then re-apply config and verify didOpen is sent again.
    let (_buf2_again, _) = host
        .open_buffer(uri2.clone(), "fn two() {}\n", None, Some("rust"), 18)
        .unwrap_or_else(|e| panic!("reopen two.rs: {e}"));
    let _ = host.drain_system_requests();

    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(RequestId::Number(777)),
            SystemResponse::LspStreamCanceled { stream_id },
        ),
        19,
    )
    .unwrap_or_else(|e| panic!("LspStreamCanceled: {e}"));

    // Applying config restarts server for existing open buf2_again.
    host.apply_config(lsp_config_for_rust(), 20)
        .unwrap_or_else(|e| panic!("reapply config after cancel: {e}"));
    let restart_reqs = host.drain_system_requests();
    let start_env2 = restart_reqs
        .iter()
        .find(|r| matches!(r.request, SystemRequest::LspStreamStart(_)))
        .unwrap_or_else(|| panic!("expected new LspStreamStart after LspStreamCanceled"));
    let stream_id_2 = match &start_env2.request {
        SystemRequest::LspStreamStart(s) => s.stream_id,
        _ => unreachable!(),
    };
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(start_env2.id.clone()),
            SystemResponse::LspStreamStarted {
                stream_id: stream_id_2,
            },
        ),
        21,
    )
    .unwrap_or_else(|e| panic!("LspStreamStarted 2: {e}"));
    let init_msgs_2 = decode_client_lsp_messages(&host.drain_system_requests());
    let init_id_2 = init_msgs_2
        .iter()
        .find(|(_, v)| v.get("method").and_then(|m| m.as_str()) == Some("initialize"))
        .and_then(|(_, v)| v.get("id"))
        .cloned()
        .unwrap_or_else(|| panic!("missing initialize 2 id"));

    host.handle_system_response(
        encode_server_chunk(
            stream_id_2,
            &json!({
                "jsonrpc": "2.0",
                "id": init_id_2,
                "result": { "capabilities": {} }
            }),
        ),
        22,
    )
    .unwrap_or_else(|e| panic!("init resp 2: {e}"));

    let after_reinit = decode_client_lsp_messages(&host.drain_system_requests());
    assert!(
        after_reinit.iter().any(|(sid, v)| {
            *sid == stream_id_2
                && v.get("method").and_then(|m| m.as_str()) == Some("textDocument/didOpen")
                && v.pointer("/params/textDocument/uri") == Some(&json!(uri2.as_str()))
        }),
        "expected didOpen on restarted server after LspStreamCanceled, got {after_reinit:?}"
    );
}

#[test]
fn lsp_client_ignores_stale_error_for_canceled_pending_stream_start() {
    let mut ws = Workspace::new();
    ws.open_buffer_with_language_id(file_uri("/repo/main.rs"), "fn main() {}\n", None, Some("rust"))
        .unwrap_or_else(|e| panic!("open_buffer: {e}"));

    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(LspClientPlugin::new()), 1)
        .unwrap_or_else(|e| panic!("register: {e}"));
    host.apply_config(lsp_config_for_rust(), 2)
        .unwrap_or_else(|e| panic!("apply_config 1: {e}"));
    let reqs1 = host.drain_system_requests();
    let start_env1 = reqs1
        .iter()
        .find(|r| matches!(r.request, SystemRequest::LspStreamStart(_)))
        .unwrap_or_else(|| panic!("expected start 1"));
    let stream1 = match &start_env1.request {
        SystemRequest::LspStreamStart(s) => s.stream_id,
        _ => unreachable!(),
    };

    // Change config before stream1 finishes starting.
    let mut cfg2 = lsp_config_for_rust();
    cfg2.plugin_settings.insert(
        "lsp_client".to_owned(),
        json!({
            "servers": {
                "rust": { "command": "rust-analyzer", "args": ["--stdio", "-v"] }
            }
        }),
    );
    host.apply_config(cfg2, 3)
        .unwrap_or_else(|e| panic!("apply_config 2: {e}"));
    let reqs2 = host.drain_system_requests();
    assert!(reqs2.iter().any(
        |r| matches!(&r.request, SystemRequest::LspStreamCancel(c) if c.stream_id == stream1)
    ));
    let start_env2 = reqs2
        .iter()
        .find(|r| matches!(r.request, SystemRequest::LspStreamStart(_)))
        .unwrap_or_else(|| panic!("expected start 2"));
    let stream2 = match &start_env2.request {
        SystemRequest::LspStreamStart(s) => s.stream_id,
        _ => unreachable!(),
    };

    // Late Error for start_env1 must be ignored cleanly and not disturb stream2.
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(start_env1.id.clone()),
            SystemResponse::Error(ProtocolError {
                code: slimvim_protocol::ErrorCode::NotFound,
                message: "stale start failed".to_owned(),
                retryable: false,
            }),
        ),
        4,
    )
    .unwrap_or_else(|e| panic!("late error 1: {e}"));
    assert!(host.status_message().is_none());

    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(start_env2.id.clone()),
            SystemResponse::LspStreamStarted { stream_id: stream2 },
        ),
        5,
    )
    .unwrap_or_else(|e| panic!("start 2: {e}"));
    let init2 = decode_client_lsp_messages(&host.drain_system_requests());
    assert!(
        init2
            .iter()
            .any(|(sid, v)| *sid == stream2
                && v.get("method").and_then(|m| m.as_str()) == Some("initialize")),
        "expected stream2 to initialize cleanly, got {init2:?}"
    );
}
