#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use slimvim_core::{
    ByteRange, DeleteDirection, EditIntent, KeyChord, KeyCode, KeyModifiers, Selection, TextIntent,
    Workspace,
};
use slimvim_plugins::fuzzy::{PreparedQuery, fuzzy_match_path};
use slimvim_plugins::{
    ClipboardPlugin, DEFAULT_MAX_SEARCH_RESULTS, FocusTarget, HostBootstrap, ModeTouchPlugin,
    OverlayKind, PickerMode, PickerPlugin,
};
use slimvim_protocol::{
    BaseRevision, FileMetadata, SearchMatch, SearchSubmatch, SystemRequest, SystemResponse,
    SystemResponseEnvelope, Uri,
};

fn chord(key: KeyCode) -> KeyChord {
    KeyChord {
        key,
        modifiers: KeyModifiers::default(),
    }
}

fn char_chord(c: char) -> KeyChord {
    chord(KeyCode::Char(c))
}

fn mem_uri(name: &str) -> Uri {
    Uri::mem(name).unwrap_or_else(|e| panic!("mem uri: {e}"))
}

fn file_uri(path: &str) -> Uri {
    Uri::file(path).unwrap_or_else(|e| panic!("file uri: {e}"))
}

fn test_workspace(text: &str) -> Workspace {
    let mut ws = Workspace::new();
    ws.open_buffer(file_uri("/workspace/main.rs"), text, None, None)
        .unwrap_or_else(|e| panic!("open buffer: {e}"));
    ws
}

#[test]
fn fuzzy_scorer_ranks_filename_boundaries_multi_term_and_handles_long_inputs() {
    let (direct_score, direct_pos) =
        fuzzy_match_path("app", "src/ui/App.ts").unwrap_or_else(|| panic!("expected match"));
    let (scattered_score, _) = fuzzy_match_path("app", "alpha/beta/placeholder/file.txt")
        .unwrap_or_else(|| panic!("expected scattered match"));
    assert!(
        direct_score > scattered_score,
        "direct {direct_score} should beat scattered {scattered_score}"
    );
    assert_eq!(direct_pos, vec![7, 8, 9]);
    assert!(fuzzy_match_path("zzz", "src/ui/App.ts").is_none());

    let (multi_score, _) =
        fuzzy_match_path("ui app", "src/ui/App.ts").unwrap_or_else(|| panic!("multi-term match"));
    assert!(multi_score > 0);
    assert!(fuzzy_match_path("ui missing", "src/ui/App.ts").is_none());

    // Long input triggers greedy fallback (m * n > 16_384) without panicking.
    let long_path = format!("{}/target_module.rs", "deep/nested/folder/".repeat(120));
    let long_query = "deep target_module";
    let (greedy_score, positions) =
        fuzzy_match_path(long_query, &long_path).unwrap_or_else(|| panic!("greedy fallback match"));
    assert!(greedy_score != 0);
    assert!(!positions.is_empty());

    // Multibyte UTF-8 paths must never panic.
    let prepared = PreparedQuery::new("café");
    assert!(!prepared.is_empty());
    assert!(fuzzy_match_path("café", "src/café_menu.rs").is_some());
}

#[test]
fn picker_files_buffers_search_switching_cancellation_and_open_jump() {
    let mut ws = test_workspace("fn main() {}\n");
    ws.open_buffer(
        file_uri("/workspace/lib.rs"),
        "pub fn helper() {}\n",
        None,
        None,
    )
    .unwrap_or_else(|e| panic!("open lib.rs: {e}"));

    let mut host = HostBootstrap::new(ws);
    let picker = PickerPlugin::new().with_root_uri(file_uri("/workspace"));
    host.register_plugin(Box::new(picker), 1)
        .unwrap_or_else(|e| panic!("register picker: {e}"));

    // 1. Open file picker -> emits SystemRequest::List
    host.dispatch_command("picker.files", &[], 2)
        .unwrap_or_else(|e| panic!("picker.files: {e}"));
    assert!(matches!(
        host.focus_target(),
        FocusTarget::Overlay(id) if id == "picker.overlay"
    ));
    let reqs = host.drain_system_requests();
    let list_id = match reqs.first() {
        Some(env) => match &env.request {
            SystemRequest::List { uri, recursive } => {
                assert_eq!(uri, &file_uri("/workspace"));
                assert!(*recursive);
                env.id.clone()
            }
            other => panic!("expected List, got {other:?}"),
        },
        None => panic!("expected List request"),
    };

    // Provide workspace file entries
    let files = vec![
        FileMetadata {
            uri: file_uri("/workspace/alpha/placeholder.txt"),
            byte_len: 10,
            modified_unix_ms: None,
            base_revision: None,
            is_dir: false,
            readonly: false,
        },
        FileMetadata {
            uri: file_uri("/workspace/src/ui/App.ts"),
            byte_len: 20,
            modified_unix_ms: None,
            base_revision: None,
            is_dir: false,
            readonly: false,
        },
        FileMetadata {
            uri: file_uri("/workspace/src"),
            byte_len: 0,
            modified_unix_ms: None,
            base_revision: None,
            is_dir: true,
            readonly: false,
        },
    ];
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(list_id),
            SystemResponse::List {
                uri: file_uri("/workspace"),
                entries: files,
            },
        ),
        3,
    )
    .unwrap_or_else(|e| panic!("handle List: {e}"));

    // Directories are filtered out; typing "app" ranks src/ui/App.ts first.
    for ch in ['a', 'p', 'p'] {
        host.dispatch_intent(EditIntent::KeyChord(char_chord(ch)), 4)
            .unwrap_or_else(|e| panic!("type {ch}: {e}"));
    }
    let overlay = host.active_overlay().unwrap_or_else(|| panic!("overlay"));
    assert_eq!(overlay.kind, OverlayKind::Picker);
    assert_eq!(overlay.input, "app");
    let first_item = overlay.items.first().unwrap_or_else(|| panic!("first item"));
    assert_eq!(first_item.label, "src/ui/App.ts");

    // 2. Switch to Buffers mode via picker.set_mode
    host.dispatch_command("picker.set_mode", &["buffers".to_owned()], 5)
        .unwrap_or_else(|e| panic!("set_mode buffers: {e}"));
    host.dispatch_command("picker.set_query", &["main".to_owned()], 6)
        .unwrap_or_else(|e| panic!("set_query main: {e}"));
    let buf_overlay = host.active_overlay().unwrap_or_else(|| panic!("buf overlay"));
    assert_eq!(buf_overlay.items.len(), 1);
    assert_eq!(
        buf_overlay.items.first().map(|i| i.label.as_str()),
        Some("main.rs")
    );

    // Confirming buffer switches active view back to main.rs and closes overlay.
    host.dispatch_intent(EditIntent::KeyChord(chord(KeyCode::Enter)), 7)
        .unwrap_or_else(|e| panic!("confirm buffer: {e}"));
    assert!(host.active_overlay().is_none());
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.uri()),
        Some(&file_uri("/workspace/main.rs"))
    );

    // 3. Open live Search mode -> typing sends Search and cancels prior Search on query change.
    host.dispatch_command("picker.search", &[], 8)
        .unwrap_or_else(|e| panic!("picker.search: {e}"));
    let _ = host.drain_system_requests();

    host.dispatch_intent(EditIntent::KeyChord(char_chord('f')), 9)
        .unwrap_or_else(|e| panic!("type f: {e}"));
    let reqs_f = host.drain_system_requests();
    let search_id_1 = match reqs_f.first() {
        Some(env) if matches!(env.request, SystemRequest::Search { .. }) => env.id.clone(),
        other => panic!("expected first Search request, got {other:?}"),
    };

    host.dispatch_intent(EditIntent::KeyChord(char_chord('n')), 10)
        .unwrap_or_else(|e| panic!("type n: {e}"));
    let reqs_fn = host.drain_system_requests();
    assert!(
        reqs_fn.iter().any(|env| matches!(
            &env.request,
            SystemRequest::Cancel { target_id } if target_id == &search_id_1
        )),
        "expected Cancel for {search_id_1:?}, got {reqs_fn:?}"
    );
    let search_id_2 = reqs_fn
        .iter()
        .find_map(|env| match &env.request {
            SystemRequest::Search { query, .. } if query == "fn" => Some(env.id.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected second Search request"));

    // Stale match for search_id_1 must be ignored.
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(search_id_1),
            SystemResponse::SearchMatch(SearchMatch {
                uri: file_uri("/workspace/stale.rs"),
                line_number: 1,
                column: 0,
                byte_offset: 0,
                line_text: "stale".to_owned(),
                submatches: vec![SearchSubmatch { start: 0, end: 1 }],
            }),
        ),
        11,
    )
    .unwrap_or_else(|e| panic!("stale match: {e}"));
    assert!(
        host.active_overlay()
            .is_some_and(|ov| ov.items.is_empty()),
        "stale search match should be ignored"
    );

    // Match for search_id_2 populates overlay.
    let target_uri = file_uri("/workspace/target.rs");
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(search_id_2.clone()),
            SystemResponse::SearchMatch(SearchMatch {
                uri: target_uri.clone(),
                line_number: 2,
                column: 4,
                byte_offset: 10,
                line_text: "    fn hit() {}".to_owned(),
                submatches: vec![SearchSubmatch { start: 4, end: 6 }],
            }),
        ),
        12,
    )
    .unwrap_or_else(|e| panic!("valid match: {e}"));
    assert_eq!(
        host.active_overlay().map(|ov| ov.items.len()),
        Some(1)
    );

    // Selecting the search hit requests Read for the unopened file and cancels active Search.
    host.dispatch_intent(EditIntent::KeyChord(chord(KeyCode::Enter)), 13)
        .unwrap_or_else(|e| panic!("select hit: {e}"));
    assert!(host.active_overlay().is_none());
    let reqs_open = host.drain_system_requests();
    assert!(reqs_open.iter().any(|env| matches!(
        &env.request,
        SystemRequest::Cancel { target_id } if target_id == &search_id_2
    )));
    let read_id = reqs_open
        .iter()
        .find_map(|env| match &env.request {
            SystemRequest::Read { uri } if uri == &target_uri => Some(env.id.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected Read request for {target_uri}"));

    // Responding with Read opens the buffer and jumps cursor to line 2 (0-based 1), column 4.
    let file_text = "// line 1\n    fn hit() {}\n";
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_id),
            SystemResponse::Read {
                uri: target_uri.clone(),
                content: file_text.to_owned(),
                base_revision: BaseRevision::new(file_text.len() as u64, "deadbeef"),
                metadata: FileMetadata {
                    uri: target_uri.clone(),
                    byte_len: file_text.len() as u64,
                    modified_unix_ms: None,
                    base_revision: None,
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        14,
    )
    .unwrap_or_else(|e| panic!("handle Read: {e}"));

    let active_view = host
        .workspace()
        .active_view()
        .unwrap_or_else(|| panic!("active view"));
    let active_buf = host
        .workspace()
        .buffer(active_view.buffer_id)
        .unwrap_or_else(|| panic!("active buffer"));
    assert_eq!(active_buf.uri(), &target_uri);
    assert_eq!(active_view.selections().primary().head, 14); // 10 ("// line 1\n") + 4

    // Closing overlay while search is in flight cancels the search request.
    host.dispatch_command("picker.search", &[], 15)
        .unwrap_or_else(|e| panic!("reopen search: {e}"));
    let _ = host.drain_system_requests();
    host.dispatch_intent(EditIntent::KeyChord(char_chord('x')), 16)
        .unwrap_or_else(|e| panic!("type x: {e}"));
    let sid = host
        .drain_system_requests()
        .into_iter()
        .find_map(|e| matches!(e.request, SystemRequest::Search { .. }).then_some(e.id))
        .unwrap_or_else(|| panic!("expected search req"));
    host.dispatch_intent(EditIntent::KeyChord(chord(KeyCode::Escape)), 17)
        .unwrap_or_else(|e| panic!("escape: {e}"));
    assert!(host.active_overlay().is_none());
    let cancel_reqs = host.drain_system_requests();
    assert!(cancel_reqs.iter().any(|e| matches!(
        &e.request,
        SystemRequest::Cancel { target_id } if target_id == &sid
    )));

    // Verify picker can be toggled off cleanly.
    host.disable_plugin("picker", 18)
        .unwrap_or_else(|e| panic!("disable picker: {e}"));
    host.dispatch_command("picker.files", &[], 19)
        .unwrap_or_else(|e| panic!("disabled picker.files: {e}"));
    assert!(host.active_overlay().is_none());
}

#[test]
fn clipboard_copy_cut_paste_across_single_and_multicursor_selections() {
    let ws = test_workspace("alpha beta gamma");
    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(ModeTouchPlugin::new()), 1)
        .unwrap_or_else(|e| panic!("register mode_touch: {e}"));
    host.register_plugin(Box::new(ClipboardPlugin::new()), 2)
        .unwrap_or_else(|e| panic!("register clipboard: {e}"));

    // Select "alpha" (0..5) and "gamma" (11..16)
    host.dispatch_intent(
        EditIntent::Text(TextIntent::SetSelections {
            selections: vec![Selection::new(0, 5), Selection::new(11, 16)],
            primary_index: 1,
        }),
        3,
    )
    .unwrap_or_else(|e| panic!("set multi selections: {e}"));

    // Cut both selections atomically
    host.dispatch_command("clipboard.cut", &[], 4)
        .unwrap_or_else(|e| panic!("cut: {e}"));
    let buf_text = host
        .workspace()
        .active_view()
        .and_then(|v| host.workspace().buffer(v.buffer_id))
        .map(|b| b.text())
        .unwrap_or_default();
    assert_eq!(buf_text, " beta ");
    let cursors: Vec<_> = host
        .workspace()
        .active_view()
        .map(|v| v.selections().selections().iter().map(|s| s.head).collect())
        .unwrap_or_default();
    assert_eq!(cursors, vec![0, 6]);

    // Paste distributed segments back at the 2 cursors
    host.dispatch_command("clipboard.paste", &[], 5)
        .unwrap_or_else(|e| panic!("paste: {e}"));
    let buf_text = host
        .workspace()
        .active_view()
        .and_then(|v| host.workspace().buffer(v.buffer_id))
        .map(|b| b.text())
        .unwrap_or_default();
    assert_eq!(buf_text, "alpha beta gamma");

    // Host-supplied paste replaces single selection
    host.dispatch_intent(
        EditIntent::Text(TextIntent::SetSelections {
            selections: vec![Selection::new(6, 10)],
            primary_index: 0,
        }),
        6,
    )
    .unwrap_or_else(|e| panic!("set single sel: {e}"));
    host.dispatch_command("clipboard.paste", &["DELTA".to_owned()], 7)
        .unwrap_or_else(|e| panic!("host paste: {e}"));
    let buf_text = host
        .workspace()
        .active_view()
        .and_then(|v| host.workspace().buffer(v.buffer_id))
        .map(|b| b.text())
        .unwrap_or_default();
    assert_eq!(buf_text, "alpha DELTA gamma");

    // Copy into internal clipboard then paste at collapsed cursor
    host.dispatch_intent(
        EditIntent::Text(TextIntent::SetSelections {
            selections: vec![Selection::new(0, 5)],
            primary_index: 0,
        }),
        8,
    )
    .unwrap_or_else(|e| panic!("select alpha: {e}"));
    host.dispatch_command("clipboard.copy", &[], 9)
        .unwrap_or_else(|e| panic!("copy: {e}"));
    host.dispatch_intent(
        EditIntent::Text(TextIntent::SetSelections {
            selections: vec![Selection::cursor(17)],
            primary_index: 0,
        }),
        10,
    )
    .unwrap_or_else(|e| panic!("cursor end: {e}"));
    host.dispatch_command("clipboard.paste", &[], 11)
        .unwrap_or_else(|e| panic!("paste alpha: {e}"));
    let buf_text = host
        .workspace()
        .active_view()
        .and_then(|v| host.workspace().buffer(v.buffer_id))
        .map(|b| b.text())
        .unwrap_or_default();
    assert_eq!(buf_text, "alpha DELTA gammaalpha");

    // Toggle clipboard off
    host.disable_plugin("clipboard", 12)
        .unwrap_or_else(|e| panic!("disable clipboard: {e}"));
    let report = host
        .dispatch_command("clipboard.copy", &[], 13)
        .unwrap_or_else(|e| panic!("disabled copy: {e}"));
    assert_eq!(report.dispatch, slimvim_plugins::PluginDispatch::Pass);
}

#[test]
fn mode_touch_handles_all_text_intents_utf16_surrogates_and_undo_redo() {
    // Buffer contains a 4-byte emoji (2 UTF-16 code units) followed by "bc"
    // "a😀bc":
    // bytes: a(0..1), 😀(1..5), b(5..6), c(6..7)
    // utf16: a(0..1), 😀(1..3), b(3..4), c(4..5)
    let ws = test_workspace("a😀bc");
    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(ModeTouchPlugin::new()), 1)
        .unwrap_or_else(|e| panic!("register mode_touch: {e}"));

    // 1. SetSelections + Insert
    host.dispatch_intent(
        EditIntent::Text(TextIntent::SetSelections {
            selections: vec![Selection::cursor(5)],
            primary_index: 0,
        }),
        2,
    )
    .unwrap_or_else(|e| panic!("set selection: {e}"));
    host.dispatch_intent(
        EditIntent::Text(TextIntent::Insert {
            text: "X".to_owned(),
        }),
        3,
    )
    .unwrap_or_else(|e| panic!("insert X: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text())
            .as_deref(),
        Some("a😀Xbc")
    );

    // 2. Delete Backward removes 'X'
    host.dispatch_intent(
        EditIntent::Text(TextIntent::Delete {
            range: None,
            direction: DeleteDirection::Backward,
        }),
        4,
    )
    .unwrap_or_else(|e| panic!("delete backward: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text())
            .as_deref(),
        Some("a😀bc")
    );

    // 3. ReplaceRangeUtf16 across surrogate pair (utf16 1..3 is "😀")
    host.dispatch_intent(
        EditIntent::Text(TextIntent::ReplaceRangeUtf16 {
            start_utf16: 1,
            end_utf16: 3,
            text: "é".to_owned(),
        }),
        5,
    )
    .unwrap_or_else(|e| panic!("replace utf16: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text())
            .as_deref(),
        Some("aébc")
    );

    // 4. CompositionCommit & ReplaceRange (with unaligned byte offsets clamped safely)
    host.dispatch_intent(
        EditIntent::Text(TextIntent::CompositionCommit {
            start_byte: 1,
            end_byte: 3,
            text: "Z".to_owned(),
        }),
        6,
    )
    .unwrap_or_else(|e| panic!("composition commit: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text())
            .as_deref(),
        Some("aZbc")
    );

    host.dispatch_intent(
        EditIntent::Text(TextIntent::ReplaceRange {
            start_byte: 2,
            end_byte: 4,
            text: "YZ".to_owned(),
        }),
        7,
    )
    .unwrap_or_else(|e| panic!("replace range: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text())
            .as_deref(),
        Some("aZYZ")
    );

    // 5. Delete explicit ByteRange & Forward
    host.dispatch_intent(
        EditIntent::Text(TextIntent::Delete {
            range: Some(ByteRange { start: 1, end: 2 }),
            direction: DeleteDirection::Range,
        }),
        8,
    )
    .unwrap_or_else(|e| panic!("delete range: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text())
            .as_deref(),
        Some("aYZ")
    );

    host.dispatch_intent(
        EditIntent::Text(TextIntent::Delete {
            range: None,
            direction: DeleteDirection::Forward,
        }),
        9,
    )
    .unwrap_or_else(|e| panic!("delete forward: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text())
            .as_deref(),
        Some("aZ")
    );

    // 6. Undo / Redo route through core UndoTree
    host.dispatch_intent(EditIntent::Text(TextIntent::Undo), 10)
        .unwrap_or_else(|e| panic!("undo: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text())
            .as_deref(),
        Some("aYZ")
    );
    host.dispatch_intent(EditIntent::Text(TextIntent::Redo), 11)
        .unwrap_or_else(|e| panic!("redo: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text())
            .as_deref(),
        Some("aZ")
    );

    // 7. Toggle off mode_touch -> TextIntent passes
    host.disable_plugin("mode_touch", 12)
        .unwrap_or_else(|e| panic!("disable mode_touch: {e}"));
    let report = host
        .dispatch_intent(
            EditIntent::Text(TextIntent::Insert {
                text: "NOOP".to_owned(),
            }),
            13,
        )
        .unwrap_or_else(|e| panic!("disabled insert: {e}"));
    assert_eq!(report.dispatch, slimvim_plugins::PluginDispatch::Pass);
    let _unused = mem_uri("unused");
}

#[test]
fn mode_touch_multicursor_and_overlay_focus_isolation() {
    let ws = test_workspace("one two");
    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(ModeTouchPlugin::new()), 1)
        .unwrap_or_else(|e| panic!("register mode_touch: {e}"));
    host.register_plugin(
        Box::new(PickerPlugin::new().with_root_uri(file_uri("/workspace"))),
        2,
    )
    .unwrap_or_else(|e| panic!("register picker: {e}"));

    // Multi-cursor insert & backward delete
    host.dispatch_intent(
        EditIntent::Text(TextIntent::SetSelections {
            selections: vec![Selection::cursor(3), Selection::cursor(7)],
            primary_index: 1,
        }),
        3,
    )
    .unwrap_or_else(|e| panic!("set multi cursors: {e}"));
    host.dispatch_intent(
        EditIntent::Text(TextIntent::Insert {
            text: "!".to_owned(),
        }),
        4,
    )
    .unwrap_or_else(|e| panic!("multi insert: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text())
            .as_deref(),
        Some("one! two!")
    );

    host.dispatch_intent(
        EditIntent::Text(TextIntent::Delete {
            range: None,
            direction: DeleteDirection::Backward,
        }),
        5,
    )
    .unwrap_or_else(|e| panic!("multi delete: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text())
            .as_deref(),
        Some("one two")
    );

    // When Picker overlay captures focus, TextIntent goes to PickerPlugin, not ModeTouchPlugin.
    host.dispatch_command("picker.buffers", &[], 6)
        .unwrap_or_else(|e| panic!("open picker.buffers: {e}"));
    host.dispatch_intent(
        EditIntent::Text(TextIntent::Insert {
            text: "main".to_owned(),
        }),
        7,
    )
    .unwrap_or_else(|e| panic!("touch type into picker: {e}"));
    assert_eq!(
        host.active_overlay().map(|ov| ov.input.as_str()),
        Some("main")
    );
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text())
            .as_deref(),
        Some("one two")
    );
}

#[test]
fn picker_default_uses_default_max_search_results_not_zero() {
    let picker = PickerPlugin::default();
    assert_eq!(picker.mode(), PickerMode::default());
    assert_eq!(picker.mode(), PickerMode::Files);

    let ws = test_workspace("fn main() {}\n");
    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(picker), 1)
        .unwrap_or_else(|e| panic!("register default picker: {e}"));

    host.dispatch_command("picker.search", &["needle".to_owned()], 2)
        .unwrap_or_else(|e| panic!("picker.search: {e}"));

    let reqs = host.drain_system_requests();
    assert_eq!(reqs.len(), 1);
    match reqs.first() {
        Some(env) => match &env.request {
            SystemRequest::Search {
                query,
                max_results,
                ..
            } => {
                assert_eq!(query, "needle");
                assert_eq!(*max_results, Some(DEFAULT_MAX_SEARCH_RESULTS));
                assert_ne!(*max_results, Some(0));
            }
            other => panic!("expected Search request, got {other:?}"),
        },
        None => panic!("expected Search request"),
    }
}

#[test]
fn picker_ignores_unmatched_and_canceled_list_responses() {
    let ws = test_workspace("fn main() {}\n");
    let mut host = HostBootstrap::new(ws);
    let picker = PickerPlugin::new().with_root_uri(file_uri("/workspace"));
    host.register_plugin(Box::new(picker), 1)
        .unwrap_or_else(|e| panic!("register picker: {e}"));

    // 1. Open file picker -> captures list_id_1 and populates cached_files with valid.rs
    host.dispatch_command("picker.files", &[], 2)
        .unwrap_or_else(|e| panic!("picker.files: {e}"));
    let list_id_1 = host
        .drain_system_requests()
        .into_iter()
        .find_map(|env| matches!(env.request, SystemRequest::List { .. }).then_some(env.id))
        .unwrap_or_else(|| panic!("expected first List request"));

    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(list_id_1),
            SystemResponse::List {
                uri: file_uri("/workspace"),
                entries: vec![FileMetadata {
                    uri: file_uri("/workspace/valid.rs"),
                    byte_len: 12,
                    modified_unix_ms: None,
                    base_revision: None,
                    is_dir: false,
                    readonly: false,
                }],
            },
        ),
        3,
    )
    .unwrap_or_else(|e| panic!("handle valid List: {e}"));

    // Close overlay (no active_list_request now)
    host.dispatch_intent(EditIntent::KeyChord(chord(KeyCode::Escape)), 4)
        .unwrap_or_else(|e| panic!("close picker: {e}"));
    let _ = host.drain_system_requests();

    // Unmatched List response (id: None and id: Some(unknown)) while idle must be ignored.
    for stale_id in [None, Some(slimvim_protocol::RequestId::Number(999_999))] {
        host.handle_system_response(
            SystemResponseEnvelope::new(
                stale_id,
                SystemResponse::List {
                    uri: file_uri("/workspace"),
                    entries: vec![FileMetadata {
                        uri: file_uri("/workspace/stale_idle.rs"),
                        byte_len: 99,
                        modified_unix_ms: None,
                        base_revision: None,
                        is_dir: false,
                        readonly: false,
                    }],
                },
            ),
            5,
        )
        .unwrap_or_else(|e| panic!("handle idle List: {e}"));
    }

    // Reopen file picker and immediately cancel the new List via Escape -> late response must be ignored.
    host.dispatch_command("picker.files", &[], 6)
        .unwrap_or_else(|e| panic!("reopen picker.files: {e}"));
    let list_id_2 = host
        .drain_system_requests()
        .into_iter()
        .find_map(|env| matches!(env.request, SystemRequest::List { .. }).then_some(env.id))
        .unwrap_or_else(|| panic!("expected second List request"));
    host.dispatch_intent(EditIntent::KeyChord(chord(KeyCode::Escape)), 7)
        .unwrap_or_else(|e| panic!("cancel second List: {e}"));
    let _ = host.drain_system_requests();

    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(list_id_2),
            SystemResponse::List {
                uri: file_uri("/workspace"),
                entries: vec![FileMetadata {
                    uri: file_uri("/workspace/canceled.rs"),
                    byte_len: 50,
                    modified_unix_ms: None,
                    base_revision: None,
                    is_dir: false,
                    readonly: false,
                }],
            },
        ),
        8,
    )
    .unwrap_or_else(|e| panic!("handle canceled List: {e}"));

    // Switch to files mode without issuing a new List (or check cached_files via set_mode from buffers -> files? No, open_with_mode(Files) issues list_id_3, and before list_id_3 responds, cached_files is shown!)
    host.dispatch_command("picker.files", &[], 9)
        .unwrap_or_else(|e| panic!("open files again: {e}"));
    let _ = host.drain_system_requests();
    let overlay = host.active_overlay().unwrap_or_else(|| panic!("overlay"));
    let labels: Vec<&str> = overlay.items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, vec!["valid.rs"]);
}

#[test]
fn mode_vim_and_picker_infer_tsx_and_jsx_language_ids() {
    let ws = test_workspace("fn main() {}\n");
    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(slimvim_plugins::ModeVimPlugin::new()), 1)
        .unwrap_or_else(|e| panic!("register mode_vim: {e}"));

    // Open a .tsx file via :e App.tsx -> language_id must be "tsx" (not "typescript")
    host.dispatch_command("vim.edit", &["App.tsx".to_owned()], 2)
        .unwrap_or_else(|e| panic!("vim.edit App.tsx: {e}"));
    let reqs = host.drain_system_requests();
    let (read_id, tsx_uri) = match reqs.first() {
        Some(env) => match &env.request {
            SystemRequest::Read { uri } => (env.id.clone(), uri.clone()),
            other => panic!("expected Read, got {other:?}"),
        },
        None => panic!("expected Read request"),
    };
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_id),
            SystemResponse::Read {
                uri: tsx_uri.clone(),
                content: "export const App = () => <div />;\n".to_owned(),
                base_revision: BaseRevision::new(34, "tsx1"),
                metadata: FileMetadata {
                    uri: tsx_uri.clone(),
                    byte_len: 34,
                    modified_unix_ms: None,
                    base_revision: None,
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        3,
    )
    .unwrap_or_else(|e| panic!("handle Read tsx: {e}"));

    let buf_id = host
        .workspace()
        .buffer_id_for_uri(&tsx_uri)
        .unwrap_or_else(|| panic!("tsx buffer opened"));
    let buf = host
        .workspace()
        .buffer(buf_id)
        .unwrap_or_else(|| panic!("tsx buffer"));
    assert_eq!(
        buf.syntax().map(|s| s.language().id()),
        Some("tsx"),
        "expected .tsx to infer language_id 'tsx'"
    );

    // Direct unit checks on canonical infer_language_id edge cases
    use slimvim_plugins::infer_language_id;
    assert_eq!(infer_language_id("src/App.tsx"), Some("tsx"));
    assert_eq!(infer_language_id("src/App.TSX"), Some("tsx"));
    assert_eq!(infer_language_id("src/App.jsx"), Some("javascript"));
    assert_eq!(infer_language_id("src/mod.js"), Some("javascript"));
    assert_eq!(infer_language_id("src/mod.mjs"), Some("javascript"));
    assert_eq!(infer_language_id("src/mod.cjs"), Some("javascript"));
    assert_eq!(infer_language_id("docs/README.markdown"), Some("markdown"));
    assert_eq!(infer_language_id("docs/README.md"), Some("markdown"));
    assert_eq!(infer_language_id("rs"), None);
    assert_eq!(infer_language_id("/dir.rs/Makefile"), None);
    assert_eq!(infer_language_id("/dir.rs/.rs"), None);
    assert_eq!(infer_language_id("foo."), None);

    // PreparedCandidate / prepare_path_chars parity check
    use slimvim_plugins::{FuzzyScratch, PreparedCandidate, prepare_path_chars};
    let (chars, lower, fname_start) = prepare_path_chars("src/ui/App.tsx");
    assert_eq!(fname_start, 7);
    assert_eq!(lower.get(7..10), Some(['a', 'p', 'p'].as_slice()));
    let cand = PreparedCandidate::new("src/ui/App.tsx");
    assert_eq!(cand.path_chars, chars);
    assert_eq!(cand.path_lower, lower);
    assert_eq!(cand.filename_start, fname_start);
    let mut scratch = FuzzyScratch::default();
    assert!(cand.match_query(&PreparedQuery::new("app"), &mut scratch).is_some());
}
