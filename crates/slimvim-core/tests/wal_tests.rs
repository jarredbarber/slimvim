#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use slimvim_core::wal::{
    WalDecodeResult, WalRecord, WalSnapshot, WalTxEntry, WalTxKind, decode_wal_frames,
    encode_wal_frame, encode_wal_frames, replay_wal_records,
};
use slimvim_core::{
    Buffer, BufferId, BufferRevision, EditOrigin, Selection, SelectionSet, TextChange, Transaction,
    Viewport, Workspace,
};
use slimvim_protocol::{BaseRevision, Uri};

#[test]
fn wal_snapshot_and_transactions_replay_exact_buffer_revision_dirty_selections_and_undo_tree() {
    let uri = Uri::file("/tmp/wal_test.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let base_rev = BaseRevision::new(11, "deadbeef01");
    let mut ws = Workspace::new();
    let (buf_id, view_id) = ws
        .open_buffer(uri.clone(), "hello world", Some(base_rev.clone()), None)
        .unwrap_or_else(|e| panic!("open: {e}"));

    // Capture base snapshot before first dirty edit
    let snap = {
        let buf = ws.buffer(buf_id).unwrap_or_else(|| panic!("buf"));
        let view = ws.view(view_id).unwrap_or_else(|| panic!("view"));
        WalSnapshot {
            uri: uri.clone(),
            base_revision: buf.base_revision().cloned(),
            language_id: Some("rust".to_owned()),
            base_text: buf.text(),
            base_buffer_revision: buf.revision(),
            selections: view.selections().clone(),
            viewport: view.viewport,
        }
    };

    // Edit 1: insert " rust" at byte 5
    let tx1 = Transaction::builder(buf_id)
        .target_view(view_id)
        .origin(EditOrigin::User)
        .replace(5, 5, " rust")
        .set_selections(SelectionSet::single(Selection::cursor(10)))
        .build();
    let r1 = ws
        .apply_transaction(tx1.clone())
        .unwrap_or_else(|e| panic!("tx1: {e}"));

    // Edit 2: append "!" at end
    let tx2 = Transaction::builder(buf_id)
        .target_view(view_id)
        .origin(EditOrigin::User)
        .replace(16, 16, "!")
        .set_selections(SelectionSet::single(Selection::new(10, 17)))
        .build();
    let r2 = ws
        .apply_transaction(tx2.clone())
        .unwrap_or_else(|e| panic!("tx2: {e}"));

    // Undo Edit 2
    let r3 = ws
        .undo(view_id)
        .unwrap_or_else(|e| panic!("undo: {e}"))
        .unwrap_or_else(|| panic!("undo receipt"));

    let expected_text = ws.buffer(buf_id).map(Buffer::text).unwrap_or_default();
    let expected_rev = ws
        .buffer(buf_id)
        .map(Buffer::revision)
        .unwrap_or(BufferRevision(0));
    let expected_sel = ws
        .view(view_id)
        .map(|v| v.selections().clone())
        .unwrap_or_default();
    assert_eq!(expected_text, "hello rust world");
    assert_eq!(expected_rev, BufferRevision(3));

    let records = vec![
        WalRecord::Snapshot(snap),
        WalRecord::Tx(WalTxEntry {
            uri: uri.clone(),
            seq: 1,
            from_rev: r1.from_rev,
            to_rev: r1.to_rev,
            kind: WalTxKind::Apply {
                origin: tx1.origin,
                changes: tx1.changes,
                selection_update: tx1.selection_update,
                viewport_update: tx1.viewport_update,
                record_undo: tx1.record_undo,
                mark_dirty: tx1.mark_dirty,
                base_revision_update: tx1.base_revision_update,
            },
        }),
        WalRecord::Tx(WalTxEntry {
            uri: uri.clone(),
            seq: 2,
            from_rev: r2.from_rev,
            to_rev: r2.to_rev,
            kind: WalTxKind::Apply {
                origin: tx2.origin,
                changes: tx2.changes,
                selection_update: tx2.selection_update,
                viewport_update: tx2.viewport_update,
                record_undo: tx2.record_undo,
                mark_dirty: tx2.mark_dirty,
                base_revision_update: tx2.base_revision_update,
            },
        }),
        WalRecord::Tx(WalTxEntry {
            uri: uri.clone(),
            seq: 3,
            from_rev: r3.from_rev,
            to_rev: r3.to_rev,
            kind: WalTxKind::Undo,
        }),
    ];

    let encoded = encode_wal_frames(&records).unwrap_or_else(|e| panic!("encode: {e}"));
    let decoded: WalDecodeResult = decode_wal_frames(&encoded);
    assert_eq!(decoded.records, records);
    assert!(!decoded.had_corrupt_tail);
    assert_eq!(decoded.truncated_tail_bytes, 0);

    let mut restored_ws = Workspace::new();
    let summary = replay_wal_records(&mut restored_ws, &decoded.records)
        .unwrap_or_else(|e| panic!("replay: {e}"));
    assert_eq!(summary.restored_uris, vec![uri.clone()]);

    let r_buf_id = restored_ws
        .buffer_id_for_uri(&uri)
        .unwrap_or_else(|| panic!("restored buf id"));
    let r_buf = restored_ws
        .buffer(r_buf_id)
        .unwrap_or_else(|| panic!("restored buf"));
    let r_view = restored_ws
        .active_view()
        .unwrap_or_else(|| panic!("restored view"));

    assert_eq!(r_buf.text(), expected_text);
    assert_eq!(r_buf.revision(), expected_rev);
    assert_eq!(r_buf.base_revision(), Some(&base_rev));
    assert!(r_buf.is_dirty());
    assert_eq!(r_view.selections(), &expected_sel);

    // Undo tree was preserved across replay: redo restores "!"
    let redo_view_id = r_view.id;
    restored_ws
        .redo(redo_view_id)
        .unwrap_or_else(|e| panic!("redo after replay: {e}"));
    assert_eq!(
        restored_ws.buffer(r_buf_id).map(Buffer::text).as_deref(),
        Some("hello rust world!")
    );
}

#[test]
fn wal_decoder_safely_handles_truncated_and_corrupt_tail_records() {
    let uri = Uri::file("/tmp/corrupt_tail.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let r1 = WalRecord::Snapshot(WalSnapshot {
        uri: uri.clone(),
        base_revision: Some(BaseRevision::new(3, "aaa")),
        language_id: None,
        base_text: "abc".to_owned(),
        base_buffer_revision: BufferRevision(0),
        selections: SelectionSet::single(Selection::cursor(0)),
        viewport: Viewport::default(),
    });
    let r2 = WalRecord::Tx(WalTxEntry {
        uri: uri.clone(),
        seq: 1,
        from_rev: BufferRevision(0),
        to_rev: BufferRevision(1),
        kind: WalTxKind::Apply {
            origin: EditOrigin::User,
            changes: vec![TextChange::new(3, 3, "def")],
            selection_update: Some(SelectionSet::single(Selection::cursor(6))),
            viewport_update: None,
            record_undo: true,
            mark_dirty: None,
            base_revision_update: None,
        },
    });
    let r3 = WalRecord::Tx(WalTxEntry {
        uri,
        seq: 2,
        from_rev: BufferRevision(1),
        to_rev: BufferRevision(2),
        kind: WalTxKind::Apply {
            origin: EditOrigin::User,
            changes: vec![TextChange::new(6, 6, "ghi")],
            selection_update: Some(SelectionSet::single(Selection::cursor(9))),
            viewport_update: None,
            record_undo: true,
            mark_dirty: None,
            base_revision_update: None,
        },
    });

    let f1 = encode_wal_frame(&r1).unwrap_or_else(|e| panic!("f1: {e}"));
    let f2 = encode_wal_frame(&r2).unwrap_or_else(|e| panic!("f2: {e}"));
    let f3 = encode_wal_frame(&r3).unwrap_or_else(|e| panic!("f3: {e}"));

    let mut full = Vec::new();
    full.extend_from_slice(&f1);
    full.extend_from_slice(&f2);
    full.extend_from_slice(&f3);

    let prefix_len = f1.len() + f2.len();

    // Truncating anywhere inside frame 3 must recover frames 1 & 2 cleanly without panic
    for cut in (prefix_len + 1)..full.len() {
        let slice = full.get(..cut).unwrap_or(&[]);
        let res = decode_wal_frames(slice);
        assert_eq!(res.records, vec![r1.clone(), r2.clone()]);
        assert!(res.had_corrupt_tail);
        assert_eq!(res.truncated_tail_bytes, cut - prefix_len);
    }

    // Corrupting a byte inside frame 3 payload or CRC must reject frame 3 and keep 1 & 2
    let mut bitflipped = full.clone();
    if let Some(last_byte) = bitflipped.last_mut() {
        *last_byte ^= 0xFF;
    }
    let flipped_res = decode_wal_frames(&bitflipped);
    assert_eq!(flipped_res.records, vec![r1.clone(), r2.clone()]);
    assert!(flipped_res.had_corrupt_tail);

    // Random garbage bytes at offset 0 must return empty records and corrupt tail flag
    let garbage = decode_wal_frames(b"NOT_A_WAL_FRAME");
    assert!(garbage.records.is_empty());
    assert!(garbage.had_corrupt_tail);
}

#[test]
fn wal_property_fuzz_encode_decode_replay_preserves_exact_state_and_handles_clear() {
    let uri_a = Uri::file("/tmp/a.txt").unwrap_or_else(|e| panic!("uri_a: {e}"));
    let uri_b = Uri::file("/tmp/b.txt").unwrap_or_else(|e| panic!("uri_b: {e}"));
    let mut ws = Workspace::new();
    let (buf_a, view_a) = ws
        .open_buffer(uri_a.clone(), "alpha", Some(BaseRevision::new(5, "h1")), None)
        .unwrap_or_else(|e| panic!("open a: {e}"));

    let mut records = Vec::new();
    records.push(WalRecord::Snapshot(WalSnapshot {
        uri: uri_a.clone(),
        base_revision: Some(BaseRevision::new(5, "h1")),
        language_id: None,
        base_text: "alpha".to_owned(),
        base_buffer_revision: BufferRevision(0),
        selections: SelectionSet::single(Selection::cursor(0)),
        viewport: Viewport::default(),
    }));

    let mut state: u64 = 0x1234_5678_9ABC_DEF0;
    let mut next_u64 = || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };

    let samples = ["x", "é", "🦀", "\n", "123"];
    let mut seq = 1u64;
    for _ in 0..50 {
        let cur_len = ws.buffer(buf_a).map(Buffer::len_bytes).unwrap_or(0);
        let rope_chars = ws.buffer(buf_a).map(Buffer::len_chars).unwrap_or(0);
        let c0 = (next_u64() as usize) % (rope_chars + 1);
        let c1 = (next_u64() as usize) % (rope_chars + 1);
        let (s_char, e_char) = if c0 <= c1 { (c0, c1) } else { (c1, c0) };
        let (s_byte, e_byte) = {
            let b = ws.buffer(buf_a).unwrap_or_else(|| panic!("buf_a"));
            (b.rope().char_to_byte(s_char), b.rope().char_to_byte(e_char))
        };
        let ins = samples
            .get((next_u64() as usize) % samples.len())
            .copied()
            .unwrap_or("x");
        let next_cursor = s_byte.saturating_add(ins.len());
        let tx = Transaction::builder(buf_a)
            .target_view(view_a)
            .replace(s_byte, e_byte.min(cur_len), ins)
            .set_selections(SelectionSet::single(Selection::cursor(next_cursor)))
            .build();
        let receipt = ws
            .apply_transaction(tx.clone())
            .unwrap_or_else(|e| panic!("apply: {e}"));
        records.push(WalRecord::Tx(WalTxEntry {
            uri: uri_a.clone(),
            seq,
            from_rev: receipt.from_rev,
            to_rev: receipt.to_rev,
            kind: WalTxKind::Apply {
                origin: tx.origin,
                changes: tx.changes,
                selection_update: tx.selection_update,
                viewport_update: tx.viewport_update,
                record_undo: tx.record_undo,
                mark_dirty: tx.mark_dirty,
                base_revision_update: tx.base_revision_update,
            },
        }));
        seq = seq.saturating_add(1);
    }

    // Add a second buffer snapshot then clear it
    records.push(WalRecord::Snapshot(WalSnapshot {
        uri: uri_b.clone(),
        base_revision: Some(BaseRevision::new(4, "h2")),
        language_id: None,
        base_text: "beta".to_owned(),
        base_buffer_revision: BufferRevision(0),
        selections: SelectionSet::single(Selection::cursor(0)),
        viewport: Viewport::default(),
    }));
    records.push(WalRecord::Clear { uri: uri_b.clone() });

    let bytes = encode_wal_frames(&records).unwrap_or_else(|e| panic!("encode: {e}"));
    let decoded = decode_wal_frames(&bytes);
    assert!(!decoded.had_corrupt_tail);

    let mut restored_ws = Workspace::new();
    let summary = replay_wal_records(&mut restored_ws, &decoded.records)
        .unwrap_or_else(|e| panic!("replay: {e}"));
    assert_eq!(summary.restored_uris, vec![uri_a.clone()]);
    assert!(restored_ws.buffer_id_for_uri(&uri_b).is_none());

    let orig_buf = ws.buffer(buf_a).unwrap_or_else(|| panic!("orig buf"));
    let orig_view = ws.view(view_a).unwrap_or_else(|| panic!("orig view"));
    let rest_id = restored_ws
        .buffer_id_for_uri(&uri_a)
        .unwrap_or_else(|| panic!("rest id"));
    let rest_buf = restored_ws.buffer(rest_id).unwrap_or_else(|| panic!("rest buf"));
    let rest_view = restored_ws.active_view().unwrap_or_else(|| panic!("rest view"));

    assert_eq!(rest_buf.text(), orig_buf.text());
    assert_eq!(rest_buf.revision(), orig_buf.revision());
    assert_eq!(rest_buf.base_revision(), orig_buf.base_revision());
    assert_eq!(rest_buf.is_dirty(), orig_buf.is_dirty());
    assert_eq!(rest_view.selections(), orig_view.selections());

    // Sanity check unused BufferId import isn't needed if not referenced
    let _ = BufferId(1);
}

#[test]
fn wal_replays_redo_and_redo_branch_across_branching_history() {
    let uri = Uri::file("/tmp/wal_branch.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut ws = Workspace::new();
    let (buf_id, view_id) = ws
        .open_buffer(uri.clone(), "root", None, None)
        .unwrap_or_else(|e| panic!("open: {e}"));

    let snap = {
        let buf = ws.buffer(buf_id).unwrap_or_else(|| panic!("buf"));
        let view = ws.view(view_id).unwrap_or_else(|| panic!("view"));
        WalSnapshot {
            uri: uri.clone(),
            base_revision: buf.base_revision().cloned(),
            language_id: None,
            base_text: buf.text(),
            base_buffer_revision: buf.revision(),
            selections: view.selections().clone(),
            viewport: view.viewport,
        }
    };

    let tx_a = Transaction::builder(buf_id)
        .target_view(view_id)
        .origin(EditOrigin::User)
        .replace(4, 4, " A")
        .set_selections(SelectionSet::single(Selection::cursor(6)))
        .build();
    let r_a = ws
        .apply_transaction(tx_a.clone())
        .unwrap_or_else(|e| panic!("tx_a: {e}"));

    let u1 = ws
        .undo(view_id)
        .unwrap_or_else(|e| panic!("u1: {e}"))
        .unwrap_or_else(|| panic!("u1 receipt"));

    let tx_b = Transaction::builder(buf_id)
        .target_view(view_id)
        .origin(EditOrigin::User)
        .replace(4, 4, " B")
        .set_selections(SelectionSet::single(Selection::cursor(6)))
        .build();
    let r_b = ws
        .apply_transaction(tx_b.clone())
        .unwrap_or_else(|e| panic!("tx_b: {e}"));

    let u2 = ws
        .undo(view_id)
        .unwrap_or_else(|e| panic!("u2: {e}"))
        .unwrap_or_else(|| panic!("u2 receipt"));

    let redo_b = ws
        .redo(view_id)
        .unwrap_or_else(|e| panic!("redo_b: {e}"))
        .unwrap_or_else(|| panic!("redo_b receipt"));
    assert_eq!(ws.buffer(buf_id).map(Buffer::text).as_deref(), Some("root B"));

    let mut base_records = vec![
        WalRecord::Snapshot(snap),
        WalRecord::Tx(WalTxEntry {
            uri: uri.clone(),
            seq: 1,
            from_rev: r_a.from_rev,
            to_rev: r_a.to_rev,
            kind: WalTxKind::Apply {
                origin: tx_a.origin,
                changes: tx_a.changes,
                selection_update: tx_a.selection_update,
                viewport_update: tx_a.viewport_update,
                record_undo: tx_a.record_undo,
                mark_dirty: tx_a.mark_dirty,
                base_revision_update: tx_a.base_revision_update,
            },
        }),
        WalRecord::Tx(WalTxEntry {
            uri: uri.clone(),
            seq: 2,
            from_rev: u1.from_rev,
            to_rev: u1.to_rev,
            kind: WalTxKind::Undo,
        }),
        WalRecord::Tx(WalTxEntry {
            uri: uri.clone(),
            seq: 3,
            from_rev: r_b.from_rev,
            to_rev: r_b.to_rev,
            kind: WalTxKind::Apply {
                origin: tx_b.origin,
                changes: tx_b.changes,
                selection_update: tx_b.selection_update,
                viewport_update: tx_b.viewport_update,
                record_undo: tx_b.record_undo,
                mark_dirty: tx_b.mark_dirty,
                base_revision_update: tx_b.base_revision_update,
            },
        }),
        WalRecord::Tx(WalTxEntry {
            uri: uri.clone(),
            seq: 4,
            from_rev: u2.from_rev,
            to_rev: u2.to_rev,
            kind: WalTxKind::Undo,
        }),
        WalRecord::Tx(WalTxEntry {
            uri: uri.clone(),
            seq: 5,
            from_rev: redo_b.from_rev,
            to_rev: redo_b.to_rev,
            kind: WalTxKind::Redo,
        }),
    ];

    // 1. Replay ending at WalTxKind::Redo -> restores branch B ("root B") as active branch
    let encoded_redo = encode_wal_frames(&base_records).unwrap_or_else(|e| panic!("encode redo: {e}"));
    let mut ws_redo = Workspace::new();
    let report_redo = slimvim_core::wal::replay_wal_bytes(&mut ws_redo, &encoded_redo)
        .unwrap_or_else(|e| panic!("replay redo: {e}"));
    assert_eq!(report_redo.applied_tx_count, 5);
    let b_redo_id = ws_redo
        .buffer_id_for_uri(&uri)
        .unwrap_or_else(|| panic!("redo buf id"));
    let b_redo = ws_redo
        .buffer(b_redo_id)
        .unwrap_or_else(|| panic!("redo buf"));
    assert_eq!(b_redo.text(), "root B");
    assert_eq!(b_redo.revision(), BufferRevision(5));
    assert_eq!(b_redo.undo_tree().current_node_id(), 2);

    // 2. Undo again and switch to branch 0 via WalTxKind::RedoBranch { branch_index: 0 } -> "root A"
    let u3 = ws
        .undo(view_id)
        .unwrap_or_else(|e| panic!("u3: {e}"))
        .unwrap_or_else(|| panic!("u3 receipt"));
    let redo_a = ws
        .redo_branch(view_id, 0)
        .unwrap_or_else(|e| panic!("redo_a: {e}"))
        .unwrap_or_else(|| panic!("redo_a receipt"));

    base_records.push(WalRecord::Tx(WalTxEntry {
        uri: uri.clone(),
        seq: 6,
        from_rev: u3.from_rev,
        to_rev: u3.to_rev,
        kind: WalTxKind::Undo,
    }));
    base_records.push(WalRecord::Tx(WalTxEntry {
        uri: uri.clone(),
        seq: 7,
        from_rev: redo_a.from_rev,
        to_rev: redo_a.to_rev,
        kind: WalTxKind::RedoBranch { branch_index: 0 },
    }));

    let encoded_branch =
        encode_wal_frames(&base_records).unwrap_or_else(|e| panic!("encode branch: {e}"));
    let mut ws_branch = Workspace::new();
    let report_branch = slimvim_core::wal::replay_wal_bytes(&mut ws_branch, &encoded_branch)
        .unwrap_or_else(|e| panic!("replay branch: {e}"));
    assert_eq!(report_branch.applied_tx_count, 7);

    let b_branch_id = ws_branch
        .buffer_id_for_uri(&uri)
        .unwrap_or_else(|| panic!("branch buf id"));
    let b_branch_view = ws_branch.active_view_id().unwrap_or_else(|| panic!("branch view id"));
    let b_branch = ws_branch
        .buffer(b_branch_id)
        .unwrap_or_else(|| panic!("branch buf"));
    assert_eq!(b_branch.text(), "root A");
    assert_eq!(b_branch.revision(), BufferRevision(7));
    assert_eq!(b_branch.undo_tree().current_node_id(), 1);

    // Active branch on root is now branch 0 ("root A"): undo + default redo returns to "root A".
    ws_branch
        .undo(b_branch_view)
        .unwrap_or_else(|e| panic!("post-replay undo: {e}"));
    assert_eq!(
        ws_branch.buffer(b_branch_id).map(Buffer::undo_tree).map(|t| t.current_children_count()),
        Some(2)
    );
    ws_branch
        .redo(b_branch_view)
        .unwrap_or_else(|e| panic!("post-replay redo: {e}"));
    let b_after = ws_branch
        .buffer(b_branch_id)
        .unwrap_or_else(|| panic!("post-replay buf"));
    assert_eq!(b_after.text(), "root A");
    assert_eq!(b_after.undo_tree().current_node_id(), 1);
}
