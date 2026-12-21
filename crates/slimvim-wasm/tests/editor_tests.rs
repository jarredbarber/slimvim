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
