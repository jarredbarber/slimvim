#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use serde_json::json;
use slimvim_core::{
    DecorationKind, EditIntent, KeyChord, KeyCode, KeyModifiers, Selection,
    SelectionSet, Transaction, Workspace,
};
use slimvim_plugins::{
    HostBootstrap, LspClientPlugin, LspFramer, OverlayKind, PluginDispatch,
};
use slimvim_protocol::{
    BaseRevision, ConfigFile, FileMetadata, LspStreamChunk, RequestId, SystemRequest,
    SystemRequestEnvelope, SystemResponse, SystemResponseEnvelope, Uri,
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
