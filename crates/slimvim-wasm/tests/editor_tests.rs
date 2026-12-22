#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::fs;
use std::path::PathBuf;

use slimvim_core::{DeleteDirection, EditIntent, KeyChord, KeyCode, KeyModifiers, TextIntent};
use slimvim_protocol::{
    BaseRevision, ConflictInfo, ErrorCode, FileMetadata, ProtocolError, SystemRequestEnvelope,
    SystemResponse, SystemResponseEnvelope, Uri, WatchEvent,
};
use slimvim_render::frame::LayerKind;
use slimvim_wasm::engine::EditorEngine;

fn load_primary_font() -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/public/fonts/JetBrainsMono-Regular.ttf");
    fs::read(path).expect("read JetBrainsMono-Regular.ttf")
}

#[test]
fn editor_engine_opens_edits_renders_and_marks_saved() {
    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(800, 600);

    let rev0 = BaseRevision::new(5, "abc");
    engine
        .open_document("file:///tmp/hello.txt", "hello", Some(rev0.clone()), None)
        .unwrap();

    assert_eq!(engine.active_text(), "hello");
    assert!(!engine.is_dirty());
    assert!(engine.row_text(0).contains("hello"));
    assert!(!engine.glyph_slice().is_empty());
    assert!(!engine.overlay_slice().is_empty());

    // Enter Insert mode, move to end of line, and type " world"
    engine
        .apply_edit_intent_json(&key_intent_json(KeyCode::Char('i')))
        .unwrap();
    let end_intent = serde_json::to_string(&EditIntent::KeyChord(KeyChord {
        key: KeyCode::End,
        modifiers: KeyModifiers::default(),
    }))
    .unwrap();
    assert!(engine.apply_edit_intent_json(&end_intent).unwrap());

    let insert_intent = serde_json::to_string(&EditIntent::Text(TextIntent::Insert {
        text: " world".to_owned(),
    }))
    .unwrap();
    assert!(engine.apply_edit_intent_json(&insert_intent).unwrap());
    assert_eq!(engine.active_text(), "hello world");
    assert!(engine.is_dirty());
    assert!(engine.row_text(0).contains("hello world"));

    // Backspace deletes 'd'
    let bs_intent = serde_json::to_string(&EditIntent::Text(TextIntent::Delete {
        range: None,
        direction: DeleteDirection::Backward,
    }))
    .unwrap();
    assert!(engine.apply_edit_intent_json(&bs_intent).unwrap());
    assert_eq!(engine.active_text(), "hello worl");

    // Mark saved updates base revision and clears dirty flag
    let rev1 = BaseRevision::new(10, "def");
    engine.mark_saved(Some(rev1.clone())).unwrap();
    assert!(!engine.is_dirty());
    assert_eq!(engine.base_revision(), Some(rev1));
}

#[test]
fn editor_engine_emits_wal_snapshot_tx_undo_clear_enforces_readonly_and_replays() {
    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(800, 600);

    let rev0 = BaseRevision::new(5, "sha_init");
    engine
        .open_document("file:///tmp/wal_doc.rs", "hello", Some(rev0.clone()), Some("rust"))
        .unwrap();

    // Enter Insert mode so End moves to line end; clean cursor navigation must not dirty the buffer or emit WAL records
    engine
        .apply_edit_intent_json(&key_intent_json(KeyCode::Char('i')))
        .unwrap();
    let end_intent = serde_json::to_string(&EditIntent::KeyChord(KeyChord {
        key: KeyCode::End,
        modifiers: KeyModifiers::default(),
    }))
    .unwrap();
    engine.apply_edit_intent_json(&end_intent).unwrap();
    assert!(!engine.is_dirty());
    assert_eq!(engine.pending_wal_op_count(), 0);

    // First dirty edit emits Snapshot + Tx
    let ins1 = serde_json::to_string(&EditIntent::Text(TextIntent::Insert {
        text: " world".to_owned(),
    }))
    .unwrap();
    assert!(engine.apply_edit_intent_json(&ins1).unwrap());
    assert!(engine.is_dirty());
    assert_eq!(engine.pending_wal_op_count(), 2);

    let mut wal_stream = Vec::new();
    let op1 = engine.pop_wal_op().unwrap();
    assert_eq!(op1.kind, "snapshot");
    assert_eq!(op1.uri, "file:///tmp/wal_doc.rs");
    wal_stream.extend_from_slice(&engine.take_wal_frame_bytes());

    let op2 = engine.pop_wal_op().unwrap();
    assert_eq!(op2.kind, "tx");
    wal_stream.extend_from_slice(&engine.take_wal_frame_bytes());

    // Second edit + undo emit Tx entries without re-emitting Snapshot
    let ins2 = serde_json::to_string(&EditIntent::Text(TextIntent::Insert {
        text: "!".to_owned(),
    }))
    .unwrap();
    assert!(engine.apply_edit_intent_json(&ins2).unwrap());
    assert_eq!(engine.pending_wal_op_count(), 1);
    let op3 = engine.pop_wal_op().unwrap();
    assert_eq!(op3.kind, "tx");
    wal_stream.extend_from_slice(&engine.take_wal_frame_bytes());

    let undo = serde_json::to_string(&EditIntent::Text(TextIntent::Undo)).unwrap();
    assert!(engine.apply_edit_intent_json(&undo).unwrap());
    assert_eq!(engine.active_text(), "hello world");
    let op4 = engine.pop_wal_op().unwrap();
    assert_eq!(op4.kind, "tx");
    wal_stream.extend_from_slice(&engine.take_wal_frame_bytes());
    assert_eq!(engine.pending_wal_op_count(), 0);

    // Replay WAL stream into a fresh EditorEngine (simulating crash/reload)
    let mut restored = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    restored.resize(800, 600);
    let report = restored.replay_wal_bytes(&wal_stream).unwrap();
    assert_eq!(report.restored_uris.len(), 1);
    assert_eq!(restored.active_uri().as_deref(), Some("file:///tmp/wal_doc.rs"));
    assert_eq!(restored.active_text(), "hello world");
    assert!(restored.is_dirty());
    assert_eq!(restored.base_revision(), Some(rev0));
    assert_eq!(restored.pending_wal_op_count(), 0);

    // Undo tree survived replay: Redo restores "!"
    let redo = serde_json::to_string(&EditIntent::Text(TextIntent::Redo)).unwrap();
    assert!(restored.apply_edit_intent_json(&redo).unwrap());
    assert_eq!(restored.active_text(), "hello world!");
    // New edit after replay emits only Tx (not a duplicate Snapshot)
    assert_eq!(restored.pending_wal_op_count(), 1);
    assert_eq!(restored.pop_wal_op().unwrap().kind, "tx");
    // Ensure Normal mode for read-only navigation test
    assert_eq!(restored.active_mode(), "normal");

    // Read-only mode blocks mutations cleanly, and cursor navigation in a dirty buffer emits zero WAL ops
    restored.set_read_only(true);
    assert!(restored.is_read_only());
    assert!(!restored.apply_edit_intent_json(&ins2).unwrap());
    assert!(!restored.apply_edit_intent_json(&undo).unwrap());
    assert_eq!(restored.active_text(), "hello world!");
    assert_eq!(restored.pending_wal_op_count(), 0);

    let left_intent = serde_json::to_string(&EditIntent::KeyChord(KeyChord {
        key: KeyCode::Left,
        modifiers: KeyModifiers::default(),
    }))
    .unwrap();
    let home_intent = serde_json::to_string(&EditIntent::KeyChord(KeyChord {
        key: KeyCode::Home,
        modifiers: KeyModifiers::default(),
    }))
    .unwrap();
    assert!(restored.apply_edit_intent_json(&left_intent).unwrap());
    assert!(restored.apply_edit_intent_json(&home_intent).unwrap());
    assert!(restored.apply_edit_intent_json(&end_intent).unwrap());
    assert_eq!(restored.pending_wal_op_count(), 0);

    // Leaving read-only and calling mark_saved clears dirty and emits Clear op
    restored.set_read_only(false);
    let rev1 = BaseRevision::new(12, "sha_saved");
    restored.mark_saved(Some(rev1.clone())).unwrap();
    assert!(!restored.is_dirty());
    assert_eq!(restored.base_revision(), Some(rev1));
    let clear_op = restored.pop_wal_op().unwrap();
    assert_eq!(clear_op.kind, "clear");
    assert_eq!(clear_op.uri, "file:///tmp/wal_doc.rs");
}

fn key_intent_json(key: KeyCode) -> String {
    serde_json::to_string(&EditIntent::KeyChord(KeyChord {
        key,
        modifiers: KeyModifiers::default(),
    }))
    .unwrap()
}

fn insert_intent_json(text: &str) -> String {
    serde_json::to_string(&EditIntent::Text(TextIntent::Insert {
        text: text.to_owned(),
    }))
    .unwrap()
}

#[test]
fn editor_engine_scrolls_horizontally_when_typing_and_moving_with_gutter() {
    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(170, 200);
    engine
        .open_document("file:///tmp/hscroll.txt", "", None, None)
        .unwrap();

    let total_cols = engine.cols();
    let gutter_cols = engine.gutter_cols();
    assert_eq!(engine.cursor_visual_col(), Some(gutter_cols));
    assert!(gutter_cols > 0, "expected active gutter at width 170px");
    let text_cols = total_cols - gutter_cols;
    assert_eq!(engine.active_viewport().unwrap().width_cols, text_cols);
    assert_eq!(engine.active_viewport().unwrap().scroll_col, 0);
    assert!(text_cols >= 8, "unexpectedly narrow text_cols: {text_cols}");

    // Enter Insert mode so character typing places the cursor past the last inserted char
    engine
        .apply_edit_intent_json(&key_intent_json(KeyCode::Char('i')))
        .unwrap();

    // Type (text_cols - 1) chars: cursor reaches rightmost text column without scrolling yet
    let alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let prefix: String = alphabet.chars().take(text_cols - 1).collect();
    for ch in prefix.chars() {
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        assert!(engine.apply_edit_intent_json(&insert_intent_json(s)).unwrap());
    }
    assert_eq!(engine.cursor_visual_col(), Some(total_cols - 1));
    assert_eq!(engine.active_viewport().unwrap().scroll_col, 0);
    assert_eq!(engine.row_text(0), prefix);

    // Typing one more char places cursor at display col == text_cols, which must scroll right by 1
    let boundary_ch = alphabet.chars().nth(text_cols - 1).unwrap();
    assert!(
        engine
            .apply_edit_intent_json(&insert_intent_json(&boundary_ch.to_string()))
            .unwrap()
    );
    assert_eq!(engine.active_viewport().unwrap().scroll_col, 1);
    assert_eq!(
        engine.cursor_visual_col(),
        Some(total_cols - 1),
        "cursor should remain visible at rightmost column when hitting text_cols"
    );
    assert!(
        !engine.row_text(0).starts_with('A'),
        "viewport should have scrolled horizontally past 'A': {:?}",
        engine.row_text(0)
    );

    // Type 4 more chars and confirm horizontal scroll keeps tracking
    for i in 0..4 {
        let ch = alphabet.chars().nth(text_cols + i).unwrap();
        assert!(
            engine
                .apply_edit_intent_json(&insert_intent_json(&ch.to_string()))
                .unwrap()
        );
        assert_eq!(engine.cursor_visual_col(), Some(total_cols - 1));
    }

    // Home scrolls all the way back left
    assert!(engine.apply_edit_intent_json(&key_intent_json(KeyCode::Home)).unwrap());
    assert_eq!(engine.active_viewport().unwrap().scroll_col, 0);
    assert_eq!(engine.cursor_visual_col(), Some(gutter_cols));
    assert!(
        engine.row_text(0).starts_with(&prefix),
        "Home should scroll back to start of line: {:?}",
        engine.row_text(0)
    );

    // End scrolls right to keep end-of-line cursor visible
    assert!(engine.apply_edit_intent_json(&key_intent_json(KeyCode::End)).unwrap());
    assert_eq!(engine.cursor_visual_col(), Some(total_cols - 1));

    // Stepping Left past the left edge of the scrolled window scrolls back left column-by-column
    for _ in 0..(text_cols + 4) {
        engine.apply_edit_intent_json(&key_intent_json(KeyCode::Left)).unwrap();
        let col = engine
            .cursor_visual_col()
            .expect("cursor must stay visible while moving Left");
        assert!(col >= gutter_cols && col < total_cols);
    }
    assert_eq!(engine.cursor_visual_col(), Some(gutter_cols));
    assert!(engine.row_text(0).starts_with(&prefix));
}

#[test]
fn editor_engine_horizontal_scroll_handles_tabs_utf8_gutter_growth_and_resize() {
    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(170, 200);

    // 1. Tab expansion: 5 tabs = 20 display cols + "xyz" = 23 display cols (> text_cols)
    engine
        .open_document("file:///tmp/tabs.txt", "\t\t\t\t\txyz", None, None)
        .unwrap();
    engine.apply_edit_intent_json(&key_intent_json(KeyCode::Char('i'))).unwrap();
    let total_cols = engine.cols();
    let gutter_cols = engine.cursor_visual_col().unwrap();
    let text_cols = total_cols - gutter_cols;
    assert!(text_cols < 23);

    assert!(engine.apply_edit_intent_json(&key_intent_json(KeyCode::End)).unwrap());
    assert_eq!(
        engine.cursor_visual_col(),
        Some(total_cols - 1),
        "End on tab-indented line must scroll horizontally using expanded tab width"
    );
    assert!(
        engine.row_text(0).ends_with("xyz"),
        "scrolled tab line should display trailing 'xyz', got {:?}",
        engine.row_text(0)
    );

    // 2. Multi-byte UTF-8: 22 'é' chars (44 UTF-8 bytes, 22 display cols)
    let utf8_line = "é".repeat(22);
    engine
        .open_document("file:///tmp/utf8.txt", &utf8_line, None, None)
        .unwrap();
    engine.apply_edit_intent_json(&key_intent_json(KeyCode::Char('i'))).unwrap();
    assert!(engine.apply_edit_intent_json(&key_intent_json(KeyCode::End)).unwrap());
    assert_eq!(engine.cursor_visual_col(), Some(total_cols - 1));
    assert_eq!(engine.active_viewport().unwrap().scroll_col, 23 - text_cols);
    // Must not over-scroll by byte count (44); visible slice has (text_cols - 1) 'é' chars
    assert_eq!(engine.row_text(0).chars().count(), text_cols - 1);

    // 3. Gutter digit growth (9 -> 10 lines): cursor at right edge stays visible after adding line 10
    let mut nine_lines = (1..=9)
        .map(|i| format!("line{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    nine_lines.push_str(&"z".repeat(25));
    engine
        .open_document("file:///tmp/lines.txt", &nine_lines, None, None)
        .unwrap();
    engine.apply_edit_intent_json(&key_intent_json(KeyCode::Char('i'))).unwrap();
    // Move to last line and End
    for _ in 0..8 {
        engine.apply_edit_intent_json(&key_intent_json(KeyCode::Down)).unwrap();
    }
    engine.apply_edit_intent_json(&key_intent_json(KeyCode::End)).unwrap();
    assert_eq!(engine.cursor_visual_col(), Some(total_cols - 1));
    // Insert a newline at the end to grow buffer from 9 lines to 10 lines (gutter_cols 3 -> 4),
    // then go back Up and End.
    engine.apply_edit_intent_json(&key_intent_json(KeyCode::Enter)).unwrap();
    engine.apply_edit_intent_json(&key_intent_json(KeyCode::Up)).unwrap();
    engine.apply_edit_intent_json(&key_intent_json(KeyCode::End)).unwrap();
    assert_eq!(engine.gutter_cols(), gutter_cols + 1);
    assert_eq!(engine.active_viewport().unwrap().width_cols, text_cols - 1);
    assert_eq!(
        engine.cursor_visual_col(),
        Some(total_cols - 1),
        "cursor must stay visible after gutter widens from 1 to 2 digits"
    );

    // 4. Shrinking window width keeps cursor visible
    engine.resize(120, 200);
    let narrow_cols = engine.cols();
    assert!(narrow_cols < total_cols);
    assert!(
        engine
            .cursor_visual_col()
            .is_some_and(|c| c < narrow_cols),
        "cursor should remain visible after shrinking viewport width"
    );
}

#[test]
fn editor_engine_set_theme_json_applies_short_and_alpha_hex_tokens() {
    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(800, 600);
    engine
        .open_document("file:///tmp/theme.txt", "hello", None, None)
        .unwrap();

    // #RGB background and #RRGGBBAA cursor should update rendered buffers immediately.
    let light_theme_json = r##"{
        "name": "short-light",
        "appearance": "light",
        "background": "#fff",
        "foreground": "#111",
        "selection": "#0af4",
        "cursor": "#ff000080",
        "gutter_fg": "#555",
        "gutter_bg": "#eee",
        "line_highlight": "#ddd",
        "status_bg": "#ccc",
        "status_fg": "#222",
        "syntax": {},
        "diagnostics": {}
    }"##;
    engine.set_theme_json(light_theme_json).unwrap();

    assert!((engine.default_bg_r() - 1.0).abs() < 1e-6);
    assert!((engine.default_bg_g() - 1.0).abs() < 1e-6);
    assert!((engine.default_bg_b() - 1.0).abs() < 1e-6);

    let overlay = engine.overlay_slice();
    assert!(overlay.len() >= 8);
    assert!((overlay[4] - 1.0).abs() < 1e-6);
    assert!(overlay[5].abs() < 1e-6);
    assert!(overlay[6].abs() < 1e-6);
    assert!((overlay[7] - (0x80 as f32 / 255.0)).abs() < 1e-6);

    // Invalid JSON is rejected cleanly without mutating the active theme.
    assert!(engine.set_theme_json("{not json").is_err());
    assert!((engine.default_bg_r() - 1.0).abs() < 1e-6);
}

#[test]
fn editor_engine_dom_touch_snapshot_pins_selection_rows_and_reconciles_utf16_and_ime() {
    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(390, 844);
    engine.set_touch_viewport_rows(Some(10), false);

    let large_doc = (0..600)
        .map(|i| {
            if i == 2 {
                "line 2 a🦀b".to_owned()
            } else {
                format!("line {i}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    engine
        .open_document("file:///tmp/touch_large.txt", &large_doc, None, None)
        .unwrap();

    // Place selection after '🦀' on line 2 (UTF-16 col: "line 2 a🦀" = 8 + 2 = 10)
    assert!(engine.set_selections_utf16(2, 10, 2, 10).unwrap());
    // Scroll down to line 120: viewport mounts lines 120..130 plus pinned row 2
    engine.set_scroll_line(120);
    let snap = engine.dom_touch_snapshot().unwrap();
    assert_eq!(snap.total_lines, 600);
    assert_eq!(snap.scroll_line, 120);
    assert_eq!(snap.rows.len(), 11);
    assert_eq!(snap.rows[0].line, 2);
    assert!(snap.rows[0].pinned);
    assert!(snap.rows[0].has_selection);
    assert_eq!(snap.rows[1].line, 120);
    assert!(!snap.rows[1].pinned);

    // Reconcile emoji swap on pinned row 2 via ReplaceRangeUtf16 path
    assert!(
        engine
            .reconcile_dom_block(2, 2, "line 2 a😁b!", false)
            .unwrap()
    );
    assert!(engine.active_text().contains("line 2 a😁b!"));

    // CompositionCommit records one atomic UndoStep; Undo reverts it without growing node_count
    let nodes_before_comp = engine.undo_node_count();
    assert!(
        engine
            .reconcile_dom_block(2, 2, "line 2 a😁b!你好", true)
            .unwrap()
    );
    assert_eq!(engine.undo_node_count(), nodes_before_comp + 1);
    assert!(engine.active_text().contains("line 2 a😁b!你好"));

    let nodes_before_undo = engine.undo_node_count();
    let undo_json = serde_json::to_string(&EditIntent::Text(TextIntent::Undo)).unwrap();
    assert!(engine.apply_edit_intent_json(&undo_json).unwrap());
    assert_eq!(engine.undo_node_count(), nodes_before_undo);
    assert!(engine.active_text().contains("line 2 a😁b!"));
    assert!(!engine.active_text().contains("你好"));

    let redo_json = serde_json::to_string(&EditIntent::Text(TextIntent::Redo)).unwrap();
    assert!(engine.apply_edit_intent_json(&redo_json).unwrap());
    assert_eq!(engine.undo_node_count(), nodes_before_undo);
    assert!(engine.active_text().contains("line 2 a😁b!你好"));

    // Theme CSS vars reflect ThemeTokens
    let css_vars: std::collections::BTreeMap<String, String> =
        serde_json::from_str(&engine.theme_css_vars_json()).unwrap();
    assert_eq!(css_vars.get("--slimvim-bg").map(String::as_str), Some("#16181d"));
    assert_eq!(
        css_vars.get("--slimvim-cursor").map(String::as_str),
        Some("#f6c177")
    );
}

#[test]
fn reconcile_dom_block_preserves_crlf_line_endings_across_multiline_edits() {
    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine.set_touch_viewport_rows(Some(10), false);

    let crlf_doc = "line 0\r\nline 1 a🦀b\r\nline 2\r\n";
    engine
        .open_document("file:///tmp/touch_crlf.txt", crlf_doc, None, None)
        .unwrap();

    // Snapshot strips trailing \r\n per row
    let snap = engine.dom_touch_snapshot().unwrap();
    assert_eq!(snap.rows[0].text, "line 0");
    assert_eq!(snap.rows[1].text, "line 1 a🦀b");
    assert_eq!(snap.rows[2].text, "line 2");

    // No-op LF-joined DOM block must NOT rewrite CRLF to LF
    assert!(
        !engine
            .reconcile_dom_block(0, 2, "line 0\nline 1 a🦀b\nline 2", false)
            .unwrap()
    );
    assert_eq!(engine.active_text(), crlf_doc);

    // Edit middle line (with surrogate pair) inside multi-line block
    assert!(
        engine
            .reconcile_dom_block(0, 2, "line 0\nline 1 a😁b!\nline 2", false)
            .unwrap()
    );
    assert_eq!(
        engine.active_text(),
        "line 0\r\nline 1 a😁b!\r\nline 2\r\n"
    );

    // Edit first and last line inside multi-line block
    assert!(
        engine
            .reconcile_dom_block(0, 2, "line 0!\nline 1 a😁b!\nline 2", false)
            .unwrap()
    );
    assert_eq!(
        engine.active_text(),
        "line 0!\r\nline 1 a😁b!\r\nline 2\r\n"
    );
    assert!(
        engine
            .reconcile_dom_block(0, 2, "line 0!\nline 1 a😁b!\nline 2!", false)
            .unwrap()
    );
    assert_eq!(
        engine.active_text(),
        "line 0!\r\nline 1 a😁b!\r\nline 2!\r\n"
    );

    // Join lines 0 and 1 across CRLF boundary, preserving CRLF on line 1..2
    assert!(
        engine
            .reconcile_dom_block(0, 2, "line 0!line 1 a😁b!\nline 2!", false)
            .unwrap()
    );
    assert_eq!(
        engine.active_text(),
        "line 0!line 1 a😁b!\r\nline 2!\r\n"
    );

    // Split line 0 back inside CRLF file inserts CRLF
    assert!(
        engine
            .reconcile_dom_block(0, 1, "line 0!\nline 1 a😁b!\nline 2!", false)
            .unwrap()
    );
    assert_eq!(
        engine.active_text(),
        "line 0!\r\nline 1 a😁b!\r\nline 2!\r\n"
    );

    // CompositionCommit + Undo/Redo preserves CRLF
    assert!(
        engine
            .reconcile_dom_block(0, 2, "line 0!\nline 1 a😁b!你好\nline 2!", true)
            .unwrap()
    );
    assert_eq!(
        engine.active_text(),
        "line 0!\r\nline 1 a😁b!你好\r\nline 2!\r\n"
    );
    let undo_json = serde_json::to_string(&EditIntent::Text(TextIntent::Undo)).unwrap();
    assert!(engine.apply_edit_intent_json(&undo_json).unwrap());
    assert_eq!(
        engine.active_text(),
        "line 0!\r\nline 1 a😁b!\r\nline 2!\r\n"
    );
    let redo_json = serde_json::to_string(&EditIntent::Text(TextIntent::Redo)).unwrap();
    assert!(engine.apply_edit_intent_json(&redo_json).unwrap());
    assert_eq!(
        engine.active_text(),
        "line 0!\r\nline 1 a😁b!你好\r\nline 2!\r\n"
    );

    // Cursor-hint disambiguation on blank CRLF lines
    engine
        .open_document("file:///tmp/blank_crlf.txt", "\r\n\r\nx\r\n", None, None)
        .unwrap();
    assert!(engine.set_selections_utf16(1, 0, 1, 0).unwrap());
    assert!(engine.set_selections_utf16(0, 0, 0, 0).unwrap());
    assert!(
        engine
            .reconcile_dom_block(0, 2, "\n\n\nx", false)
            .unwrap()
    );
    assert_eq!(engine.active_text(), "\r\n\r\n\r\nx\r\n");
    let snap_after_blank = engine.dom_touch_snapshot().unwrap();
    assert_eq!(snap_after_blank.selections[0].head_line, 1);
    assert_eq!(snap_after_blank.selections[0].head_col_utf16, 0);
}

#[test]
fn editor_engine_conflict_watch_notices_and_wal_clear_flow() {
    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(800, 600);

    let uri_str = "file:///tmp/conflict_e2e.txt";
    let uri = Uri::parse(uri_str).unwrap();
    let rev0 = BaseRevision::new(5, "sha0");
    let rev1 = BaseRevision::new(6, "sha1");
    engine
        .open_document(uri_str, "hello", Some(rev0.clone()), None)
        .unwrap();

    // Clean WatchEvent::Modified -> queues Read request -> reloads text and base_revision
    let watch_env = SystemResponseEnvelope::new(
        None,
        SystemResponse::WatchEvent(WatchEvent::Modified {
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
    );
    let _ = engine
        .handle_system_response_json(&serde_json::to_string(&watch_env).unwrap())
        .unwrap();
    let out_reqs: Vec<SystemRequestEnvelope> =
        serde_json::from_str(&engine.take_outbound_requests_json().unwrap()).unwrap();
    assert_eq!(out_reqs.len(), 1);
    let read_env = SystemResponseEnvelope::new(
        Some(out_reqs[0].id.clone()),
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
    );
    engine
        .handle_system_response_json(&serde_json::to_string(&read_env).unwrap())
        .unwrap();
    assert_eq!(engine.active_text(), "remote");
    assert!(!engine.is_dirty());
    assert_eq!(engine.base_revision(), Some(rev1.clone()));

    // Edit locally -> buffer is dirty and WAL has snapshot + tx
    let insert_intent = serde_json::to_string(&EditIntent::Text(TextIntent::Insert {
        text: "!".to_owned(),
    }))
    .unwrap();
    engine.apply_edit_intent_json(&insert_intent).unwrap();
    assert!(engine.is_dirty());
    while engine.pop_wal_op().is_some() {}

    // WriteCasConflict triggers Read -> diff -> Adopt Remote clears WAL
    let rev2 = BaseRevision::new(7, "sha2");
    let conflict_env = SystemResponseEnvelope::new(
        None,
        SystemResponse::WriteCasConflict(ConflictInfo {
            uri: uri.clone(),
            expected_base: Some(rev1),
            current_base: Some(rev2.clone()),
            exists: true,
            message: "mismatch".to_owned(),
        }),
    );
    engine
        .handle_system_response_json(&serde_json::to_string(&conflict_env).unwrap())
        .unwrap();
    let reqs2: Vec<SystemRequestEnvelope> =
        serde_json::from_str(&engine.take_outbound_requests_json().unwrap()).unwrap();
    assert_eq!(reqs2.len(), 1);
    let read_env2 = SystemResponseEnvelope::new(
        Some(reqs2[0].id.clone()),
        SystemResponse::Read {
            uri: uri.clone(),
            content: "remote2".to_owned(),
            base_revision: rev2.clone(),
            metadata: FileMetadata {
                uri,
                byte_len: 7,
                modified_unix_ms: None,
                base_revision: Some(rev2.clone()),
                is_dir: false,
                readonly: false,
            },
        },
    );
    engine
        .handle_system_response_json(&serde_json::to_string(&read_env2).unwrap())
        .unwrap();

    let snap_json = engine.conflict_snapshot_json().unwrap();
    assert!(snap_json.contains("remote2"));

    engine
        .dispatch_conflict_command("conflict.adopt_remote", &[])
        .unwrap();
    assert_eq!(engine.active_text(), "remote2");
    assert!(!engine.is_dirty());
    assert_eq!(engine.base_revision(), Some(rev2));
    let wal_clear = engine.pop_wal_op().expect("expected WAL clear op");
    assert_eq!(wal_clear.kind, "clear");

    // BinaryFile error records notice without altering active buffer
    let err_env = SystemResponseEnvelope::new(
        None,
        SystemResponse::Error(ProtocolError {
            code: ErrorCode::BinaryFile,
            message: "file is not valid UTF-8".to_owned(),
            retryable: false,
        }),
    );
    engine
        .handle_system_response_json(&serde_json::to_string(&err_env).unwrap())
        .unwrap();
    assert_eq!(engine.active_text(), "remote2");
    assert!(engine.conflict_snapshot_json().unwrap().contains("binary_file"));
}

#[test]
fn editor_engine_replay_wal_bytes_reports_corrupt_tail_and_recovers_prefix() {
    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(800, 600);

    let rev0 = BaseRevision::new(3, "abc");
    engine
        .open_document("file:///tmp/corrupt_engine.txt", "abc", Some(rev0.clone()), None)
        .unwrap();
    engine
        .apply_edit_intent_json(&key_intent_json(KeyCode::Char('A')))
        .unwrap();

    // Edit 1 ("def") -> emits Snapshot + Tx 1
    engine
        .apply_edit_intent_json(&insert_intent_json("def"))
        .unwrap();
    let mut wal_prefix = Vec::new();
    while engine.pop_wal_op().is_some() {
        wal_prefix.extend_from_slice(&engine.take_wal_frame_bytes());
    }

    // Edit 2 ("ghi") -> emits Tx 2
    engine
        .apply_edit_intent_json(&insert_intent_json("ghi"))
        .unwrap();
    let mut frame_tail = Vec::new();
    while engine.pop_wal_op().is_some() {
        frame_tail.extend_from_slice(&engine.take_wal_frame_bytes());
    }
    assert!(frame_tail.len() > 4);

    // 1. Truncated tail: keep intact prefix + partial final frame
    let cut = frame_tail.len() / 2;
    let mut truncated = wal_prefix.clone();
    truncated.extend_from_slice(&frame_tail[..cut]);

    let mut restored_trunc = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    restored_trunc.resize(800, 600);
    let report_trunc = restored_trunc.replay_wal_bytes(&truncated).unwrap();
    assert!(report_trunc.had_corrupt_tail);
    assert_eq!(report_trunc.truncated_tail_bytes, cut);
    assert_eq!(report_trunc.applied_tx_count, 1);
    assert_eq!(
        restored_trunc.active_uri().as_deref(),
        Some("file:///tmp/corrupt_engine.txt")
    );
    assert_eq!(restored_trunc.active_text(), "abcdef");
    assert!(restored_trunc.is_dirty());
    assert_eq!(restored_trunc.base_revision(), Some(rev0.clone()));

    // 2. Bit-flipped corrupt tail: keep intact prefix + corrupted final frame
    let mut corrupted = wal_prefix;
    corrupted.extend_from_slice(&frame_tail);
    if let Some(last) = corrupted.last_mut() {
        *last ^= 0xFF;
    }

    let mut restored_corrupt = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    restored_corrupt.resize(800, 600);
    let report_corrupt = restored_corrupt.replay_wal_bytes(&corrupted).unwrap();
    assert!(report_corrupt.had_corrupt_tail);
    assert_eq!(report_corrupt.truncated_tail_bytes, frame_tail.len());
    assert_eq!(report_corrupt.applied_tx_count, 1);
    assert_eq!(restored_corrupt.active_text(), "abcdef");
    assert_eq!(restored_corrupt.base_revision(), Some(rev0));
}

#[test]
fn editor_engine_pumps_lsp_requests_and_applies_diagnostics_and_hover_overlay() {
    use slimvim_plugins::LspFramer;
    use slimvim_protocol::{
        ConfigFile, LspStreamChunk, SystemRequest, SystemRequestEnvelope, SystemResponse,
        SystemResponseEnvelope,
    };

    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(800, 600);

    let mut cfg = ConfigFile {
        enabled_plugins: vec!["lsp_client".to_owned()],
        ..ConfigFile::default()
    };
    cfg.plugin_settings.insert(
        "lsp_client".to_owned(),
        serde_json::json!({
            "servers": {
                "rust": { "command": "rust-analyzer", "args": [] }
            }
        }),
    );

    let cfg_env = SystemResponseEnvelope::new(None, SystemResponse::Config(Box::new(cfg)));
    engine
        .handle_system_response_json(&serde_json::to_string(&cfg_env).unwrap())
        .unwrap();

    engine
        .open_document("file:///tmp/app.rs", "fn main() { let x = 1; }\n", None, Some("rust"))
        .unwrap();

    let reqs: Vec<SystemRequestEnvelope> =
        serde_json::from_str(&engine.take_outbound_requests_json().unwrap()).unwrap();
    let start_env = reqs
        .iter()
        .find(|r| matches!(r.request, SystemRequest::LspStreamStart(_)))
        .expect("expected LspStreamStart");
    let stream_id = match &start_env.request {
        SystemRequest::LspStreamStart(s) => s.stream_id,
        _ => unreachable!(),
    };

    let started_env = SystemResponseEnvelope::new(
        Some(start_env.id.clone()),
        SystemResponse::LspStreamStarted { stream_id },
    );
    engine
        .handle_system_response_json(&serde_json::to_string(&started_env).unwrap())
        .unwrap();

    let init_reqs: Vec<SystemRequestEnvelope> =
        serde_json::from_str(&engine.take_outbound_requests_json().unwrap()).unwrap();
    let mut framer = LspFramer::new();
    let mut init_id = None;
    for r in &init_reqs {
        if let SystemRequest::LspStreamChunk(chunk) = &r.request {
            for res in framer.drain_messages(&chunk.payload) {
                let v: serde_json::Value = serde_json::from_str(&res.unwrap()).unwrap();
                if v.get("method").and_then(|m| m.as_str()) == Some("initialize") {
                    init_id = v.get("id").cloned();
                }
            }
        }
    }

    let init_resp = serde_json::json!({
        "jsonrpc": "2.0",
        "id": init_id.expect("initialize id"),
        "result": { "capabilities": { "positionEncoding": "utf-8" } }
    });
    let init_resp_env = SystemResponseEnvelope::new(
        None,
        SystemResponse::LspStreamChunk(LspStreamChunk {
            stream_id,
            payload: LspFramer::encode_message(&serde_json::to_string(&init_resp).unwrap()),
            is_stderr: false,
        }),
    );
    engine
        .handle_system_response_json(&serde_json::to_string(&init_resp_env).unwrap())
        .unwrap();
    let _ = engine.take_outbound_requests_json().unwrap();

    let diag_msg = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "textDocument/publishDiagnostics",
        "params": {
            "uri": "file:///tmp/app.rs",
            "version": 1,
            "diagnostics": [{
                "range": { "start": { "line": 0, "character": 16 }, "end": { "line": 0, "character": 17 } },
                "severity": 1,
                "message": "unused x"
            }]
        }
    });
    let diag_env = SystemResponseEnvelope::new(
        None,
        SystemResponse::LspStreamChunk(LspStreamChunk {
            stream_id,
            payload: LspFramer::encode_message(&serde_json::to_string(&diag_msg).unwrap()),
            is_stderr: false,
        }),
    );
    engine
        .handle_system_response_json(&serde_json::to_string(&diag_env).unwrap())
        .unwrap();

    let decs: Vec<serde_json::Value> =
        serde_json::from_str(&engine.decorations_json().unwrap()).unwrap();
    assert_eq!(decs.len(), 1);
    assert_eq!(decs[0]["label"], "unused x");
    assert_eq!(decs[0]["start_byte"], 16);
    assert_eq!(decs[0]["end_byte"], 17);
}

#[test]
fn editor_engine_host_bootstrap_vim_splits_pointer_wheel_syntax_and_overlays() {
    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(800, 500);
    engine
        .set_workspace_root("file:///workspace")
        .unwrap();

    let rs_src = (0..30)
        .map(|i| format!("pub fn fn_{i}() -> i32 {{ {i} }}"))
        .collect::<Vec<_>>()
        .join("\n");
    engine
        .open_document("file:///workspace/main.rs", &rs_src, None, Some("rust"))
        .unwrap();

    assert_eq!(engine.active_mode(), "normal");
    assert_eq!(engine.view_count(), 1);

    // Real Vim typing: `i` -> insert text -> `<Esc>` -> `dd` -> `u` -> `<C-r>`
    engine
        .apply_key_chord_json(&key_intent_json(KeyCode::Char('i')), 10.0)
        .unwrap();
    assert_eq!(engine.active_mode(), "insert");
    for ch in "// top\n".chars() {
        let k = if ch == '\n' {
            KeyCode::Enter
        } else {
            KeyCode::Char(ch)
        };
        engine.apply_key_chord_json(&key_intent_json(k), 12.0).unwrap();
    }
    engine
        .apply_key_chord_json(&key_intent_json(KeyCode::Escape), 15.0)
        .unwrap();
    assert_eq!(engine.active_mode(), "normal");
    assert!(engine.active_text().starts_with("// top\n"));
    assert!(engine.is_dirty());

    // `:vsp` splits vertically, `<C-w> h` switches focus back to left split
    for ch in ":vsp".chars() {
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char(ch)), 20.0)
            .unwrap();
    }
    assert_eq!(engine.active_mode(), "command");
    assert!(
        engine.layers().iter().any(|l| l.kind == LayerKind::Overlay),
        "expected CommandLine overlay layer"
    );
    engine
        .apply_key_chord_json(&key_intent_json(KeyCode::Enter), 25.0)
        .unwrap();
    assert_eq!(engine.view_count(), 2);
    let right_view = engine.active_view_id().unwrap();

    // Scroll right view with wheel, then click left pane via pointer_down to switch focus
    let cw = engine.cell_width();
    let ch = engine.cell_height();
    assert!(engine.wheel_scroll(650.0, 100.0, 5, 0));
    assert_eq!(engine.view_scroll_line(right_view), Some(5));

    assert!(engine.pointer_down(100.0, ch * 2.5, 0, false, false, false));
    let left_view = engine.active_view_id().unwrap();
    assert_ne!(left_view, right_view);
    assert_eq!(engine.view_scroll_line(left_view), Some(0));
    assert!(engine.pointer_up(100.0, ch * 2.5));

    // `<C-w> l` returns focus to right_view
    let ctrl_w = serde_json::to_string(&EditIntent::KeyChord(KeyChord {
        key: KeyCode::Char('w'),
        modifiers: KeyModifiers {
            ctrl: true,
            ..KeyModifiers::default()
        },
    }))
    .unwrap();
    engine.apply_key_chord_json(&ctrl_w, 30.0).unwrap();
    engine
        .apply_key_chord_json(&key_intent_json(KeyCode::Char('l')), 32.0)
        .unwrap();
    assert_eq!(engine.active_view_id(), Some(right_view));

    // Soft-wrap command `:set wrap`
    for ch in ":set wrap".chars() {
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char(ch)), 40.0)
            .unwrap();
    }
    engine
        .apply_key_chord_json(&key_intent_json(KeyCode::Enter), 42.0)
        .unwrap();

    // Picker overlay (`<C-p>`) emits SystemRequest::List and renders Overlay layer
    let ctrl_p = serde_json::to_string(&EditIntent::KeyChord(KeyChord {
        key: KeyCode::Char('p'),
        modifiers: KeyModifiers {
            ctrl: true,
            ..KeyModifiers::default()
        },
    }))
    .unwrap();
    engine.apply_key_chord_json(&ctrl_p, 50.0).unwrap();
    assert!(engine.active_overlay_json().unwrap().is_some());
    let reqs = engine.drain_system_requests();
    assert_eq!(reqs.len(), 1);
    let list_req_id = reqs[0].id.clone();

    // Feed SystemResponse::List with two files, filter to "helper.rs", press Enter -> Read -> open
    let list_resp = serde_json::json!({
        "jsonrpc": "2.0",
        "id": list_req_id,
        "kind": "list",
        "result": {
            "uri": "file:///workspace",
            "entries": [
                { "uri": "file:///workspace/main.rs", "byte_len": 100, "modified_unix_ms": null, "base_revision": null, "is_dir": false, "readonly": false },
                { "uri": "file:///workspace/helper.rs", "byte_len": 42, "modified_unix_ms": null, "base_revision": null, "is_dir": false, "readonly": false }
            ]
        }
    });
    engine
        .handle_system_response_json(&list_resp.to_string())
        .unwrap();
    for ch in "help".chars() {
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char(ch)), 56.0)
            .unwrap();
    }
    let ov_json = engine.active_overlay_json().unwrap().unwrap();
    assert!(ov_json.contains("helper.rs"));
    engine
        .apply_key_chord_json(&key_intent_json(KeyCode::Enter), 60.0)
        .unwrap();
    assert!(engine.active_overlay_json().unwrap().is_none());
    let read_reqs = engine.drain_system_requests();
    assert_eq!(read_reqs.len(), 1);
    let read_resp = serde_json::json!({
        "jsonrpc": "2.0",
        "id": read_reqs[0].id,
        "kind": "read",
        "result": {
            "uri": "file:///workspace/helper.rs",
            "content": "pub fn help() -> bool { true }\n",
            "base_revision": { "byte_len": 31, "sha256": "abc123" },
            "metadata": { "uri": "file:///workspace/helper.rs", "byte_len": 31, "modified_unix_ms": null, "base_revision": null, "is_dir": false, "readonly": false }
        }
    });
    engine
        .handle_system_response_json(&read_resp.to_string())
        .unwrap();
    assert_eq!(engine.active_uri().as_deref(), Some("file:///workspace/helper.rs"));
    assert!(engine.active_text().contains("pub fn help()"));

    // Anchored diagnostic decoration on helper.rs
    let decos_json = serde_json::json!([{
        "id": 7,
        "namespace": "lsp",
        "kind": "Diagnostic",
        "start_byte": 7,
        "end_byte": 11,
        "start_bias": "Left",
        "end_bias": "Right",
        "label": "unused",
        "style_token": "error"
    }]);
    engine
        .set_decorations_json("file:///workspace/helper.rs", &decos_json.to_string())
        .unwrap();
    assert!(engine.primitive_count() > 0);

    // Idle syntax hook resumes step-limited parse cleanly
    engine.set_syntax_step_limit(Some(1));
    let big_rs = (0..120)
        .map(|i| format!("pub fn big_{i}(x: i32) -> i32 {{ x + {i} }}"))
        .collect::<Vec<_>>()
        .join("\n");
    engine
        .open_document("file:///workspace/big.rs", &big_rs, None, Some("rust"))
        .unwrap();
    let _ = engine.tick_idle_syntax(None);
    assert!(cw > 0.0 && ch > 0.0);
}

#[test]
fn editor_engine_baseline_page_up_page_down_and_modeless_chords() {
    let primary = load_primary_font();
    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let many_lines = (0..60)
        .map(|i| format!("row-{i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    engine
        .open_document("mem://page-and-modeless", &many_lines, None, None)
        .unwrap();
    engine.resize(800, 220);

    let page_rows = engine.active_viewport().unwrap().height_rows.max(1);
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::PageDown), 10.0)
            .unwrap()
    );
    let expected_byte = many_lines.find(&format!("row-{page_rows:02}")).unwrap();
    assert_eq!(engine.cursor_byte(), Some(expected_byte));

    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::PageUp), 20.0)
            .unwrap()
    );
    assert_eq!(engine.cursor_byte(), Some(0));

    // Disable mode_vim and verify shared baseline handles modeless chords
    let cfg = slimvim_protocol::ConfigFile {
        disabled_plugins: vec!["mode_vim".to_owned()],
        ..slimvim_protocol::ConfigFile::default()
    };
    engine
        .set_config_json(&serde_json::to_string(&cfg).unwrap())
        .unwrap();
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::End), 30.0)
            .unwrap()
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('!')), 40.0)
            .unwrap()
    );
    assert!(engine.active_text().starts_with("row-00!\n"));
}

#[test]
fn editor_engine_wheel_scroll_ignored_while_overlay_active() {
    let primary = load_primary_font();
    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let many_lines = (0..60)
        .map(|i| format!("line-{i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    engine
        .open_document("file:///tmp/scroll.txt", &many_lines, None, None)
        .unwrap();
    engine.resize(800, 220);

    let view_id = engine.active_view_id().unwrap();
    assert_eq!(engine.view_scroll_line(view_id), Some(0));

    // Open command-line overlay via ':'
    engine
        .apply_key_chord_json(&key_intent_json(KeyCode::Char(':')), 10.0)
        .unwrap();
    assert!(engine.active_overlay_json().unwrap().is_some());

    // Wheel scroll while overlay is open must be ignored and keep scroll_line unchanged
    assert!(!engine.wheel_scroll(100.0, 40.0, 5, 0));
    assert_eq!(engine.view_scroll_line(view_id), Some(0));

    // Dismiss overlay -> wheel scroll works again
    engine
        .apply_key_chord_json(&key_intent_json(KeyCode::Escape), 20.0)
        .unwrap();
    assert!(engine.active_overlay_json().unwrap().is_none());
    assert!(engine.wheel_scroll(100.0, 40.0, 5, 0));
    assert_eq!(engine.view_scroll_line(view_id), Some(5));
}

#[test]
fn editor_engine_readonly_rejects_mutating_commands_and_conflict_commands() {
    let primary = load_primary_font();
    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let rev0 = BaseRevision::new(6, "sha0");
    engine
        .open_document("file:///tmp/ro.txt", "before", Some(rev0), None)
        .unwrap();
    engine.resize(800, 400);

    // Trigger a write_cas_conflict so active_conflict is populated
    let conflict_env = SystemResponseEnvelope {
        jsonrpc: "2.0".to_owned(),
        id: None,
        response: SystemResponse::WriteCasConflict(ConflictInfo {
            uri: Uri::parse("file:///tmp/ro.txt").unwrap(),
            expected_base: Some(BaseRevision::new(6, "sha0")),
            current_base: Some(BaseRevision::new(6, "sha1")),
            exists: true,
            message: "conflict on disk".to_owned(),
        }),
    };
    engine
        .handle_system_response_json(&serde_json::to_string(&conflict_env).unwrap())
        .unwrap();
    let _ = engine.drain_system_requests();

    engine.set_read_only(true);

    // Mutating conflict commands must be rejected in read-only mode
    for (cmd, args) in [
        ("conflict.save", vec!["file:///tmp/ro.txt".to_owned()]),
        ("conflict.keep_local", vec!["file:///tmp/ro.txt".to_owned()]),
        (
            "conflict.adopt_remote",
            vec!["file:///tmp/ro.txt".to_owned()],
        ),
        (
            "conflict.save_as",
            vec![
                "file:///tmp/ro.txt".to_owned(),
                "file:///tmp/ro-copy.txt".to_owned(),
            ],
        ),
    ] {
        assert!(
            !engine.dispatch_conflict_command(cmd, &args).unwrap(),
            "{cmd} must be rejected via dispatch_conflict_command in read-only mode"
        );
        assert!(
            !engine.dispatch_command(cmd, &args, 100.0).unwrap(),
            "{cmd} must be rejected via dispatch_command in read-only mode"
        );
        assert!(
            engine.drain_system_requests().is_empty(),
            "{cmd} must not emit outbound system requests when read-only"
        );
    }

    // Mutating clipboard commands must also be rejected in read-only mode
    assert!(
        engine
            .dispatch_command("clipboard.set", &["CLIP".to_owned()], 110.0)
            .unwrap()
    );
    assert!(!engine.dispatch_command("clipboard.cut", &[], 120.0).unwrap());
    assert!(
        !engine
            .dispatch_command("clipboard.paste", &[], 130.0)
            .unwrap()
    );
    assert_eq!(engine.active_text(), "before");

    // Non-mutating conflict commands (diff, dismiss) remain permitted
    assert!(
        engine
            .dispatch_conflict_command("conflict.diff", &["file:///tmp/ro.txt".to_owned()])
            .unwrap()
    );
    assert!(
        engine
            .dispatch_conflict_command("conflict.dismiss", &[])
            .unwrap()
    );
}

#[test]
fn editor_engine_pointer_and_decoration_commits_fire_on_transaction() {
    use std::sync::{Arc, Mutex};
    use slimvim_core::TransactionReceipt;
    use slimvim_plugins::{Plugin, PluginContext};

    type TxLog = Arc<Mutex<Vec<(Option<usize>, usize, bool)>>>;

    struct TxSpyPlugin {
        receipts: TxLog,
    }

    impl Plugin for TxSpyPlugin {
        fn id(&self) -> &'static str {
            "tx_spy"
        }

        fn on_transaction(&mut self, receipt: &TransactionReceipt, ctx: &mut PluginContext<'_>) {
            let decos_len = ctx
                .workspace()
                .buffer(receipt.buffer_id)
                .map_or(0, |b| b.decorations().len());
            self.receipts.lock().unwrap().push((
                receipt.selections_after.as_ref().map(|s| s.primary().head),
                decos_len,
                receipt.text_changed,
            ));
        }
    }

    let primary = load_primary_font();
    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let receipts = Arc::new(Mutex::new(Vec::new()));
    engine
        .register_plugin(Box::new(TxSpyPlugin {
            receipts: Arc::clone(&receipts),
        }))
        .unwrap();

    engine
        .open_document("file:///tmp/pointer_tx.txt", "hello world\nsecond line", None, None)
        .unwrap();
    engine.resize(800, 400);
    receipts.lock().unwrap().clear();

    let cw = engine.cell_width();
    let ch = engine.cell_height();
    let gutter_px = engine.gutter_cols() as f32 * cw;

    // pointer_down fires Plugin::on_transaction
    assert!(engine.pointer_down(gutter_px + 2.5 * cw, ch * 0.5, 0, false, false, false));
    // pointer_move fires Plugin::on_transaction
    assert!(engine.pointer_move(gutter_px + 6.5 * cw, ch * 0.5));
    assert!(engine.pointer_up(gutter_px + 6.5 * cw, ch * 0.5));

    // set_decorations_json fires Plugin::on_transaction with decorations updated
    let decos_json = serde_json::json!([{
        "id": 1,
        "namespace": "lsp",
        "kind": "Diagnostic",
        "start_byte": 0,
        "end_byte": 5,
        "start_bias": "Left",
        "end_bias": "Right",
        "label": "hint",
        "style_token": "info"
    }]);
    engine
        .set_decorations_json("file:///tmp/pointer_tx.txt", &decos_json.to_string())
        .unwrap();

    let log = receipts.lock().unwrap().clone();
    assert_eq!(log.len(), 3, "expected on_transaction for pointer_down, pointer_move, and set_decorations_json");
    assert_eq!(log[0].0, Some(2));
    assert_eq!(log[0].1, 0);
    assert_eq!(log[1].0, Some(6));
    assert_eq!(log[1].1, 0);
    assert_eq!(log[2].1, 1, "set_decorations_json should commit 1 decoration");
}

#[test]
fn editor_engine_infers_language_id_on_open_and_reload() {
    let primary = load_primary_font();
    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap();

    engine
        .open_document(
            "file:///app/Component.tsx",
            "export const App = () => <div />;",
            None,
            None,
        )
        .unwrap();
    let active_buf = engine
        .host()
        .workspace()
        .active_view()
        .and_then(|v| engine.host().workspace().buffer(v.buffer_id))
        .unwrap();
    assert_eq!(active_buf.syntax().map(|s| s.language().id()), Some("tsx"));

    engine
        .reload_document("file:///app/mod.mjs", "export const x = 1;", None, None)
        .unwrap();
    let reloaded_buf = engine
        .host()
        .workspace()
        .active_view()
        .and_then(|v| engine.host().workspace().buffer(v.buffer_id))
        .unwrap();
    assert_eq!(
        reloaded_buf.syntax().map(|s| s.language().id()),
        Some("javascript")
    );

    engine
        .open_document("file:///dir.rs/Makefile", "all:\n\techo hi\n", None, None)
        .unwrap();
    let makefile_buf = engine
        .host()
        .workspace()
        .active_view()
        .and_then(|v| engine.host().workspace().buffer(v.buffer_id))
        .unwrap();
    assert_eq!(makefile_buf.syntax().map(|s| s.language().id()), None);
}

#[test]
fn editor_engine_readonly_rejects_mutating_vim_ex_and_cmdline_overlay() {
    let primary = load_primary_font();
    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    let rev0 = BaseRevision::new(6, "sha0");
    engine
        .open_document("file:///tmp/ro_ex.txt", "before\nw", Some(rev0), None)
        .unwrap();
    engine.resize(800, 400);
    let _ = engine.drain_system_requests();

    engine.set_read_only(true);
    assert!(engine.is_read_only());

    // 1. Mutating vim.ex payloads must be rejected via dispatch_command and EditIntent::Command
    for payload in ["w", "write", "wq", "x", "exit", ":w", "  :wq  "] {
        assert!(
            !engine
                .dispatch_command("vim.ex", &[payload.to_owned()], 100.0)
                .unwrap(),
            "vim.ex({payload:?}) must be rejected via dispatch_command in read-only mode"
        );
        let cmd_intent = serde_json::to_string(&EditIntent::Command {
            name: "vim.ex".to_owned(),
            args: vec![payload.to_owned()],
        })
        .unwrap();
        assert!(
            !engine.apply_edit_intent_json(&cmd_intent).unwrap(),
            "vim.ex({payload:?}) must be rejected via EditIntent::Command in read-only mode"
        );
        assert!(
            engine.drain_system_requests().is_empty(),
            "vim.ex({payload:?}) must not emit WriteCas in read-only mode"
        );
    }

    // Non-mutating vim.ex payloads remain permitted in read-only mode
    assert!(
        engine
            .dispatch_command("vim.ex", &["set wrap".to_owned()], 110.0)
            .unwrap()
    );
    assert!(engine.drain_system_requests().is_empty());

    // 2. Submitting :w and :wq (and :write / :x) via the ':' command-line overlay must be blocked
    for cmd in ["w", "write", "wq", "x"] {
        assert!(
            engine
                .apply_key_chord_json(&key_intent_json(KeyCode::Char(':')), 120.0)
                .unwrap()
        );
        assert_eq!(
            engine.active_overlay().map(|o| o.prompt.as_str()),
            Some(":")
        );
        for ch in cmd.chars() {
            assert!(
                engine
                    .apply_key_chord_json(&key_intent_json(KeyCode::Char(ch)), 121.0)
                    .unwrap()
            );
        }
        assert!(
            !engine
                .apply_key_chord_json(&key_intent_json(KeyCode::Enter), 122.0)
                .unwrap(),
            ":{cmd} submitted via ':' command-line overlay must be rejected in read-only mode"
        );
        assert!(
            engine.drain_system_requests().is_empty(),
            ":{cmd} must not emit WriteCas in read-only mode"
        );
        // Escape still cancels the overlay cleanly
        assert!(
            engine
                .apply_key_chord_json(&key_intent_json(KeyCode::Escape), 123.0)
                .unwrap()
        );
        assert!(engine.active_overlay().is_none());
        assert_eq!(engine.active_mode(), "normal");
    }

    // Non-mutating :q via ':' overlay remains permitted
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char(':')), 130.0)
            .unwrap()
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('q')), 131.0)
            .unwrap()
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Enter), 132.0)
            .unwrap()
    );
    assert!(engine.active_overlay().is_none());
    assert!(engine.drain_system_requests().is_empty());

    // TextIntent::Insert into ':' overlay followed by Enter is also blocked for :wq
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char(':')), 135.0)
            .unwrap()
    );
    assert!(
        engine
            .apply_edit_intent_json(&insert_intent_json("wq"))
            .unwrap()
    );
    assert!(
        !engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Enter), 136.0)
            .unwrap()
    );
    assert!(engine.drain_system_requests().is_empty());
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Escape), 137.0)
            .unwrap()
    );

    // Search overlay '/' with "w" remains permitted
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('/')), 140.0)
            .unwrap()
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('w')), 141.0)
            .unwrap()
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Enter), 142.0)
            .unwrap()
    );
    assert!(engine.active_overlay().is_none());
    assert!(engine.drain_system_requests().is_empty());

    // Leaving read-only mode restores vim.ex("w") WriteCas emission
    engine.set_read_only(false);
    assert!(
        engine
            .dispatch_command("vim.ex", &["w".to_owned()], 150.0)
            .unwrap()
    );
    let reqs = engine.drain_system_requests();
    assert_eq!(reqs.len(), 1);
    assert!(matches!(
        reqs[0].request,
        slimvim_protocol::SystemRequest::WriteCas { .. }
    ));
}

#[test]
fn editor_engine_file_browser_overlay_pointer_and_wheel_routing() {
    let primary = load_primary_font();
    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(800, 600);
    engine.set_workspace_root("file:///workspace").unwrap();
    engine
        .open_document("file:///workspace/a.txt", "alpha\n", None, None)
        .unwrap();

    // Open file browser via `<Space> e`
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char(' ')), 10.0)
            .unwrap()
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('e')), 20.0)
            .unwrap()
    );
    let overlay = engine.active_overlay().unwrap();
    assert_eq!(overlay.id, "file_browser.overlay");

    let reqs = engine.drain_system_requests();
    let list_id = match reqs.first() {
        Some(env) => match &env.request {
            slimvim_protocol::SystemRequest::List { uri, recursive } => {
                assert_eq!(uri.as_str(), "file:///workspace");
                assert!(!recursive);
                env.id.clone()
            }
            other => panic!("expected List, got {other:?}"),
        },
        None => panic!("expected List request"),
    };

    let list_resp = SystemResponseEnvelope {
        jsonrpc: "2.0".to_owned(),
        id: Some(list_id),
        response: SystemResponse::List {
            uri: Uri::parse("file:///workspace").unwrap(),
            entries: vec![
                FileMetadata {
                    uri: Uri::parse("file:///workspace/a.txt").unwrap(),
                    byte_len: 6,
                    modified_unix_ms: None,
                    base_revision: None,
                    is_dir: false,
                    readonly: false,
                },
                FileMetadata {
                    uri: Uri::parse("file:///workspace/b.txt").unwrap(),
                    byte_len: 5,
                    modified_unix_ms: None,
                    base_revision: None,
                    is_dir: false,
                    readonly: false,
                },
                FileMetadata {
                    uri: Uri::parse("file:///workspace/c.txt").unwrap(),
                    byte_len: 5,
                    modified_unix_ms: None,
                    base_revision: None,
                    is_dir: false,
                    readonly: false,
                },
            ],
        },
    };
    assert!(
        engine
            .handle_system_response_json(&serde_json::to_string(&list_resp).unwrap())
            .unwrap()
    );
    assert_eq!(engine.active_overlay().unwrap().selected_index, 0);

    // Wheel scroll moves selection down and up inside the overlay
    assert!(engine.wheel_scroll(400.0, 200.0, 1, 0));
    assert_eq!(engine.active_overlay().unwrap().selected_index, 1);
    assert!(engine.wheel_scroll(400.0, 200.0, -1, 0));
    assert_eq!(engine.active_overlay().unwrap().selected_index, 0);

    // Click row 1 (`b.txt`) inside overlay clip_rect -> selects & activates (emits Read)
    let ov_layer = engine
        .layers()
        .iter()
        .find(|l| l.kind == LayerKind::Overlay)
        .unwrap()
        .clip_rect;
    let ch = engine.cell_height();
    let row_1_x = ov_layer.x + ov_layer.w * 0.5;
    let row_1_y = ov_layer.y + 3.5 * ch;
    assert!(engine.pointer_down(row_1_x, row_1_y, 0, false, false, false));
    assert!(engine.active_overlay().is_none());

    let read_reqs = engine.drain_system_requests();
    assert_eq!(read_reqs.len(), 1);
    assert!(matches!(
        &read_reqs[0].request,
        slimvim_protocol::SystemRequest::Read { uri } if uri.as_str() == "file:///workspace/b.txt"
    ));

    // Reopen and click outside overlay bounds -> closes overlay
    assert!(
        engine
            .dispatch_command("file_browser.open", &[], 30.0)
            .unwrap()
    );
    assert!(engine.active_overlay().is_some());
    assert!(engine.pointer_down(2.0, 2.0, 0, false, false, false));
    assert!(engine.active_overlay().is_none());
}

#[test]
fn editor_engine_styled_fonts_display_path_and_overlay_has_blend() {
    let primary = load_primary_font();
    let bold_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/public/fonts/JetBrainsMono-Bold.ttf");
    let italic_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/public/fonts/JetBrainsMono-Italic.ttf");
    let bold = fs::read(bold_path).expect("read JetBrainsMono-Bold.ttf");
    let italic = fs::read(italic_path).expect("read JetBrainsMono-Italic.ttf");

    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    engine
        .set_styled_fonts(Some(&bold), Some(&italic))
        .unwrap();
    engine.set_workspace_root("file:///workspace").unwrap();
    engine
        .open_document(
            "file:///workspace/src/main.rs",
            "pub fn main() {}\n// note\n",
            None,
            Some("rust"),
        )
        .unwrap();
    engine.resize(800, 500);

    assert_eq!(engine.active_display_path().as_deref(), Some("src/main.rs"));
    assert!(engine.status_line_text().contains("src/main.rs"));
    assert!(!engine.status_line_text().contains("file:///workspace"));

    // CommandLine overlay does NOT set has_blend
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char(':')), 10.0)
            .unwrap()
    );
    assert!(
        engine.layers().iter().all(|l| !l.has_blend),
        "CommandLine layer must not set has_blend"
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Escape), 20.0)
            .unwrap()
    );

    // Picker floating overlay sets has_blend = true on its Overlay layer
    assert!(engine.dispatch_command("picker.files", &[], 30.0).unwrap());
    let overlay_layer = engine
        .layers()
        .iter()
        .find(|l| l.kind == slimvim_render::frame::LayerKind::Overlay)
        .expect("expected Picker overlay layer");
    assert!(overlay_layer.has_blend);
}

#[test]
fn editor_engine_clipboard_outbox_syncs_plus_register_and_clipboard_plugin() {
    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine
        .open_document("mem://clip-sync.txt", "hello world\nsecond", None, None)
        .unwrap();

    // `"+yy` queues pending clipboard write via `take_pending_clipboard_write()`
    for (idx, ch) in ['"', '+', 'y', 'y'].into_iter().enumerate() {
        assert!(
            engine
                .apply_key_chord_json(&key_intent_json(KeyCode::Char(ch)), (idx as f64) + 10.0)
                .unwrap()
        );
    }
    assert_eq!(
        engine.take_pending_clipboard_write(),
        Some("hello world\n".to_owned())
    );
    assert_eq!(engine.take_pending_clipboard_write(), None);

    // Host `clipboard.set` updates shared clipboard without re-queueing an outbound write
    assert!(
        engine
            .dispatch_command("clipboard.set", &["FROM_HOST".to_owned()], 50.0)
            .unwrap()
    );
    assert_eq!(engine.take_pending_clipboard_write(), None);

    // `"+p` pastes text from shared clipboard
    for (idx, ch) in ['"', '+', 'p'].into_iter().enumerate() {
        assert!(
            engine
                .apply_key_chord_json(&key_intent_json(KeyCode::Char(ch)), (idx as f64) + 60.0)
                .unwrap()
        );
    }
    assert_eq!(engine.active_text(), "hFROM_HOSTello world\nsecond");

    // `clipboard.copy` also populates `take_pending_clipboard_write()`
    assert!(
        engine
            .apply_edit_intent(EditIntent::Text(TextIntent::SetSelections {
                selections: vec![slimvim_core::Selection::new(0, 10)],
                primary_index: 0,
            }))
            .unwrap()
    );
    assert!(engine.dispatch_command("clipboard.copy", &[], 80.0).unwrap());
    assert_eq!(
        engine.take_pending_clipboard_write(),
        Some("hFROM_HOST".to_owned())
    );
}

#[test]
fn editor_engine_settings_overlay_pointer_wheel_metrics_and_local_prefs() {
    let primary = load_primary_font();
    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap_or_else(|e| {
        panic!("engine: {e}")
    });
    engine.resize(900, 600);
    engine.set_workspace_root("file:///workspace").unwrap_or_else(|e| {
        panic!("workspace root: {e}")
    });
    engine
        .open_document("file:///workspace/main.rs", "line 1\nline 2\n", None, None)
        .unwrap_or_else(|e| panic!("open: {e}"));

    // Open settings via `<Space> ,`
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char(' ')), 10.0)
            .unwrap_or(false)
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char(',')), 20.0)
            .unwrap_or(false)
    );
    let overlay = engine.active_overlay().unwrap_or_else(|| panic!("overlay"));
    assert_eq!(overlay.id, "settings.overlay");

    // Wheel scroll moves selection down & up
    assert!(engine.wheel_scroll(450.0, 240.0, 1, 0));
    assert_eq!(
        engine.active_overlay().map(|o| o.selected_index),
        Some(1)
    );
    assert!(engine.wheel_scroll(450.0, 240.0, -1, 0));
    assert_eq!(
        engine.active_overlay().map(|o| o.selected_index),
        Some(0)
    );

    // Clicking row 0 (Colorscheme) cycles theme and updates default_bg_r/g/b immediately
    let orig_r = engine.default_bg_r();
    let ov_clip = engine
        .layers()
        .iter()
        .find(|l| l.kind == LayerKind::Overlay)
        .map(|l| l.clip_rect)
        .unwrap_or_else(|| panic!("overlay clip"));
    let ch = engine.cell_height();
    assert!(engine.pointer_down(ov_clip.x + ov_clip.w * 0.5, ov_clip.y + 2.5 * ch, 0, false, false, false));
    assert_ne!(engine.resolved_theme().name, "slimvim-default");
    assert_ne!(engine.default_bg_r(), orig_r);

    // Clicking row 1 (Font size) increases font_size and updates cell_height immediately
    let old_ch = engine.cell_height();
    assert!(engine.pointer_down(ov_clip.x + ov_clip.w * 0.5, ov_clip.y + 3.5 * ch, 0, false, false, false));
    assert!(engine.cell_height() > old_ch);
    let ui_json = engine.ui_settings_json();
    assert!(ui_json.contains("\"font_size\":15"));

    // Clicking outside closes settings overlay
    assert!(engine.pointer_down(2.0, 2.0, 0, false, false, false));
    assert!(engine.active_overlay().is_none());

    // apply_local_ui_prefs_json restores theme & viewport options
    engine
        .apply_local_ui_prefs_json(
            r#"{"theme":"nord","font_size":18,"line_height":1.5,"floating_opacity":0.75,"backdrop_blur":false,"soft_wrap":true,"scrolloff":4,"relativenumber":true}"#,
        )
        .unwrap_or_else(|e| panic!("apply_local_ui_prefs_json: {e}"));
    assert_eq!(engine.resolved_theme().name, "nord");
    let vp = engine.active_viewport().unwrap_or_else(|| panic!("vp"));
    assert!(vp.soft_wrap);
    assert_eq!(vp.scrolloff, 4);
    assert!(vp.relativenumber);
    let restored_json = engine.ui_settings_json();
    assert!(restored_json.contains("\"font_size\":18"));
    assert!(restored_json.contains("\"backdrop_blur\":false"));
}

fn submit_ex_via_cmdline(engine: &mut EditorEngine, cmd: &str, ts: f64) -> bool {
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char(':')), ts)
            .unwrap()
    );
    assert!(
        engine
            .apply_edit_intent_json(&insert_intent_json(cmd))
            .unwrap()
    );
    let accepted = engine
        .apply_key_chord_json(&key_intent_json(KeyCode::Enter), ts + 1.0)
        .unwrap();
    if !accepted && engine.active_overlay().is_some() {
        let _ = engine.apply_key_chord_json(&key_intent_json(KeyCode::Escape), ts + 2.0);
    }
    accepted
}

#[test]
fn editor_engine_readonly_blocks_all_mutating_ex_and_spell_suggest_while_allowing_nav() {
    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(800, 600);
    engine
        .open_document(
            "file:///tmp/ro_all.txt",
            "helo world\nsecond line\nthird line\n",
            Some(BaseRevision::new(34, "sha_ro")),
            None,
        )
        .unwrap();
    engine
        .open_document(
            "file:///tmp/ro_other.txt",
            "other file\n",
            Some(BaseRevision::new(11, "sha_other")),
            None,
        )
        .unwrap();
    assert!(
        engine
            .dispatch_command("vim.ex", &["bp".to_owned()], 10.0)
            .unwrap()
    );
    assert_eq!(engine.active_uri().as_deref(), Some("file:///tmp/ro_all.txt"));
    let _ = engine.drain_system_requests();

    // Open spell_suggest overlay BEFORE enabling read_only so we can test read-only protection on an open overlay
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('z')), 20.0)
            .unwrap()
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('=')), 21.0)
            .unwrap()
    );
    let spell_ov = engine.active_overlay().expect("expected spell_suggest overlay");
    assert_eq!(spell_ov.id, "mode_vim.spell_suggest");
    assert!(!spell_ov.items.is_empty());

    engine.set_read_only(true);
    assert!(engine.is_read_only());

    // Pressing Enter or '1' or clicking an item in spell_suggest must be blocked in read-only mode
    assert!(
        !engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Enter), 30.0)
            .unwrap()
    );
    assert!(
        !engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('1')), 31.0)
            .unwrap()
    );
    let ov_clip = engine
        .layers()
        .iter()
        .find(|l| l.kind == LayerKind::Overlay)
        .unwrap()
        .clip_rect;
    let ch = engine.cell_height();
    assert!(!engine.pointer_down(
        ov_clip.x + ov_clip.w * 0.5,
        ov_clip.y + 2.5 * ch,
        0,
        false,
        false,
        false,
    ));
    assert!(
        !engine
            .dispatch_command("mode_vim.spell_suggest.confirm", &[], 32.0)
            .unwrap()
    );
    assert_eq!(
        engine.active_text(),
        "helo world\nsecond line\nthird line\n",
        "spell_suggest must not mutate buffer in read-only mode"
    );

    // Dismiss spell_suggest with Escape
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Escape), 35.0)
            .unwrap()
    );
    assert!(engine.active_overlay().is_none());

    // All mutating Ex commands must be rejected via both vim.ex and ':' cmdline overlay
    for payload in [
        "%s/helo/hello/g",
        "s/helo/hello/",
        "&",
        "g/second/d",
        "v/helo/d",
        "norm dd",
        "!cat",
        "1,2d",
        "diffget",
        "diffput",
        "1,2fold",
    ] {
        assert!(
            !engine
                .dispatch_command("vim.ex", &[payload.to_owned()], 40.0)
                .unwrap(),
            "vim.ex({payload:?}) must be rejected in read-only mode"
        );
        assert!(
            !submit_ex_via_cmdline(&mut engine, payload, 50.0),
            ":{payload} via cmdline must be rejected in read-only mode"
        );
        assert_eq!(
            engine.active_text(),
            "helo world\nsecond line\nthird line\n",
            "{payload:?} must not modify buffer in read-only mode"
        );
        assert!(engine.drain_system_requests().is_empty());
    }

    // Non-mutating Ex commands (:q, :bn, :e, :copen) still work in read-only mode
    assert!(
        engine
            .dispatch_command("vim.ex", &["q".to_owned()], 60.0)
            .unwrap()
    );
    assert!(
        engine
            .dispatch_command("vim.ex", &["bn".to_owned()], 61.0)
            .unwrap()
    );
    assert_eq!(engine.active_uri().as_deref(), Some("file:///tmp/ro_other.txt"));
    assert!(
        engine
            .dispatch_command("vim.ex", &["copen".to_owned()], 62.0)
            .unwrap()
    );
    assert_eq!(
        engine.active_overlay().map(|o| o.id.as_str()),
        Some("mode_vim.quickfix")
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Escape), 63.0)
            .unwrap()
    );
    assert!(
        engine
            .dispatch_command("vim.ex", &["e /tmp/ro_new.txt".to_owned()], 64.0)
            .unwrap()
    );
    let read_reqs = engine.drain_system_requests();
    assert!(matches!(
        read_reqs.first().map(|r| &r.request),
        Some(slimvim_protocol::SystemRequest::Read { .. })
    ));
}

#[test]
fn editor_engine_quickfix_and_spell_suggest_overlay_pointer_and_wheel_routing() {
    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(800, 600);
    engine
        .open_document(
            "file:///tmp/qf_spell.txt",
            "helo line one\nhelo line two\nhelo line three\n",
            None,
            None,
        )
        .unwrap();

    // 1. Quickfix overlay: populate with :grep helo, then :copen
    assert!(
        engine
            .dispatch_command("vim.ex", &["grep helo".to_owned()], 10.0)
            .unwrap()
    );
    assert!(
        engine
            .dispatch_command("vim.ex", &["copen".to_owned()], 15.0)
            .unwrap()
    );
    let qf_ov = engine.active_overlay().expect("expected quickfix overlay");
    assert_eq!(qf_ov.id, "mode_vim.quickfix");
    assert_eq!(qf_ov.items.len(), 3);
    assert_eq!(qf_ov.selected_index, 0);

    // Wheel scroll moves selection down & up inside quickfix overlay
    assert!(engine.wheel_scroll(400.0, 200.0, 1, 0));
    assert_eq!(engine.active_overlay().unwrap().selected_index, 1);
    assert!(engine.wheel_scroll(400.0, 200.0, 1, 0));
    assert_eq!(engine.active_overlay().unwrap().selected_index, 2);
    assert!(engine.wheel_scroll(400.0, 200.0, -2, 0));
    assert_eq!(engine.active_overlay().unwrap().selected_index, 0);

    // Click row 2 ("helo line three") -> jumps cursor to line 2 and closes overlay
    let ov_clip = engine
        .layers()
        .iter()
        .find(|l| l.kind == LayerKind::Overlay)
        .unwrap()
        .clip_rect;
    let ch = engine.cell_height();
    assert!(engine.pointer_down(
        ov_clip.x + ov_clip.w * 0.5,
        ov_clip.y + 4.5 * ch,
        0,
        false,
        false,
        false,
    ));
    assert!(engine.active_overlay().is_none());
    let byte = engine.cursor_byte().unwrap();
    assert!(
        byte >= "helo line one\nhelo line two\n".len(),
        "clicking 3rd quickfix entry should jump to line 3, cursor_byte={byte}"
    );

    // 2. Spell suggest overlay: `z=` on "helo"
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('z')), 30.0)
            .unwrap()
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('=')), 31.0)
            .unwrap()
    );
    let spell_ov = engine.active_overlay().expect("expected spell_suggest overlay");
    assert_eq!(spell_ov.id, "mode_vim.spell_suggest");
    assert!(spell_ov.items.len() >= 2);
    assert_eq!(spell_ov.selected_index, 0);

    // Wheel scroll moves selection in spell_suggest overlay
    assert!(engine.wheel_scroll(400.0, 200.0, 1, 0));
    assert_eq!(engine.active_overlay().unwrap().selected_index, 1);
    assert!(engine.wheel_scroll(400.0, 200.0, -1, 0));
    assert_eq!(engine.active_overlay().unwrap().selected_index, 0);

    // Click row 1 (item index 1) -> replaces "helo" with suggestion[1] and closes overlay
    let second_word = engine.active_overlay().unwrap().items[1].label.clone();
    let spell_clip = engine
        .layers()
        .iter()
        .find(|l| l.kind == LayerKind::Overlay)
        .unwrap()
        .clip_rect;
    assert!(engine.pointer_down(
        spell_clip.x + spell_clip.w * 0.5,
        spell_clip.y + 3.5 * ch,
        0,
        false,
        false,
        false,
    ));
    assert!(engine.active_overlay().is_none());
    assert!(
        engine.active_text().contains(&format!("{second_word} line three")),
        "expected '{second_word}' replacement in '{}'",
        engine.active_text()
    );
}

#[test]
fn editor_engine_set_number_relativenumber_and_cursorline_update_rendered_frame() {
    let font = load_primary_font();
    let mut engine = EditorEngine::new(&font, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(800, 600);
    engine
        .open_document("file:///tmp/opts.txt", "one\ntwo\nthree\n", None, None)
        .unwrap();

    // Default: number=true -> gutter_cols > 0
    let default_gutter = engine.gutter_cols();
    assert!(default_gutter > 0);
    assert_eq!(engine.cursor_visual_col(), Some(default_gutter));

    // `:set nonumber` hides the line number gutter
    assert!(
        engine
            .dispatch_command("vim.ex", &["set nonumber".to_owned()], 10.0)
            .unwrap()
    );
    assert_eq!(engine.gutter_cols(), 0);
    assert_eq!(engine.cursor_visual_col(), Some(0));

    // `:set relativenumber` restores the gutter
    assert!(
        engine
            .dispatch_command("vim.ex", &["set relativenumber".to_owned()], 20.0)
            .unwrap()
    );
    assert_eq!(engine.gutter_cols(), default_gutter);
    assert_eq!(engine.cursor_visual_col(), Some(default_gutter));
}

#[test]
fn editor_engine_readonly_blocks_file_browser_and_settings_mutating_intents() {
    let primary = load_primary_font();
    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(900, 600);
    engine.set_workspace_root("file:///workspace").unwrap();
    engine
        .open_document("file:///workspace/a.txt", "alpha\n", None, None)
        .unwrap();

    // 1. Open file browser and populate entries while writable
    assert!(engine.dispatch_command("file_browser.open", &[], 10.0).unwrap());
    let list_id = engine.drain_system_requests().remove(0).id;
    let list_resp = SystemResponseEnvelope {
        jsonrpc: "2.0".to_owned(),
        id: Some(list_id),
        response: SystemResponse::List {
            uri: Uri::parse("file:///workspace").unwrap(),
            entries: vec![FileMetadata {
                uri: Uri::parse("file:///workspace/a.txt").unwrap(),
                byte_len: 6,
                modified_unix_ms: None,
                base_revision: None,
                is_dir: false,
                readonly: false,
            }],
        },
    };
    engine
        .handle_system_response_json(&serde_json::to_string(&list_resp).unwrap())
        .unwrap();

    // Enter read-only mode while file_browser.overlay is active
    engine.set_read_only(true);
    assert!(engine.is_read_only());

    // Browse mode: `a`, `r`, `d` keys must be blocked
    for ch in ['a', 'r', 'd'] {
        assert!(
            !engine
                .apply_key_chord_json(&key_intent_json(KeyCode::Char(ch)), 20.0)
                .unwrap(),
            "key {ch} in file_browser browse mode must be blocked in read_only"
        );
        assert_eq!(engine.active_overlay().unwrap().prompt, "browse> ");
    }

    // Mutating file_browser.action commands must be blocked via dispatch_command and EditIntent::Command
    for args in [
        vec!["create".to_owned()],
        vec!["create".to_owned(), "evil.txt".to_owned()],
        vec!["rename".to_owned()],
        vec!["rename".to_owned(), "evil.txt".to_owned()],
        vec!["delete".to_owned()],
        vec!["delete".to_owned(), "confirm".to_owned()],
        vec!["confirm".to_owned()],
    ] {
        assert!(
            !engine
                .dispatch_command("file_browser.action", &args, 30.0)
                .unwrap(),
            "file_browser.action({args:?}) must be blocked in read_only"
        );
        let cmd_json = serde_json::to_string(&EditIntent::Command {
            name: "file_browser.action".to_owned(),
            args: args.clone(),
        })
        .unwrap();
        assert!(
            !engine.apply_edit_intent_json(&cmd_json).unwrap(),
            "EditIntent::Command file_browser.action({args:?}) must be blocked in read_only"
        );
    }
    assert!(engine.drain_system_requests().is_empty());

    // Non-mutating file_browser actions & filter typing remain allowed
    assert!(
        engine
            .dispatch_command("file_browser.action", &["refresh".to_owned()], 35.0)
            .unwrap()
    );
    assert_eq!(engine.drain_system_requests().len(), 1);
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('/')), 36.0)
            .unwrap()
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('a')), 37.0)
            .unwrap()
    );
    assert_eq!(engine.active_overlay().unwrap().input, "a");
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Escape), 38.0)
            .unwrap()
    );

    // If a confirmation prompt was already open before switching to read_only, `y`/`Enter` are blocked
    engine.set_read_only(false);
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('d')), 40.0)
            .unwrap()
    );
    assert!(engine.active_overlay().unwrap().prompt.starts_with("delete "));
    engine.set_read_only(true);
    assert!(
        !engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('y')), 41.0)
            .unwrap()
    );
    assert!(
        !engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Enter), 42.0)
            .unwrap()
    );
    assert!(engine.drain_system_requests().is_empty());
    // Cancel still works
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Escape), 43.0)
            .unwrap()
    );

    // Create prompt entered before read_only also blocks Enter
    engine.set_read_only(false);
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('a')), 44.0)
            .unwrap()
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('x')), 45.0)
            .unwrap()
    );
    engine.set_read_only(true);
    assert!(
        !engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Enter), 46.0)
            .unwrap()
    );
    assert!(engine.drain_system_requests().is_empty());
    assert!(
        engine
            .dispatch_command("file_browser.close", &[], 47.0)
            .unwrap()
    );
    // Closing cancels the unresponded `refresh` List request from above.
    let close_reqs = engine.drain_system_requests();
    assert!(close_reqs.iter().all(|r| matches!(
        r.request,
        slimvim_protocol::SystemRequest::Cancel { .. }
    )));

    // 2. Settings overlay in read_only: blocks `s`, `settings.save`, and activating the `save` row
    assert!(engine.dispatch_command("settings.open", &[], 50.0).unwrap());
    assert!(
        !engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('s')), 51.0)
            .unwrap()
    );
    assert!(!engine.dispatch_command("settings.save", &[], 52.0).unwrap());
    let save_cmd_json = serde_json::to_string(&EditIntent::Command {
        name: "settings.save".to_owned(),
        args: Vec::new(),
    })
    .unwrap();
    assert!(!engine.apply_edit_intent_json(&save_cmd_json).unwrap());

    let save_idx = engine
        .active_overlay()
        .unwrap()
        .items
        .iter()
        .position(|i| i.id == "save")
        .expect("save row");
    assert!(
        engine
            .dispatch_command("settings.select_index", &[save_idx.to_string()], 53.0)
            .unwrap()
    );
    assert!(
        !engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Enter), 54.0)
            .unwrap()
    );
    assert!(
        !engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char(' ')), 55.0)
            .unwrap()
    );
    assert!(!engine.dispatch_command("settings.activate", &[], 56.0).unwrap());
    assert!(engine.drain_system_requests().is_empty());

    // Live session preview (non-save rows) remains permitted in read-only mode
    assert!(
        engine
            .dispatch_command("settings.select_index", &["0".to_owned()], 57.0)
            .unwrap()
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char('l')), 58.0)
            .unwrap()
    );
    assert_ne!(engine.resolved_theme().name, "slimvim-default");
    assert!(engine.drain_system_requests().is_empty());
}

#[test]
fn editor_engine_workspace_root_does_not_leak_into_saved_slimvim_toml() {
    let primary = load_primary_font();
    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(900, 600);
    engine
        .set_workspace_root("file:///Users/alice/myproj")
        .unwrap();
    engine
        .open_document("file:///Users/alice/myproj/main.rs", "fn main() {}\n", None, None)
        .unwrap();
    let _ = engine.drain_system_requests();

    assert!(engine.dispatch_command("settings.open", &[], 10.0).unwrap());
    assert!(
        engine
            .dispatch_command("settings.adjust", &["1".to_owned()], 11.0)
            .unwrap()
    );
    assert!(engine.dispatch_command("settings.save", &[], 12.0).unwrap());

    let reqs = engine.drain_system_requests();
    assert_eq!(reqs.len(), 1);
    let read_id = reqs[0].id.clone();
    assert!(matches!(
        &reqs[0].request,
        slimvim_protocol::SystemRequest::Read { uri }
            if uri.as_str() == "file:///Users/alice/myproj/.slimvim.toml"
    ));

    let not_found = SystemResponseEnvelope {
        jsonrpc: "2.0".to_owned(),
        id: Some(read_id),
        response: SystemResponse::Error(ProtocolError {
            code: ErrorCode::NotFound,
            message: "not found".to_owned(),
            retryable: false,
        }),
    };
    engine
        .handle_system_response_json(&serde_json::to_string(&not_found).unwrap())
        .unwrap();

    let write_reqs = engine.drain_system_requests();
    assert_eq!(write_reqs.len(), 1);
    let slimvim_protocol::SystemRequest::WriteCas { uri, content, .. } = &write_reqs[0].request
    else {
        panic!("expected WriteCas");
    };
    assert_eq!(uri.as_str(), "file:///Users/alice/myproj/.slimvim.toml");
    assert!(
        !content.contains("workspace_root"),
        "saved .slimvim.toml must not contain workspace_root:\n{content}"
    );
    assert!(
        !content.contains("root_uri"),
        "saved .slimvim.toml must not contain root_uri:\n{content}"
    );
    assert!(
        !content.contains("file:///Users/alice/myproj"),
        "saved .slimvim.toml must not contain local workspace path:\n{content}"
    );
    assert!(content.contains("[plugin_settings.ui]"));
}

fn type_ex_keys(engine: &mut EditorEngine, text: &str, start_ms: f64) {
    for (idx, ch) in text.chars().enumerate() {
        let key = match ch {
            '\n' => KeyCode::Enter,
            '\x1b' => KeyCode::Escape,
            c => KeyCode::Char(c),
        };
        let ts = start_ms + (idx as f64) * 5.0;
        engine
            .apply_key_chord_json(&key_intent_json(key), ts)
            .unwrap();
    }
}

#[test]
fn editor_engine_ex_aliases_open_overlays_set_colorscheme_and_sync_rnu() {
    let primary = load_primary_font();
    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(900, 600);
    engine.set_workspace_root("file:///workspace").unwrap();
    engine
        .open_document("file:///workspace/main.rs", "one\ntwo\nthree\n", None, None)
        .unwrap();
    let _ = engine.drain_system_requests();

    // `:Ex\n` opens `file_browser.overlay`
    type_ex_keys(&mut engine, ":Ex\n", 10.0);
    assert_eq!(
        engine.active_overlay().map(|o| o.id.as_str()),
        Some("file_browser.overlay")
    );
    let _ = engine.drain_system_requests();
    type_ex_keys(&mut engine, "\x1b", 100.0);
    assert!(engine.active_overlay().is_none());

    // `:Settings\n` opens `settings.overlay`
    type_ex_keys(&mut engine, ":Settings\n", 200.0);
    assert_eq!(
        engine.active_overlay().map(|o| o.id.as_str()),
        Some("settings.overlay")
    );
    type_ex_keys(&mut engine, "\x1b", 300.0);
    assert!(engine.active_overlay().is_none());

    // `:colorscheme tokyonight-night\n` updates active theme
    type_ex_keys(&mut engine, ":colorscheme tokyonight-night\n", 400.0);
    assert_eq!(engine.resolved_theme().name, "tokyonight-night");

    // `:colo\n` lists available colorschemes in status message
    type_ex_keys(&mut engine, ":colo\n", 600.0);
    assert!(
        engine
            .status_message()
            .is_some_and(|m| m.contains("tokyonight-night"))
    );

    // `:set rnu\n` and `:set scrolloff=3\n` update active viewport immediately
    type_ex_keys(&mut engine, ":set rnu\n", 700.0);
    assert!(engine.active_viewport().unwrap().relativenumber);
    assert!(engine.ui_settings().relativenumber);

    type_ex_keys(&mut engine, ":set scrolloff=3\n", 800.0);
    assert_eq!(engine.active_viewport().unwrap().scrolloff, 3);
    assert_eq!(engine.ui_settings().scrolloff, 3);
}

#[test]
fn editor_engine_readonly_blocks_write_with_path_and_saveas_ex_commands() {
    let primary = load_primary_font();
    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    engine.set_workspace_root("file:///workspace").unwrap();
    engine.open_document("mem://untitled-1", "draft", None, None).unwrap();
    let _ = engine.drain_system_requests();

    engine.set_read_only(true);

    for cmd_name in ["vim.saveas", "saveas"] {
        assert!(
            !engine
                .dispatch_command(cmd_name, &["foo.txt".to_owned()], 40.0)
                .unwrap(),
            "{cmd_name} must be blocked in read-only mode"
        );
        assert!(engine.drain_system_requests().is_empty());
    }

    for ex_cmd in ["w foo.txt", "wq foo.txt", "saveas foo.txt"] {
        assert!(
            !engine
                .dispatch_command("vim.ex", &[ex_cmd.to_owned()], 50.0)
                .unwrap(),
            "vim.ex '{ex_cmd}' must be blocked in read-only mode"
        );
        assert!(engine.drain_system_requests().is_empty());

        // Also verify submitting through CommandLine overlay is blocked on Enter
        type_ex_keys(&mut engine, &format!(":{ex_cmd}\n"), 100.0);
        assert!(engine.drain_system_requests().is_empty());
        // Escape out of command line if Enter was blocked
        type_ex_keys(&mut engine, "\x1b", 200.0);
    }
}

#[test]
fn editor_engine_saving_dirty_mem_buffer_clears_old_wal_uri() {
    let primary = load_primary_font();
    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    engine.set_workspace_root("file:///workspace").unwrap();
    engine
        .open_document("mem://untitled-1", "", None, None)
        .unwrap();
    let _ = engine.drain_system_requests();

    // Edit the mem:// buffer so it becomes dirty and emits WAL snapshot+tx
    type_ex_keys(&mut engine, "ihello\x1b", 10.0);
    assert!(engine.pending_wal_op_count() > 0);
    while engine.pop_wal_op().is_some() {}

    // Save to disk via `:w saved.rs`
    type_ex_keys(&mut engine, ":w saved.rs\n", 100.0);
    let reqs = engine.drain_system_requests();
    assert_eq!(reqs.len(), 1);
    let req = reqs.first().unwrap();
    let saved_uri = Uri::parse("file:///workspace/saved.rs").unwrap();
    let rev1 = BaseRevision::new(5, "h1");
    let resp = SystemResponseEnvelope::new(
        Some(req.id.clone()),
        SystemResponse::WriteCasOk {
            uri: saved_uri.clone(),
            base_revision: rev1.clone(),
            metadata: FileMetadata {
                uri: saved_uri,
                byte_len: 5,
                modified_unix_ms: None,
                base_revision: Some(rev1),
                is_dir: false,
                readonly: false,
            },
        },
    );
    engine
        .handle_system_response_json(&serde_json::to_string(&resp).unwrap())
        .unwrap();

    let mut clear_ops = Vec::new();
    while let Some(op) = engine.pop_wal_op() {
        clear_ops.push((op.kind, op.uri));
    }
    assert!(
        clear_ops
            .iter()
            .any(|(kind, uri)| *kind == "clear" && uri == "mem://untitled-1"),
        "expected WAL clear op for old mem://untitled-1 URI, got: {clear_ops:?}"
    );
    assert_eq!(engine.active_uri().as_deref(), Some("file:///workspace/saved.rs"));

    // `conflict.save` on a mem:// buffer returns E32 status message
    type_ex_keys(&mut engine, ":enew\n", 200.0);
    assert!(
        engine
            .active_uri()
            .as_deref()
            .is_some_and(|u| u.starts_with("mem://untitled-"))
    );
    engine
        .dispatch_conflict_command("conflict.save", &[])
        .unwrap();
    assert_eq!(
        engine.status_message(),
        Some("E32: No file name (use :w <path>)")
    );
    assert!(engine.drain_system_requests().is_empty());
}

#[test]
fn editor_engine_command_palette_which_key_pointer_wheel_and_host_commands() {
    let primary = load_primary_font();
    let mut engine = EditorEngine::new(&primary, None, 14.0, 1.25, 1.0).unwrap();
    engine.resize(900, 600);
    engine
        .open_document("file:///workspace/main.rs", "alpha\nbeta\n", None, None)
        .unwrap();

    // 1. `<Space>` opens Which-Key popup, wheel scroll moves selection, clicking row drills/activates, outside click closes
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Char(' ')), 10.0)
            .unwrap()
    );
    assert_eq!(
        engine.active_overlay().map(|o| o.id.as_str()),
        Some("which_key.overlay")
    );
    assert!(engine.wheel_scroll(450.0, 240.0, 1, 0));
    assert_eq!(
        engine.active_overlay().map(|o| o.selected_index),
        Some(1)
    );
    assert!(engine.wheel_scroll(450.0, 240.0, -1, 0));
    assert_eq!(
        engine.active_overlay().map(|o| o.selected_index),
        Some(0)
    );

    // Click outside Which-Key closes it cleanly without moving cursor
    assert!(engine.pointer_down(2.0, 2.0, 0, false, false, false));
    assert!(engine.active_overlay().is_none());
    assert_eq!(engine.cursor_byte(), Some(0));

    // 2. `<M-k>` opens Command Palette, wheel scroll & pointer click work, and `view.toggle_touch` emits host command JSON
    let cmd_k = serde_json::to_string(&EditIntent::KeyChord(KeyChord {
        key: KeyCode::Char('k'),
        modifiers: KeyModifiers {
            meta: true,
            ..KeyModifiers::default()
        },
    }))
    .unwrap();
    assert!(engine.apply_key_chord_json(&cmd_k, 20.0).unwrap());
    assert_eq!(
        engine.active_overlay().map(|o| o.id.as_str()),
        Some("command_palette.overlay")
    );
    assert!(engine.wheel_scroll(450.0, 240.0, 1, 0));
    assert_eq!(
        engine.active_overlay().map(|o| o.selected_index),
        Some(1)
    );

    // Filter to `toggle touch` and confirm via Enter -> `take_host_commands_json` returns `[["view.toggle_touch",[]]]`
    assert!(
        engine
            .apply_text_intent_json(&insert_intent_json("toggle touch"), 30.0)
            .unwrap()
    );
    assert!(
        engine
            .apply_key_chord_json(&key_intent_json(KeyCode::Enter), 40.0)
            .unwrap()
    );
    assert!(engine.active_overlay().is_none());
    assert_eq!(
        engine.take_host_commands_json().unwrap(),
        r#"[["view.toggle_touch",[]]]"#
    );
    assert_eq!(engine.take_host_commands_json().unwrap(), "[]");
}
