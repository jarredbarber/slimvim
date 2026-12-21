#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::fs;
use std::path::PathBuf;

use slimvim_core::{DeleteDirection, EditIntent, KeyChord, KeyCode, KeyModifiers, TextIntent};
use slimvim_protocol::BaseRevision;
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

    // Move to end of line and type " world"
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

    // Clean cursor navigation must not dirty the buffer or emit WAL records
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
