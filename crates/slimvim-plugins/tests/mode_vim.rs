#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use slimvim_core::{
    ByteRange, DeleteDirection, EditIntent, KeyChord, KeyCode, KeyModifiers, Selection,
    SplitDirection, TextIntent, Workspace,
};
use slimvim_plugins::mode_vim::{
    ExCommand, ModeVimPlugin, Motion, Operator, RegisterKind, RegisterStore, TextObject, VimMode,
};
use slimvim_plugins::{
    FocusTarget, HostBootstrap, OverlayItem, OverlayKind, OverlaySpec, Plugin, PluginContext,
    PluginDispatch, ViewAction,
};
use slimvim_protocol::{
    BaseRevision, ConfigFile, ConflictInfo, FileMetadata, KeymapBinding, SystemRequest,
    SystemResponse, SystemResponseEnvelope, Uri,
};

fn chord_char(c: char) -> KeyChord {
    KeyChord {
        key: KeyCode::Char(c),
        modifiers: KeyModifiers::default(),
    }
}

fn chord_ctrl(c: char) -> KeyChord {
    KeyChord {
        key: KeyCode::Char(c),
        modifiers: KeyModifiers {
            ctrl: true,
            ..KeyModifiers::default()
        },
    }
}

fn chord_key(key: KeyCode) -> KeyChord {
    KeyChord {
        key,
        modifiers: KeyModifiers::default(),
    }
}

fn feed_keys(host: &mut HostBootstrap, keys: &[KeyChord], start_ms: u64) {
    for (idx, chord) in keys.iter().cloned().enumerate() {
        let now = start_ms.saturating_add((idx as u64).saturating_mul(10));
        host.dispatch_intent(EditIntent::KeyChord(chord), now)
            .unwrap_or_else(|e| panic!("dispatch key {idx} failed: {e}"));
    }
}

fn type_str(host: &mut HostBootstrap, s: &str, start_ms: u64) {
    let chords: Vec<KeyChord> = s
        .chars()
        .map(|c| match c {
            '\n' => chord_key(KeyCode::Enter),
            '\t' => chord_key(KeyCode::Tab),
            '\x1b' => chord_key(KeyCode::Escape),
            other => chord_char(other),
        })
        .collect();
    feed_keys(host, &chords, start_ms);
}

fn setup_host_with_text(uri: Uri, text: &str) -> HostBootstrap {
    let mut ws = Workspace::new();
    ws.open_buffer(uri, text, None, None)
        .unwrap_or_else(|e| panic!("open_buffer: {e}"));
    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(ModeVimPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("register mode_vim: {e}"));
    host
}

fn active_text(host: &HostBootstrap) -> String {
    host.workspace()
        .active_view()
        .and_then(|v| host.workspace().buffer(v.buffer_id))
        .map(|b| b.text())
        .unwrap_or_default()
}

fn active_sel(host: &HostBootstrap) -> Selection {
    host.workspace()
        .active_view()
        .map(|v| v.selections().primary())
        .unwrap_or(Selection::cursor(0))
}

#[test]
fn mode_transitions_insert_utf8_esc_clamp_and_undo_redo_with_sibling_split() {
    let uri = Uri::mem("test/insert.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "  hello\nworld");

    assert_eq!(host.active_mode(), "normal");

    // `I` enters Insert at first non-whitespace char (`'h'` at byte 2)
    type_str(&mut host, "I🦀", 10);
    assert_eq!(host.active_mode(), "insert");
    assert_eq!(active_text(&host), "  🦀hello\nworld");

    // `<Esc>` moves cursor back 1 char onto `'🦀'` (byte 2) and returns to Normal
    feed_keys(&mut host, &[chord_key(KeyCode::Escape)], 50);
    assert_eq!(host.active_mode(), "normal");
    assert_eq!(active_sel(&host).head, 2);

    // Split vertically so sibling view watches same buffer
    type_str(&mut host, ":vsp\n", 100);
    let mut leaves = Vec::new();
    if let Some(root) = host.workspace().root_split() {
        root.collect_leaves(&mut leaves);
    }
    assert_eq!(leaves.len(), 2);
    let first_view = leaves.first().copied().unwrap_or_else(|| panic!("leaf 0"));
    let second_view = leaves.get(1).copied().unwrap_or_else(|| panic!("leaf 1"));
    assert_eq!(host.workspace().active_view_id(), Some(second_view));

    // Move sibling view cursor to "world" (after "  🦀hello\n" = 12 bytes)
    type_str(&mut host, "j$", 200);
    let second_before_undo = active_sel(&host).head;
    assert!(second_before_undo > 12);

    // Switch back to first_view, `A` at end of line 0, insert "!", Esc
    host.workspace_mut()
        .focus_view(first_view)
        .unwrap_or_else(|e| panic!("focus: {e}"));
    type_str(&mut host, "A!\x1b", 300);
    assert_eq!(active_text(&host), "  🦀hello!\nworld");
    // Esc clamped cursor onto `'!'` (`"  🦀hello"` = 2 + 4 + 5 = 11 bytes)
    assert_eq!(active_sel(&host).head, 11);

    // `u` undoes `"!"` and preserves sibling split selection mapped forward
    type_str(&mut host, "u", 400);
    assert_eq!(active_text(&host), "  🦀hello\nworld");
    let sibling_after_undo = host
        .workspace()
        .view(second_view)
        .map(|v| v.selections().primary().head)
        .unwrap_or(0);
    assert_eq!(sibling_after_undo, second_before_undo);

    // `<C-r>` redoes `"!"`
    feed_keys(&mut host, &[chord_ctrl('r')], 450);
    assert_eq!(active_text(&host), "  🦀hello!\nworld");

    // `o` and `O` open lines below and above; `a` and `i` insert after/before cursor
    type_str(&mut host, "0oNEW\x1bOAB\x1b", 500);
    assert_eq!(active_text(&host), "  🦀hello!\nAB\nNEW\nworld");

    // Insert mode keys: Backspace, Delete, Tab, Enter, Arrow keys, and TextIntent
    type_str(&mut host, "gg0i\t\x1b", 650);
    assert!(active_text(&host).starts_with("\t  🦀hello!"));
    type_str(&mut host, "i", 700);
    feed_keys(
        &mut host,
        &[
            chord_key(KeyCode::Right),
            chord_key(KeyCode::Backspace),
            chord_key(KeyCode::Delete),
        ],
        720,
    );
    host.dispatch_intent(
        EditIntent::Text(TextIntent::Insert {
            text: "Z".to_owned(),
        }),
        760,
    )
    .unwrap_or_else(|e| panic!("text insert: {e}"));
    host.dispatch_intent(
        EditIntent::Text(TextIntent::CompositionCommit {
            start_byte: 0,
            end_byte: 1,
            text: "Q".to_owned(),
        }),
        780,
    )
    .unwrap_or_else(|e| panic!("composition commit: {e}"));
    host.dispatch_intent(
        EditIntent::Text(TextIntent::Delete {
            range: Some(ByteRange { start: 0, end: 1 }),
            direction: DeleteDirection::Range,
        }),
        800,
    )
    .unwrap_or_else(|e| panic!("text delete: {e}"));
    feed_keys(&mut host, &[chord_key(KeyCode::Escape)], 820);
    assert_eq!(host.active_mode(), "normal");
}

#[test]
fn motions_counts_goal_column_utf8_safety_and_half_page_scroll() {
    let uri = Uri::mem("test/motions.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut text = String::from("🦀a🎉b long-line\nhi\n0123456789 end\n  first_word.second()\n");
    for idx in 4..40 {
        text.push_str(&format!("line {idx}\n"));
    }
    let mut host = setup_host_with_text(uri, &text);

    // Move right 3 chars on line 0 (`'🦀'` -> `'a'` -> `'🎉'` -> `'b'` at byte 9)
    type_str(&mut host, "3l", 10);
    assert_eq!(active_sel(&host).head, 9);

    // `j` to short line "hi" (clamped to `'i'` at last char), `goal_column` preserved, then `j` to line 2
    type_str(&mut host, "j", 20);
    let line1_start = "🦀a🎉b long-line\n".len();
    assert_eq!(active_sel(&host).head, line1_start + 1); // `'i'`
    assert_eq!(active_sel(&host).goal_column, Some(3));

    type_str(&mut host, "j", 30);
    let line2_start = line1_start + "hi\n".len();
    assert_eq!(active_sel(&host).head, line2_start + 3); // `'3'`

    // `0`, `$`, `^` on line 3 ("  first_word.second()")
    type_str(&mut host, "j^", 40);
    let line3_start = line2_start + "0123456789 end\n".len();
    assert_eq!(active_sel(&host).head, line3_start + 2); // `'f'`
    type_str(&mut host, "$", 50);
    assert_eq!(active_sel(&host).head, line3_start + "  first_word.second()".len() - 1);
    type_str(&mut host, "0", 60);
    assert_eq!(active_sel(&host).head, line3_start);

    // `w`, `e`, `b` across word / punctuation boundaries
    type_str(&mut host, "w", 70);
    assert_eq!(active_sel(&host).head, line3_start + 2); // `'f'`
    type_str(&mut host, "e", 80);
    assert_eq!(active_sel(&host).head, line3_start + 11); // `'d'` of first_word
    type_str(&mut host, "w", 90);
    assert_eq!(active_sel(&host).head, line3_start + 12); // `'.'`
    type_str(&mut host, "w", 100);
    assert_eq!(active_sel(&host).head, line3_start + 13); // `'s'` of second
    type_str(&mut host, "b", 110);
    assert_eq!(active_sel(&host).head, line3_start + 12); // `'.'`

    // `f`, `t`, `F`, `T` with counts
    type_str(&mut host, "gg0", 120);
    type_str(&mut host, "f-", 130); // `'🦀'`(4)+`a`(1)+`🎉`(4)+`b`(1)+` `(1)+`long`(4) = byte 15
    assert_eq!(active_sel(&host).head, 15);
    type_str(&mut host, "0t-", 140);
    assert_eq!(active_sel(&host).head, 14); // `'g'` before `'-'`
    type_str(&mut host, "$Fa", 150);
    assert_eq!(active_sel(&host).head, 4); // `'a'`
    type_str(&mut host, "$Ta", 160);
    assert_eq!(active_sel(&host).head, 5); // `'🎉'` right after `'a'`

    // `[count]G`, `G`, `gg`, `[count]gg`
    type_str(&mut host, "5G", 170);
    let line4_start = host.workspace().active_view().and_then(|v| {
        host.workspace().buffer(v.buffer_id).map(|b| b.rope().line_to_byte(4))
    });
    assert_eq!(Some(active_sel(&host).head), line4_start);

    type_str(&mut host, "G", 180);
    let last_line = host.workspace().active_view().and_then(|v| {
        host.workspace().buffer(v.buffer_id).map(|b| b.rope().len_lines() - 1)
    });
    let cur_line = host.workspace().active_view().and_then(|v| {
        host.workspace().buffer(v.buffer_id).map(|b| b.rope().byte_to_line(active_sel(&host).head))
    });
    assert_eq!(cur_line, last_line);

    type_str(&mut host, "3gg", 190);
    assert_eq!(active_sel(&host).head, line2_start);

    // `<C-d>` and `<C-u>` update Viewport::scroll_line and cursor together
    type_str(&mut host, "gg", 200);
    let scroll_before = host
        .workspace()
        .active_view()
        .map(|v| v.viewport.scroll_line)
        .unwrap_or(999);
    assert_eq!(scroll_before, 0);
    feed_keys(&mut host, &[chord_ctrl('d')], 210);
    let scroll_after_down = host
        .workspace()
        .active_view()
        .map(|v| v.viewport.scroll_line)
        .unwrap_or(0);
    assert_eq!(scroll_after_down, 12);
    feed_keys(&mut host, &[chord_ctrl('u')], 220);
    let scroll_after_up = host
        .workspace()
        .active_view()
        .map(|v| v.viewport.scroll_line)
        .unwrap_or(999);
    assert_eq!(scroll_after_up, 0);
}

#[test]
fn operators_text_objects_counts_and_registers() {
    let uri = Uri::mem("test/ops.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "one two three\nfn f(a, b) { \"hi\" ['x'] }\nlast");

    // `d2w` deletes "one two "
    type_str(&mut host, "d2w", 10);
    assert_eq!(active_text(&host), "three\nfn f(a, b) { \"hi\" ['x'] }\nlast");

    // `"ayy` yanks line 0 into `"a`, `2dd` deletes lines 0 and 1 into `""` without overwriting `"0`
    type_str(&mut host, "yw", 20); // yanks "three" into "" and "0"
    type_str(&mut host, "\"ayy", 30);
    type_str(&mut host, "2dd", 40);
    assert_eq!(active_text(&host), "last");

    // `"0p` pastes `"three"` charwise after cursor (`l` -> `lthreeast`)
    type_str(&mut host, "\"0p", 50);
    assert_eq!(active_text(&host), "lthreeast");

    // `"ap` pastes `"three\n"` linewise below
    type_str(&mut host, "\"ap", 60);
    assert_eq!(active_text(&host), "lthreeast\nthree");

    // Reset text for text object tests
    let uri2 = Uri::mem("test/obj.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host2 = setup_host_with_text(uri2, "fn g(x, y) { \"hello\" 'w' [1, 2] }");
    // Move into `x` inside `(x, y)`
    type_str(&mut host2, "fxdi(", 10);
    assert_eq!(active_text(&host2), "fn g() { \"hello\" 'w' [1, 2] }");

    // `ci"` inside `"hello"`
    type_str(&mut host2, "feci\"world\x1b", 20);
    assert_eq!(active_text(&host2), "fn g() { \"world\" 'w' [1, 2] }");

    // `da'` around `'w'`
    type_str(&mut host2, "fwda'", 40);
    assert_eq!(active_text(&host2), "fn g() { \"world\"  [1, 2] }");

    // `di[` and `da{`
    type_str(&mut host2, "f1di[", 60);
    assert_eq!(active_text(&host2), "fn g() { \"world\"  [] }");
    type_str(&mut host2, "da{", 80);
    assert_eq!(active_text(&host2), "fn g() ");

    // `iw`, `aw`, `x`, `P`
    let uri3 = Uri::mem("test/word.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host3 = setup_host_with_text(uri3, "alpha beta gamma");
    type_str(&mut host3, "wdaw", 10);
    assert_eq!(active_text(&host3), "alpha gamma");
    type_str(&mut host3, "0ciwOMEGA\x1b", 20);
    assert_eq!(active_text(&host3), "OMEGA gamma");
    type_str(&mut host3, "02xP", 40);
    assert_eq!(active_text(&host3), "OMEGA gamma");
}

#[test]
fn visual_and_visual_line_modes_forward_and_backward() {
    let uri = Uri::mem("test/visual.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "abcd\nefgh\nijkl");

    // Charwise Visual forward: `v l l d` on "abcd" -> "d"
    type_str(&mut host, "v", 10);
    assert_eq!(host.active_mode(), "visual");
    type_str(&mut host, "lld", 20);
    assert_eq!(host.active_mode(), "normal");
    assert_eq!(active_text(&host), "d\nefgh\nijkl");

    // Charwise Visual backward across lines: from `'g'` (line 1 col 2) backward to `'d'` (line 0)
    type_str(&mut host, "jllvhk", 40);
    assert!(active_sel(&host).head < active_sel(&host).anchor);
    type_str(&mut host, "y", 60);
    assert_eq!(host.active_mode(), "normal");
    // Esc collapses Visual selection
    type_str(&mut host, "vll\x1b", 80);
    assert_eq!(host.active_mode(), "normal");
    assert!(active_sel(&host).is_collapsed());

    // VisualLine: `V j d` deletes lines 0 and 1, `v` <-> `V` switching
    type_str(&mut host, "ggvV", 100);
    assert_eq!(host.active_mode(), "visual_line");
    type_str(&mut host, "jd", 120);
    assert_eq!(host.active_mode(), "normal");
    assert_eq!(active_text(&host), "ijkl");
}

#[test]
fn search_and_ex_commands_integrate_with_plugin_context_and_system_protocol() {
    let file_uri = Uri::file("/workspace/main.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut ws = Workspace::new();
    let rev0 = BaseRevision::new(22, "abc123");
    ws.open_buffer(
        file_uri.clone(),
        "foo one\nbar foo\nbaz foo",
        Some(rev0.clone()),
        None,
    )
    .unwrap_or_else(|e| panic!("open: {e}"));

    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(ModeVimPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("register: {e}"));

    // Search forward `/` with overlay focus routing and `n`/`N` wrap-around
    type_str(&mut host, "/", 10);
    assert_eq!(host.active_mode(), "search");
    assert_eq!(host.focus_target(), &FocusTarget::CommandLine);
    assert_eq!(
        host.active_overlay().map(|o| o.prompt.as_str()),
        Some("/")
    );
    type_str(&mut host, "foo\n", 20);
    assert_eq!(host.active_mode(), "normal");
    assert!(matches!(host.focus_target(), FocusTarget::BufferView(_)));
    assert_eq!(active_sel(&host).head, "foo one\nbar ".len());

    type_str(&mut host, "n", 40);
    assert_eq!(active_sel(&host).head, "foo one\nbar foo\nbaz ".len());
    type_str(&mut host, "n", 50); // wraps to 0
    assert_eq!(active_sel(&host).head, 0);
    type_str(&mut host, "N", 60); // opposite wraps to last match
    assert_eq!(active_sel(&host).head, "foo one\nbar foo\nbaz ".len());

    // Backward search `?`
    type_str(&mut host, "?bar\n", 70);
    assert_eq!(active_sel(&host).head, "foo one\n".len());

    // `:e lib.rs` resolves relative to `/workspace/main.rs` -> `file:///workspace/lib.rs`
    type_str(&mut host, ":e lib.rs\n", 100);
    let requests = host.drain_system_requests();
    assert_eq!(requests.len(), 1);
    let read_req = requests.first().unwrap_or_else(|| panic!("missing read req"));
    let expected_lib_uri = Uri::file("/workspace/lib.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    assert_eq!(
        read_req.request,
        SystemRequest::Read {
            uri: expected_lib_uri.clone(),
        }
    );

    // Respond with SystemResponse::Read -> opens buffer
    let rev_lib = BaseRevision::new(10, "libhash");
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_req.id.clone()),
            SystemResponse::Read {
                uri: expected_lib_uri.clone(),
                content: "pub fn x() {}".to_owned(),
                base_revision: rev_lib.clone(),
                metadata: FileMetadata {
                    uri: expected_lib_uri.clone(),
                    byte_len: 13,
                    modified_unix_ms: None,
                    base_revision: Some(rev_lib),
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        120,
    )
    .unwrap_or_else(|e| panic!("handle_system_response Read: {e}"));
    assert_eq!(active_text(&host), "pub fn x() {}");

    // `:bp` and `:bn` cycle open buffers
    type_str(&mut host, ":bp\n", 140);
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.uri()),
        Some(&file_uri)
    );
    type_str(&mut host, ":bn\n", 160);
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.uri()),
        Some(&expected_lib_uri)
    );

    // Switch back to main.rs, edit, test `:q` dirty guard, `:w` WriteCasConflict, `:wq` WriteCasOk
    type_str(&mut host, ":bp\nx", 180);
    assert!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .is_some_and(|b| b.is_dirty())
    );

    // `:sp` creates second split, `:q` refuses to close dirty buffer
    type_str(&mut host, ":sp\n", 200);
    let mut leaves = Vec::new();
    if let Some(root) = host.workspace().root_split() {
        root.collect_leaves(&mut leaves);
    }
    assert_eq!(leaves.len(), 2);

    type_str(&mut host, ":q\n", 220);
    let mut leaves_after_dirty_q = Vec::new();
    if let Some(root) = host.workspace().root_split() {
        root.collect_leaves(&mut leaves_after_dirty_q);
    }
    assert_eq!(leaves_after_dirty_q.len(), 2);

    // `:w` emits WriteCas; WriteCasConflict preserves dirty flag
    type_str(&mut host, ":w\n", 240);
    let write_reqs = host.drain_system_requests();
    assert_eq!(write_reqs.len(), 1);
    let write_req = write_reqs.first().unwrap_or_else(|| panic!("write req"));
    assert!(matches!(write_req.request, SystemRequest::WriteCas { .. }));

    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(write_req.id.clone()),
            SystemResponse::WriteCasConflict(ConflictInfo {
                uri: file_uri.clone(),
                expected_base: Some(rev0.clone()),
                current_base: Some(BaseRevision::new(22, "remote")),
                exists: true,
                message: "modified externally".to_owned(),
            }),
        ),
        260,
    )
    .unwrap_or_else(|e| panic!("conflict resp: {e}"));
    assert!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .is_some_and(|b| b.is_dirty())
    );

    // `:wq` emits WriteCas; WriteCasOk clears dirty, updates base_revision, and closes split
    type_str(&mut host, ":wq\n", 280);
    let wq_reqs = host.drain_system_requests();
    assert_eq!(wq_reqs.len(), 1);
    let wq_req = wq_reqs.first().unwrap_or_else(|| panic!("wq req"));
    let rev1 = BaseRevision::new(21, "savedhash");
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(wq_req.id.clone()),
            SystemResponse::WriteCasOk {
                uri: file_uri.clone(),
                base_revision: rev1.clone(),
                metadata: FileMetadata {
                    uri: file_uri.clone(),
                    byte_len: 21,
                    modified_unix_ms: None,
                    base_revision: Some(rev1.clone()),
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        300,
    )
    .unwrap_or_else(|e| panic!("write ok: {e}"));

    let mut leaves_after_wq = Vec::new();
    if let Some(root) = host.workspace().root_split() {
        root.collect_leaves(&mut leaves_after_wq);
    }
    assert_eq!(leaves_after_wq.len(), 1);
    let buf_after = host
        .workspace()
        .buffer_id_for_uri(&file_uri)
        .and_then(|id| host.workspace().buffer(id))
        .unwrap_or_else(|| panic!("buf missing"));
    assert!(!buf_after.is_dirty());
    assert_eq!(buf_after.base_revision(), Some(&rev1));

    // `:q` on last clean view surfaces clean status without erroring
    type_str(&mut host, ":q\n", 320);
    assert!(host.status_message().is_some());
}

struct DummyOverlayPlugin;

impl Plugin for DummyOverlayPlugin {
    fn id(&self) -> &'static str {
        "dummy_overlay"
    }

    fn handle_intent(
        &mut self,
        intent: &EditIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        if matches!(ctx.focus_target(), FocusTarget::Overlay(id) if id == "picker")
            && matches!(intent, EditIntent::KeyChord(c) if c.key == KeyCode::Escape)
        {
            ctx.clear_overlay();
            return PluginDispatch::Handled;
        }
        PluginDispatch::Pass
    }

    fn handle_command(
        &mut self,
        name: &str,
        _args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        if name == "open_picker" {
            ctx.set_overlay(OverlaySpec {
                id: "picker".to_owned(),
                kind: OverlayKind::Picker,
                title: "Picker".to_owned(),
                prompt: "> ".to_owned(),
                input: String::new(),
                items: vec![OverlayItem {
                    id: "1".to_owned(),
                    label: "a.rs".to_owned(),
                    detail: None,
                }],
                selected_index: 0,
                captures_focus: true,
            });
            return PluginDispatch::Handled;
        }
        PluginDispatch::Pass
    }
}

#[test]
fn lifecycle_config_keymap_override_overlay_focus_and_pending_timeout() {
    let uri = Uri::mem("test/lifecycle.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "hello world");
    host.register_plugin(Box::new(DummyOverlayPlugin), 0)
        .unwrap_or_else(|e| panic!("register dummy: {e}"));
    host.keymap_resolver_mut().set_timeout_ms(200);

    // Pending operator `d` expires via tick_timeouts
    let pending = host
        .dispatch_intent(EditIntent::KeyChord(chord_char('d')), 100)
        .unwrap_or_else(|e| panic!("d: {e}"));
    assert_eq!(pending.dispatch, PluginDispatch::Pending);
    let timed_out = host
        .tick_timeouts(350)
        .unwrap_or_else(|e| panic!("tick: {e}"));
    assert!(timed_out.is_some());

    // Pressing `w` after timeout acts as standalone motion (NOT `dw`)
    type_str(&mut host, "w", 360);
    assert_eq!(active_text(&host), "hello world");
    assert_eq!(active_sel(&host).head, 6);

    // User keymap override takes precedence over mode_vim default keys (`x` -> `vim.write` / `open_picker`)
    host.apply_config(
        ConfigFile {
            keymaps: vec![KeymapBinding {
                mode: "normal".to_owned(),
                sequence: "K".to_owned(),
                command: "open_picker".to_owned(),
                args: Vec::new(),
            }],
            ..ConfigFile::default()
        },
        400,
    )
    .unwrap_or_else(|e| panic!("apply_config: {e}"));

    type_str(&mut host, "K", 410);
    assert_eq!(host.focus_target(), &FocusTarget::Overlay("picker".to_owned()));
    // While overlay has focus, mode_vim does not steal Esc
    feed_keys(&mut host, &[chord_key(KeyCode::Escape)], 420);
    assert!(matches!(host.focus_target(), FocusTarget::BufferView(_)));

    // Disabling mode_vim via ConfigFile stops it from handling keys
    host.apply_config(
        ConfigFile {
            disabled_plugins: vec!["mode_vim".to_owned()],
            ..ConfigFile::default()
        },
        500,
    )
    .unwrap_or_else(|e| panic!("disable: {e}"));
    assert_eq!(host.is_plugin_enabled("mode_vim"), Some(false));
    let pass_report = host
        .dispatch_intent(EditIntent::KeyChord(chord_char('x')), 510)
        .unwrap_or_else(|e| panic!("x while disabled: {e}"));
    assert_eq!(pass_report.dispatch, PluginDispatch::Pass);
    assert_eq!(active_text(&host), "hello world");

    // Re-enabling mode_vim restores modal editing
    host.apply_config(
        ConfigFile {
            enabled_plugins: vec!["mode_vim".to_owned()],
            ..ConfigFile::default()
        },
        600,
    )
    .unwrap_or_else(|e| panic!("enable: {e}"));
    assert_eq!(host.is_plugin_enabled("mode_vim"), Some(true));
    type_str(&mut host, "x", 610);
    assert_eq!(active_text(&host), "hello orld");

    // Verify public types exist and parse cleanly
    let _mode = VimMode::Normal;
    let _op = Operator::Delete;
    let _motion = Motion::WordForward;
    let _obj = TextObject::InnerWord;
    let _ex = ExCommand::parse("wq");
    let mut regs = RegisterStore::default();
    regs.set_yank(None, "abc".to_owned(), RegisterKind::Charwise);
    assert_eq!(regs.get(Some('0')).map(|e| e.text.as_str()), Some("abc"));
    assert!(matches!(ViewAction::CycleBuffer { target_view: None, delta: 1 }, ViewAction::CycleBuffer { .. }));
    assert_eq!(SplitDirection::Horizontal, SplitDirection::Horizontal);
}

#[test]
fn edge_cases_multiline_pairs_failed_find_max_goal_col_and_cmdline_cancel() {
    let uri = Uri::mem("test/edge.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(
        uri,
        "fn outer() {\n  let v = ((1 + 2));\n}\nshort\nvery long trailing line",
    );

    // Multi-line `di{` deletes body inside outer `{ ... }` and keeps cursor on `}`
    type_str(&mut host, "jdi{", 10);
    assert_eq!(
        active_text(&host),
        "fn outer() {}\nshort\nvery long trailing line"
    );
    assert_eq!(active_sel(&host).head, "fn outer() {".len());

    // `u` restores, then nested `2di(` from inside `((1 + 2))` deletes outer parens' inner content
    type_str(&mut host, "u", 20);
    type_str(&mut host, "ggjf12di(", 30);
    assert_eq!(
        active_text(&host),
        "fn outer() {\n  let v = ();\n}\nshort\nvery long trailing line"
    );

    // Failed find `dfz` does not delete anything and clears pending state
    type_str(&mut host, "gg0dfz", 40);
    assert!(active_text(&host).starts_with("fn outer()"));
    // Next `l` moves normally rather than acting as `dl`
    type_str(&mut host, "l", 50);
    assert_eq!(active_sel(&host).head, 1);

    // `$` preserves end-of-line goal_column across `j` over shorter line onto longer line
    type_str(&mut host, "Gkk$", 60);
    type_str(&mut host, "jj", 70);
    assert_eq!(active_sel(&host).head, active_text(&host).len() - 1);

    // Command/Search prompt: Backspace on empty cancels back to Normal and restores BufferView focus
    type_str(&mut host, ":", 80);
    assert_eq!(host.active_mode(), "command");
    assert_eq!(host.focus_target(), &FocusTarget::CommandLine);
    feed_keys(&mut host, &[chord_key(KeyCode::Backspace)], 90);
    assert_eq!(host.active_mode(), "normal");
    assert!(matches!(host.focus_target(), FocusTarget::BufferView(_)));

    // Disabling mode_vim while CommandLine is open clears overlay and restores focus
    type_str(&mut host, "/foo", 100);
    assert_eq!(host.active_mode(), "search");
    host.disable_plugin("mode_vim", 110)
        .unwrap_or_else(|e| panic!("disable: {e}"));
    assert!(host.active_overlay().is_none());
    assert!(matches!(host.focus_target(), FocusTarget::BufferView(_)));
    assert_eq!(host.active_mode(), "normal");
}

#[test]
fn review_fixes_cw_post_delete_crlf_and_outer_pair() {
    // 1. `cw` on single-char words, punctuation boundary, and end-of-word
    let mut host1 = setup_host_with_text(
        Uri::mem("test/cw1.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "a b",
    );
    type_str(&mut host1, "cwX\x1b", 10);
    assert_eq!(active_text(&host1), "X b");

    let mut host2 = setup_host_with_text(
        Uri::mem("test/cw2.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "a, b",
    );
    type_str(&mut host2, "cwX\x1b", 10);
    assert_eq!(active_text(&host2), "X, b");

    let mut host3 = setup_host_with_text(
        Uri::mem("test/cw3.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "hello world",
    );
    type_str(&mut host3, "focwX\x1b", 10);
    assert_eq!(active_text(&host3), "hellX world");

    let mut host4 = setup_host_with_text(
        Uri::mem("test/cw4.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "a b c",
    );
    type_str(&mut host4, "c2wX\x1b", 10);
    assert_eq!(active_text(&host4), "X c");

    // 2. Cross-line Visual delete places cursor on `'g'` (byte 2) in `"abgh"`
    let mut host_vis = setup_host_with_text(
        Uri::mem("test/vis_cross.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "abcd\nefgh",
    );
    type_str(&mut host_vis, "llvjhd", 10);
    assert_eq!(active_text(&host_vis), "abgh");
    assert_eq!(active_sel(&host_vis).head, 2);

    // 3. CRLF blank lines with `b` motion
    let mut host_crlf = setup_host_with_text(
        Uri::mem("test/crlf.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "foo\r\n\r\nbar",
    );
    type_str(&mut host_crlf, "Gb", 10);
    assert_eq!(active_sel(&host_crlf).head, "foo\r\n".len());
    type_str(&mut host_crlf, "b", 20);
    assert_eq!(active_sel(&host_crlf).head, 0);

    // 4. `2di(` on outermost pair `(a)` is a no-op
    let mut host_pair = setup_host_with_text(
        Uri::mem("test/pair.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "(a)",
    );
    type_str(&mut host_pair, "l2di(", 10);
    assert_eq!(active_text(&host_pair), "(a)");
}
