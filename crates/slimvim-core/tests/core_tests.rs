#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use slimvim_core::{
    Buffer, BufferId, BufferRevision, CoreError, Decoration, DecorationId, DecorationKind,
    DecorationOp, DeleteDirection, EditIntent, EditOrigin, FoldRange, KeyChord, KeyCode,
    KeyModifiers, MappingBias, Selection, SelectionSet, SplitDirection, StaleRevisionError,
    SyntaxEngine, TabId, TextChange, TextIntent, Transaction, Viewport, VirtualLine, Workspace,
    WorkspaceSession, diff_utf8_strings, line_content_col_utf16_to_utf8_byte,
    line_content_utf16_len, str_utf8_to_utf16, str_utf16_to_utf8,
};
use slimvim_protocol::{BaseRevision, Uri};
use slimvim_syntax::{SyntaxLanguage, SyntaxSession};

#[test]
fn transaction_updates_rope_revision_dirty_and_anchored_decorations() {
    let uri = Uri::mem("doc/1").unwrap_or_else(|e| panic!("uri: {e}"));
    let base = BaseRevision::new(11, "deadbeef");
    let mut buf = Buffer::new(BufferId(1), uri, "hello world").with_base_revision(Some(base));

    assert_eq!(buf.revision(), BufferRevision(0));
    assert!(!buf.is_dirty());

    let dec_expand_id = DecorationId(1);
    let dec_shift_id = DecorationId(2);
    let tx_add = Transaction::builder(BufferId(1))
        .add_decoration(Decoration {
            id: dec_expand_id,
            namespace: "lsp".to_owned(),
            kind: DecorationKind::Diagnostic,
            start_byte: 6,
            end_byte: 11,
            start_bias: MappingBias::Left,
            end_bias: MappingBias::Right,
            label: Some("word".to_owned()),
            style_token: Some("diag.warn".to_owned()),
        })
        .add_decoration(Decoration {
            id: dec_shift_id,
            namespace: "lsp".to_owned(),
            kind: DecorationKind::Bookmark,
            start_byte: 6,
            end_byte: 11,
            start_bias: MappingBias::Right,
            end_bias: MappingBias::Right,
            label: None,
            style_token: None,
        })
        .record_undo(false)
        .build();
    let r1 = buf
        .apply_transaction(&tx_add)
        .unwrap_or_else(|e| panic!("apply decoration tx: {e}"));
    assert_eq!(r1.to_rev, BufferRevision(1));
    assert!(!buf.is_dirty());

    // Insert "rust " at byte 6 ("hello world" -> "hello rust world")
    let tx_edit = Transaction::builder(BufferId(1))
        .origin(EditOrigin::User)
        .replace(6, 6, "rust ")
        .build();
    let r2 = buf
        .apply_transaction(&tx_edit)
        .unwrap_or_else(|e| panic!("apply edit tx: {e}"));
    assert_eq!(r2.to_rev, BufferRevision(2));
    assert!(buf.is_dirty());
    assert_eq!(buf.text(), "hello rust world");

    let dec_expand = buf
        .decorations()
        .iter()
        .find(|d| d.id == dec_expand_id)
        .unwrap_or_else(|| panic!("expanding decoration preserved"));
    assert_eq!((dec_expand.start_byte, dec_expand.end_byte), (6, 16));

    let dec_shift = buf
        .decorations()
        .iter()
        .find(|d| d.id == dec_shift_id)
        .unwrap_or_else(|| panic!("right-biased decoration preserved"));
    assert_eq!((dec_shift.start_byte, dec_shift.end_byte), (11, 16));

    // Clear namespace via transaction
    let tx_clear = Transaction::builder(BufferId(1))
        .decoration_op(DecorationOp::ClearNamespace("lsp".to_owned()))
        .record_undo(false)
        .build();
    buf.apply_transaction(&tx_clear)
        .unwrap_or_else(|e| panic!("clear decoration tx: {e}"));
    assert!(buf.decorations().is_empty());
}

#[test]
fn undo_tree_supports_branching_and_does_not_record_undo_as_edit() {
    let uri = Uri::mem("undo").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut buf = Buffer::new(BufferId(1), uri, "a");

    let tx1 = Transaction::builder(BufferId(1))
        .origin(EditOrigin::User)
        .replace(1, 1, "b")
        .build();
    buf.apply_transaction(&tx1)
        .unwrap_or_else(|e| panic!("tx1: {e}"));
    assert_eq!(buf.text(), "ab");

    let tx2 = Transaction::builder(BufferId(1))
        .origin(EditOrigin::Plugin("mode_vim".to_owned()))
        .replace(2, 2, "c")
        .build();
    buf.apply_transaction(&tx2)
        .unwrap_or_else(|e| panic!("tx2: {e}"));
    assert_eq!(buf.text(), "abc");
    assert_eq!(buf.revision(), BufferRevision(2));

    // Undo once -> "ab", revision advances monotonically, no new undo branch created
    let u1 = buf
        .undo()
        .unwrap_or_else(|e| panic!("undo 1: {e}"))
        .unwrap_or_else(|| panic!("expected undo step"));
    assert_eq!(u1.to_rev, BufferRevision(3));
    assert_eq!(buf.text(), "ab");

    // Edit at "ab" creates a second branch: "abd"
    let tx3 = Transaction::builder(BufferId(1))
        .origin(EditOrigin::User)
        .replace(2, 2, "d")
        .build();
    buf.apply_transaction(&tx3)
        .unwrap_or_else(|e| panic!("tx3: {e}"));
    assert_eq!(buf.text(), "abd");

    // Undo back to "ab"
    buf.undo().unwrap_or_else(|e| panic!("undo 2: {e}"));
    assert_eq!(buf.text(), "ab");
    assert_eq!(buf.undo_tree().current_children_count(), 2);

    // Default redo goes to last active branch ("abd")
    buf.redo().unwrap_or_else(|e| panic!("redo: {e}"));
    assert_eq!(buf.text(), "abd");

    // Undo and explicitly redo branch 0 ("abc")
    buf.undo().unwrap_or_else(|e| panic!("undo 3: {e}"));
    buf.redo_branch(0)
        .unwrap_or_else(|e| panic!("redo branch 0: {e}"));
    assert_eq!(buf.text(), "abc");
}

#[test]
fn utf16_utf8_conversion_handles_ascii_cjk_emoji_and_invalid_bounds() {
    // 'a' (1B, 1 UTF-16), 'é' (2B, 1 UTF-16), '中' (3B, 1 UTF-16), '🦀' (4B, 2 UTF-16)
    let text = "aé中🦀\nline2🦀end";
    let uri = Uri::mem("utf16").unwrap_or_else(|e| panic!("uri: {e}"));
    let buf = Buffer::new(BufferId(1), uri, text);

    // Line 0 bytes: a=0..1, é=1..3, 中=3..6, 🦀=6..10, \n=10..11
    // Line 0 UTF-16: a=0..1, é=1..2, 中=2..3, 🦀=3..5, \n=5..6
    assert_eq!(buf.utf8_byte_to_utf16(0), 0);
    assert_eq!(buf.utf8_byte_to_utf16(1), 1);
    assert_eq!(buf.utf8_byte_to_utf16(3), 2);
    assert_eq!(buf.utf8_byte_to_utf16(6), 3);
    assert_eq!(buf.utf8_byte_to_utf16(10), 5);
    assert_eq!(buf.utf8_byte_to_utf16(11), 6);

    assert_eq!(buf.utf16_to_utf8_byte(0), 0);
    assert_eq!(buf.utf16_to_utf8_byte(1), 1);
    assert_eq!(buf.utf16_to_utf8_byte(2), 3);
    assert_eq!(buf.utf16_to_utf8_byte(3), 6);
    assert_eq!(buf.utf16_to_utf8_byte(5), 10);

    // Mid-surrogate UTF-16 offset (4 is inside 🦀) clamps safely without panic to valid char boundary
    let mid_surrogate_byte = buf.utf16_to_utf8_byte(4);
    assert!(text.is_char_boundary(mid_surrogate_byte));
    assert_eq!(mid_surrogate_byte, 6);

    // Mid-UTF-8 byte offset (8 is inside 🦀) clamps safely without panic
    let mid_utf8_u16 = buf.utf8_byte_to_utf16(8);
    assert_eq!(mid_utf8_u16, 3);

    // Out-of-bounds offsets clamp to end cleanly without panic
    assert_eq!(buf.utf16_to_utf8_byte(99_999), text.len());
    assert_eq!(buf.utf8_byte_to_utf16(99_999), text.encode_utf16().count());

    // Line/column UTF-16 roundtrip on line 1 ("line2🦀end")
    let (line, col16) = buf.utf8_byte_to_line_col_utf16(11 + 5 + 4); // after "line2🦀"
    assert_eq!((line, col16), (1, 7));
    assert_eq!(buf.line_col_utf16_to_utf8_byte(1, 7), 11 + 5 + 4);
    assert_eq!(buf.line_col_utf16_to_utf8_byte(999, 999), text.len());

    // Line/column UTF-8 roundtrip and clamping on line 1 ("line2🦀end")
    let (line8, col8) = buf.utf8_byte_to_line_col_utf8(11 + 5 + 4);
    assert_eq!((line8, col8), (1, 9));
    assert_eq!(buf.line_col_utf8_to_utf8_byte(1, 9), 11 + 5 + 4);
    // Mid-UTF-8 column inside 🦀 snaps to char boundary without panicking
    let mid_utf8_col = buf.line_col_utf8_to_utf8_byte(1, 7);
    assert!(text.is_char_boundary(mid_utf8_col));
    assert_eq!(mid_utf8_col, 11 + 5);
    assert_eq!(buf.line_col_utf8_to_utf8_byte(1, 999), text.len());
    assert_eq!(buf.line_col_utf8_to_utf8_byte(999, 999), text.len());
}

#[test]
fn delta_ring_maps_positions_forward_and_rejects_stale_revisions() {
    let uri = Uri::mem("delta").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut buf = Buffer::new(BufferId(1), uri, "alpha beta gamma").with_delta_capacity(3);

    let rev0 = buf.revision(); // 0
    // Edit 1: insert "00_" at start -> "00_alpha beta gamma" (rev 1)
    buf.apply_transaction(&Transaction::builder(BufferId(1)).replace(0, 0, "00_").build())
        .unwrap_or_else(|e| panic!("e1: {e}"));
    let rev1 = buf.revision();

    // Edit 2: replace "beta" (now at 9..13) with "BETA_LONG" (+5 bytes) (rev 2)
    buf.apply_transaction(
        &Transaction::builder(BufferId(1))
            .replace(9, 13, "BETA_LONG")
            .build(),
    )
    .unwrap_or_else(|e| panic!("e2: {e}"));

    // Map "gamma" range from rev0 (11..16) forward to rev2 (should be 19..24)
    let mapped = buf
        .map_range_from_revision(rev0, 11, 16, MappingBias::Left, MappingBias::Right)
        .unwrap_or_else(|e| panic!("map rev0: {e}"));
    assert_eq!(mapped, (19, 24));
    assert_eq!(buf.text().get(mapped.0..mapped.1), Some("gamma"));

    // Push 2 more edits so rev0 falls outside ring capacity (capacity 3 holds rev2, rev3, rev4; rev1->rev2, rev2->rev3, rev3->rev4)
    buf.apply_transaction(&Transaction::builder(BufferId(1)).replace(0, 0, "1").build())
        .unwrap_or_else(|e| panic!("e3: {e}"));
    buf.apply_transaction(&Transaction::builder(BufferId(1)).replace(0, 0, "2").build())
        .unwrap_or_else(|e| panic!("e4: {e}"));

    // rev0 is now too stale and must be rejected explicitly
    let stale_err = buf.map_byte_from_revision(rev0, 11, MappingBias::Left);
    assert!(matches!(stale_err, Err(StaleRevisionError::Stale { .. })));

    // rev1 is still inside ring capacity=3 (covers rev1 -> rev4)
    let from_rev1 = buf
        .map_byte_from_revision(rev1, 14, MappingBias::Left)
        .unwrap_or_else(|e| panic!("rev1 still mappable: {e}"));
    assert_eq!(from_rev1, 14 + 5 + 2);

    // Future revision is rejected
    let future_err = buf.map_byte_from_revision(BufferRevision(999), 0, MappingBias::Left);
    assert!(matches!(future_err, Err(StaleRevisionError::Future { .. })));
}

#[test]
fn workspace_splits_and_view_states_are_independent_and_project_viewport_bounded() {
    let mut ws = Workspace::new();
    let mut text = String::new();
    for i in 0..200 {
        text.push_str(&format!("line_{i:03}_abcdefghijklmnop\n"));
    }
    let uri = Uri::file("/repo/long.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let (buf_id, view1) = ws
        .open_buffer(uri.clone(), &text, None, None)
        .unwrap_or_else(|e| panic!("open: {e}"));

    // Opening same URI again returns same BufferId
    let (buf_id_again, _) = ws
        .open_buffer(uri, &text, None, None)
        .unwrap_or_else(|e| panic!("reopen: {e}"));
    assert_eq!(buf_id, buf_id_again);

    let view2 = ws
        .split_view(view1, SplitDirection::Vertical, None)
        .unwrap_or_else(|e| panic!("split: {e}"));
    assert_ne!(view1, view2);
    assert_eq!(ws.active_view_id(), Some(view2));

    // Configure independent cursors, folds, and wrap widths per split
    let tx_v1 = Transaction::builder(buf_id)
        .target_view(view1)
        .set_selections(SelectionSet::single(Selection::cursor(0)))
        .viewport(Viewport {
            scroll_line: 0,
            scroll_col: 0,
            width_cols: 10,
            height_rows: 5,
            soft_wrap: true,
            ..Viewport::default()
        })
        .record_undo(false)
        .build();
    ws.apply_transaction(tx_v1)
        .unwrap_or_else(|e| panic!("tx_v1: {e}"));

    let tx_v2 = Transaction::builder(buf_id)
        .target_view(view2)
        .set_selections(SelectionSet::single(Selection::cursor(50)))
        .viewport(Viewport {
            scroll_line: 10,
            scroll_col: 0,
            width_cols: 80,
            height_rows: 4,
            soft_wrap: false,
            ..Viewport::default()
        })
        .record_undo(false)
        .build();
    ws.apply_transaction(tx_v2)
        .unwrap_or_else(|e| panic!("tx_v2: {e}"));

    // Add fold to view2 only
    {
        let v2 = ws
            .view_mut(view2)
            .unwrap_or_else(|| panic!("view2 exists"));
        v2.add_fold(FoldRange {
            start_line: 10,
            end_line: 12,
            placeholder: Some("...".to_owned()),
        });
        v2.add_virtual_line(VirtualLine {
            after_logical_line: 10,
            text: "// folded hint".to_owned(),
            style_token: Some("comment".to_owned()),
        });
    }

    let buf = ws.buffer(buf_id).unwrap_or_else(|| panic!("buf exists"));
    let v1 = ws.view(view1).unwrap_or_else(|| panic!("v1 exists"));
    let v2 = ws.view(view2).unwrap_or_else(|| panic!("v2 exists"));

    assert_eq!(v1.selections().primary().head, 0);
    assert_eq!(v2.selections().primary().head, 50);

    // Soft wrap projection for view1 is bounded by height_rows=5
    let proj1 = v1.project_viewport(buf);
    assert_eq!(proj1.rows.len(), 5);
    assert_eq!(proj1.rows.first().map(|r| (r.logical_line, r.wrap_index)), Some((0, 0)));
    assert_eq!(proj1.rows.get(1).map(|r| (r.logical_line, r.wrap_index)), Some((0, 1)));

    // Folded projection for view2 skips lines 11 and 12, renders virtual line after 10, and stops at height_rows=4
    let proj2 = v2.project_viewport(buf);
    assert_eq!(proj2.rows.len(), 4);
    assert_eq!(proj2.rows.first().map(|r| r.logical_line), Some(10));
    assert_eq!(proj2.rows.first().map(|r| r.folded_line_count), Some(2));
    assert!(proj2.rows.get(1).and_then(|r| r.virtual_line.as_ref()).is_some());
    assert_eq!(proj2.rows.get(2).map(|r| r.logical_line), Some(13));
    assert_eq!(proj2.rows.get(3).map(|r| r.logical_line), Some(14));

    // Visual <-> logical coordinate mapping on soft-wrapped view1
    assert_eq!(proj1.logical_to_visual(buf, 0, 12), Some((1, 2)));
    assert_eq!(proj1.visual_to_logical(buf, 1, 2), Some((0, 12)));

    // Edit in view1 at byte 0 maps view2's selection forward without clobbering view2's distinct cursor
    let tx_insert = Transaction::builder(buf_id)
        .target_view(view1)
        .replace(0, 0, "PREFIX_")
        .set_selections(SelectionSet::single(Selection::cursor(7)))
        .build();
    ws.apply_transaction(tx_insert)
        .unwrap_or_else(|e| panic!("insert: {e}"));

    let v1_after = ws.view(view1).unwrap_or_else(|| panic!("v1"));
    let v2_after = ws.view(view2).unwrap_or_else(|| panic!("v2"));
    assert_eq!(v1_after.selections().primary().head, 7);
    assert_eq!(v2_after.selections().primary().head, 57);

    // Session snapshot round-trips and restores independent views
    let session = ws.session_snapshot();
    let json = serde_json::to_string(&session).unwrap_or_else(|e| panic!("ser session: {e}"));
    let decoded_session: slimvim_core::WorkspaceSession =
        serde_json::from_str(&json).unwrap_or_else(|e| panic!("de session: {e}"));
    let restored_text = ws.buffer(buf_id).map(Buffer::text).unwrap_or_default();
    let restored = Workspace::restore_session(&decoded_session, |_| restored_text.clone())
        .unwrap_or_else(|e| panic!("restore session: {e}"));
    assert_eq!(restored.active_view_id(), Some(view2));
    assert_eq!(
        restored.view(view1).map(|v| v.selections().primary().head),
        Some(7)
    );
    assert_eq!(
        restored.view(view2).map(|v| v.selections().primary().head),
        Some(57)
    );

    // Closing view2 collapses split tree back to view1; closing last view is rejected
    ws.close_view(view2)
        .unwrap_or_else(|e| panic!("close view2: {e}"));
    assert_eq!(ws.active_view_id(), Some(view1));
    assert!(ws.close_view(view1).is_err());
}

#[test]
fn multicursor_atomic_transaction_and_undo_redo_with_workspace_views() {
    let mut ws = Workspace::new();
    let uri = Uri::mem("multi").unwrap_or_else(|e| panic!("uri: {e}"));
    let (buf_id, view_id) = ws
        .open_buffer(uri, "aa bb cc", None, None)
        .unwrap_or_else(|e| panic!("open: {e}"));

    let initial_sels = SelectionSet::from_vec(
        vec![Selection::cursor(0), Selection::cursor(3), Selection::cursor(6)],
        1,
    );
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .set_selections(initial_sels)
            .record_undo(false)
            .build(),
    )
    .unwrap_or_else(|e| panic!("set sels: {e}"));

    let tx_multi = Transaction::builder(buf_id)
        .target_view(view_id)
        .changes(vec![
            TextChange::new(0, 0, "X"),
            TextChange::new(3, 3, "Y"),
            TextChange::new(6, 6, "Z"),
        ])
        .set_selections(SelectionSet::from_vec(
            vec![Selection::cursor(1), Selection::cursor(5), Selection::cursor(9)],
            1,
        ))
        .build();
    ws.apply_transaction(tx_multi)
        .unwrap_or_else(|e| panic!("multi: {e}"));
    assert_eq!(
        ws.buffer(buf_id).map(Buffer::text).as_deref(),
        Some("Xaa Ybb Zcc")
    );

    ws.undo(view_id)
        .unwrap_or_else(|e| panic!("undo: {e}"));
    assert_eq!(
        ws.buffer(buf_id).map(Buffer::text).as_deref(),
        Some("aa bb cc")
    );
    assert_eq!(
        ws.view(view_id).map(|v| v.selections().selections().len()),
        Some(3)
    );
    assert_eq!(
        ws.view(view_id).map(|v| v.selections().primary().head),
        Some(3)
    );

    ws.redo(view_id)
        .unwrap_or_else(|e| panic!("redo: {e}"));
    assert_eq!(
        ws.buffer(buf_id).map(Buffer::text).as_deref(),
        Some("Xaa Ybb Zcc")
    );
    assert_eq!(
        ws.view(view_id).map(|v| v.selections().primary().head),
        Some(5)
    );
}

#[test]
fn workspace_apply_transaction_rejects_missing_or_mismatched_target_view_atomically() {
    let mut ws = Workspace::new();
    let uri1 = Uri::mem("one").unwrap_or_else(|e| panic!("uri1: {e}"));
    let uri2 = Uri::mem("two").unwrap_or_else(|e| panic!("uri2: {e}"));
    let (buf1, view1) = ws
        .open_buffer(uri1, "alpha", None, None)
        .unwrap_or_else(|e| panic!("open1: {e}"));
    let (buf2, _) = ws
        .open_buffer(uri2, "beta", None, None)
        .unwrap_or_else(|e| panic!("open2: {e}"));
    let view2 = ws
        .split_view(view1, SplitDirection::Horizontal, Some(buf2))
        .unwrap_or_else(|e| panic!("split2: {e}"));

    let rev_before = ws.buffer(buf1).map(Buffer::revision);

    // Non-existent target_view must fail without modifying buf1 or its undo tree
    let bad_missing = Transaction::builder(buf1)
        .target_view(slimvim_core::ViewId(999))
        .replace(0, 0, "NOPE_")
        .build();
    assert!(matches!(
        ws.apply_transaction(bad_missing),
        Err(slimvim_core::CoreError::ViewNotFound(slimvim_core::ViewId(999)))
    ));
    assert_eq!(ws.buffer(buf1).map(Buffer::text).as_deref(), Some("alpha"));
    assert_eq!(ws.buffer(buf1).map(Buffer::revision), rev_before);
    assert!(!ws.buffer(buf1).is_some_and(|b| b.undo_tree().can_undo()));

    // Mismatched target_view (view2 belongs to buf2, not buf1) must fail atomically
    let bad_mismatch = Transaction::builder(buf1)
        .target_view(view2)
        .replace(0, 0, "NOPE_")
        .build();
    assert!(matches!(
        ws.apply_transaction(bad_mismatch),
        Err(slimvim_core::CoreError::ViewBufferMismatch { .. })
    ));
    assert_eq!(ws.buffer(buf1).map(Buffer::text).as_deref(), Some("alpha"));
    assert_eq!(ws.buffer(buf1).map(Buffer::revision), rev_before);
    assert!(!ws.buffer(buf1).is_some_and(|b| b.undo_tree().can_undo()));
}

#[test]
fn edit_delta_maps_adjacent_spans_correctly_with_left_and_right_bias() {
    use slimvim_core::EditDelta;

    // Adjacent replacement [0..3] -> "XX" (len 2) followed by pure insertion [3..3] -> "YY" (len 2)
    let delta = EditDelta::from_sorted_changes(
        BufferRevision(0),
        BufferRevision(1),
        &[
            TextChange::new(0, 3, "XX"),
            TextChange::new(3, 3, "YY"),
        ],
    );
    assert_eq!(delta.map_byte(3, MappingBias::Left), 2);
    assert_eq!(delta.map_byte(3, MappingBias::Right), 4);

    // Adjacent pure insertions at byte 3: "AA" then "BB"
    let adj_inserts = EditDelta::from_sorted_changes(
        BufferRevision(1),
        BufferRevision(2),
        &[
            TextChange::new(3, 3, "AA"),
            TextChange::new(3, 3, "BB"),
        ],
    );
    assert_eq!(adj_inserts.map_byte(3, MappingBias::Left), 3);
    assert_eq!(adj_inserts.map_byte(3, MappingBias::Right), 7);

    // Adjacent replacement [0..3] -> "XX" followed by replacement [3..5] -> "ZZZ"
    let adj_replacements = EditDelta::from_sorted_changes(
        BufferRevision(2),
        BufferRevision(3),
        &[
            TextChange::new(0, 3, "XX"),
            TextChange::new(3, 5, "ZZZ"),
        ],
    );
    assert_eq!(adj_replacements.map_byte(3, MappingBias::Left), 2);
    assert_eq!(adj_replacements.map_byte(3, MappingBias::Right), 5);
}

#[test]
fn syntax_engine_supports_step_limited_parse_fallback_resume_and_viewport_highlights() {
    let mut large_rust = String::new();
    for i in 0..300 {
        large_rust.push_str(&format!(
            "pub fn f_{i}(x: i32) -> i32 {{ let val = x + {i}; val }}\n"
        ));
    }

    let uri = Uri::file("/repo/big.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut buf = Buffer::new(BufferId(1), uri, &large_rust)
        .with_language(Some(SyntaxLanguage::Rust))
        .unwrap_or_else(|e| panic!("with_language: {e}"));

    assert!(buf.syntax().map(|s| s.is_parse_complete()).unwrap_or(false));

    // Insert header with step limit = 1 -> cancels mid-parse, keeps shifted fallback tree
    let header = "// top\n";
    let tx = Transaction::builder(BufferId(1))
        .replace(0, 0, header)
        .syntax_step_limit(Some(1))
        .build();
    let receipt = buf
        .apply_transaction(&tx)
        .unwrap_or_else(|e| panic!("tx: {e}"));
    let report = receipt
        .syntax_report
        .unwrap_or_else(|| panic!("expected syntax report"));
    assert!(report.canceled);
    assert!(report.has_tree);

    let syn = buf.syntax().unwrap_or_else(|| panic!("syntax"));
    assert!(!syn.is_parse_complete());
    assert_eq!(syn.tree_start_byte(), Some(header.len()));

    // Resume to completion during idle time
    let resumed = buf
        .resume_syntax_parse(None)
        .unwrap_or_else(|e| panic!("resume: {e}"))
        .unwrap_or_else(|| panic!("report"));
    assert!(resumed.completed);
    assert_eq!(buf.syntax().and_then(|s| s.tree_start_byte()), Some(0));

    // Viewport-bounded highlight query only spans requested lines
    let spans = buf
        .highlight_viewport(0, 3)
        .unwrap_or_else(|e| panic!("highlight: {e}"));
    assert!(!spans.is_empty());
    let line3_byte = buf.rope().line_to_byte(3);
    assert!(spans.iter().all(|s| s.start_byte < line3_byte));
}

#[test]
fn multi_chunk_rope_parse_and_highlight_match_contiguous_str_with_predicates() {
    // Generate >4 KiB Rust & Lua buffers with multi-byte UTF-8 and #match?/#eq? predicate targets.
    let mut rust_src = String::from("// café 🦀 中 header\n");
    let long_const = "CROSS_CHUNK_BOUNDARY_CONSTANT_IDENTIFIER_ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789";
    for i in 0..45 {
        rust_src.push_str(&format!(
            "pub const {long_const}_{i}: usize = {i}; // café 🦀 中\n\
             pub struct Item_{i}(pub Option<String>);\n\
             pub fn fn_{i}(x: i32) -> Item_{i} {{ Item_{i}(Some(format!(\"héllo {{x}} 🚀\"))) }}\n"
        ));
    }

    let mut lua_src = String::from("-- café 🦀 中 Lua header\nlocal Obj = {}\n");
    for i in 0..80 {
        lua_src.push_str(&format!(
            "local {long_const}_{i} = {i}\n\
             function Obj:method_{i}(arg)\n\
               if self ~= nil then return self.val .. tostring({long_const}_{i}) .. arg end\n\
               return \"café 🦀\"\n\
             end\n"
        ));
    }

    for (lang, text) in [
        (SyntaxLanguage::Rust, rust_src),
        (SyntaxLanguage::Lua, lua_src),
    ] {
        let rope = ropey::Rope::from_str(&text);
        let chunk_count = rope.chunks().count();
        assert!(
            chunk_count >= 4,
            "expected multi-chunk rope for {}, got {chunk_count} chunks",
            lang.id()
        );

        let mut engine = SyntaxEngine::new(lang)
            .unwrap_or_else(|e| panic!("engine {}: {e}", lang.id()));
        let rope_report = engine
            .parse_full(&rope, None)
            .unwrap_or_else(|e| panic!("rope parse {}: {e}", lang.id()));

        let mut ref_session = SyntaxSession::new(lang)
            .unwrap_or_else(|e| panic!("ref session {}: {e}", lang.id()));
        let ref_report = ref_session
            .parse(&text, None)
            .unwrap_or_else(|e| panic!("ref parse {}: {e}", lang.id()));

        assert_eq!(rope_report, ref_report);
        assert!(rope_report.completed);
        assert!(!rope_report.root_has_error);

        // Full-document viewport highlight matches contiguous &str highlight span-for-span.
        let total_lines = rope.len_lines();
        let rope_all_spans = engine
            .highlight_viewport(&rope, 0, total_lines)
            .unwrap_or_else(|e| panic!("rope hl all {}: {e}", lang.id()));
        let ref_all_spans = ref_session
            .highlight_range(&text, 0, text.len())
            .unwrap_or_else(|e| panic!("ref hl all {}: {e}", lang.id()));
        assert_eq!(rope_all_spans, ref_all_spans);

        // Verify at least one highlighted span actually straddles a rope chunk boundary.
        let mut chunk_boundaries = Vec::new();
        let mut acc = 0usize;
        for chunk in rope.chunks() {
            acc = acc.saturating_add(chunk.len());
            if acc < rope.len_bytes() {
                chunk_boundaries.push(acc);
            }
        }
        assert!(
            rope_all_spans.iter().any(|span| {
                chunk_boundaries
                    .iter()
                    .any(|&b| span.start_byte < b && b < span.end_byte)
            }),
            "expected at least one span to cross a rope chunk boundary in {}",
            lang.id()
        );

        // Mid-document viewport slice matches contiguous &str range highlight.
        let mid_start = total_lines / 3;
        let mid_end = (mid_start + 15).min(total_lines);
        let start_byte = rope.line_to_byte(mid_start);
        let end_byte = rope.line_to_byte(mid_end);
        let rope_slice_spans = engine
            .highlight_viewport(&rope, mid_start, mid_end)
            .unwrap_or_else(|e| panic!("rope hl slice {}: {e}", lang.id()));
        let ref_slice_spans = ref_session
            .highlight_range(&text, start_byte, end_byte)
            .unwrap_or_else(|e| panic!("ref hl slice {}: {e}", lang.id()));
        assert_eq!(rope_slice_spans, ref_slice_spans);
        assert!(!rope_slice_spans.is_empty());
    }
}

#[test]
fn multi_chunk_rope_step_limit_fallback_resume_and_stale_highlight_safety() {
    let mut rust_src = String::new();
    for i in 0..300 {
        rust_src.push_str(&format!(
            "pub const K_{i}: i32 = {i}; pub fn f_{i}(x: i32) -> i32 {{ x + K_{i} }}\n"
        ));
    }

    let uri = Uri::file("/repo/multichunk.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut buf = Buffer::new(BufferId(7), uri, &rust_src)
        .with_language(Some(SyntaxLanguage::Rust))
        .unwrap_or_else(|e| panic!("with_language: {e}"));
    assert!(buf.rope().chunks().count() > 4);

    // Edit at byte 0 with max_steps = Some(1) -> canceled, keeps shifted fallback tree
    let header = "// 🦀 multi-byte header\n";
    let tx = Transaction::builder(BufferId(7))
        .replace(0, 0, header)
        .syntax_step_limit(Some(1))
        .build();
    let receipt = buf
        .apply_transaction(&tx)
        .unwrap_or_else(|e| panic!("tx: {e}"));
    let report = receipt
        .syntax_report
        .unwrap_or_else(|| panic!("expected syntax report"));
    assert!(report.canceled);
    assert!(report.has_tree);
    assert_eq!(buf.syntax().and_then(|s| s.tree_start_byte()), Some(header.len()));

    // Highlighting while shifted fallback tree is active must not panic.
    let fallback_spans = buf
        .highlight_viewport(0, 10)
        .unwrap_or_else(|e| panic!("fallback highlight: {e}"));
    let _ = fallback_spans;

    // Resume to completion and verify mid-buffer viewport highlights match reference &str.
    let resumed = buf
        .resume_syntax_parse(None)
        .unwrap_or_else(|e| panic!("resume: {e}"))
        .unwrap_or_else(|| panic!("expected report"));
    assert!(resumed.completed);
    assert_eq!(buf.syntax().and_then(|s| s.tree_start_byte()), Some(0));

    let full_text = buf.text();
    let mut ref_session =
        SyntaxSession::new(SyntaxLanguage::Rust).unwrap_or_else(|e| panic!("ref: {e}"));
    ref_session
        .parse(&full_text, None)
        .unwrap_or_else(|e| panic!("ref parse: {e}"));

    let start_line = 120;
    let end_line = 140;
    let rope_spans = buf
        .highlight_viewport(start_line, end_line)
        .unwrap_or_else(|e| panic!("viewport highlight: {e}"));
    let ref_spans = ref_session
        .highlight_range(
            &full_text,
            buf.rope().line_to_byte(start_line),
            buf.rope().line_to_byte(end_line),
        )
        .unwrap_or_else(|e| panic!("ref highlight: {e}"));
    assert_eq!(rope_spans, ref_spans);
    assert!(!rope_spans.is_empty());

    // Stale/truncated rope highlight (node ranges out of bounds or mid-UTF-8) must not panic.
    let mut engine =
        SyntaxEngine::new(SyntaxLanguage::Rust).unwrap_or_else(|e| panic!("engine: {e}"));
    let full_rope = ropey::Rope::from_str("pub fn foo() { let CONST_VAL = 1; }\n");
    engine
        .parse_full(&full_rope, None)
        .unwrap_or_else(|e| panic!("parse: {e}"));
    let truncated_rope = ropey::Rope::from_str("🦀\n");
    let stale_spans = engine
        .highlight_viewport(&truncated_rope, 0, 1)
        .unwrap_or_else(|e| panic!("stale viewport highlight: {e}"));
    let _ = stale_spans;

    // Inverted/empty viewport lines must return empty Vec without panic.
    let inverted = engine
        .highlight_viewport(&full_rope, 5, 1)
        .unwrap_or_else(|e| panic!("inverted: {e}"));
    assert!(inverted.is_empty());
}

#[test]
fn edit_intents_and_property_fuzz_invariants_hold() {
    let chord = EditIntent::KeyChord(KeyChord {
        key: KeyCode::Char('s'),
        modifiers: KeyModifiers {
            ctrl: true,
            ..KeyModifiers::default()
        },
    });
    let text_intent = EditIntent::Text(TextIntent::Delete {
        range: None,
        direction: DeleteDirection::Backward,
    });
    let cmd = EditIntent::Command {
        name: "write".to_owned(),
        args: vec![],
    };
    assert_ne!(chord, text_intent);
    assert_ne!(text_intent, cmd);

    // Deterministic property test: random edits + undo/redo preserve rope == reference String and valid UTF-8/UTF-16 offsets
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };

    let samples = ["", "a", "é", "中", "🦀", "\n", "xyz"];
    let uri = Uri::mem("fuzz").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut buf = Buffer::new(BufferId(1), uri, "initial 🦀 text\nline two\n");
    let mut reference = buf.text();

    for step in 0..200u32 {
        let choice = next_u64() % 10;
        if choice < 2 && buf.undo_tree().can_undo() {
            buf.undo().unwrap_or_else(|e| panic!("undo at {step}: {e}"));
            reference = buf.text();
            continue;
        }
        if choice == 2 && buf.undo_tree().can_redo() {
            buf.redo().unwrap_or_else(|e| panic!("redo at {step}: {e}"));
            reference = buf.text();
            continue;
        }

        let len = reference.len();
        let a = if len == 0 { 0 } else { (next_u64() as usize) % (len + 1) };
        let b = if len == 0 { 0 } else { (next_u64() as usize) % (len + 1) };
        let raw_start = a.min(b);
        let raw_end = a.max(b);
        let start = buf.clamp_byte_to_char_boundary(raw_start);
        let end = buf.clamp_byte_to_char_boundary(raw_end).max(start);
        let piece_idx = (next_u64() as usize) % samples.len();
        let insert = samples.get(piece_idx).copied().unwrap_or("");

        reference.replace_range(start..end, insert);
        let tx = Transaction::builder(BufferId(1))
            .changes(vec![TextChange {
                start_byte: start,
                old_end_byte: end,
                inserted_text: insert.to_owned(),
            }])
            .build();
        buf.apply_transaction(&tx)
            .unwrap_or_else(|e| panic!("apply at {step}: {e}"));
        assert_eq!(buf.text(), reference);

        // Check UTF-16 roundtrip on a clamped offset
        let probe = buf.clamp_byte_to_char_boundary((next_u64() as usize) % (reference.len() + 1));
        let u16_off = buf.utf8_byte_to_utf16(probe);
        assert_eq!(buf.utf16_to_utf8_byte(u16_off), probe);
    }
}

#[test]
fn visual_projection_soft_wrap_boundary_maps_to_next_wrapped_row() {
    let mut ws = Workspace::new();
    let uri = Uri::mem("wrap_boundary").unwrap_or_else(|e| panic!("uri: {e}"));
    let (buf_id, view_id) = ws
        .open_buffer(uri, "0123456789abcdefghij\nsecond", None, None)
        .unwrap_or_else(|e| panic!("open: {e}"));

    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .viewport(Viewport {
                scroll_line: 0,
                scroll_col: 0,
                width_cols: 10,
                height_rows: 5,
                soft_wrap: true,
                ..Viewport::default()
            })
            .record_undo(false)
            .build(),
    )
    .unwrap_or_else(|e| panic!("vp: {e}"));

    let buf = ws.buffer(buf_id).unwrap_or_else(|| panic!("buf"));
    let view = ws.view(view_id).unwrap_or_else(|| panic!("view"));
    let proj = view.project_viewport(buf);

    assert_eq!(proj.logical_to_visual(buf, 0, 0), Some((0, 0)));
    assert_eq!(proj.logical_to_visual(buf, 0, 9), Some((0, 9)));
    assert_eq!(proj.logical_to_visual(buf, 0, 10), Some((1, 0)));
    assert_eq!(proj.logical_to_visual(buf, 0, 20), Some((1, 10)));
    assert_eq!(proj.logical_to_visual(buf, 1, 0), Some((2, 0)));
    assert_eq!(proj.logical_to_visual(buf, 1, 6), Some((2, 6)));

    // Height-clipped viewport where second wrapped row is off-screen
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .viewport(Viewport {
                scroll_line: 0,
                scroll_col: 0,
                width_cols: 10,
                height_rows: 1,
                soft_wrap: true,
                ..Viewport::default()
            })
            .record_undo(false)
            .build(),
    )
    .unwrap_or_else(|e| panic!("vp2: {e}"));
    let buf = ws.buffer(buf_id).unwrap_or_else(|| panic!("buf"));
    let view = ws.view(view_id).unwrap_or_else(|| panic!("view"));
    let clipped = view.project_viewport(buf);
    assert_eq!(clipped.logical_to_visual(buf, 0, 9), Some((0, 9)));
    assert_eq!(clipped.logical_to_visual(buf, 0, 10), None);

    // Multi-byte UTF-8 soft-wrap boundary ('é' is 2 bytes, 1 char): 5 chars = 10 bytes wrapped at 3 cols
    let uri_mb = Uri::mem("wrap_mb").unwrap_or_else(|e| panic!("uri_mb: {e}"));
    let (mb_buf_id, mb_view_id) = ws
        .open_buffer(uri_mb, "ééééé", None, None)
        .unwrap_or_else(|e| panic!("open mb: {e}"));
    ws.apply_transaction(
        Transaction::builder(mb_buf_id)
            .target_view(mb_view_id)
            .viewport(Viewport {
                scroll_line: 0,
                scroll_col: 0,
                width_cols: 3,
                height_rows: 4,
                soft_wrap: true,
                ..Viewport::default()
            })
            .record_undo(false)
            .build(),
    )
    .unwrap_or_else(|e| panic!("vp mb: {e}"));
    let mb_buf = ws.buffer(mb_buf_id).unwrap_or_else(|| panic!("mb buf"));
    let mb_view = ws.view(mb_view_id).unwrap_or_else(|| panic!("mb view"));
    let mb_proj = mb_view.project_viewport(mb_buf);
    assert_eq!(mb_proj.logical_to_visual(mb_buf, 0, 6), Some((1, 0)));
    assert_eq!(mb_proj.logical_to_visual(mb_buf, 0, 10), Some((1, 2)));
}

#[test]
fn visual_projection_stale_after_buffer_shrink_never_panics() {
    let mut ws = Workspace::new();
    let uri = Uri::mem("stale_proj").unwrap_or_else(|e| panic!("uri: {e}"));
    let (buf_id, view_id) = ws
        .open_buffer(
            uri,
            "0123456789abcdefghij\nline two\nline three\nline four\nline five",
            None,
            None,
        )
        .unwrap_or_else(|e| panic!("open: {e}"));

    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .viewport(Viewport {
                scroll_line: 0,
                scroll_col: 0,
                width_cols: 10,
                height_rows: 10,
                soft_wrap: true,
                ..Viewport::default()
            })
            .record_undo(false)
            .build(),
    )
    .unwrap_or_else(|e| panic!("vp: {e}"));

    let stale_proj = {
        let buf = ws.buffer(buf_id).unwrap_or_else(|| panic!("buf"));
        let view = ws.view(view_id).unwrap_or_else(|| panic!("view"));
        view.project_viewport(buf)
    };

    // Shrink buffer drastically while holding onto old VisualProjection
    let total_len = ws.buffer(buf_id).map_or(0, Buffer::len_bytes);
    ws.apply_transaction(
        Transaction::builder(buf_id)
            .target_view(view_id)
            .replace(0, total_len, "hi")
            .build(),
    )
    .unwrap_or_else(|e| panic!("shrink: {e}"));

    let shrunk_buf = ws.buffer(buf_id).unwrap_or_else(|| panic!("buf"));
    assert_eq!(stale_proj.logical_to_visual(shrunk_buf, 3, 0), None);
    assert_eq!(stale_proj.visual_to_logical(shrunk_buf, 5, 0), None);
    // Row 1 had byte_start=10 > shrunk len 2 -> returns None cleanly
    assert_eq!(stale_proj.visual_to_logical(shrunk_buf, 1, 0), None);
    // Row 0 had logical_line=0, byte_start=0 -> clamps safely to shrunk len
    assert_eq!(stale_proj.visual_to_logical(shrunk_buf, 0, 20), Some((0, 2)));
    let _ = stale_proj.logical_to_visual(shrunk_buf, 0, 2);
}

#[test]
fn workspace_open_buffer_resets_scroll_on_buffer_switch() {
    let mut ws = Workspace::new();
    let uri1 = Uri::mem("doc1").unwrap_or_else(|e| panic!("uri1: {e}"));
    let uri2 = Uri::mem("doc2").unwrap_or_else(|e| panic!("uri2: {e}"));

    let (buf1, view1) = ws
        .open_buffer(uri1.clone(), "a\nb\nc\nd\ne\nf", None, None)
        .unwrap_or_else(|e| panic!("open1: {e}"));

    ws.apply_transaction(
        Transaction::builder(buf1)
            .target_view(view1)
            .viewport(Viewport {
                scroll_line: 4,
                scroll_col: 12,
                width_cols: 42,
                height_rows: 15,
                soft_wrap: true,
                ..Viewport::default()
            })
            .record_undo(false)
            .build(),
    )
    .unwrap_or_else(|e| panic!("vp: {e}"));

    // Re-opening same URI preserves scroll
    let (buf1_again, view1_again) = ws
        .open_buffer(uri1, "", None, None)
        .unwrap_or_else(|e| panic!("reopen1: {e}"));
    assert_eq!((buf1_again, view1_again), (buf1, view1));
    assert_eq!(
        ws.view(view1).map(|v| (v.viewport.scroll_line, v.viewport.scroll_col)),
        Some((4, 12))
    );

    // Switching active_view to a different BufferId resets scroll_line and scroll_col to 0
    let (buf2, view2) = ws
        .open_buffer(uri2, "new buffer", None, None)
        .unwrap_or_else(|e| panic!("open2: {e}"));
    assert_ne!(buf2, buf1);
    assert_eq!(view2, view1);
    let vp = ws.view(view2).map(|v| v.viewport);
    assert_eq!(
        vp,
        Some(Viewport {
            scroll_line: 0,
            scroll_col: 0,
            width_cols: 42,
            height_rows: 15,
            soft_wrap: true,
            ..Viewport::default()
        })
    );
}

#[test]
fn str_utf8_utf16_helpers_handle_ascii_multibyte_surrogates_and_bounds() {
    assert_eq!(str_utf8_to_utf16("", 0), 0);
    assert_eq!(str_utf8_to_utf16("", 10), 0);
    assert_eq!(str_utf16_to_utf8("", 0), 0);
    assert_eq!(str_utf16_to_utf8("", 10), 0);

    // 'a' (1B, 1u16), 'é' (2B, 1u16), '中' (3B, 1u16), '🦀' (4B, 2u16), 'z' (1B, 1u16)
    let s = "aé中🦀z";
    let valid_pairs = [(0, 0), (1, 1), (3, 2), (6, 3), (10, 5), (11, 6)];
    for (b, u16_off) in valid_pairs {
        assert_eq!(str_utf8_to_utf16(s, b), u16_off);
        assert_eq!(str_utf16_to_utf8(s, u16_off), b);
    }

    // Mid-UTF-8 byte offsets floor to character start
    assert_eq!(str_utf8_to_utf16(s, 2), 1); // inside 'é'
    assert_eq!(str_utf8_to_utf16(s, 4), 2); // inside '中'
    assert_eq!(str_utf8_to_utf16(s, 5), 2); // inside '中'
    assert_eq!(str_utf8_to_utf16(s, 7), 3); // inside '🦀'
    assert_eq!(str_utf8_to_utf16(s, 9), 3); // inside '🦀'

    // Mid-surrogate UTF-16 offset floors to '🦀' start byte
    assert_eq!(str_utf16_to_utf8(s, 4), 6);

    // Out-of-bounds clamp to end
    assert_eq!(str_utf8_to_utf16(s, 999), 6);
    assert_eq!(str_utf16_to_utf8(s, 999), s.len());
}

#[test]
fn buffer_line_content_len_handles_lf_crlf_multibyte_and_out_of_bounds() {
    let uri = Uri::mem("line_len").unwrap_or_else(|e| panic!("uri: {e}"));
    let buf = Buffer::new(BufferId(1), uri, "abc\r\né🦀\n\nlast");
    assert_eq!(buf.line_content_byte_len(0), Some(3));
    assert_eq!(buf.line_content_char_len(0), Some(3));
    assert_eq!(buf.line_content_byte_len(1), Some(6)); // 'é' (2B) + '🦀' (4B)
    assert_eq!(buf.line_content_char_len(1), Some(2));
    assert_eq!(buf.line_content_byte_len(2), Some(0));
    assert_eq!(buf.line_content_char_len(2), Some(0));
    assert_eq!(buf.line_content_byte_len(3), Some(4));
    assert_eq!(buf.line_content_char_len(3), Some(4));
    assert_eq!(buf.line_content_byte_len(4), None);
    assert_eq!(buf.line_content_char_len(4), None);
}

#[test]
fn line_content_utf16_clamps_to_line_content_without_spilling_across_newline() {
    // Line 0: "a🦀" (1 + 2 = 3 utf16 cu, 5 bytes) + "\r\n"
    // Line 1: "b😀" (1 + 2 = 3 utf16 cu, 5 bytes)
    let uri = Uri::mem("line_u16").unwrap_or_else(|e| panic!("uri: {e}"));
    let buf = Buffer::new(BufferId(1), uri, "a🦀\r\nb😀");
    let rope = buf.rope();

    assert_eq!(line_content_utf16_len(rope, 0), 3);
    assert_eq!(line_content_utf16_len(rope, 1), 3);
    assert_eq!(line_content_utf16_len(rope, 2), 0);

    // Out-of-range UTF-16 column on line 0 clamps to byte 5 (before "\r\n"), NOT line 1
    assert_eq!(line_content_col_utf16_to_utf8_byte(rope, 0, 99), 5);
    // Mid-surrogate column 2 on line 0 clamps to start of '🦀' (byte 1)
    assert_eq!(line_content_col_utf16_to_utf8_byte(rope, 0, 2), 1);
    // Column 3 on line 1 resolves to end of "b😀"
    assert_eq!(line_content_col_utf16_to_utf8_byte(rope, 1, 3), rope.len_bytes());
    // Out-of-range line clamps to rope.len_bytes()
    assert_eq!(line_content_col_utf16_to_utf8_byte(rope, 99, 0), rope.len_bytes());
}

#[test]
fn diff_utf8_strings_preserves_surrogate_pairs_and_handles_splits_joins_and_repeated_chars() {
    assert_eq!(diff_utf8_strings("hello", "hello", None), None);

    // Swapping '😀' (F0 9F 98 80, UTF-16 D83D DE00) with '😁' (F0 9F 98 81, UTF-16 D83D DE01):
    // must replace the full scalar value rather than splitting high/low UTF-16 surrogates.
    assert_eq!(
        diff_utf8_strings("a😀b", "a😁b", None),
        Some((1, 5, "😁".to_owned()))
    );

    // Multi-line split and join
    assert_eq!(
        diff_utf8_strings("hello world", "hello\n world", None),
        Some((5, 5, "\n".to_owned()))
    );
    assert_eq!(
        diff_utf8_strings("hello\nworld", "helloworld", None),
        Some((5, 6, String::new()))
    );

    // Repeated char tie-breaking respects cursor hint
    assert_eq!(
        diff_utf8_strings("aaa", "aaaa", Some(1)),
        Some((1, 1, "a".to_owned()))
    );
    assert_eq!(
        diff_utf8_strings("aaa", "aa", Some(1)),
        Some((0, 1, String::new()))
    );
}

#[test]
fn apply_signed_shift_and_char_boundary_steps_are_safe_and_exact() {
    use ropey::Rope;
    use slimvim_core::{apply_signed_shift, next_char_byte, prev_char_byte};

    assert_eq!(apply_signed_shift(10, 5), 15);
    assert_eq!(apply_signed_shift(10, -4), 6);
    assert_eq!(apply_signed_shift(3, -10), 0);
    assert_eq!(apply_signed_shift(usize::MAX - 1, 10), usize::MAX);

    let rope = Rope::from_str("aé🦀z");
    // Byte offsets: a=0..1, é=1..3, 🦀=3..7, z=7..8
    assert_eq!(prev_char_byte(&rope, 0), 0);
    assert_eq!(prev_char_byte(&rope, 1), 0);
    assert_eq!(prev_char_byte(&rope, 3), 1);
    assert_eq!(prev_char_byte(&rope, 5), 1); // mid-'🦀' floors to 3, prev is 1
    assert_eq!(prev_char_byte(&rope, 8), 7);
    assert_eq!(prev_char_byte(&rope, 999), 7);

    assert_eq!(next_char_byte(&rope, 0), 1);
    assert_eq!(next_char_byte(&rope, 1), 3);
    assert_eq!(next_char_byte(&rope, 2), 3); // mid-'é' floors to 1, next is 3
    assert_eq!(next_char_byte(&rope, 3), 7);
    assert_eq!(next_char_byte(&rope, 7), 8);
    assert_eq!(next_char_byte(&rope, 8), 8);
    assert_eq!(next_char_byte(&rope, 999), 8);
}

#[test]
fn workspace_tabs_creation_splits_closing_navigation_and_session_roundtrip() {
    let mut ws = Workspace::new();
    let uri1 = Uri::mem("tab1").unwrap_or_else(|e| panic!("uri1: {e}"));
    let uri2 = Uri::mem("tab2").unwrap_or_else(|e| panic!("uri2: {e}"));

    let (buf1, v1) = ws
        .open_buffer(uri1, "alpha", None, None)
        .unwrap_or_else(|e| panic!("open1: {e}"));
    assert_eq!(ws.tabs().len(), 1);
    assert_eq!(ws.active_tab_index(), 0);
    assert_eq!(ws.active_view_id(), Some(v1));

    // Closing the only tab is rejected
    assert!(matches!(
        ws.tab_close(None),
        Err(CoreError::CannotCloseLastTab)
    ));

    // Create tab 2 with a split inside it; tab 1 stays untouched
    let (tab2, v2) = ws
        .tab_new(None)
        .unwrap_or_else(|e| panic!("tab_new2: {e}"));
    assert_eq!(ws.tabs().len(), 2);
    assert_eq!(ws.active_tab_index(), 1);
    assert_eq!(ws.active_view_id(), Some(v2));
    let v2_split = ws
        .split_view(v2, SplitDirection::Vertical, None)
        .unwrap_or_else(|e| panic!("split v2: {e}"));
    assert_eq!(ws.active_view_id(), Some(v2_split));

    // Tab 1 still has only v1 as its split leaf
    let mut tab1_leaves = Vec::new();
    if let Some(root1) = ws.tabs().first().and_then(|t| t.root_split.as_ref()) {
        root1.collect_leaves(&mut tab1_leaves);
    }
    assert_eq!(tab1_leaves, vec![v1]);

    // Open a distinct buffer in tab 3 inserted after tab 2
    let (tab3, v3) = ws
        .tab_new(Some(buf1))
        .unwrap_or_else(|e| panic!("tab_new3: {e}"));
    let (buf2, v3_updated) = ws
        .open_buffer(uri2, "beta", None, None)
        .unwrap_or_else(|e| panic!("open2: {e}"));
    assert_eq!(v3_updated, v3);
    assert_ne!(buf2, buf1);
    assert_eq!(ws.tabs().len(), 3);
    assert_eq!(ws.active_tab_index(), 2);

    // Navigation: tab_next wraps, tab_prev wraps, tab_focus selects 0-based tab
    ws.tab_next(1).unwrap_or_else(|e| panic!("tab_next wrap: {e}"));
    assert_eq!(ws.active_tab_index(), 0);
    assert_eq!(ws.active_view_id(), Some(v1));

    ws.tab_prev(1).unwrap_or_else(|e| panic!("tab_prev wrap: {e}"));
    assert_eq!(ws.active_tab_index(), 2);
    assert_eq!(ws.active_view_id(), Some(v3));

    ws.tab_focus(1).unwrap_or_else(|e| panic!("tab_focus(1): {e}"));
    assert_eq!(ws.active_tab_index(), 1);
    assert_eq!(ws.active_view_id(), Some(v2_split));
    assert!(ws.tab_focus(99).is_err());

    // Closing v2_split leaves v2 active in tab 2; closing v2 closes tab 2 entirely
    ws.close_view(v2_split)
        .unwrap_or_else(|e| panic!("close v2_split: {e}"));
    assert_eq!(ws.tabs().len(), 2 + 1);
    assert_eq!(ws.active_view_id(), Some(v2));

    // Session snapshot round-trips multi-tab layout and active tab
    let session = ws.session_snapshot();
    let json = serde_json::to_string(&session).unwrap_or_else(|e| panic!("ser: {e}"));
    let decoded: WorkspaceSession =
        serde_json::from_str(&json).unwrap_or_else(|e| panic!("de: {e}"));
    let restored = Workspace::restore_session(&decoded, |b| {
        if b.id == buf1 {
            "alpha".to_owned()
        } else {
            "beta".to_owned()
        }
    })
    .unwrap_or_else(|e| panic!("restore: {e}"));
    assert_eq!(restored.tabs().len(), 3);
    assert_eq!(restored.active_tab_index(), 1);
    assert_eq!(restored.active_view_id(), Some(v2));
    assert_eq!(restored.tabs().get(1).map(|t| t.id), Some(tab2));
    assert_eq!(restored.tabs().get(2).map(|t| t.id), Some(tab3));

    // Closing last view in tab 2 removes tab 2 and focuses tab 3
    ws.close_view(v2).unwrap_or_else(|e| panic!("close v2: {e}"));
    assert_eq!(ws.tabs().len(), 2);
    assert!(ws.view(v2).is_none());

    // Add another tab then test tab_close(Some) and tab_only
    let (tab4, v4) = ws.tab_new(None).unwrap_or_else(|e| panic!("tab4: {e}"));
    assert_eq!(ws.tabs().len(), 3);
    ws.tab_close(Some(tab4))
        .unwrap_or_else(|e| panic!("tab_close(tab4): {e}"));
    assert!(ws.view(v4).is_none());
    assert_eq!(ws.tabs().len(), 2);

    ws.tab_only().unwrap_or_else(|e| panic!("tab_only: {e}"));
    assert_eq!(ws.tabs().len(), 1);
    assert_eq!(ws.active_tab_index(), 0);
}

#[test]
fn workspace_session_deserializes_legacy_single_tab_json_without_tabs_field() {
    let mut ws = Workspace::new();
    let uri = Uri::mem("legacy").unwrap_or_else(|e| panic!("uri: {e}"));
    let (buf_id, v1) = ws
        .open_buffer(uri, "legacy text", None, None)
        .unwrap_or_else(|e| panic!("open: {e}"));
    let v2 = ws
        .split_view(v1, SplitDirection::Horizontal, None)
        .unwrap_or_else(|e| panic!("split: {e}"));

    let session = ws.session_snapshot();
    let mut value = serde_json::to_value(&session).unwrap_or_else(|e| panic!("to_value: {e}"));
    if let Some(obj) = value.as_object_mut() {
        obj.remove("tabs");
        obj.remove("active_tab");
    }
    let legacy_json = serde_json::to_string(&value).unwrap_or_else(|e| panic!("to_string: {e}"));
    let decoded: WorkspaceSession =
        serde_json::from_str(&legacy_json).unwrap_or_else(|e| panic!("from_str: {e}"));
    assert!(decoded.tabs.is_empty());
    assert_eq!(decoded.active_tab, 0);

    let restored = Workspace::restore_session(&decoded, |_| "legacy text".to_owned())
        .unwrap_or_else(|e| panic!("restore legacy: {e}"));
    assert_eq!(restored.tabs().len(), 1);
    assert_eq!(restored.active_tab_index(), 0);
    assert_eq!(restored.active_view_id(), Some(v2));
    assert_eq!(restored.tabs().first().map(|t| t.id), Some(TabId(1)));
    assert_eq!(restored.buffer(buf_id).map(Buffer::text).as_deref(), Some("legacy text"));
}

#[test]
fn viewport_defaults_and_deserializes_legacy_json_without_scrolloff_or_relativenumber() {
    let vp = Viewport::default();
    assert_eq!(vp.scrolloff, 0);
    assert!(!vp.relativenumber);

    let legacy_json = r#"{"scroll_line":2,"scroll_col":4,"width_cols":80,"height_rows":24,"soft_wrap":true}"#;
    let decoded: Viewport =
        serde_json::from_str(legacy_json).unwrap_or_else(|e| panic!("from_str: {e}"));
    assert_eq!(decoded.scroll_line, 2);
    assert_eq!(decoded.scroll_col, 4);
    assert!(decoded.soft_wrap);
    assert_eq!(decoded.scrolloff, 0);
    assert!(!decoded.relativenumber);

    let custom = Viewport {
        scrolloff: 5,
        relativenumber: true,
        ..Viewport::default()
    };
    let roundtrip: Viewport = serde_json::from_str(
        &serde_json::to_string(&custom).unwrap_or_else(|e| panic!("to_string: {e}")),
    )
    .unwrap_or_else(|e| panic!("roundtrip: {e}"));
    assert_eq!(roundtrip, custom);
}

#[test]
fn replace_or_open_buffer_resets_scroll_offsets_on_reused_view() {
    let mut ws = Workspace::new();
    let uri_a = Uri::parse("file:///tmp/a.txt").unwrap_or_else(|e| panic!("uri_a: {e}"));
    let uri_b = Uri::parse("file:///tmp/b.txt").unwrap_or_else(|e| panic!("uri_b: {e}"));
    let content: String = (0..100).map(|i| format!("line {i} with long text\n")).collect();

    let (_, v1) = ws
        .open_buffer(uri_a.clone(), &content, None, None)
        .unwrap_or_else(|e| panic!("open: {e}"));

    if let Some(view) = ws.view_mut(v1) {
        view.viewport.scroll_line = 25;
        view.viewport.scroll_col = 12;
        view.add_fold(FoldRange {
            start_line: 1,
            end_line: 3,
            placeholder: None,
        });
    }

    // Replacing the same URI on the reused view resets scroll offsets
    let (_, reused_v1) = ws
        .replace_or_open_buffer(uri_a, "fresh\n", None, BufferRevision(1), None)
        .unwrap_or_else(|e| panic!("replace same: {e}"));
    assert_eq!(reused_v1, v1);
    let view = ws.view(v1).unwrap_or_else(|| panic!("missing view"));
    assert_eq!(view.viewport.scroll_line, 0);
    assert_eq!(view.viewport.scroll_col, 0);
    assert!(view.folds().is_empty());

    // Opening a different URI via replace_or_open_buffer also resets scroll offsets
    if let Some(view) = ws.view_mut(v1) {
        view.viewport.scroll_line = 9;
        view.viewport.scroll_col = 7;
    }
    let (_, reused_v2) = ws
        .replace_or_open_buffer(uri_b, "second\n", None, BufferRevision(2), None)
        .unwrap_or_else(|e| panic!("replace other: {e}"));
    assert_eq!(reused_v2, v1);
    let view = ws.view(v1).unwrap_or_else(|| panic!("missing view"));
    assert_eq!(view.viewport.scroll_line, 0);
    assert_eq!(view.viewport.scroll_col, 0);
}

#[test]
fn rename_buffer_uri_and_ensure_buffer() {
    let mut ws = Workspace::new();
    let mem_uri = Uri::mem("untitled-1").unwrap_or_else(|e| panic!("mem uri: {e}"));
    let file_uri = Uri::parse("file:///tmp/hello.rs").unwrap_or_else(|e| panic!("file uri: {e}"));
    let other_uri = Uri::parse("file:///tmp/other.txt").unwrap_or_else(|e| panic!("other uri: {e}"));

    let (buf1, v1) = ws
        .open_buffer(mem_uri.clone(), "fn main() {}\n", None, None)
        .unwrap_or_else(|e| panic!("open: {e}"));
    assert!(ws.buffer(buf1).is_some_and(|b| b.syntax().is_none()));

    // ensure_buffer creates a detached buffer without altering v1's buffer
    let buf2 = ws
        .ensure_buffer(other_uri.clone(), "other", None, None)
        .unwrap_or_else(|e| panic!("ensure: {e}"));
    assert_ne!(buf1, buf2);
    assert_eq!(ws.view(v1).map(|v| v.buffer_id), Some(buf1));
    assert_eq!(ws.buffer_id_for_uri(&other_uri), Some(buf2));

    // Cannot rename buf1 onto a URI already owned by buf2
    let dup_err = ws.rename_buffer_uri(buf1, other_uri.clone(), None);
    assert!(matches!(dup_err, Err(CoreError::UriAlreadyOpen(u)) if u == other_uri));
    assert_eq!(ws.buffer_id_for_uri(&mem_uri), Some(buf1));

    // Missing buffer returns BufferNotFound
    assert!(matches!(
        ws.rename_buffer_uri(BufferId(999), file_uri.clone(), None),
        Err(CoreError::BufferNotFound(BufferId(999)))
    ));

    // Rename mem_uri -> file_uri with language_id="rust" updates uri_index, buffer.uri(), and syntax
    ws.rename_buffer_uri(buf1, file_uri.clone(), Some("rust"))
        .unwrap_or_else(|e| panic!("rename: {e}"));
    assert_eq!(ws.buffer_id_for_uri(&mem_uri), None);
    assert_eq!(ws.buffer_id_for_uri(&file_uri), Some(buf1));
    let buf = ws.buffer(buf1).unwrap_or_else(|| panic!("buf1 missing"));
    assert_eq!(buf.uri(), &file_uri);
    assert!(buf.syntax().is_some());

    // Renaming foo.rs -> notes.txt (language_id: None) clears the old syntax tree
    let txt_uri = Uri::parse("file:///tmp/notes.txt").unwrap_or_else(|e| panic!("txt uri: {e}"));
    ws.rename_buffer_uri(buf1, txt_uri.clone(), None)
        .unwrap_or_else(|e| panic!("rename to txt: {e}"));
    assert_eq!(ws.buffer_id_for_uri(&file_uri), None);
    assert_eq!(ws.buffer_id_for_uri(&txt_uri), Some(buf1));
    let buf = ws.buffer(buf1).unwrap_or_else(|| panic!("buf1 missing after txt rename"));
    assert_eq!(buf.uri(), &txt_uri);
    assert!(buf.syntax().is_none());
}
