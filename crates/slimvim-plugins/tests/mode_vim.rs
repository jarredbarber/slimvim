#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use ropey::Rope;
use slimvim_core::{
    Buffer, BufferId, ByteRange, Decoration, DecorationId, DecorationKind, DeleteDirection,
    EditIntent, EditOrigin, KeyChord, KeyCode, KeyModifiers, MappingBias, Selection, SplitDirection,
    TextIntent, Transaction, Workspace, rope_line_content_byte_len,
};
use slimvim_plugins::mode_vim::motion::line_bounds;
use slimvim_plugins::mode_vim::regex::{Regex, RegexError, expand_replacement};
use slimvim_plugins::mode_vim::search::{find_next_match, find_next_regex_match};
use slimvim_plugins::mode_vim::{
    ExCommand, ModeVimPlugin, Motion, Operator, RegisterKind, RegisterStore, SearchDirection,
    TextObject, VimMode,
};
use slimvim_plugins::{
    FocusTarget, HostBootstrap, OverlayItem, OverlayKind, OverlaySpec, Plugin, PluginContext,
    PluginDispatch, ViewAction,
};
use slimvim_protocol::{
    BaseRevision, ConfigFile, ConflictInfo, FileMetadata, KeymapBinding, SearchMatch,
    SearchSubmatch, SystemRequest, SystemResponse, SystemResponseEnvelope, Uri,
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
    type_str(&mut host, ":set noet\ngg0i\t\x1b", 650);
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

    // `:sp` creates second split on `lib.rs`, so `:q` refuses to close the sole view of dirty `main.rs`
    type_str(&mut host, ":sp\n", 200);
    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('w')], 205);
    type_str(&mut host, ":bn\n", 210);
    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('w')], 215);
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

#[test]
fn search_chunks_cross_boundary_multibyte_wrap_and_edge_cases() {
    // Empty rope and edge cases
    let empty = Rope::new();
    assert_eq!(
        find_next_match(&empty, "a", 0, SearchDirection::Forward, 1),
        None
    );
    assert_eq!(
        find_next_match(&empty, "", 0, SearchDirection::Forward, 1),
        None
    );

    let short = Rope::from_str("abc");
    assert_eq!(
        find_next_match(&short, "", 0, SearchDirection::Forward, 1),
        None
    );
    assert_eq!(
        find_next_match(&short, "a", 0, SearchDirection::Forward, 0),
        None
    );
    assert_eq!(
        find_next_match(&short, "abcd", 0, SearchDirection::Forward, 1),
        None
    );

    // Build a >4KB multi-chunk rope and verify chunk boundaries exist
    let needle = "🦀alpha🎉beta";
    let mut raw = "x".repeat(6000);
    let probe = Rope::from_str(&raw);
    let chunk_count = probe.chunks().count();
    assert!(
        chunk_count >= 4,
        "expected >=4 rope chunks for >4KB buffer, got {chunk_count}"
    );
    let first_boundary = probe.chunks().next().map_or(0, str::len);
    let second_boundary = first_boundary
        + probe.chunks().nth(1).map_or(0, str::len);
    assert!(first_boundary > 20 && second_boundary > first_boundary + 20);

    // Place matches: near start (byte 2), straddling first chunk boundary, straddling second chunk boundary, and near end
    let pos0 = 2usize;
    let pos1 = first_boundary.saturating_sub(5);
    let pos2 = second_boundary.saturating_sub(6);
    let pos3 = raw.len().saturating_sub(needle.len() + 3);
    raw.replace_range(pos0..pos0 + needle.len(), needle);
    raw.replace_range(pos1..pos1 + needle.len(), needle);
    raw.replace_range(pos2..pos2 + needle.len(), needle);
    raw.replace_range(pos3..pos3 + needle.len(), needle);

    let rope = Rope::from_str(&raw);
    assert!(rope.chunks().count() >= 4);

    // Verify pos1 and pos2 actually straddle rope chunk boundaries
    let mut offset = 0usize;
    let mut boundaries = Vec::new();
    for c in rope.chunks() {
        offset += c.len();
        boundaries.push(offset);
    }
    assert!(
        boundaries
            .iter()
            .any(|&b| pos1 < b && b < pos1 + needle.len()),
        "pos1 should straddle a chunk boundary"
    );
    assert!(
        boundaries
            .iter()
            .any(|&b| pos2 < b && b < pos2 + needle.len()),
        "pos2 should straddle a chunk boundary"
    );

    // Forward search from 0 -> pos0 -> pos1 -> pos2 -> pos3 -> wraps to pos0
    assert_eq!(
        find_next_match(&rope, needle, 0, SearchDirection::Forward, 1),
        Some(pos0)
    );
    assert_eq!(
        find_next_match(&rope, needle, pos0, SearchDirection::Forward, 1),
        Some(pos1)
    );
    assert_eq!(
        find_next_match(&rope, needle, pos1, SearchDirection::Forward, 1),
        Some(pos2)
    );
    assert_eq!(
        find_next_match(&rope, needle, pos2, SearchDirection::Forward, 1),
        Some(pos3)
    );
    assert_eq!(
        find_next_match(&rope, needle, pos3, SearchDirection::Forward, 1),
        Some(pos0)
    );

    // Forward with count > 1 and count > total matches (wrap modulo 4)
    assert_eq!(
        find_next_match(&rope, needle, pos0, SearchDirection::Forward, 3),
        Some(pos3)
    );
    assert_eq!(
        find_next_match(&rope, needle, pos0, SearchDirection::Forward, 6),
        Some(pos2)
    );

    // Backward search from pos0 wraps to pos3, and steps backward across chunk boundaries
    assert_eq!(
        find_next_match(&rope, needle, pos0, SearchDirection::Backward, 1),
        Some(pos3)
    );
    assert_eq!(
        find_next_match(&rope, needle, pos3, SearchDirection::Backward, 1),
        Some(pos2)
    );
    assert_eq!(
        find_next_match(&rope, needle, pos2, SearchDirection::Backward, 1),
        Some(pos1)
    );
    assert_eq!(
        find_next_match(&rope, needle, pos1, SearchDirection::Backward, 1),
        Some(pos0)
    );
    // Match starting strictly before from_byte whose body crosses from_byte
    assert_eq!(
        find_next_match(&rope, needle, pos1 + 3, SearchDirection::Backward, 1),
        Some(pos1)
    );
    // Backward with count > total matches
    assert_eq!(
        find_next_match(&rope, needle, pos3, SearchDirection::Backward, 6),
        Some(pos1)
    );
    // Out-of-bounds from_byte clamps safely
    assert_eq!(
        find_next_match(
            &rope,
            needle,
            rope.len_bytes() + 50,
            SearchDirection::Forward,
            1
        ),
        Some(pos0)
    );
    assert_eq!(
        find_next_match(
            &rope,
            needle,
            rope.len_bytes() + 50,
            SearchDirection::Backward,
            1
        ),
        Some(pos3)
    );

    // Pattern spanning >2 chunks (long 2500-byte needle)
    let long_needle = format!("A{}Z", "y".repeat(2500));
    let mut long_raw = "q".repeat(1500);
    let long_pos = long_raw.len();
    long_raw.push_str(&long_needle);
    long_raw.push_str(&"q".repeat(1500));
    let long_rope = Rope::from_str(&long_raw);
    assert!(long_rope.chunks().count() >= 4);
    assert_eq!(
        find_next_match(&long_rope, &long_needle, 0, SearchDirection::Forward, 1),
        Some(long_pos)
    );
    assert_eq!(
        find_next_match(
            &long_rope,
            &long_needle,
            long_pos + 10,
            SearchDirection::Backward,
            1
        ),
        Some(long_pos)
    );

    // Single-byte needle (overlap == 0) at exact chunk boundary and wrap-around
    let mut single_raw = ".".repeat(5000);
    let single_probe = Rope::from_str(&single_raw);
    let b1 = single_probe.chunks().next().map_or(0, str::len);
    single_raw.replace_range(b1..b1 + 1, "!");
    single_raw.replace_range(b1 - 1..b1, "?");
    let single_rope = Rope::from_str(&single_raw);
    assert_eq!(
        find_next_match(&single_rope, "!", 0, SearchDirection::Forward, 1),
        Some(b1)
    );
    assert_eq!(
        find_next_match(&single_rope, "!", b1, SearchDirection::Forward, 1),
        Some(b1)
    );
    assert_eq!(
        find_next_match(&single_rope, "?", b1, SearchDirection::Backward, 1),
        Some(b1 - 1)
    );
    assert_eq!(
        find_next_match(&single_rope, "?", 0, SearchDirection::Backward, 1),
        Some(b1 - 1)
    );

    // End-to-end ModeVimPlugin `/`, `n`, `N`, `?` over the >4KB multi-chunk buffer
    let uri = Uri::mem("test/large_search.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, &raw);
    type_str(&mut host, &format!("/{needle}\n"), 10);
    assert_eq!(active_sel(&host).head, pos0);
    type_str(&mut host, "n", 30);
    assert_eq!(active_sel(&host).head, pos1);
    type_str(&mut host, "2n", 40);
    assert_eq!(active_sel(&host).head, pos3);
    type_str(&mut host, "N", 50);
    assert_eq!(active_sel(&host).head, pos2);
    type_str(&mut host, &format!("?{needle}\n"), 60);
    assert_eq!(active_sel(&host).head, pos1);

    // `find_next_regex_match` routes case-sensitive literals (and `\C` overrides) through `find_next_match`
    let lit_re = Regex::compile(needle, false).unwrap_or_else(|e| panic!("lit regex: {e}"));
    assert_eq!(lit_re.as_case_sensitive_literal(), Some(needle));
    assert_eq!(
        find_next_regex_match(&rope, &lit_re, pos0, SearchDirection::Forward, 1).map(|m| (m.start, m.end)),
        Some((pos1, pos1 + needle.len()))
    );
    let forced_cs_re = Regex::compile(&format!("{needle}\\C"), true).unwrap_or_else(|e| panic!("cs regex: {e}"));
    assert_eq!(forced_cs_re.as_case_sensitive_literal(), Some(needle));
    assert_eq!(
        find_next_regex_match(&rope, &forced_cs_re, pos1, SearchDirection::Backward, 1).map(|m| m.start),
        Some(pos0)
    );
    let ic_re = Regex::compile("\\calpha", false).unwrap_or_else(|e| panic!("ic regex: {e}"));
    assert_eq!(ic_re.as_case_sensitive_literal(), None);
    let ic_rope = Rope::from_str("Alpha");
    assert_eq!(
        find_next_regex_match(&ic_rope, &ic_re, 0, SearchDirection::Forward, 1).map(|m| (m.start, m.end)),
        Some((0, 5))
    );
}

#[test]
fn crlf_line_lengths_and_motions_match_core_buffer_line_content_byte_len() {
    let text = "abc\r\né🦀\r\n\r\nlf_line\nlast";
    let rope = Rope::from_str(text);
    let uri = Uri::mem("test/crlf_lines.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let buf = Buffer::new(BufferId(1), uri.clone(), text);

    for line_idx in 0..rope.len_lines() {
        let (start, content_end, _) = line_bounds(&rope, line_idx);
        let slice = rope.get_line(line_idx).unwrap_or_else(|| panic!("line {line_idx}"));
        assert_eq!(
            content_end.saturating_sub(start),
            rope_line_content_byte_len(slice)
        );
        assert_eq!(
            Some(content_end.saturating_sub(start)),
            buf.line_content_byte_len(line_idx)
        );
    }

    let mut host = setup_host_with_text(uri, text);
    // `$` on line 0 ("abc\r\n") lands on `'c'` (byte 2)
    type_str(&mut host, "$", 10);
    assert_eq!(active_sel(&host).head, 2);
    // `j$` on line 1 ("é🦀\r\n") lands on `'🦀'` (after "abc\r\né" = 5 + 2 = 7)
    type_str(&mut host, "j$", 20);
    assert_eq!(active_sel(&host).head, 7);
    // `j` onto empty CRLF line 2 ("\r\n") lands at start of line 2
    type_str(&mut host, "j", 30);
    assert_eq!(active_sel(&host).head, "abc\r\né🦀\r\n".len());
    // `A!` on CRLF line inserts before `\r\n`
    type_str(&mut host, "ggA!\x1b", 40);
    assert_eq!(active_text(&host), "abc!\r\né🦀\r\n\r\nlf_line\nlast");
}

#[test]
fn ctrl_w_split_navigation_creation_closing_and_set_wrap() {
    let uri = Uri::mem("test/splits.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "alpha\nbeta\ngamma");
    let v1 = host.workspace().active_view_id().unwrap_or_else(|| panic!("v1"));

    // `<C-w> v` creates a vertical split and focuses the new view
    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('v')], 10);
    let v2 = host.workspace().active_view_id().unwrap_or_else(|| panic!("v2"));
    assert_ne!(v1, v2);

    // `<C-w> h` moves focus left to v1, `<C-w> l` moves right to v2
    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('h')], 20);
    assert_eq!(host.workspace().active_view_id(), Some(v1));
    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('l')], 30);
    assert_eq!(host.workspace().active_view_id(), Some(v2));

    // `<C-w> s` creates a horizontal split below v2
    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('s')], 40);
    let v3 = host.workspace().active_view_id().unwrap_or_else(|| panic!("v3"));
    assert_ne!(v3, v1);
    assert_ne!(v3, v2);

    // `<C-w> k` moves up to v2, `<C-w> j` moves back down to v3
    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('k')], 50);
    assert_eq!(host.workspace().active_view_id(), Some(v2));
    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('j')], 60);
    assert_eq!(host.workspace().active_view_id(), Some(v3));

    // `<C-w> w` cycles forward across leaves
    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('w')], 70);
    assert_eq!(host.workspace().active_view_id(), Some(v1));

    // `:set wrap` / `:set nowrap` / `:set wrap!` toggle active view soft_wrap without touching sibling
    type_str(&mut host, ":set wrap\n", 80);
    assert!(host.workspace().view(v1).is_some_and(|v| v.viewport.soft_wrap));
    assert!(host.workspace().view(v2).is_some_and(|v| !v.viewport.soft_wrap));
    type_str(&mut host, ":set nowrap\n", 90);
    assert!(host.workspace().view(v1).is_some_and(|v| !v.viewport.soft_wrap));
    type_str(&mut host, ":set wrap!\n", 100);
    assert!(host.workspace().view(v1).is_some_and(|v| v.viewport.soft_wrap));

    // `<C-w> c` closes active view
    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('c')], 110);
    assert!(host.workspace().view(v1).is_none());
    assert!(host.workspace().active_view_id().is_some());
}

#[test]
fn tab_pages_ex_commands_and_gt_g_t_navigation() {
    let uri = Uri::file("/repo/main.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "fn main() {}");
    let v1 = host.workspace().active_view_id().unwrap_or_else(|| panic!("v1"));
    assert_eq!(host.workspace().tabs().len(), 1);

    // `:tabnew lib.rs` creates tab 2, emits SystemRequest::Read for `/repo/lib.rs`, and loads it
    type_str(&mut host, ":tabnew lib.rs\n", 10);
    assert_eq!(host.workspace().tabs().len(), 2);
    assert_eq!(host.workspace().active_tab_index(), 1);
    let v2 = host.workspace().active_view_id().unwrap_or_else(|| panic!("v2"));
    assert_ne!(v1, v2);
    let reqs = host.drain_system_requests();
    assert_eq!(reqs.len(), 1);
    let read_req = reqs.first().unwrap_or_else(|| panic!("read req"));
    let lib_uri = Uri::file("/repo/lib.rs").unwrap_or_else(|e| panic!("lib uri: {e}"));
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_req.id.clone()),
            SystemResponse::Read {
                uri: lib_uri.clone(),
                content: "pub fn lib() {}".to_owned(),
                base_revision: BaseRevision::new(15, "hlib"),
                metadata: FileMetadata {
                    uri: lib_uri.clone(),
                    byte_len: 15,
                    modified_unix_ms: None,
                    base_revision: Some(BaseRevision::new(15, "hlib")),
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        20,
    )
    .unwrap_or_else(|e| panic!("read resp: {e}"));
    assert_eq!(active_text(&host), "pub fn lib() {}");

    // `:tabnew` without path opens tab 3
    type_str(&mut host, ":tabnew\n", 30);
    assert_eq!(host.workspace().tabs().len(), 3);
    assert_eq!(host.workspace().active_tab_index(), 2);

    // `:tabprev` and `:tabnext` cycle tabs (wrapping around)
    type_str(&mut host, ":tabprev\n", 40);
    assert_eq!(host.workspace().active_tab_index(), 1);
    type_str(&mut host, ":tabnext\n", 50);
    assert_eq!(host.workspace().active_tab_index(), 2);
    type_str(&mut host, ":tabnext\n", 60);
    assert_eq!(host.workspace().active_tab_index(), 0);
    assert_eq!(active_text(&host), "fn main() {}");

    // `gt` advances to next tab; `gT` moves to previous tab; `[count]gt` jumps to 1-based tab
    type_str(&mut host, "gt", 70);
    assert_eq!(host.workspace().active_tab_index(), 1);
    assert_eq!(active_text(&host), "pub fn lib() {}");

    type_str(&mut host, "gT", 80);
    assert_eq!(host.workspace().active_tab_index(), 0);

    type_str(&mut host, "3gt", 90);
    assert_eq!(host.workspace().active_tab_index(), 2);

    type_str(&mut host, "2gT", 100);
    assert_eq!(host.workspace().active_tab_index(), 0);

    // Out-of-bounds `[count]gt` is a safe no-op
    type_str(&mut host, "99gt", 110);
    assert_eq!(host.workspace().active_tab_index(), 0);

    // `:tabclose` on dirty exclusive buffer requires `!`, `:tabclose!` closes it
    type_str(&mut host, "1gtix\x1b", 120);
    type_str(&mut host, ":tabclose\n", 130);
    assert_eq!(host.workspace().tabs().len(), 3);
    assert!(
        host.status_message()
            .is_some_and(|m| m.contains("E37"))
    );
    type_str(&mut host, ":tabclose!\n", 140);
    assert_eq!(host.workspace().tabs().len(), 2);

    // `:tabonly` closes all other tabs
    type_str(&mut host, ":tabnew\n", 150);
    assert_eq!(host.workspace().tabs().len(), 3);
    type_str(&mut host, "1gt", 160);
    type_str(&mut host, ":tabonly\n", 170);
    assert_eq!(host.workspace().tabs().len(), 1);
    assert_eq!(host.workspace().active_tab_index(), 0);
    assert_eq!(active_text(&host), "pub fn lib() {}");

    // `:tabclose` on last remaining tab does not close it
    type_str(&mut host, ":tabclose\n", 180);
    assert_eq!(host.workspace().tabs().len(), 1);
}

#[test]
fn extended_word_motions_and_operators_utf8() {
    let text = "foo.bar-🦀  baz!qux\n\n  é.π end";
    let uri = Uri::mem("test/big_words.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, text);

    // `W` skips punctuation as part of WORD -> lands on `'b'` of `baz!qux`
    type_str(&mut host, "W", 10);
    assert_eq!(active_sel(&host).head, "foo.bar-🦀  ".len());

    // `E` moves to end of current WORD (`'x'` of `baz!qux`)
    type_str(&mut host, "E", 20);
    assert_eq!(active_sel(&host).head, "foo.bar-🦀  baz!qu".len());

    // `2W` from start stops on empty line; `3W` crosses empty line and lands on `'é'`
    type_str(&mut host, "gg02W", 30);
    assert_eq!(active_sel(&host).head, "foo.bar-🦀  baz!qux\n".len());
    type_str(&mut host, "W", 35);
    assert_eq!(active_sel(&host).head, "foo.bar-🦀  baz!qux\n\n  ".len());

    // `B` moves back to `'b'` of `baz!qux` (stopping on empty line first, like `b`)
    type_str(&mut host, "B", 40);
    assert_eq!(active_sel(&host).head, "foo.bar-🦀  baz!qux\n".len());
    type_str(&mut host, "B", 50);
    assert_eq!(active_sel(&host).head, "foo.bar-🦀  ".len());

    // `ge` and `gE` from `'e'` of `end`
    type_str(&mut host, "G$b", 60); // on `'e'` of `end`
    type_str(&mut host, "ge", 70); // backward word-end -> `'π'`
    assert_eq!(active_sel(&host).head, "foo.bar-🦀  baz!qux\n\n  é.".len());
    type_str(&mut host, "gE", 80); // backward WORD-end across blank line -> `'x'` of `baz!qux`
    assert_eq!(active_sel(&host).head, "foo.bar-🦀  baz!qu".len());

    // `ge` inside a word moves to previous word end (`.` -> `é` -> `'x'`)
    type_str(&mut host, "G$", 90); // on `'d'` of `end`
    type_str(&mut host, "ge", 100); // `'π'`
    assert_eq!(active_sel(&host).head, "foo.bar-🦀  baz!qux\n\n  é.".len());
    type_str(&mut host, "ge", 110); // `'.'`
    assert_eq!(active_sel(&host).head, "foo.bar-🦀  baz!qux\n\n  é".len());
    type_str(&mut host, "ge", 120); // `'é'`
    assert_eq!(active_sel(&host).head, "foo.bar-🦀  baz!qux\n\n  ".len());

    // Operators `dW`, `cW`, `dE`, `dge`, `dgE` and Visual `vW`
    let mut h2 = setup_host_with_text(
        Uri::mem("test/big_ops.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "a.b c.d e.f",
    );
    type_str(&mut h2, "cWONE\x1b", 10);
    assert_eq!(active_text(&h2), "ONE c.d e.f");
    type_str(&mut h2, "0dW", 30);
    assert_eq!(active_text(&h2), "c.d e.f");
    type_str(&mut h2, "Wdge", 50); // from `'e'` of `e.f`, `dge` deletes `'d'`..=`'e'`
    assert_eq!(active_text(&h2), "c..f");
    type_str(&mut h2, "0vEd", 70);
    assert_eq!(active_text(&h2), "");

    let mut h3 = setup_host_with_text(
        Uri::mem("test/big_ge.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "foo.bar baz",
    );
    type_str(&mut h3, "WdgE", 10); // from `'b'` of `baz`, `dgE` deletes `'r'` of `foo.bar` through `'b'`
    assert_eq!(active_text(&h3), "foo.baaz");
}

#[test]
fn matching_bracket_percent_motion_operators_and_visual_utf8() {
    let text = "fn f(x: Vec<Option<🦀>>) {\n  let a = [1, (2 + 3)];\n}";
    let uri = Uri::mem("test/percent.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, text);

    // Cursor at col 0 (`'f'`), `%` scans forward on line to `'('` and jumps to matching `')'` before ` {`
    type_str(&mut host, "%", 10);
    let outer_close_paren = "fn f(x: Vec<Option<🦀>>".len();
    assert_eq!(active_sel(&host).head, outer_close_paren);

    // `%` again jumps back to opening `'('`
    type_str(&mut host, "%", 20);
    assert_eq!(active_sel(&host).head, "fn f".len());

    // Jump to `<` of `Vec<...>`, `%` jumps to outer `>`
    type_str(&mut host, "f<%", 30);
    assert_eq!(active_sel(&host).head, "fn f(x: Vec<Option<🦀>".len());

    // Jump to `{` at end of line 0, `%` jumps to `}` on line 2
    type_str(&mut host, "f{%", 40);
    assert_eq!(active_sel(&host).head, text.len() - 1);

    // `%` on line with no brackets is a no-op
    let mut no_br = setup_host_with_text(
        Uri::mem("test/nobr.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "no brackets here",
    );
    type_str(&mut no_br, "d%", 10);
    assert_eq!(active_text(&no_br), "no brackets here");

    // `d%`, `c%`, `y%`, and Visual `v%d`
    let mut h2 = setup_host_with_text(
        Uri::mem("test/percent_ops.rs").unwrap_or_else(|e| panic!("uri: {e}")),
        "pre(🦀[1])post",
    );
    type_str(&mut h2, "f)d%", 10); // backward from `')'` deletes `(🦀[1])`
    assert_eq!(active_text(&h2), "prepost");

    let mut h3 = setup_host_with_text(
        Uri::mem("test/percent_ops2.rs").unwrap_or_else(|e| panic!("uri: {e}")),
        "pre(🦀)post",
    );
    type_str(&mut h3, "c%X\x1b", 10); // from col 0, scans forward to `(` and replaces `pre(🦀)` with `X`
    assert_eq!(active_text(&h3), "Xpost");

    let mut h4 = setup_host_with_text(
        Uri::mem("test/percent_vis.rs").unwrap_or_else(|e| panic!("uri: {e}")),
        "a[b[c]]d",
    );
    type_str(&mut h4, "f[v%d", 10);
    assert_eq!(active_text(&h4), "ad");
}

#[test]
fn paragraph_motions_braces_counts_operators_and_visual() {
    let text = "p1_a\np1_b\n\np2_a 🦀\n\n\np3_a\np3_b";
    let uri = Uri::mem("test/para.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, text);

    // `}` jumps to blank line 2
    type_str(&mut host, "}", 10);
    assert_eq!(active_sel(&host).head, "p1_a\np1_b\n".len());

    // `}` again skips blank line 2 + p2_a and lands on blank line 4
    type_str(&mut host, "}", 20);
    assert_eq!(active_sel(&host).head, "p1_a\np1_b\n\np2_a 🦀\n".len());

    // `}` again skips blank lines 4..5 + p3_a + p3_b and lands at last char of buffer
    type_str(&mut host, "}", 30);
    assert_eq!(active_sel(&host).head, text.len() - 1);

    // `2{` from end jumps back 2 paragraphs to blank line 2
    type_str(&mut host, "2{", 40);
    assert_eq!(active_sel(&host).head, "p1_a\np1_b\n".len());

    // `{` from blank line 2 jumps to start of buffer (0)
    type_str(&mut host, "{", 50);
    assert_eq!(active_sel(&host).head, 0);

    // Operators `d}` and `d{` and Visual `v}`
    type_str(&mut host, "d}", 60);
    assert_eq!(active_text(&host), "\np2_a 🦀\n\n\np3_a\np3_b");

    type_str(&mut host, "G0d{", 70);
    assert_eq!(active_text(&host), "\np2_a 🦀\n\np3_b");

    let mut h2 = setup_host_with_text(
        Uri::mem("test/para_vis.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "aa\nbb\n\ncc",
    );
    type_str(&mut h2, "V}d", 10);
    assert_eq!(active_text(&h2), "cc");
}

#[test]
fn repeat_char_find_semicolon_and_comma_with_counts_operators_and_visual() {
    let text = "a_b_🦀_c_d";
    let uri = Uri::mem("test/find_repeat.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, text);

    // `;` with no prior search is a safe no-op
    type_str(&mut host, ";,", 10);
    assert_eq!(active_sel(&host).head, 0);

    // `f_` -> first `_` (byte 1), `;` -> second `_` (byte 3), `;` -> third `_` (byte 8 after `🦀`), `,` -> back to byte 3
    type_str(&mut host, "f_", 20);
    assert_eq!(active_sel(&host).head, 1);
    type_str(&mut host, ";", 30);
    assert_eq!(active_sel(&host).head, 3);
    type_str(&mut host, ";", 40);
    assert_eq!(active_sel(&host).head, "a_b_🦀".len());
    type_str(&mut host, ",", 50);
    assert_eq!(active_sel(&host).head, 3);

    // `t_` from 0 stays on `'a'`, `;` advances past adjacent `'_'` to `'b'` (byte 2), `2;` skips to `'c'` (byte 9)
    type_str(&mut host, "0t_", 60);
    assert_eq!(active_sel(&host).head, 0);
    type_str(&mut host, ";", 70);
    assert_eq!(active_sel(&host).head, 2);
    type_str(&mut host, ";", 80);
    assert_eq!(active_sel(&host).head, 4); // `'🦀'` before third `'_'`
    type_str(&mut host, "0t_2;", 90);
    assert_eq!(active_sel(&host).head, 4);

    // `d;` and `2,` with operators
    let mut h2 = setup_host_with_text(
        Uri::mem("test/find_ops.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "1-2-3-4-5",
    );
    type_str(&mut h2, "f-d;", 10); // finds first `-` (1), `d;` deletes `-2-`
    assert_eq!(active_text(&h2), "13-4-5");
    type_str(&mut h2, "$2,", 30); // `,` reverses `f-` to backward: 2nd `-` from end is byte 2 (`-` after 3)
    assert_eq!(active_sel(&h2).head, 2);
    type_str(&mut h2, "$d,", 40); // from `'5'`, `d,` deletes `"-5"`? Wait: backward `F-` is exclusive of `'5'`, deletes `"-"` leaving `"13-45"`
    assert_eq!(active_text(&h2), "13-45");

    // Visual `v;`
    let mut h3 = setup_host_with_text(
        Uri::mem("test/find_vis.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "x:y:z",
    );
    type_str(&mut h3, "f:0v;d", 10);
    assert_eq!(active_text(&h3), "y:z");
}

#[test]
fn viewport_scroll_zz_zt_zb_and_relative_motions_h_m_l() {
    let uri = Uri::mem("test/viewport.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut text = String::new();
    for i in 0..80 {
        if i > 0 {
            text.push('\n');
        }
        text.push_str(&format!("  line_{i:02}"));
    }
    let mut host = setup_host_with_text(uri, &text);
    // Default Viewport height_rows = 24
    // Move to line 40 (1-based `41G`)
    type_str(&mut host, "41G", 10);
    let vp_scroll = |h: &HostBootstrap| {
        h.workspace()
            .active_view()
            .map(|v| v.viewport.scroll_line)
            .unwrap_or(999)
    };
    let cur_line = |h: &HostBootstrap| {
        h.workspace()
            .active_view()
            .and_then(|v| {
                h.workspace()
                    .buffer(v.buffer_id)
                    .map(|b| b.rope().byte_to_line(active_sel(h).head))
            })
            .unwrap_or(999)
    };
    assert_eq!(cur_line(&host), 40);

    // `zt` puts line 40 at top (`scroll_line = 40`)
    type_str(&mut host, "zt", 20);
    assert_eq!(vp_scroll(&host), 40);
    assert_eq!(cur_line(&host), 40);

    // `zz` centers line 40 (`scroll_line = 40 - 24/2 = 28`)
    type_str(&mut host, "zz", 30);
    assert_eq!(vp_scroll(&host), 28);
    assert_eq!(cur_line(&host), 40);

    // `zb` puts line 40 at bottom (`scroll_line = 40 - (24 - 1) = 17`)
    type_str(&mut host, "zb", 40);
    assert_eq!(vp_scroll(&host), 17);
    assert_eq!(cur_line(&host), 40);

    // With scroll_line = 17 and height_rows = 24, visible lines are 17..=40:
    // `H` -> line 17 (first non-blank), `3H` -> line 19, `M` -> line 28 (17 + 23/2), `L` -> line 40, `3L` -> line 38
    type_str(&mut host, "H", 50);
    assert_eq!(cur_line(&host), 17);
    assert_eq!(
        active_sel(&host).head,
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id).map(|b| b.rope().line_to_byte(17) + 2))
            .unwrap_or(0)
    );
    type_str(&mut host, "3H", 60);
    assert_eq!(cur_line(&host), 19);
    type_str(&mut host, "M", 70);
    assert_eq!(cur_line(&host), 28);
    type_str(&mut host, "L", 80);
    assert_eq!(cur_line(&host), 40);
    type_str(&mut host, "3L", 90);
    assert_eq!(cur_line(&host), 38);

    // `dH` deletes linewise from line 38 up through line 17 (22 lines)
    type_str(&mut host, "dH", 100);
    let remaining_lines = host
        .workspace()
        .active_view()
        .and_then(|v| host.workspace().buffer(v.buffer_id).map(|b| b.rope().len_lines()))
        .unwrap_or(0);
    assert_eq!(remaining_lines, 80 - 22);

    // `vL` selects down to bottom of viewport
    type_str(&mut host, "ggztvL", 110);
    assert_eq!(host.active_mode(), "visual");
    assert_eq!(cur_line(&host), 23);
}

#[test]
fn extended_text_objects_bigword_backtick_angles_sentence_paragraph_tag_utf8() {
    // 1. `iW` / `aW`
    let mut h_w = setup_host_with_text(
        Uri::mem("test/obj_bigword.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "foo.bar-🦀 baz",
    );
    type_str(&mut h_w, "ciWNEW\x1b", 10);
    assert_eq!(active_text(&h_w), "NEW baz");
    type_str(&mut h_w, "daW", 30);
    assert_eq!(active_text(&h_w), "baz");

    // 2. `i\`` / `a\``
    let mut h_bt = setup_host_with_text(
        Uri::mem("test/obj_bt.md").unwrap_or_else(|e| panic!("uri: {e}")),
        "run `cargo test 🦀` now",
    );
    type_str(&mut h_bt, "fcci`fmt\x1b", 10);
    assert_eq!(active_text(&h_bt), "run `fmt` now");
    type_str(&mut h_bt, "da`", 30);
    assert_eq!(active_text(&h_bt), "run  now");

    // 3. `i<` / `a<` / `i>` / `a>` (nested + count + Visual)
    let mut h_ang = setup_host_with_text(
        Uri::mem("test/obj_ang.rs").unwrap_or_else(|e| panic!("uri: {e}")),
        "type T = Vec<Option<🦀>>;",
    );
    type_str(&mut h_ang, "f🦀2di<", 10);
    assert_eq!(active_text(&h_ang), "type T = Vec<>;");
    type_str(&mut h_ang, "u", 20);
    type_str(&mut h_ang, "f🦀da>", 30); // inside `<🦀>` -> `Option`
    assert_eq!(active_text(&h_ang), "type T = Vec<Option>;");

    // 4. `is` / `as` (sentences, multi-line, !/?, quotes, UTF-8)
    let mut h_sent = setup_host_with_text(
        Uri::mem("test/obj_sent.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "First sentence! \"Second?\" Third\nline 🦀. Last.",
    );
    type_str(&mut h_sent, "das", 10);
    assert_eq!(active_text(&h_sent), "\"Second?\" Third\nline 🦀. Last.");
    type_str(&mut h_sent, "dis", 20);
    assert_eq!(active_text(&h_sent), " Third\nline 🦀. Last.");
    type_str(&mut h_sent, "jfLdas", 30); // last sentence with no trailing ws deletes leading space too
    assert_eq!(active_text(&h_sent), " Third\nline 🦀.");
    type_str(&mut h_sent, "gg0cisREPLACED\x1b", 40);
    assert_eq!(active_text(&h_sent), " REPLACED");

    // 5. `ip` / `ap` (paragraphs, linewise operators, Visual, UTF-8)
    let mut h_para = setup_host_with_text(
        Uri::mem("test/obj_para.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "p1_a\np1_b 🦀\n\np2_a\n\np3_a",
    );
    type_str(&mut h_para, "dip", 10);
    assert_eq!(active_text(&h_para), "\np2_a\n\np3_a");
    type_str(&mut h_para, "u", 20);
    type_str(&mut h_para, "dap", 30);
    assert_eq!(active_text(&h_para), "p2_a\n\np3_a");
    type_str(&mut h_para, "Gdap", 40); // last paragraph without trailing blank line deletes preceding blank line
    assert_eq!(active_text(&h_para), "p2_a");

    let mut h_para_vis = setup_host_with_text(
        Uri::mem("test/obj_para_vis.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "aa\nbb\n\ncc",
    );
    type_str(&mut h_para_vis, "vipd", 10);
    assert_eq!(active_text(&h_para_vis), "\ncc");

    // 6. `it` / `at` (balanced HTML/XML tags, nested, attributes, self-closing, UTF-8)
    let mut h_tag = setup_host_with_text(
        Uri::mem("test/obj_tag.html").unwrap_or_else(|e| panic!("uri: {e}")),
        "<div class=\"a>b\"><p>hi <br/>🦀</p></div>",
    );
    type_str(&mut h_tag, "fhdit", 10);
    assert_eq!(active_text(&h_tag), "<div class=\"a>b\"><p></p></div>");
    type_str(&mut h_tag, "u", 20);
    type_str(&mut h_tag, "fhd2it", 30);
    assert_eq!(active_text(&h_tag), "<div class=\"a>b\"></div>");
    type_str(&mut h_tag, "u", 40);
    type_str(&mut h_tag, "fhdat", 50);
    assert_eq!(active_text(&h_tag), "<div class=\"a>b\"></div>");
    type_str(&mut h_tag, "vatd", 60);
    assert_eq!(active_text(&h_tag), "");
}

#[test]
fn quickfix_grep_fallback_navigation_copen_cexpr_and_system_search() {
    let uri_a = Uri::mem("test/alpha.rs").unwrap_or_else(|e| panic!("uri_a: {e}"));
    let uri_b = Uri::mem("test/beta.rs").unwrap_or_else(|e| panic!("uri_b: {e}"));
    let mut host = setup_host_with_text(uri_a.clone(), "let alpha = 1;\nlet needle_one = 2;\n");
    let (buf_b, _) = host
        .open_buffer(uri_b.clone(), "fn beta() {}\n// 🦀 needle_two here\nlet needle_three = 3;\n", None, None, 5)
        .unwrap_or_else(|e| panic!("open_buffer b: {e}"));

    // Open-buffer fallback `:grep needle_` scans across open buffers
    type_str(&mut host, ":grep needle_\n", 10);
    assert!(host.drain_system_requests().is_empty());

    // `:clist` summarizes matches
    type_str(&mut host, ":cl\n", 20);
    let cl_msg = host.status_message().unwrap_or("");
    assert!(cl_msg.contains("needle_one") && cl_msg.contains("needle_two"));

    // `:copen` opens OverlayKind::Picker
    type_str(&mut host, ":copen\n", 30);
    let overlay = host.active_overlay().unwrap_or_else(|| panic!("qf overlay"));
    assert_eq!(overlay.kind, OverlayKind::Picker);
    assert_eq!(overlay.items.len(), 3);
    assert_eq!(overlay.selected_index, 0);

    // Move down to item 1 (`needle_two` in beta.rs) and press Enter to jump
    feed_keys(&mut host, &[chord_key(KeyCode::Down), chord_key(KeyCode::Enter)], 40);
    assert!(host.active_overlay().is_none());
    let active_view = host.workspace().active_view().unwrap_or_else(|| panic!("active view"));
    assert_eq!(active_view.buffer_id, buf_b);
    let cursor_line = host
        .workspace()
        .buffer(buf_b)
        .map(|b| b.rope().byte_to_line(active_view.selections().primary().head))
        .unwrap_or(99);
    assert_eq!(cursor_line, 1);

    // `:cn` advances to item 2 (`needle_three`), `:cp` returns to item 1, `:cc 1` jumps to item 0 (`alpha.rs`)
    type_str(&mut host, ":cn\n", 50);
    assert_eq!(
        host.workspace()
            .buffer(buf_b)
            .map(|b| b.rope().byte_to_line(active_sel(&host).head)),
        Some(2)
    );
    type_str(&mut host, ":cp\n", 60);
    assert_eq!(
        host.workspace()
            .buffer(buf_b)
            .map(|b| b.rope().byte_to_line(active_sel(&host).head)),
        Some(1)
    );
    type_str(&mut host, ":cc 1\n", 70);
    assert_eq!(
        host.workspace().active_view().map(|v| v.buffer_id),
        host.workspace().buffer_id_for_uri(&uri_a)
    );

    // `:copen` then `:cclose` closes overlay
    type_str(&mut host, ":copen\n", 80);
    assert!(host.active_overlay().is_some());
    feed_keys(&mut host, &[chord_key(KeyCode::Escape)], 90);
    assert!(host.active_overlay().is_none());
    type_str(&mut host, ":copen\n", 95);
    assert!(host.active_overlay().is_some());
    type_str(&mut host, ":cclose\n", 100);
    assert!(host.active_overlay().is_none());

    // `:cexpr` from buffer Diagnostic decorations
    let diag_tx = Transaction::builder(buf_b)
        .origin(EditOrigin::Lsp)
        .record_undo(false)
        .add_decoration(Decoration {
            id: DecorationId(9001),
            namespace: "lsp.diagnostics".to_owned(),
            kind: DecorationKind::Diagnostic,
            start_byte: 13,
            end_byte: 20,
            start_bias: MappingBias::Left,
            end_bias: MappingBias::Right,
            label: Some("unused symbol".to_owned()),
            style_token: Some("warning".to_owned()),
        })
        .build();
    host.apply_transaction(diag_tx, 110)
        .unwrap_or_else(|e| panic!("diag tx: {e}"));
    type_str(&mut host, ":cexpr\n", 120);
    type_str(&mut host, ":cc 1\n", 130);
    assert_eq!(host.workspace().active_view().map(|v| v.buffer_id), Some(buf_b));

    // `:cexpr <path:line:col: msg>` parses explicit entries
    type_str(&mut host, ":cexpr mem://test/alpha.rs:2:5: manual error\n", 132);
    type_str(&mut host, ":cc 1\n", 135);
    assert_eq!(
        host.workspace().active_view().map(|v| v.buffer_id),
        host.workspace().buffer_id_for_uri(&uri_a)
    );

    // When `workspace_root` is configured, `:grep` emits `SystemRequest::Search` and `<Enter>` on unopened hit triggers `SystemRequest::Read`
    let root_uri = Uri::file("/tmp/qf_ws").unwrap_or_else(|e| panic!("root_uri: {e}"));
    let mut cfg = ConfigFile::default();
    cfg.plugin_settings.insert(
        "mode_vim".to_owned(),
        serde_json::json!({ "workspace_root": root_uri.as_str() }),
    );
    host.apply_config(cfg, 140)
        .unwrap_or_else(|e| panic!("apply_config: {e}"));

    type_str(&mut host, ":grep target_fn\n", 150);
    let reqs = host.drain_system_requests();
    let search_req_id = reqs
        .iter()
        .find_map(|env| match &env.request {
            SystemRequest::Search { query, root, .. } if query == "target_fn" && root.as_ref() == Some(&root_uri) => {
                Some(env.id.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected SystemRequest::Search, got {reqs:?}"));

    let remote_uri = Uri::file("/tmp/qf_ws/src/remote.rs").unwrap_or_else(|e| panic!("remote_uri: {e}"));
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(search_req_id.clone()),
            SystemResponse::SearchMatch(SearchMatch {
                uri: remote_uri.clone(),
                line_number: 2,
                column: 4,
                byte_offset: 15,
                line_text: "    target_fn();".to_owned(),
                submatches: vec![SearchSubmatch { start: 4, end: 13 }],
            }),
        ),
        160,
    )
    .unwrap_or_else(|e| panic!("search match: {e}"));
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(search_req_id),
            SystemResponse::SearchDone {
                total_matches: 1,
                truncated: false,
            },
        ),
        170,
    )
    .unwrap_or_else(|e| panic!("search done: {e}"));

    type_str(&mut host, ":copen\n", 180);
    assert_eq!(host.active_overlay().map(|o| o.items.len()), Some(1));
    feed_keys(&mut host, &[chord_key(KeyCode::Enter)], 190);
    let read_reqs = host.drain_system_requests();
    let read_id = read_reqs
        .iter()
        .find_map(|env| match &env.request {
            SystemRequest::Read { uri } if uri == &remote_uri => Some(env.id.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected SystemRequest::Read for {remote_uri}"));

    let remote_rev = BaseRevision::new(29, "h");
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_id),
            SystemResponse::Read {
                uri: remote_uri.clone(),
                content: "fn top() {}\n    target_fn();\n".to_owned(),
                base_revision: remote_rev.clone(),
                metadata: FileMetadata {
                    uri: remote_uri.clone(),
                    byte_len: 29,
                    modified_unix_ms: None,
                    base_revision: Some(remote_rev),
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        200,
    )
    .unwrap_or_else(|e| panic!("read response: {e}"));

    let active_after = host.workspace().active_view().unwrap_or_else(|| panic!("active after"));
    assert_eq!(
        host.workspace().buffer(active_after.buffer_id).map(Buffer::uri),
        Some(&remote_uri)
    );
    assert_eq!(
        host.workspace()
            .buffer(active_after.buffer_id)
            .map(|b| b.rope().byte_to_line(active_after.selections().primary().head)),
        Some(1)
    );
}

#[test]
fn replace_char_and_replace_mode_utf8_backspace_esc_and_count() {
    assert_eq!(VimMode::Replace.as_str(), "replace");

    // 1. `r{char}` replaces [count] chars on current line, handles UTF-8, aborts on Esc, fails if too short
    let uri = Uri::mem("test/replace_char.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "ab🦀de\nhi");
    type_str(&mut host, "rX", 10);
    assert_eq!(active_text(&host), "Xb🦀de\nhi");
    assert_eq!(active_sel(&host).head, 0);

    // `3r🎉` starting at `'b'` replaces `'b'`, `'🦀'`, `'d'` -> `"X🎉🎉🎉e"`
    type_str(&mut host, "l3r🎉", 20);
    assert_eq!(active_text(&host), "X🎉🎉🎉e\nhi");
    // Cursor lands on the 3rd `'🎉'` (`1 + 2 * 4 = 9`)
    assert_eq!(active_sel(&host).head, 9);

    // `r<Esc>` aborts cleanly
    type_str(&mut host, "r\x1b", 40);
    assert_eq!(active_text(&host), "X🎉🎉🎉e\nhi");

    // Line shorter than count fails cleanly
    type_str(&mut host, "j03rz", 50);
    assert_eq!(active_text(&host), "X🎉🎉🎉e\nhi");

    // 2. `R` Replace mode: overtypes UTF-8, appends past EOL, restores on Backspace, Esc clamps
    let uri2 = Uri::mem("test/replace_mode.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host2 = setup_host_with_text(uri2, "a🦀b\nend");
    type_str(&mut host2, "R", 10);
    assert_eq!(host2.active_mode(), "replace");

    type_str(&mut host2, "XYZW", 20);
    assert_eq!(active_text(&host2), "XYZW\nend");

    // Backspace deletes appended 'W', then restores 'b', '🦀', 'a'
    feed_keys(
        &mut host2,
        &[
            chord_key(KeyCode::Backspace),
            chord_key(KeyCode::Backspace),
            chord_key(KeyCode::Backspace),
            chord_key(KeyCode::Backspace),
        ],
        60,
    );
    assert_eq!(active_text(&host2), "a🦀b\nend");
    assert_eq!(active_sel(&host2).head, 0);

    // Overtype with multi-byte UTF-8 and exit via Esc
    type_str(&mut host2, "🎉\x1b", 100);
    assert_eq!(host2.active_mode(), "normal");
    assert_eq!(active_text(&host2), "🎉🦀b\nend");
    assert_eq!(active_sel(&host2).head, 0);

    // `[count]R` repeats replacement text on Esc
    type_str(&mut host2, "j02R!\x1b", 130);
    assert_eq!(active_text(&host2), "🎉🦀b\n!!d");
}

#[test]
fn shorthand_operators_d_c_y_s_big_s_with_counts_and_registers() {
    let uri = Uri::mem("test/shorthands.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "alpha beta\ngamma\ndelta\nepsilon\n");

    // `"aY` yanks current line linewise (`yy`)
    type_str(&mut host, "\"aY", 10);
    assert_eq!(active_text(&host), "alpha beta\ngamma\ndelta\nepsilon\n");

    // `"bD` deletes to EOL (`d$`) into `"b`
    type_str(&mut host, "ll\"bD", 20);
    assert_eq!(active_text(&host), "al\ngamma\ndelta\nepsilon\n");

    // `2C` changes from cursor to end of 2nd line (`c2$`)
    type_str(&mut host, "j0ll2CX\x1b", 30);
    assert_eq!(active_text(&host), "al\ngaX\nepsilon\n");

    // `2s` substitutes 2 chars (`cl`), `"cs` stores deleted chars in `"c`
    type_str(&mut host, "j0\"c2sZZ\x1b", 50);
    assert_eq!(active_text(&host), "al\ngaX\nZZsilon\n");

    // `S` substitutes whole line (`cc`)
    type_str(&mut host, "oextra\x1b0Snew\x1b", 70);
    assert_eq!(active_text(&host), "al\ngaX\nZZsilon\nnew\n");

    // Verify `"a`, `"b`, `"c` registers and linewise put from `Y`
    type_str(&mut host, "\"ap", 90);
    assert_eq!(active_text(&host), "al\ngaX\nZZsilon\nnew\nalpha beta\n");

    // `C` and `s` on an empty line still enter Insert mode
    let uri_empty = Uri::mem("test/empty_shorthand.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host_empty = setup_host_with_text(uri_empty, "\n");
    type_str(&mut host_empty, "Cok\x1b", 10);
    assert_eq!(active_text(&host_empty), "ok\n");
    type_str(&mut host_empty, "o\x1bshi\x1b", 30);
    assert_eq!(active_text(&host_empty), "ok\nhi\n");
}

#[test]
fn line_join_j_and_gj_with_counts_whitespace_and_visual() {
    let uri = Uri::mem("test/join.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "one\n   two\n   three\nfour\n  five\n   ");

    // `J` joins 2 lines with single space, trimming leading whitespace on joined line
    type_str(&mut host, "J", 10);
    assert_eq!(active_text(&host), "one two\n   three\nfour\n  five\n   ");
    assert_eq!(active_sel(&host).head, 3); // on the inserted space

    // `gJ` raw joins without adding or trimming whitespace
    type_str(&mut host, "j0gJ", 20);
    assert_eq!(active_text(&host), "one two\n   threefour\n  five\n   ");

    // `3J` joins 3 lines
    type_str(&mut host, "gg3J", 30);
    assert_eq!(active_text(&host), "one two threefour five\n   ");

    // Visual-line `J` joins selected lines
    let uri2 = Uri::mem("test/join_vis.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host2 = setup_host_with_text(uri2, "a\n  b\n  c\nd");
    type_str(&mut host2, "VjjJ", 10);
    assert_eq!(active_text(&host2), "a b c\nd");
    assert_eq!(host2.active_mode(), "normal");
}

#[test]
fn case_operators_tilde_gu_g_big_u_g_tilde_and_visual() {
    assert_eq!(Operator::Lowercase.as_str(), "gu");
    assert_eq!(Operator::Uppercase.as_str(), "gU");
    assert_eq!(Operator::ToggleCase.as_str(), "g~");

    let uri = Uri::mem("test/case.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "Hello É🦀\nfoo bar\nBAZ QUX");

    // Yank first so we verify case operators do not touch unnamed register
    type_str(&mut host, "yy", 5);

    // `3~` toggles first 3 chars -> "hELlo É🦀"
    type_str(&mut host, "3~", 10);
    assert!(active_text(&host).starts_with("hELlo É🦀"));
    assert_eq!(active_sel(&host).head, 3);

    // `gu$` lowercases to EOL including Unicode `É` -> `é`
    type_str(&mut host, "0gu$", 20);
    assert!(active_text(&host).starts_with("hello é🦀"));

    // `gUiw` uppercases inner word, `gUU` uppercases whole line
    type_str(&mut host, "j0gUiw", 30);
    assert_eq!(active_text(&host), "hello é🦀\nFOO bar\nBAZ QUX");
    type_str(&mut host, "gUU", 40);
    assert_eq!(active_text(&host), "hello é🦀\nFOO BAR\nBAZ QUX");

    // `g~~` toggles whole line, `guu` lowercases whole line
    type_str(&mut host, "j0g~~", 50);
    assert_eq!(active_text(&host), "hello é🦀\nFOO BAR\nbaz qux");
    type_str(&mut host, "kguu", 60);
    assert_eq!(active_text(&host), "hello é🦀\nfoo bar\nbaz qux");

    // Visual `U`, `u`, `~`
    type_str(&mut host, "0vllU", 70);
    assert_eq!(active_text(&host), "hello é🦀\nFOO bar\nbaz qux");
    type_str(&mut host, "0vllu", 80);
    assert_eq!(active_text(&host), "hello é🦀\nfoo bar\nbaz qux");
    type_str(&mut host, "0vll~", 90);
    assert_eq!(active_text(&host), "hello é🦀\nFOO bar\nbaz qux");
}

#[test]
fn indent_outdent_and_autoindent_operators_with_settings_and_visual() {
    assert_eq!(Operator::Indent.as_str(), ">");
    assert_eq!(Operator::Outdent.as_str(), "<");
    assert_eq!(Operator::AutoIndent.as_str(), "=");

    let uri = Uri::mem("test/indent.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let code = "fn main() {\nlet x = \"{\";\n// {\nif true {\nprintln!(\"hi\");\n}\n}\n";
    let mut host = setup_host_with_text(uri, code);

    // `gg=G` autoindents whole file with default shiftwidth=4, expandtab=true
    type_str(&mut host, "gg=G", 10);
    assert_eq!(
        active_text(&host),
        "fn main() {\n    let x = \"{\";\n    // {\n    if true {\n        println!(\"hi\");\n    }\n}\n"
    );

    // `>>` and `<<` on line 1
    type_str(&mut host, "j>>", 20);
    assert!(active_text(&host).contains("\n        let x = \"{\";\n"));
    type_str(&mut host, "<<", 30);
    assert!(active_text(&host).contains("\n    let x = \"{\";\n"));

    // Visual `>` and `<`
    type_str(&mut host, "Vj>", 40);
    assert!(active_text(&host).contains("\n        let x = \"{\";\n        // {\n"));
    type_str(&mut host, "Vj<", 50);
    assert!(active_text(&host).contains("\n    let x = \"{\";\n    // {\n"));

    // Respect `shiftwidth = 2`, `tabstop = 2`, `expandtab = false` via config
    let mut cfg = slimvim_protocol::ConfigFile::default();
    cfg.plugin_settings.insert(
        "mode_vim".to_owned(),
        serde_json::json!({
            "shiftwidth": 2,
            "tabstop": 2,
            "expandtab": false
        }),
    );
    host.apply_config(cfg, 60)
        .unwrap_or_else(|e| panic!("apply_config: {e}"));

    type_str(&mut host, "gg=G", 70);
    assert_eq!(
        active_text(&host),
        "fn main() {\n\tlet x = \"{\";\n\t// {\n\tif true {\n\t\tprintln!(\"hi\");\n\t}\n}\n"
    );
}

#[test]
fn loclist_lgrep_lopen_navigation_and_per_view_isolation() {
    let uri_a = Uri::mem("test/loc_a.txt").unwrap_or_else(|e| panic!("uri_a: {e}"));
    let uri_b = Uri::mem("test/loc_b.txt").unwrap_or_else(|e| panic!("uri_b: {e}"));
    let mut host = setup_host_with_text(uri_a, "one foo\ntwo bar\nthree foo\n");
    let v1 = host.workspace().active_view_id().unwrap_or_else(|| panic!("v1"));

    // Split and open second buffer in v2
    type_str(&mut host, ":vsp\n", 10);
    let v2 = host.workspace().active_view_id().unwrap_or_else(|| panic!("v2"));
    assert_ne!(v1, v2);
    host.open_buffer(uri_b, "alpha baz\nbeta baz\n", None, None, 20)
        .unwrap_or_else(|e| panic!("open_buffer b: {e}"));

    // `:lgrep baz` populates v2's loclist
    type_str(&mut host, ":lgrep baz\n", 30);
    type_str(&mut host, ":lopen\n", 40);
    assert_eq!(host.active_overlay().map(|o| o.items.len()), Some(2));
    type_str(&mut host, "", 45);
    feed_keys(&mut host, &[chord_key(KeyCode::Escape)], 50);

    // `:ln`, `:lp`, `:ll 2`, `:llist` on v2
    type_str(&mut host, ":ln\n", 60);
    assert_eq!(
        host.workspace().active_view().and_then(|v| {
            host.workspace()
                .buffer(v.buffer_id)
                .map(|b| b.rope().byte_to_line(v.selections().primary().head))
        }),
        Some(1)
    );
    type_str(&mut host, ":lp\n", 70);
    assert_eq!(
        host.workspace().active_view().and_then(|v| {
            host.workspace()
                .buffer(v.buffer_id)
                .map(|b| b.rope().byte_to_line(v.selections().primary().head))
        }),
        Some(0)
    );
    type_str(&mut host, ":ll 2\n", 80);
    assert_eq!(
        host.workspace().active_view().and_then(|v| {
            host.workspace()
                .buffer(v.buffer_id)
                .map(|b| b.rope().byte_to_line(v.selections().primary().head))
        }),
        Some(1)
    );
    type_str(&mut host, ":llist\n", 90);
    assert!(host.status_message().unwrap_or("").contains("baz"));

    // Switch to v1 and run `:lgrep foo`; verify v1 has its own loclist and v2's is untouched
    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('h')], 100);
    assert_eq!(host.workspace().active_view_id(), Some(v1));
    type_str(&mut host, ":lgrep foo\n", 110);
    type_str(&mut host, ":llist\n", 120);
    assert!(host.status_message().unwrap_or("").contains("foo"));
    type_str(&mut host, ":lopen\n", 125);
    assert!(host.active_overlay().is_some());
    type_str(&mut host, ":lclose\n", 130);
    assert!(host.active_overlay().is_none());

    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('l')], 140);
    assert_eq!(host.workspace().active_view_id(), Some(v2));
    type_str(&mut host, ":llist\n", 150);
    assert!(host.status_message().unwrap_or("").contains("baz"));
}

#[test]
fn diff_mode_decorations_virtual_lines_navigation_and_do_dp() {
    let uri_left = Uri::mem("test/left.txt").unwrap_or_else(|e| panic!("uri_left: {e}"));
    let uri_right = Uri::mem("test/right.txt").unwrap_or_else(|e| panic!("uri_right: {e}"));

    let left_text = "keep1\nold_line\nkeep2\nkeep3\nextra_left\nkeep4\n";
    let right_text = "keep1\nnew_line\nkeep2\nadded_a\nadded_b\nkeep3\nkeep4\n";

    let mut host = setup_host_with_text(uri_left, left_text);
    let v_left = host.workspace().active_view_id().unwrap_or_else(|| panic!("v_left"));
    let buf_left = host
        .workspace()
        .view(v_left)
        .map(|v| v.buffer_id)
        .unwrap_or_else(|| panic!("buf_left"));

    type_str(&mut host, ":vsp\n", 10);
    let v_right = host.workspace().active_view_id().unwrap_or_else(|| panic!("v_right"));
    let (buf_right, _) = host
        .open_buffer(uri_right, right_text, None, None, 20)
        .unwrap_or_else(|e| panic!("open right: {e}"));

    // Enable diff mode on both splits
    type_str(&mut host, ":diffthis\n", 30);
    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('h')], 40);
    assert_eq!(host.workspace().active_view_id(), Some(v_left));
    type_str(&mut host, ":diffthis\n", 50);

    // Verify Decorations (`diff_add`, `diff_change`, `diff_delete`) and VirtualLine alignment fillers
    let left_decs = host
        .workspace()
        .buffer(buf_left)
        .map(|b| b.decorations().to_vec())
        .unwrap_or_default();
    let right_decs = host
        .workspace()
        .buffer(buf_right)
        .map(|b| b.decorations().to_vec())
        .unwrap_or_default();

    assert!(
        left_decs.iter().any(|d| d.style_token.as_deref() == Some("diff_change")),
        "expected diff_change on left buffer: {left_decs:?}"
    );
    assert!(
        left_decs.iter().any(|d| d.style_token.as_deref() == Some("diff_add")),
        "expected diff_add on left buffer (`extra_left`): {left_decs:?}"
    );
    assert!(
        left_decs.iter().any(|d| d.style_token.as_deref() == Some("diff_delete")),
        "expected diff_delete marker on left buffer for `added_a`/`added_b`: {left_decs:?}"
    );
    assert!(
        right_decs.iter().any(|d| d.style_token.as_deref() == Some("diff_change")),
        "expected diff_change on right buffer: {right_decs:?}"
    );
    assert!(
        right_decs.iter().any(|d| d.style_token.as_deref() == Some("diff_add")),
        "expected diff_add on right buffer: {right_decs:?}"
    );
    assert!(
        right_decs.iter().any(|d| d.style_token.as_deref() == Some("diff_delete")),
        "expected diff_delete marker on right buffer for `extra_left`: {right_decs:?}"
    );

    let left_vlines = host
        .workspace()
        .view(v_left)
        .map(|v| v.virtual_lines().to_vec())
        .unwrap_or_default();
    let right_vlines = host
        .workspace()
        .view(v_right)
        .map(|v| v.virtual_lines().to_vec())
        .unwrap_or_default();
    assert_eq!(left_vlines.len(), 2, "left needs 2 filler lines for added_a/added_b");
    assert_eq!(right_vlines.len(), 1, "right needs 1 filler line for extra_left");

    // `]c` jumps from line 0 to hunk 1 (line 1: `old_line`)
    type_str(&mut host, "gg]c", 60);
    let line_after_1 = host
        .workspace()
        .buffer(buf_left)
        .map(|b| b.rope().byte_to_line(active_sel(&host).head));
    assert_eq!(line_after_1, Some(1));

    // `do` (`:diffget`) pulls `new_line` from right into left
    type_str(&mut host, "do", 70);
    assert!(active_text(&host).contains("new_line"));
    assert!(!active_text(&host).contains("old_line"));

    // `]c` jumps to hunk 2 (deletion anchor at line 3), then `]c` to hunk 3 (line 4: `extra_left`), then `dp` pushes `extra_left` to right
    type_str(&mut host, "]c", 75);
    assert_eq!(
        host.workspace()
            .buffer(buf_left)
            .map(|b| b.rope().byte_to_line(active_sel(&host).head)),
        Some(3)
    );
    type_str(&mut host, "]c", 80);
    let line_at_extra = host
        .workspace()
        .buffer(buf_left)
        .map(|b| b.rope().byte_to_line(active_sel(&host).head));
    assert_eq!(line_at_extra, Some(4));
    type_str(&mut host, "dp", 90);
    let right_after_dp = host
        .workspace()
        .buffer(buf_right)
        .map(Buffer::text)
        .unwrap_or_default();
    assert!(right_after_dp.contains("extra_left"));

    // `[c` jumps backward to previous hunk
    type_str(&mut host, "G[c", 100);
    let line_prev = host
        .workspace()
        .buffer(buf_left)
        .map(|b| b.rope().byte_to_line(active_sel(&host).head));
    assert!(line_prev.is_some_and(|l| l < 5));

    // `:diffoff!` clears all diff decorations and virtual lines across both views
    type_str(&mut host, ":diffoff!\n", 110);
    assert!(
        host.workspace()
            .buffer(buf_left)
            .is_some_and(|b| b.decorations().is_empty())
    );
    assert!(
        host.workspace()
            .buffer(buf_right)
            .is_some_and(|b| b.decorations().is_empty())
    );
    assert!(
        host.workspace()
            .view(v_left)
            .is_some_and(|v| v.virtual_lines().is_empty())
    );
    assert!(
        host.workspace()
            .view(v_right)
            .is_some_and(|v| v.virtual_lines().is_empty())
    );
}

#[test]
fn diffsplit_opens_path_and_diffoff_clears_state() {
    let uri_a = Uri::file("/tmp/diff_test/a.txt").unwrap_or_else(|e| panic!("uri_a: {e}"));
    let uri_b = Uri::file("/tmp/diff_test/b.txt").unwrap_or_else(|e| panic!("uri_b: {e}"));
    let mut host = setup_host_with_text(uri_a, "line one\nline two\n");
    let v_a = host.workspace().active_view_id().unwrap_or_else(|| panic!("v_a"));

    // `:diffsplit b.txt` emits SystemRequest::Read for sibling file
    type_str(&mut host, ":diffsplit b.txt\n", 10);
    let reqs = host.drain_system_requests();
    let read_id = reqs
        .iter()
        .find_map(|env| match &env.request {
            SystemRequest::Read { uri } if uri == &uri_b => Some(env.id.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected SystemRequest::Read for {uri_b}"));

    let rev_b = BaseRevision::new(18, "hb");
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_id),
            SystemResponse::Read {
                uri: uri_b.clone(),
                content: "line one\nline TWO\n".to_owned(),
                base_revision: rev_b.clone(),
                metadata: FileMetadata {
                    uri: uri_b,
                    byte_len: 18,
                    modified_unix_ms: None,
                    base_revision: Some(rev_b),
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        20,
    )
    .unwrap_or_else(|e| panic!("read resp: {e}"));

    let v_b = host.workspace().active_view_id().unwrap_or_else(|| panic!("v_b"));
    assert_ne!(v_a, v_b);
    let buf_b = host
        .workspace()
        .view(v_b)
        .map(|v| v.buffer_id)
        .unwrap_or_else(|| panic!("buf_b"));
    assert!(
        host.workspace()
            .buffer(buf_b)
            .is_some_and(|b| b.decorations().iter().any(|d| d.style_token.as_deref() == Some("diff_change")))
    );

    // `:diffoff` disables diff mode on active view and clears stale diff decorations
    type_str(&mut host, ":diffoff\n", 30);
    assert!(
        host.workspace()
            .buffer(buf_b)
            .is_some_and(|b| b.decorations().is_empty())
    );
}

#[test]
fn spellcheck_decorations_navigation_zg_zw_and_z_equals_suggestions() {
    let uri = Uri::mem("test/spell.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(
        uri,
        "hello helo customword world teh wrld myBadWrod\n",
    );
    let buf_id = host
        .workspace()
        .active_view()
        .map(|v| v.buffer_id)
        .unwrap_or_else(|| panic!("buf_id"));

    // Configure `plugin_settings.mode_vim.spell_words` so `customword` is accepted
    let mut cfg = ConfigFile::default();
    cfg.plugin_settings.insert(
        "mode_vim".to_owned(),
        serde_json::json!({ "spell_words": ["customword"] }),
    );
    host.apply_config(cfg, 10)
        .unwrap_or_else(|e| panic!("apply_config: {e}"));

    // `:set spell` flags `helo`, `teh`, `wrld`, `Wrod` (not `hello`, `customword`, `world`, `my`, `Bad`)
    type_str(&mut host, ":set spell\n", 20);
    let bad_words = |host: &HostBootstrap| -> Vec<String> {
        let buf = host.workspace().buffer(buf_id).unwrap_or_else(|| panic!("buf"));
        let text = buf.text();
        let mut out: Vec<(usize, String)> = buf
            .decorations()
            .iter()
            .filter(|d| d.namespace == "mode_vim.spell")
            .filter_map(|d| text.get(d.start_byte..d.end_byte).map(|s| (d.start_byte, s.to_owned())))
            .collect();
        out.sort_by_key(|(start, _)| *start);
        out.into_iter().map(|(_, w)| w).collect()
    };
    assert_eq!(bad_words(&host), vec!["helo", "teh", "wrld", "Wrod"]);
    assert!(
        host.workspace()
            .buffer(buf_id)
            .is_some_and(|b| b.decorations().iter().all(|d| {
                d.style_token.as_deref() == Some("diagnostic.warning")
                    || d.style_token.as_deref() == Some("spell.bad")
            }))
    );

    // `]s` jumps to `helo` (byte 6), next `]s` to `teh`, `[s` back to `helo`
    type_str(&mut host, "]s", 30);
    assert_eq!(active_sel(&host).head, 6);
    type_str(&mut host, "]s", 40);
    assert_eq!(active_sel(&host).head, "hello helo customword world ".len());
    type_str(&mut host, "[s", 50);
    assert_eq!(active_sel(&host).head, 6);

    // `z=` opens suggestion OverlaySpec ranked by edit distance; `<Enter>` replaces `helo` -> `hello`
    type_str(&mut host, "z=", 60);
    let overlay = host.active_overlay().unwrap_or_else(|| panic!("spell overlay"));
    assert_eq!(overlay.kind, OverlayKind::Picker);
    assert!(
        overlay
            .items
            .first()
            .is_some_and(|item| item.detail.as_deref().is_some_and(|d| d.contains("dist 1"))),
        "unexpected top suggestion: {:?}",
        overlay.items
    );
    let hello_idx = overlay
        .items
        .iter()
        .position(|i| i.label == "hello")
        .unwrap_or_else(|| panic!("expected 'hello' in suggestions: {:?}", overlay.items));
    for _ in 0..hello_idx {
        feed_keys(&mut host, &[chord_key(KeyCode::Down)], 65);
    }
    feed_keys(&mut host, &[chord_key(KeyCode::Enter)], 70);
    assert!(host.active_overlay().is_none());
    assert_eq!(active_text(&host), "hello hello customword world teh wrld myBadWrod\n");
    assert_eq!(bad_words(&host), vec!["teh", "wrld", "Wrod"]);

    // `zg` marks `teh` as good
    type_str(&mut host, "]szg", 80);
    assert_eq!(bad_words(&host), vec!["wrld", "Wrod"]);

    // `zw` marks `world` as bad
    type_str(&mut host, "gg3wzw", 90);
    assert_eq!(bad_words(&host), vec!["world", "wrld", "Wrod"]);

    // `:set nospell` clears all spell decorations
    type_str(&mut host, ":set nospell\n", 100);
    assert!(bad_words(&host).is_empty());
}

#[test]
fn increment_decrement_dec_signed_hex_bin_normal_and_visual() {
    let uri = Uri::mem("test/numbers.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "x = 9\ny = -5\nh = 0x09\nb = 0b0010\nH = 0X0F\n");

    // Normal `<C-a>` seeks forward on line 0 (`9` -> `10`), `5<C-x>` (`10` -> `5`)
    feed_keys(&mut host, &[chord_ctrl('a')], 10);
    assert!(active_text(&host).starts_with("x = 10\n"));
    type_str(&mut host, "5", 20);
    feed_keys(&mut host, &[chord_ctrl('x')], 30);
    assert!(active_text(&host).starts_with("x = 5\n"));

    // Signed decimal on line 1: `-5` + 7 -> `2`, `4<C-x>` -> `-2`
    type_str(&mut host, "j07", 40);
    feed_keys(&mut host, &[chord_ctrl('a')], 50);
    assert!(active_text(&host).contains("y = 2\n"));
    type_str(&mut host, "4", 60);
    feed_keys(&mut host, &[chord_ctrl('x')], 70);
    assert!(active_text(&host).contains("y = -2\n"));

    // Hex lowercase zero-padded on line 2: `0x09` -> `0x0a` -> `0x09`
    type_str(&mut host, "j0", 80);
    feed_keys(&mut host, &[chord_ctrl('a')], 90);
    assert!(active_text(&host).contains("h = 0x0a\n"));
    feed_keys(&mut host, &[chord_ctrl('x')], 100);
    assert!(active_text(&host).contains("h = 0x09\n"));

    // Binary zero-padded on line 3: `0b0010` -> `0b0011`
    type_str(&mut host, "j0", 110);
    feed_keys(&mut host, &[chord_ctrl('a')], 120);
    assert!(active_text(&host).contains("b = 0b0011\n"));

    // Hex uppercase on line 4: `0X0F` -> `0X10`
    type_str(&mut host, "j0", 130);
    feed_keys(&mut host, &[chord_ctrl('a')], 140);
    assert!(active_text(&host).contains("H = 0X10\n"));

    // Visual-line `<C-a>` across lines
    let uri2 = Uri::mem("test/num_vis.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host2 = setup_host_with_text(uri2, "a 1\nb 2\nc 3");
    type_str(&mut host2, "Vj2", 10);
    feed_keys(&mut host2, &[chord_ctrl('a')], 20);
    assert_eq!(active_text(&host2), "a 3\nb 4\nc 3");
    assert_eq!(host2.active_mode(), "normal");
}

#[test]
fn dot_repeat_across_insert_replace_operators_char_edits_and_count_overrides() {
    // 1. Insert session repeat and count override (`A` appends at EOL, `2.` repeats twice)
    let uri = Uri::mem("test/dot_insert.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "one\ntwo\nthree");
    type_str(&mut host, "A;\x1b", 10);
    assert_eq!(active_text(&host), "one;\ntwo\nthree");
    type_str(&mut host, "j0", 30);
    type_str(&mut host, ".", 40);
    assert_eq!(active_text(&host), "one;\ntwo;\nthree");
    type_str(&mut host, "j02.", 50);
    assert_eq!(active_text(&host), "one;\ntwo;\nthree;;");

    // 2. Operator + textobj (`ciw`) repeat, unaffected by non-mutating `yy` or `u`
    let uri2 = Uri::mem("test/dot_op.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host2 = setup_host_with_text(uri2, "foo bar baz");
    type_str(&mut host2, "ciwX\x1b", 10);
    assert_eq!(active_text(&host2), "X bar baz");
    type_str(&mut host2, "yyw.", 30);
    assert_eq!(active_text(&host2), "X X baz");

    // 3. `x`, `r`, `p`, `J`, `<C-a>`, `>>`, `R` repeat with count overrides
    let uri3 = Uri::mem("test/dot_misc.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host3 = setup_host_with_text(uri3, "abcdef\n123456\nval 1\nval 10");

    // `x` then `2.`
    type_str(&mut host3, "x", 10);
    assert_eq!(active_text(&host3), "bcdef\n123456\nval 1\nval 10");
    type_str(&mut host3, "2.", 20);
    assert_eq!(active_text(&host3), "def\n123456\nval 1\nval 10");

    // `ra` then `2.`
    type_str(&mut host3, "ra", 30);
    type_str(&mut host3, "l2.", 40);
    assert_eq!(active_text(&host3), "aaa\n123456\nval 1\nval 10");

    // `RXY<Esc>` then `.` (Esc lands on `'Y'` at col 1, so `l.` starts at col 2)
    type_str(&mut host3, "j0RXY\x1b", 50);
    assert_eq!(active_text(&host3), "aaa\nXY3456\nval 1\nval 10");
    type_str(&mut host3, "l.", 70);
    assert_eq!(active_text(&host3), "aaa\nXYXY56\nval 1\nval 10");

    // `<C-a>` then `3.`
    type_str(&mut host3, "j0", 80);
    feed_keys(&mut host3, &[chord_ctrl('a')], 90);
    type_str(&mut host3, "j03.", 100);
    assert_eq!(active_text(&host3), "aaa\nXYXY56\nval 2\nval 13");

    // `a`, `I`, `o`, `O` dot repeat, `J` dot repeat, `>>` dot repeat, `guw` dot repeat
    let uri4 = Uri::mem("test/dot_more.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host4 = setup_host_with_text(uri4, "  abc\n  def\nFOO BAR\n1\n2\n3\n4");
    type_str(&mut host4, "I!\x1bj.", 10);
    assert!(active_text(&host4).starts_with("  !abc\n  !def\n"));

    // `o` then `.`
    type_str(&mut host4, "oNEW\x1b.", 30);
    assert!(active_text(&host4).contains("  !def\nNEW\nNEW\nFOO BAR"));

    // `guw` then `w.`
    type_str(&mut host4, "j0guww.", 50);
    assert!(active_text(&host4).contains("\nfoo bar\n"));

    // `J` then `.`
    type_str(&mut host4, "j0J.", 70);
    assert!(active_text(&host4).ends_with("1 2 3\n4"));

    // `>>` then `j.`
    type_str(&mut host4, "gg>>j.", 90);
    assert!(active_text(&host4).starts_with("      !abc\n      !def\n"));
}

#[test]
fn editing_staples_edge_cases_ex_set_indent_numbers_and_replace_navigation() {
    // 1. `:set sw=2 ts=2 noet` + `>i{` + `=i{`
    let uri = Uri::mem("test/ex_indent.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "fn f() {\nlet a = 1;\n}");
    type_str(&mut host, ":set sw=2\n:set ts=2\n:set noet\n", 10);
    type_str(&mut host, "j>i{", 50);
    assert_eq!(active_text(&host), "fn f() {\n\tlet a = 1;\n}");
    type_str(&mut host, ":set et\n=i{", 70);
    assert_eq!(active_text(&host), "fn f() {\n  let a = 1;\n}");

    // 2. Number edge cases: `-0x10`, `0xz`, `0x10` - 1 = `0xf`, `0b100` - 1 = `0b11`, `10-5`
    let uri2 = Uri::mem("test/num_edge.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host2 = setup_host_with_text(uri2, "-0x10\n0xz\n0x10\n0b100\n10-5\nno_num");
    feed_keys(&mut host2, &[chord_ctrl('a')], 10);
    type_str(&mut host2, "j0", 20);
    feed_keys(&mut host2, &[chord_ctrl('a')], 30);
    type_str(&mut host2, "j0", 40);
    feed_keys(&mut host2, &[chord_ctrl('x')], 50);
    type_str(&mut host2, "j0", 60);
    feed_keys(&mut host2, &[chord_ctrl('x')], 70);
    type_str(&mut host2, "j$", 80);
    feed_keys(&mut host2, &[chord_ctrl('a')], 90);
    type_str(&mut host2, "j0", 100);
    feed_keys(&mut host2, &[chord_ctrl('a')], 110);
    assert_eq!(active_text(&host2), "-0x11\n1xz\n0xf\n0b11\n10-4\nno_num");

    // 3. Replace mode Enter + Backspace + Left arrow resetting replace stack
    let uri3 = Uri::mem("test/replace_nav.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host3 = setup_host_with_text(uri3, "abcd");
    type_str(&mut host3, "R1\n2", 10);
    assert_eq!(active_text(&host3), "1\n2cd");
    feed_keys(
        &mut host3,
        &[
            chord_key(KeyCode::Backspace),
            chord_key(KeyCode::Backspace),
            chord_key(KeyCode::Backspace),
        ],
        30,
    );
    assert_eq!(active_text(&host3), "abcd");
    type_str(&mut host3, "X", 60);
    feed_keys(
        &mut host3,
        &[chord_key(KeyCode::Right), chord_key(KeyCode::Backspace)],
        70,
    );
    // After arrow key, Backspace moves left without restoring 'a'
    assert_eq!(active_text(&host3), "Xbcd");
    assert_eq!(active_sel(&host3).head, 1);
    type_str(&mut host3, "\x1b", 90);
    assert_eq!(host3.active_mode(), "normal");

    // 4. `J` on last line is a clean no-op
    type_str(&mut host3, "J", 100);
    assert_eq!(active_text(&host3), "Xbcd");

    // 5. `Vjj>` followed by `.` repeats indent across all 3 lines (and preserves indent_levels)
    let uri4 = Uri::mem("test/vis_indent_dot.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host4 = setup_host_with_text(uri4, "a\nb\nc\nd\ne\nf");
    type_str(&mut host4, "Vjj>.", 10);
    assert_eq!(
        active_text(&host4),
        "        a\n        b\n        c\nd\ne\nf"
    );

    // 6. `TextIntent::Insert` and `CompositionCommit` in Replace mode overtype and restore on Backspace
    let uri5 = Uri::mem("test/replace_text_intent.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host5 = setup_host_with_text(uri5, "abcdef");
    type_str(&mut host5, "R", 10);
    host5
        .dispatch_intent(
            EditIntent::Text(TextIntent::Insert {
                text: "XY".to_owned(),
            }),
            20,
        )
        .unwrap_or_else(|e| panic!("replace text insert: {e}"));
    assert_eq!(active_text(&host5), "XYcdef");
    host5
        .dispatch_intent(
            EditIntent::Text(TextIntent::CompositionCommit {
                start_byte: 2,
                end_byte: 2,
                text: "ZW".to_owned(),
            }),
            30,
        )
        .unwrap_or_else(|e| panic!("replace composition commit: {e}"));
    assert_eq!(active_text(&host5), "XYZWef");
    feed_keys(
        &mut host5,
        &[chord_key(KeyCode::Backspace), chord_key(KeyCode::Backspace)],
        40,
    );
    assert_eq!(active_text(&host5), "XYcdef");

    // 7. Large u64 `shiftwidth`/`tabstop` clamps safely before usize conversion
    let large_cfg = serde_json::json!({
        "tabstop": u64::MAX,
        "shiftwidth": (1_u64 << 32)
    });
    let indent_cfg = slimvim_plugins::mode_vim::edit::IndentConfig::from_settings(Some(&large_cfg));
    assert_eq!(indent_cfg.tabstop, 32);
    assert_eq!(indent_cfg.shiftwidth, 32);
}

#[test]
fn visual_block_selection_utf8_ragged_and_corner_switching() {
    let uri = Uri::mem("test/vblock_sel.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "a🦀bcde\nxy\nf🎉ghij\nklmnop");

    // Enter VisualBlock at line 0, col 1 ('🦀')
    feed_keys(&mut host, &[chord_char('l'), chord_ctrl('v')], 10);
    assert_eq!(host.active_mode(), "visual_block");

    // Move down 2 lines and right 1 char -> col 2 ('g' on line 2)
    // Line 1 ("xy") has length 2 (cols 0..=1), so cols 1..=2 clamps to col 1 ('y').
    type_str(&mut host, "jjl", 30);
    let sels = host
        .workspace()
        .active_view()
        .map(|v| v.selections().selections().to_vec())
        .unwrap_or_default();
    assert_eq!(sels.len(), 3, "expected 3 selections across lines 0..=2");
    // Line 0: cols 1..=2 = "🦀b" (bytes 1..6)
    assert_eq!(sels.first().map(|s| (s.start(), s.end())), Some((1, 6)));
    // Line 1 ("xy"): col 1..=1 = "y" (bytes 11..12)
    assert_eq!(sels.get(1).map(|s| (s.start(), s.end())), Some((11, 12)));
    // Line 2 ("f🎉ghij"): primary selection on line 2 with head at 'g' (col 2, byte 17)
    let primary = active_sel(&host);
    assert_eq!(primary.head, "a🦀bcde\nxy\nf🎉".len());

    // `o` swaps diagonal corners: head moves to line 0, col 1 ('🦀' at byte 1)
    type_str(&mut host, "o", 60);
    assert_eq!(active_sel(&host).head, 1);

    // `O` swaps horizontal corners on same line: head moves to line 0, col 2 ('b' at byte 5)
    type_str(&mut host, "O", 70);
    assert_eq!(active_sel(&host).head, "a🦀".len());

    // `<C-v>` exits VisualBlock back to Normal
    feed_keys(&mut host, &[chord_ctrl('v')], 80);
    assert_eq!(host.active_mode(), "normal");
    assert!(active_sel(&host).is_collapsed());

    // Switching Visual -> VisualBlock -> VisualLine -> VisualBlock
    type_str(&mut host, "ggvll", 100);
    assert_eq!(host.active_mode(), "visual");
    feed_keys(&mut host, &[chord_ctrl('v')], 120);
    assert_eq!(host.active_mode(), "visual_block");
    type_str(&mut host, "V", 130);
    assert_eq!(host.active_mode(), "visual_line");
    feed_keys(&mut host, &[chord_ctrl('v')], 140);
    assert_eq!(host.active_mode(), "visual_block");
    feed_keys(&mut host, &[chord_key(KeyCode::Escape)], 150);
    assert_eq!(host.active_mode(), "normal");

    // Verify `w`, `b`, `e`, `0`, `^`, `G`, `gg` motions in VisualBlock
    type_str(&mut host, "gg", 160);
    feed_keys(&mut host, &[chord_ctrl('v')], 170);
    type_str(&mut host, "Ge^0wbe", 180);
    assert_eq!(host.active_mode(), "visual_block");
    feed_keys(&mut host, &[chord_key(KeyCode::Escape)], 190);
}

#[test]
fn clipboard_registers_plus_and_star_sync_with_clipboard_plugin_and_host_outbox() {
    let uri = Uri::mem("test/clip.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut ws = Workspace::new();
    ws.open_buffer(uri, "alpha one\nbeta\ngamma", None, None)
        .unwrap_or_else(|e| panic!("open: {e}"));
    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(ModeVimPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("register mode_vim: {e}"));
    host.register_plugin(Box::new(slimvim_plugins::ClipboardPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("register clipboard: {e}"));

    // `"+yy` yanks line 0 linewise into `"+`, emits clipboard outbox, and updates shared clipboard
    type_str(&mut host, "\"+yy", 10);
    assert_eq!(host.take_clipboard_outbox(), vec!["alpha one\n".to_owned()]);
    assert_eq!(host.clipboard_text(), "alpha one\n");

    // Moving to line 2 and `"+p` preserves linewise shape from `"+yy`
    type_str(&mut host, "2j\"+p", 30);
    assert_eq!(active_text(&host), "alpha one\nbeta\ngamma\nalpha one");

    // `"*dw` deletes charwise into `"*` and updates clipboard outbox
    type_str(&mut host, "gg\"*dw", 50);
    assert_eq!(active_text(&host), "one\nbeta\ngamma\nalpha one");
    assert_eq!(host.take_clipboard_outbox(), vec!["alpha ".to_owned()]);

    // External host clipboard update via `clipboard.set` is readable by `"+p` and `"*p`
    host.dispatch_command("clipboard.set", &["CLIP".to_owned()], 70)
        .unwrap_or_else(|e| panic!("clipboard.set: {e}"));
    assert!(
        host.take_clipboard_outbox().is_empty(),
        "clipboard.set from host must not echo back into clipboard_outbox"
    );
    type_str(&mut host, "gg\"+p", 80);
    assert_eq!(active_text(&host), "oCLIPne\nbeta\ngamma\nalpha one");

    // `clipboard.copy` in ClipboardPlugin emits outbox and is readable via `"*p`
    host.dispatch_intent(
        EditIntent::Text(TextIntent::SetSelections {
            selections: vec![Selection::new(0, 5)],
            primary_index: 0,
        }),
        90,
    )
    .unwrap_or_else(|e| panic!("set sel: {e}"));
    host.dispatch_command("clipboard.copy", &[], 100)
        .unwrap_or_else(|e| panic!("clipboard.copy: {e}"));
    assert_eq!(host.take_clipboard_outbox(), vec!["oCLIP".to_owned()]);
    type_str(&mut host, "G0\"*P", 110);
    assert_eq!(active_text(&host), "oCLIPne\nbeta\ngamma\noCLIPalpha one");
}

#[test]
fn black_hole_numbered_delete_stack_and_readonly_registers() {
    let uri = Uri::file("/workspace/src/demo.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "L1\nL2\nL3\nL4\nL5\nL6\nL7\nL8\nL9\nL10\nL11");

    // Seed `"0` with a yank and `"_` black-hole delete must NOT clobber `""`, `"0`, or `"1`
    type_str(&mut host, "yw", 10); // "0 = "L1", "" = "L1"
    type_str(&mut host, "\"_dd", 20);
    assert_eq!(active_text(&host), "L2\nL3\nL4\nL5\nL6\nL7\nL8\nL9\nL10\nL11");
    type_str(&mut host, "p", 30); // unnamed `""` still holds "L1" from yw
    assert_eq!(active_text(&host), "LL12\nL3\nL4\nL5\nL6\nL7\nL8\nL9\nL10\nL11");

    // Undo the put and test `"1.."9` shift stack on 10 linewise deletes
    type_str(&mut host, "u", 40);
    for step in 0..10 {
        type_str(&mut host, "dd", 50 + (step as u64) * 10);
    }
    // Deleted in order: L2..L11 -> "1 = L11, "2 = L10, ..., "9 = L3 (L2 fell off)
    assert_eq!(active_text(&host), "");
    type_str(&mut host, "\"1p\"9p", 200);
    assert_eq!(active_text(&host), "L11\nL3");

    // Single-line charwise delete (`dw`, `x`) must NOT shift `"1.."9`
    type_str(&mut host, "gg0iword \x1b", 220);
    type_str(&mut host, "0dw", 240);
    type_str(&mut host, "G\"1p", 260);
    assert_eq!(active_text(&host), "L11\nL3\nL11");

    // Multi-line charwise visual delete (`vjd`) DOES shift `"1.."9`
    type_str(&mut host, "ggvjd", 280);
    assert_eq!(active_text(&host), "3\nL11");
    type_str(&mut host, "G0\"1P", 300);
    assert_eq!(active_text(&host), "3\nL11\nLL11");

    // Read-only registers: `".` (last insert), `"%` (active path), `":` (last Ex cmd), `"/` (last search)
    type_str(&mut host, "gg0iABC\x1b", 320);
    type_str(&mut host, "G$\".p", 340);
    assert!(active_text(&host).ends_with("ABC"));

    type_str(&mut host, ":set wrap\n", 360);
    type_str(&mut host, "G$\":p", 380);
    assert!(active_text(&host).ends_with("set wrap"));

    type_str(&mut host, "/L11\n", 400);
    type_str(&mut host, "G$\"/p", 420);
    assert!(active_text(&host).ends_with("L11"));

    type_str(&mut host, "G$\"%p", 440);
    assert!(active_text(&host).ends_with("/workspace/src/demo.rs"));

    // Writing to read-only registers must not clobber `""` or `".`
    type_str(&mut host, "gg\"ayw\".dd", 460);
    type_str(&mut host, "G$\".p", 480);
    assert!(active_text(&host).ends_with("ABC"));
}

#[test]
fn expression_register_normal_visual_and_insert_ctrl_r_equals() {
    let uri = Uri::mem("test/expr.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "alpha\nbeta\ngamma");

    // Yank "beta" into `"a`, then Normal `"=` arithmetic + register lookup + concat
    type_str(&mut host, "j\"ayw", 10);
    type_str(&mut host, "gg\"=(2 + 3) * 4 . '-' . @a\n", 30);
    assert_eq!(host.active_mode(), "normal");
    type_str(&mut host, "p", 50);
    assert_eq!(active_text(&host), "a20-betalpha\nbeta\ngamma");

    // Normal `"=` with count + `line('.')` and `col('.')`
    type_str(&mut host, "j0ll", 70); // line 2 (1-based), col 3 (1-based, on 't' of beta)
    type_str(&mut host, "2\"=line('.') . ':' . col('.')\np", 90);
    assert_eq!(active_text(&host), "a20-betalpha\nbet2:32:3a\ngamma");

    // Visual `"=` replaces selected text on `p`
    type_str(&mut host, "G0viw\"=7 % 4\np", 110);
    assert_eq!(host.active_mode(), "normal");
    assert_eq!(active_text(&host), "a20-betalpha\nbet2:32:3a\n3");

    // Insert `<C-r>=` evaluates and inserts directly while staying in Insert mode, and `<C-r>a` inserts `"a`
    type_str(&mut host, "G$a ", 130);
    assert_eq!(host.active_mode(), "insert");
    feed_keys(&mut host, &[chord_ctrl('r'), chord_char('=')], 150);
    assert_eq!(host.active_mode(), "command");
    assert_eq!(
        host.active_overlay().map(|o| o.prompt.as_str()),
        Some("=")
    );
    type_str(&mut host, "10 / 2 + 1\n", 170);
    assert_eq!(host.active_mode(), "insert");
    feed_keys(&mut host, &[chord_ctrl('r'), chord_char('a')], 190);
    type_str(&mut host, "\x1b", 210);
    assert_eq!(host.active_mode(), "normal");
    assert_eq!(active_text(&host), "a20-betalpha\nbet2:32:3a\n3 6beta");

    // Invalid expression (e.g. division by zero) reports error cleanly without panicking
    type_str(&mut host, "\"=1/0\n", 230);
    assert!(host.status_message().is_some());
    assert_eq!(host.active_mode(), "normal");

    // VisualLine `V` `p` on last line without trailing newline must not eat preceding newline
    let uri2 = Uri::mem("test/vline_last.txt").unwrap_or_else(|e| panic!("uri2: {e}"));
    let mut host2 = setup_host_with_text(uri2, "alpha\nbeta");
    type_str(&mut host2, "yyGVp", 10);
    assert_eq!(active_text(&host2), "alpha\nalpha");
    type_str(&mut host2, "GV\"=\"GAMMA\"\np", 30);
    assert_eq!(active_text(&host2), "alpha\nGAMMA");
}

#[test]
fn visual_block_yank_put_delete_change_and_undo() {
    let uri = Uri::mem("test/vblock_ops.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "1234\n56\n7890");

    // Select cols 1..=2 across all 3 lines with `<C-v> Gl`? Wait: start at (0,1), `G` goes to first non-blank (col 0) unless goal_col keeps col 1!
    // Use `jjl` from (0,1):
    type_str(&mut host, "l", 10);
    feed_keys(&mut host, &[chord_ctrl('v')], 20);
    type_str(&mut host, "jjl", 30);
    // Yank block: line0="23", line1="6", line2="89"
    type_str(&mut host, "\"ay", 50);
    assert_eq!(host.active_mode(), "normal");

    // Verify RegisterStore directly handles RegisterKind::Blockwise
    let mut regs = RegisterStore::new();
    regs.set_yank(Some('a'), "23\n6\n89".to_owned(), RegisterKind::Blockwise);
    assert_eq!(
        regs.get(Some('a')).map(|e| (e.kind, e.text.as_str())),
        Some((RegisterKind::Blockwise, "23\n6\n89"))
    );

    // `"aP` at (0, 0) puts blockwise before col 0
    type_str(&mut host, "gg0\"aP", 70);
    assert_eq!(active_text(&host), "231234\n656\n897890");
    type_str(&mut host, "u", 90);
    assert_eq!(active_text(&host), "1234\n56\n7890");

    // `"ap` at (1, 1) ('6') inserts at col 2, extending past line 2 to line 3!
    type_str(&mut host, "j$\"ap", 110);
    assert_eq!(active_text(&host), "1234\n5623\n78690\n  89");
    type_str(&mut host, "u", 130);
    assert_eq!(active_text(&host), "1234\n56\n7890");

    // Block `d` and `u` (atomic single undo): cols 1..=2 across lines 0..=2
    type_str(&mut host, "ggl", 150);
    feed_keys(&mut host, &[chord_ctrl('v')], 160);
    type_str(&mut host, "jjld", 170);
    assert_eq!(active_text(&host), "14\n5\n70");
    type_str(&mut host, "u", 190);
    assert_eq!(active_text(&host), "1234\n56\n7890");

    // Block `x`
    type_str(&mut host, "ggl", 200);
    feed_keys(&mut host, &[chord_ctrl('v')], 210);
    type_str(&mut host, "jjx", 220);
    assert_eq!(active_text(&host), "134\n5\n790");
    type_str(&mut host, "u", 240);

    // Block `c` and `s`
    type_str(&mut host, "ggl", 250);
    feed_keys(&mut host, &[chord_ctrl('v')], 260);
    type_str(&mut host, "jjlcXY\x1b", 270);
    assert_eq!(host.active_mode(), "normal");
    assert_eq!(active_text(&host), "1XY4\n5XY\n7XY0");

    type_str(&mut host, "ggl", 300);
    feed_keys(&mut host, &[chord_ctrl('v')], 310);
    type_str(&mut host, "jjls!\x1b", 320);
    assert_eq!(active_text(&host), "1!4\n5!\n7!0");
}

#[test]
fn visual_block_insert_append_replace_case_and_indent() {
    // `I` (insert before left_col, skipping short lines unless col == 0)
    let mut h_ins = setup_host_with_text(
        Uri::mem("test/vblock_ins.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "alpha\nb\ngamma",
    );
    type_str(&mut h_ins, "ll", 10);
    feed_keys(&mut h_ins, &[chord_ctrl('v')], 20);
    type_str(&mut h_ins, "jjI::\x1b", 30);
    assert_eq!(h_ins.active_mode(), "normal");
    assert_eq!(active_text(&h_ins), "al::pha\nb\nga::mma");

    // `A` (append after right_col, padding short lines with spaces)
    let mut h_app = setup_host_with_text(
        Uri::mem("test/vblock_app.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "abcd\nx\nefgh",
    );
    feed_keys(&mut h_app, &[chord_ctrl('v')], 10);
    type_str(&mut h_app, "jjllA;\x1b", 20);
    assert_eq!(h_app.active_mode(), "normal");
    assert_eq!(active_text(&h_app), "abc;d\nx  ;\nefg;h");

    // `A` when top_line itself is short (`"x\nabcd"` from bottom-right up to top-left)
    let mut h_app_top = setup_host_with_text(
        Uri::mem("test/vblock_app_top.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "x\nabcd",
    );
    type_str(&mut h_app_top, "j$", 10);
    feed_keys(&mut h_app_top, &[chord_ctrl('v')], 20);
    type_str(&mut h_app_top, "k0A;\x1b", 30);
    assert_eq!(active_text(&h_app_top), "x   ;\nabcd;");

    // `$` + `A` appends at EOL of each line without padding
    let mut h_dollar = setup_host_with_text(
        Uri::mem("test/vblock_dollar.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "aa\nbbbb\nc",
    );
    feed_keys(&mut h_dollar, &[chord_ctrl('v')], 10);
    type_str(&mut h_dollar, "jj$A!\x1b", 20);
    assert_eq!(active_text(&h_dollar), "aa!\nbbbb!\nc!");

    // `r{char}` fills block with UTF-8 char
    let mut h_rep = setup_host_with_text(
        Uri::mem("test/vblock_rep.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "1234\n5678\n90ab",
    );
    type_str(&mut h_rep, "l", 10);
    feed_keys(&mut h_rep, &[chord_ctrl('v')], 20);
    type_str(&mut h_rep, "jjlr🦀", 30);
    assert_eq!(h_rep.active_mode(), "normal");
    assert_eq!(active_text(&h_rep), "1🦀🦀4\n5🦀🦀8\n9🦀🦀b");

    // `~`, `u`, `U` case transforms on cols 0..=1 across lines 0..=1
    let mut h_case = setup_host_with_text(
        Uri::mem("test/vblock_case.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "aBcD\neFgH",
    );
    feed_keys(&mut h_case, &[chord_ctrl('v')], 10);
    type_str(&mut h_case, "jl~", 20);
    assert_eq!(active_text(&h_case), "AbcD\nEfgH");
    feed_keys(&mut h_case, &[chord_ctrl('v')], 30);
    type_str(&mut h_case, "jlU", 40);
    assert_eq!(active_text(&h_case), "ABcD\nEFgH");
    feed_keys(&mut h_case, &[chord_ctrl('v')], 50);
    type_str(&mut h_case, "jlu", 60);
    assert_eq!(active_text(&h_case), "abcD\nefgH");

    // `>` and `<` indent / outdent block lines
    let mut h_ind = setup_host_with_text(
        Uri::mem("test/vblock_ind.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "foo\nbar\nbaz",
    );
    feed_keys(&mut h_ind, &[chord_ctrl('v')], 10);
    type_str(&mut h_ind, "j>", 20);
    assert_eq!(active_text(&h_ind), "    foo\n    bar\nbaz");
    type_str(&mut h_ind, "gg0", 30);
    feed_keys(&mut h_ind, &[chord_ctrl('v')], 40);
    type_str(&mut h_ind, "j<", 50);
    assert_eq!(active_text(&h_ind), "foo\nbar\nbaz");
}

fn active_search_decorations(host: &HostBootstrap) -> Vec<(usize, usize)> {
    let Some(view) = host.workspace().active_view() else {
        return Vec::new();
    };
    let Some(buf) = host.workspace().buffer(view.buffer_id) else {
        return Vec::new();
    };
    buf.decorations()
        .iter()
        .filter(|d| d.kind == DecorationKind::Search)
        .map(|d| (d.start_byte, d.end_byte))
        .collect()
}

#[test]
fn regex_engine_matching_captures_anchors_classes_and_replacement_backrefs() {
    // Literals, `.`, `*`, `+`, `?`, `{m,n}`, alternation, captures
    let re = Regex::compile(r"(foo|bar)+-(\d{2,3})-[a-z]+?", false)
        .unwrap_or_else(|e| panic!("compile: {e}"));
    let m = re.find("xx foobar-123-abc yy").unwrap_or_else(|| panic!("expected match"));
    assert_eq!(m.group_str("xx foobar-123-abc yy", 0), Some("foobar-123-a"));
    assert_eq!(m.group_str("xx foobar-123-abc yy", 1), Some("bar"));
    assert_eq!(m.group_str("xx foobar-123-abc yy", 2), Some("123"));

    // Replacement backrefs: &, \0, \1..\9, \n, \t, \\
    let expanded = expand_replacement(r"[\0|\1|\2]\n\t&\\", "xx foobar-123-abc yy", &m);
    assert_eq!(
        expanded,
        "[foobar-123-a|bar|123]\n\tfoobar-123-a\\"
    );

    // Word boundaries \<, \>, \b and shorthands \d, \D, \w, \W, \s, \S
    let word_re = Regex::compile(r"\<foo\>", false).unwrap_or_else(|e| panic!("word_re: {e}"));
    assert!(word_re.find("foobar").is_none());
    assert_eq!(word_re.find("bar foo baz").map(|x| (x.start, x.end)), Some((4, 7)));

    let b_re = Regex::compile(r"\b\w+\d+\b", false).unwrap_or_else(|e| panic!("b_re: {e}"));
    assert_eq!(
        b_re.find(".. a12 _x9!").map(|x| (x.start, x.end)),
        Some((3, 6))
    );

    let neg_shorthand = Regex::compile(r"\D+\S\W", false).unwrap_or_else(|e| panic!("neg: {e}"));
    assert!(neg_shorthand.is_match("ab! "));
    assert!(!neg_shorthand.is_match("12! "));

    // Character classes [...] and [^...] with ranges, escapes, leading ]
    let cls = Regex::compile(r"[^a-z0-9]+", false).unwrap_or_else(|e| panic!("cls: {e}"));
    assert_eq!(cls.find("abc🦀!xyz").map(|x| (x.start, x.end)), Some((3, 8)));

    let bracket_cls = Regex::compile(r"[]a]+", false).unwrap_or_else(|e| panic!("bcls: {e}"));
    assert_eq!(bracket_cls.find("zz]a]zz").map(|x| (x.start, x.end)), Some((2, 5)));

    // Anchors ^ and $ including CRLF and empty lines
    let line_re = Regex::compile(r"^foo$", false).unwrap_or_else(|e| panic!("line_re: {e}"));
    assert_eq!(
        line_re.find("bar\r\nfoo\r\nbaz").map(|x| (x.start, x.end)),
        Some((5, 8))
    );
    let empty_line_re = Regex::compile(r"^$", false).unwrap_or_else(|e| panic!("empty: {e}"));
    assert_eq!(
        empty_line_re.find("a\n\nb").map(|x| (x.start, x.end)),
        Some((2, 2))
    );

    // \c and \C case overrides + smartcase
    let ic_override = Regex::compile_with_smartcase(r"Foo\c", false, false)
        .unwrap_or_else(|e| panic!("ic_override: {e}"));
    assert!(ic_override.is_match("foo"));

    let cs_override = Regex::compile_with_smartcase(r"foo\C", true, false)
        .unwrap_or_else(|e| panic!("cs_override: {e}"));
    assert!(!cs_override.is_match("FOO"));
    assert!(cs_override.is_match("foo"));

    let scs_lower = Regex::compile_with_smartcase(r"foo", true, true)
        .unwrap_or_else(|e| panic!("scs_lower: {e}"));
    assert!(scs_lower.is_match("FOO"));

    let scs_upper = Regex::compile_with_smartcase(r"Foo", true, true)
        .unwrap_or_else(|e| panic!("scs_upper: {e}"));
    assert!(!scs_upper.is_match("foo"));
    assert!(scs_upper.is_match("Foo"));

    // UTF-8 multibyte and invalid regex error handling
    let utf8_re = Regex::compile(r"🦀.", false).unwrap_or_else(|e| panic!("utf8: {e}"));
    assert_eq!(utf8_re.find("a🦀b").map(|x| (x.start, x.end)), Some((1, 6)));
    assert!(Regex::compile(r"(unclosed", false).is_err());
    assert!(Regex::compile(r"[unclosed", false).is_err());
    assert!(Regex::compile(r"*bad", false).is_err());
}

#[test]
fn search_regex_word_star_hash_ignorecase_smartcase_and_hlsearch_noh() {
    let uri = Uri::mem("test/regex_search.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let text = "alpha Alpha ALPHABET\nfoo foobar foo_bar foo\n  beta gamma beta";
    let mut host = setup_host_with_text(uri, text);

    // Regex search `/` with `\<\w+\>` and `hlsearch` decorations
    type_str(&mut host, "/\\<foo\\>\n", 10);
    let line1_start = "alpha Alpha ALPHABET\n".len();
    assert_eq!(active_sel(&host).head, line1_start);
    let decs = active_search_decorations(&host);
    assert_eq!(
        decs,
        vec![
            (line1_start, line1_start + 3),
            (line1_start + "foo foobar foo_bar ".len(), line1_start + "foo foobar foo_bar foo".len()),
        ]
    );

    // `n` jumps to second `foo`, `N` jumps back to first `foo`
    type_str(&mut host, "n", 20);
    assert_eq!(active_sel(&host).head, line1_start + "foo foobar foo_bar ".len());
    type_str(&mut host, "N", 30);
    assert_eq!(active_sel(&host).head, line1_start);

    // `:noh` clears Search decorations without forgetting last_search
    type_str(&mut host, ":noh\n", 40);
    assert!(active_search_decorations(&host).is_empty());
    type_str(&mut host, "n", 50);
    assert_eq!(active_sel(&host).head, line1_start + "foo foobar foo_bar ".len());
    assert_eq!(active_search_decorations(&host).len(), 2);

    // `:set ic` and `:set scs`
    type_str(&mut host, "gg0:set ic\n", 60);
    type_str(&mut host, "/alpha\n", 70);
    // cursor was at 0 ("alpha"), so forward search lands on "Alpha" at byte 6
    assert_eq!(active_sel(&host).head, 6);
    assert_eq!(active_search_decorations(&host).len(), 3); // "alpha", "Alpha", and "ALPHA" in ALPHABET

    // With smartcase on, uppercase in pattern becomes case-sensitive
    type_str(&mut host, "gg0:set scs\n", 80);
    type_str(&mut host, "/Alpha\n", 90);
    assert_eq!(active_sel(&host).head, 6);
    assert_eq!(active_search_decorations(&host).len(), 1); // only "Alpha"

    // `\c` overrides smartcase to case-insensitive
    type_str(&mut host, "gg0/Alpha\\c\n", 100);
    assert_eq!(active_search_decorations(&host).len(), 3);

    // `incsearch` previews matches before Enter and clears on Esc when hlsearch was cleared
    type_str(&mut host, ":noh\n:set incsearch\n", 102);
    assert!(active_search_decorations(&host).is_empty());
    type_str(&mut host, "/gamma", 104);
    assert_eq!(active_search_decorations(&host).len(), 1);
    feed_keys(&mut host, &[chord_key(KeyCode::Escape)], 106);
    assert!(active_search_decorations(&host).is_empty());

    // `*` and `#` word search (whole word under or after cursor)
    type_str(&mut host, "G0", 110); // line 2: "  beta gamma beta" (on leading space before "beta")
    let line2_start = line1_start + "foo foobar foo_bar foo\n".len();
    type_str(&mut host, "*", 120);
    assert_eq!(active_sel(&host).head, line2_start + 2); // first "beta"
    type_str(&mut host, "*", 130);
    assert_eq!(active_sel(&host).head, line2_start + "  beta gamma ".len()); // second "beta"
    type_str(&mut host, "#", 140);
    assert_eq!(active_sel(&host).head, line2_start + 2); // back to first "beta"
    type_str(&mut host, "n", 150); // `n` repeats `#` backward -> wraps to second "beta"
    assert_eq!(active_sel(&host).head, line2_start + "  beta gamma ".len());

    // `:set nohls` turns off search highlights immediately
    type_str(&mut host, ":set nohls\n", 160);
    assert!(active_search_decorations(&host).is_empty());
}

#[test]
fn ex_ranges_substitute_global_normal_delete_yank_and_goto() {
    let uri = Uri::mem("test/ex_ops.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let initial = "one foo\ntwo bar\nthree foo\nfour baz\nfive foo";
    let mut host = setup_host_with_text(uri, initial);

    // `:%s/foo/qux/g` replaces all `foo` across whole buffer; single `u` undoes all
    type_str(&mut host, ":%s/foo/qux/g\n", 10);
    assert_eq!(
        active_text(&host),
        "one qux\ntwo bar\nthree qux\nfour baz\nfive qux"
    );
    type_str(&mut host, "u", 20);
    assert_eq!(active_text(&host), initial);

    // `:'<,'>s/foo/CAP/` via VisualLine selection + `:` prefill
    type_str(&mut host, "ggjVjj:s/foo/CAP/\n", 30);
    // lines 1..=3 ("two bar", "three foo", "four baz") -> only line 2 has "foo"
    assert_eq!(
        active_text(&host),
        "one foo\ntwo bar\nthree CAP\nfour baz\nfive foo"
    );
    type_str(&mut host, "u", 40);
    assert_eq!(active_text(&host), initial);

    // `:'<,'>s/...` after `<Esc>` uses saved visual marks
    type_str(&mut host, "ggVj\x1b:'<,'>s/$/!/\n", 50);
    assert_eq!(
        active_text(&host),
        "one foo!\ntwo bar!\nthree foo\nfour baz\nfive foo"
    );
    type_str(&mut host, "u", 60);

    // Mark `'a` + `/pat/` + `+N`/`-N` offsets + alternate delimiter `#` + backrefs `\1`
    type_str(&mut host, "ggjma", 70); // mark 'a' on line 2 ("two bar")
    type_str(&mut host, ":'a,/four/-1s#(\\w+)#[\\1]#g\n", 80); // lines 2..=3 ("two bar", "three foo")
    assert_eq!(
        active_text(&host),
        "one foo\n[two] [bar]\n[three] [foo]\nfour baz\nfive foo"
    );
    type_str(&mut host, "u", 90);

    // `:s` with `i`/`I` flags and repeat `:&`
    type_str(&mut host, "gg:s/ONE/1/i\n", 100);
    assert!(active_text(&host).starts_with("1 foo\n"));
    type_str(&mut host, "u", 110);

    type_str(&mut host, "gg:s/foo/X/\n", 120);
    type_str(&mut host, "3G:&", 130);
    // Wait: need Enter after `:&`
    type_str(&mut host, "\n", 140);
    assert_eq!(
        active_text(&host),
        "one X\ntwo bar\nthree X\nfour baz\nfive foo"
    );
    type_str(&mut host, "uu", 150);
    assert_eq!(active_text(&host), initial);

    // `:g/foo/d` and `:g//d` (reusing last_search) delete matching lines atomically
    type_str(&mut host, "/foo\n:g//d\n", 160);
    assert_eq!(active_text(&host), "two bar\nfour baz");
    type_str(&mut host, "u", 170);
    assert_eq!(active_text(&host), initial);

    // `:v//norm I# ` (reusing last_search) prepends `# ` to lines NOT matching `foo`
    type_str(&mut host, ":v//norm I# \n", 180);
    assert_eq!(
        active_text(&host),
        "one foo\n# two bar\nthree foo\n# four baz\nfive foo"
    );
    type_str(&mut host, "u", 190);

    // `:g/foo/s/foo/BAR/` runs substitute on matching lines
    type_str(&mut host, ":g/foo/s/foo/BAR/\n", 192);
    assert_eq!(
        active_text(&host),
        "one BAR\ntwo bar\nthree BAR\nfour baz\nfive BAR"
    );
    type_str(&mut host, "u", 195);

    // `:.,$norm A;` and `:%norm A;` and `:%norm! A;` append `;` across range
    type_str(&mut host, ":%norm A;\n", 200);
    assert_eq!(
        active_text(&host),
        "one foo;\ntwo bar;\nthree foo;\nfour baz;\nfive foo;"
    );
    type_str(&mut host, "u", 210);
    type_str(&mut host, ":%norm! A!\n", 215);
    assert_eq!(
        active_text(&host),
        "one foo!\ntwo bar!\nthree foo!\nfour baz!\nfive foo!"
    );
    type_str(&mut host, "u", 218);

    // `:2,3d` and `:1,2y` and `:{line}` jump and `:?pat?` backward address
    type_str(&mut host, ":1,2y a\n", 220);
    type_str(&mut host, ":2,3d\n", 230);
    assert_eq!(active_text(&host), "one foo\nfour baz\nfive foo");
    type_str(&mut host, ":3\n", 240);
    assert_eq!(
        active_sel(&host).head,
        "one foo\nfour baz\n".len()
    );
    type_str(&mut host, ":?four?\n", 250);
    assert_eq!(active_sel(&host).head, "one foo\n".len());
}

#[test]
fn ex_bang_exec_and_range_filter_via_system_request_exec() {
    let uri = Uri::file("/workspace/list.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "cherry\napple\nbanana");

    // `:!echo hello` dispatches SystemRequest::Exec
    type_str(&mut host, ":!echo hello\n", 10);
    let reqs = host.drain_system_requests();
    assert_eq!(reqs.len(), 1);
    let req0 = reqs.first().unwrap_or_else(|| panic!("exec req"));
    assert!(matches!(
        &req0.request,
        SystemRequest::Exec { command, args, .. }
            if command == "sh" && args.len() == 2 && args.get(1).is_some_and(|s| s.contains("echo hello"))
    ));

    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(req0.id.clone()),
            SystemResponse::ExecOutput {
                stdout: "hello\n".to_owned(),
                stderr: String::new(),
            },
        ),
        20,
    )
    .unwrap_or_else(|e| panic!("exec out: {e}"));
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(req0.id.clone()),
            SystemResponse::ExecDone { exit_code: Some(0) },
        ),
        30,
    )
    .unwrap_or_else(|e| panic!("exec done: {e}"));
    assert!(
        host.status_message()
            .is_some_and(|msg| msg.contains("hello"))
    );
    assert_eq!(active_text(&host), "cherry\napple\nbanana");

    // `:%!sort` filters entire buffer via SystemRequest::Exec and replaces range on ExecDone(0)
    type_str(&mut host, ":%!sort\n", 40);
    let filter_reqs = host.drain_system_requests();
    assert_eq!(filter_reqs.len(), 1);
    let freq = filter_reqs.first().unwrap_or_else(|| panic!("filter req"));
    assert!(matches!(
        &freq.request,
        SystemRequest::Exec { command, args, .. }
            if command == "sh"
                && args.get(1).is_some_and(|s| s.contains("cherry") && s.contains("sort"))
    ));

    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(freq.id.clone()),
            SystemResponse::ExecOutput {
                stdout: "apple\nbanana\ncherry\n".to_owned(),
                stderr: String::new(),
            },
        ),
        50,
    )
    .unwrap_or_else(|e| panic!("filter out: {e}"));
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(freq.id.clone()),
            SystemResponse::ExecDone { exit_code: Some(0) },
        ),
        60,
    )
    .unwrap_or_else(|e| panic!("filter done: {e}"));
    assert_eq!(active_text(&host), "apple\nbanana\ncherry");

    // Non-zero exit code preserves buffer and surfaces error
    type_str(&mut host, ":1,2!false\n", 70);
    let bad_reqs = host.drain_system_requests();
    let breq = bad_reqs.first().unwrap_or_else(|| panic!("bad req"));
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(breq.id.clone()),
            SystemResponse::ExecOutput {
                stdout: String::new(),
                stderr: "filter failed\n".to_owned(),
            },
        ),
        80,
    )
    .unwrap_or_else(|e| panic!("bad out: {e}"));
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(breq.id.clone()),
            SystemResponse::ExecDone { exit_code: Some(1) },
        ),
        90,
    )
    .unwrap_or_else(|e| panic!("bad done: {e}"));
    assert_eq!(active_text(&host), "apple\nbanana\ncherry");
    assert!(
        host.status_message()
            .is_some_and(|msg| msg.contains("filter failed") || msg.contains("1"))
    );
}

#[test]
fn set_options_parsing_querying_toggling_and_expandtab_behavior() {
    let uri = Uri::mem("test/opts.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "hello");

    // Multi-option set with short aliases: nu, rnu, et, ts=4, sw=2, so=5, cul, spell, is
    type_str(&mut host, ":set nu rnu et ts=4 sw=2 so=5 cul spell incsearch\n", 10);
    type_str(&mut host, ":set ts?\n", 20);
    assert_eq!(host.status_message(), Some("tabstop=4"));
    type_str(&mut host, ":set number?\n", 30);
    assert_eq!(host.status_message(), Some("number"));

    // Toggle `!` and `no<opt>`
    type_str(&mut host, ":set nonumber rnu!\n", 40);
    type_str(&mut host, ":set number?\n", 50);
    assert_eq!(host.status_message(), Some("nonumber"));
    type_str(&mut host, ":set relativenumber?\n", 60);
    assert_eq!(host.status_message(), Some("norelativenumber"));

    // `expandtab` + `tabstop=4` inserts 4 spaces on `<Tab>` in Insert mode
    type_str(&mut host, "0i\t\x1b", 70);
    assert_eq!(active_text(&host), "    hello");

    // `:set noet` inserts literal `\t`
    type_str(&mut host, ":set noet\n", 80);
    type_str(&mut host, "0i\t\x1b", 90);
    assert_eq!(active_text(&host), "\t    hello");

    // Unknown option surfaces E518
    type_str(&mut host, ":set nonexistent\n", 100);
    assert!(
        host.status_message()
            .is_some_and(|msg| msg.contains("E518"))
    );

    // Unified `:set spell` / `:set nospell` / `:set spell?` syncs with SpellState
    type_str(&mut host, ":set spell?\n", 110);
    assert_eq!(host.status_message(), Some("spell"));
    type_str(&mut host, ":set nospell\n", 120);
    type_str(&mut host, ":set spell?\n", 130);
    assert_eq!(host.status_message(), Some("nospell"));
}

#[test]
fn review_fixes_empty_group_repeat_bounds_async_filter_revision_and_delete_last_line() {
    // 1. Empty-group and huge repeat bounds return TooComplex immediately (no hang)
    assert_eq!(
        Regex::compile(r"(?:){1000000000}", false).err(),
        Some(RegexError::TooComplex)
    );
    assert_eq!(
        Regex::compile(r"(){1000000}", false).err(),
        Some(RegexError::TooComplex)
    );
    assert_eq!(
        Regex::compile(r"a{1000000}", false).err(),
        Some(RegexError::TooComplex)
    );
    // Small empty-group repeat compiles cleanly without spinning
    assert!(Regex::compile(r"(?:){3}foo", false).is_ok_and(|re| re.is_match("foo")));

    // 2. `:g` deleting trailing line without trailing newline clamps cursor cleanly
    let mut host_del = setup_host_with_text(
        Uri::mem("test/del_last.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "alpha\nbeta\ngamma",
    );
    type_str(&mut host_del, ":g/gamma/d\n", 10);
    assert_eq!(active_text(&host_del), "alpha\nbeta");
    assert!(active_sel(&host_del).head < active_text(&host_del).len());

    // 3. Async `:{range}!{cmd}` maps non-overlapping concurrent edits and rejects stale overlapping edits
    let mut host_exec = setup_host_with_text(
        Uri::file("/workspace/filter_async.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "top\nc\na\nb",
    );
    // Filter lines 2..=4 ("c\na\nb")
    type_str(&mut host_exec, ":2,4!sort\n", 10);
    let reqs1 = host_exec.drain_system_requests();
    let req1 = reqs1.first().unwrap_or_else(|| panic!("req1"));

    // Concurrent edit on line 1 (outside lines 2..=4) inserts multibyte UTF-8 before filter completes
    type_str(&mut host_exec, "ggA🦀\x1b", 20);
    assert_eq!(active_text(&host_exec), "top🦀\nc\na\nb");

    host_exec
        .handle_system_response(
            SystemResponseEnvelope::new(
                Some(req1.id.clone()),
                SystemResponse::ExecOutput {
                    stdout: "a\nb\nc\n".to_owned(),
                    stderr: String::new(),
                },
            ),
            30,
        )
        .unwrap_or_else(|e| panic!("out1: {e}"));
    host_exec
        .handle_system_response(
            SystemResponseEnvelope::new(
                Some(req1.id.clone()),
                SystemResponse::ExecDone { exit_code: Some(0) },
            ),
            40,
        )
        .unwrap_or_else(|e| panic!("done1: {e}"));
    assert_eq!(active_text(&host_exec), "top🦀\na\nb\nc");

    // Concurrent edit INSIDE the filtered range aborts cleanly without corrupting buffer
    type_str(&mut host_exec, ":2,4!sort\n", 50);
    let reqs2 = host_exec.drain_system_requests();
    let req2 = reqs2.first().unwrap_or_else(|| panic!("req2"));
    type_str(&mut host_exec, "2GccMODIFIED\x1b", 60);
    assert_eq!(active_text(&host_exec), "top🦀\nMODIFIED\nb\nc");

    host_exec
        .handle_system_response(
            SystemResponseEnvelope::new(
                Some(req2.id.clone()),
                SystemResponse::ExecOutput {
                    stdout: "a\nb\nc\n".to_owned(),
                    stderr: String::new(),
                },
            ),
            70,
        )
        .unwrap_or_else(|e| panic!("out2: {e}"));
    host_exec
        .handle_system_response(
            SystemResponseEnvelope::new(
                Some(req2.id.clone()),
                SystemResponse::ExecDone { exit_code: Some(0) },
            ),
            80,
        )
        .unwrap_or_else(|e| panic!("done2: {e}"));
    assert_eq!(active_text(&host_exec), "top🦀\nMODIFIED\nb\nc");
    assert!(
        host_exec
            .status_message()
            .is_some_and(|msg| msg.contains("Filter aborted"))
    );
}

#[test]
fn marks_local_global_special_forward_mapping_and_operators() {
    let uri_a = Uri::file("/tmp/marks_a.rs").unwrap_or_else(|e| panic!("uri_a: {e}"));
    let uri_b = Uri::file("/tmp/marks_b.rs").unwrap_or_else(|e| panic!("uri_b: {e}"));
    let mut host = setup_host_with_text(
        uri_a.clone(),
        "  alpha 🦀\n    beta gamma\n  delta epsilon\n",
    );

    // Move to `'g'` in `"    beta gamma"` (line 1, byte 13 + 4 + 5 = 22)
    type_str(&mut host, "jfgma", 10);
    assert_eq!(active_sel(&host).head, 22);

    // Jump to line 0, check `'a` (first non-blank = 'b' at 17) vs `` `a `` (exact byte = 22)
    type_str(&mut host, "gg'a", 20);
    assert_eq!(active_sel(&host).head, 17);
    type_str(&mut host, "gg`a", 30);
    assert_eq!(active_sel(&host).head, 22);

    // `''` and `` `` `` jump back to line 0 (last jump position, first non-blank byte 2)
    type_str(&mut host, "``", 40);
    assert_eq!(active_sel(&host).head, 2);
    type_str(&mut host, "''", 50);
    assert_eq!(active_sel(&host).head, 17);

    // Insert a line at top -> mark `'a` maps forward by `"XX\n".len()` (3 bytes)
    type_str(&mut host, "ggOXX\x1b", 60);
    type_str(&mut host, "`a", 70);
    assert_eq!(active_sel(&host).head, 25);

    // Special marks `.` (last edit) and `^` (last insert)
    type_str(&mut host, "G$`^", 80);
    assert_eq!(active_sel(&host).head, 1);
    type_str(&mut host, "G`.", 90);
    assert_eq!(active_sel(&host).head, 1);

    // Special marks `<` and `>` (last visual bounds)
    type_str(&mut host, "j^vll\x1b", 100);
    type_str(&mut host, "G`<", 110);
    assert_eq!(active_sel(&host).head, 5);
    type_str(&mut host, "G`>", 120);
    assert_eq!(active_sel(&host).head, 7);

    // Operator targets: `` d`a `` (charwise exclusive) and `d'b` (linewise)
    type_str(&mut host, "j^d`a", 130);
    assert_eq!(
        active_text(&host),
        "XX\n  alpha 🦀\n    gamma\n  delta epsilon\n"
    );
    type_str(&mut host, "$mbggd'b", 140);
    assert_eq!(active_text(&host), "  delta epsilon\n");

    // Global marks `A-Z` across buffers (open buffer switch + edit forward mapping)
    type_str(&mut host, "gg^wfemb", 150);
    type_str(&mut host, "mA", 160); // 'e' in epsilon (byte 8)
    let _ = host.open_buffer(uri_b.clone(), "zero\none two\nthree\n", None, None, 165);
    type_str(&mut host, "jftmB", 170); // 't' in "one two" (byte 9)

    // Jump back to mark `A` in `marks_a.rs`
    type_str(&mut host, "`A", 180);
    let active_uri = host
        .workspace()
        .active_view()
        .and_then(|v| host.workspace().buffer(v.buffer_id).map(|b| b.uri().clone()));
    assert_eq!(active_uri, Some(uri_a));
    assert_eq!(active_sel(&host).head, 8);

    // Edit `marks_b.rs` before mark `B` and verify `B` maps forward
    let _ = host.open_buffer(uri_b.clone(), "", None, None, 185);
    type_str(&mut host, "ggOHEAD\x1b", 190); // adds 5 bytes before "zero..."
    type_str(&mut host, "`A", 200);
    type_str(&mut host, "`B", 210);
    let active_uri2 = host
        .workspace()
        .active_view()
        .and_then(|v| host.workspace().buffer(v.buffer_id).map(|b| b.uri().clone()));
    assert_eq!(active_uri2, Some(uri_b));
    assert_eq!(active_sel(&host).head, 14);
}

#[test]
fn jumplist_ctrl_o_ctrl_i_intra_and_cross_buffer() {
    let uri_a = Uri::file("/tmp/jump_a.rs").unwrap_or_else(|e| panic!("uri_a: {e}"));
    let uri_b = Uri::file("/tmp/jump_b.rs").unwrap_or_else(|e| panic!("uri_b: {e}"));
    let mut host = setup_host_with_text(
        uri_a.clone(),
        "fn main() {\n    let x = 1;\n}\n\nfn helper() {\n    let needle = 2;\n}\n",
    );

    // Start at byte 0 (`fn main`), jump with `G` (last line), `/needle`, `:2`
    type_str(&mut host, "G", 10);
    let pos_after_g = active_sel(&host).head;
    type_str(&mut host, "/needle\n", 20);
    let pos_needle = active_sel(&host).head;
    assert_ne!(pos_needle, pos_after_g);
    type_str(&mut host, ":2\n", 30);
    let line2_pos = active_sel(&host).head;
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id).map(|b| b.rope().byte_to_line(v.selections().primary().head))),
        Some(1)
    );

    // `<C-o>` steps back through `:2` -> `needle` -> `G` -> `0`
    feed_keys(&mut host, &[chord_ctrl('o')], 40);
    assert_eq!(active_sel(&host).head, pos_needle);
    feed_keys(&mut host, &[chord_ctrl('o')], 50);
    assert_eq!(active_sel(&host).head, pos_after_g);
    feed_keys(&mut host, &[chord_ctrl('o')], 60);
    assert_eq!(active_sel(&host).head, 0);

    // `<C-i>` steps forward: `0` -> `G` -> `needle` -> `line2`
    feed_keys(&mut host, &[chord_ctrl('i')], 70);
    assert_eq!(active_sel(&host).head, pos_after_g);
    feed_keys(&mut host, &[chord_ctrl('i')], 80);
    assert_eq!(active_sel(&host).head, pos_needle);
    feed_keys(&mut host, &[chord_ctrl('i')], 90);
    assert_eq!(active_sel(&host).head, line2_pos);

    // `:e /tmp/jump_b.rs` triggers SystemRequest::Read -> SystemResponse::Read
    type_str(&mut host, ":e /tmp/jump_b.rs\n", 100);
    let reqs = host.drain_system_requests();
    let read_req = reqs
        .iter()
        .find(|r| matches!(&r.request, SystemRequest::Read { uri } if *uri == uri_b))
        .unwrap_or_else(|| panic!("expected Read request for jump_b.rs"));
    let rev_b = BaseRevision::new(18, "b");
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_req.id.clone()),
            SystemResponse::Read {
                uri: uri_b.clone(),
                content: "b line 0\nb line 1\n".to_owned(),
                base_revision: rev_b.clone(),
                metadata: FileMetadata {
                    uri: uri_b.clone(),
                    byte_len: 18,
                    modified_unix_ms: None,
                    base_revision: Some(rev_b),
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        110,
    )
    .unwrap_or_else(|e| panic!("read response: {e}"));
    type_str(&mut host, "G", 120);

    // `<C-o>` goes back inside `jump_b.rs` (0), then `<C-o>` switches back to `jump_a.rs` at `line2_pos`
    feed_keys(&mut host, &[chord_ctrl('o')], 130);
    assert_eq!(active_sel(&host).head, 0);
    feed_keys(&mut host, &[chord_ctrl('o')], 140);
    let active_uri = host
        .workspace()
        .active_view()
        .and_then(|v| host.workspace().buffer(v.buffer_id).map(|b| b.uri().clone()));
    assert_eq!(active_uri, Some(uri_a));
    assert_eq!(active_sel(&host).head, line2_pos);

    // `<C-i>` goes forward to `jump_b.rs`
    feed_keys(&mut host, &[chord_ctrl('i')], 150);
    let active_uri_b = host
        .workspace()
        .active_view()
        .and_then(|v| host.workspace().buffer(v.buffer_id).map(|b| b.uri().clone()));
    assert_eq!(active_uri_b, Some(uri_b));
}

#[test]
fn changelist_g_semicolon_g_comma_and_forward_mapping() {
    let uri = Uri::mem("test/changelist.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "line0\nline1\nline2\nline3");

    // Edit 1: Insert "AAA" at line 0 (single Insert session -> 1 changelist entry)
    type_str(&mut host, "ggIAAA\x1b", 10);
    // Edit 2: `x` at line 1 col 0
    type_str(&mut host, "j0x", 20);
    // Edit 3: Insert "ZZ" at line 3 end
    type_str(&mut host, "GAZZ\x1b", 30);

    let line_of = |h: &HostBootstrap| -> usize {
        h.workspace()
            .active_view()
            .and_then(|v| {
                h.workspace()
                    .buffer(v.buffer_id)
                    .map(|b| b.rope().byte_to_line(v.selections().primary().head))
            })
            .unwrap_or(999)
    };
    assert_eq!(line_of(&host), 3);

    // `g;` steps back to Edit 2 (line 1), then Edit 1 (line 0)
    type_str(&mut host, "g;", 40);
    assert_eq!(line_of(&host), 1);
    type_str(&mut host, "g;", 50);
    assert_eq!(line_of(&host), 0);

    // `g,` steps forward to Edit 2 (line 1), then Edit 3 (line 3)
    type_str(&mut host, "g,", 60);
    assert_eq!(line_of(&host), 1);
    type_str(&mut host, "g,", 70);
    assert_eq!(line_of(&host), 3);

    // Insert a new line at top -> prior changelist entries shift down by 1 line!
    type_str(&mut host, "ggOtop\x1b", 80);
    type_str(&mut host, "g;", 90);
    assert_eq!(line_of(&host), 4);
    type_str(&mut host, "g;", 100);
    assert_eq!(line_of(&host), 2);

    // Boundary status messages distinguish empty vs oldest/newest
    type_str(&mut host, "5g;g;", 110);
    assert_eq!(host.status_message(), Some("At start of changelist"));
    type_str(&mut host, "5g,g,", 120);
    assert_eq!(host.status_message(), Some("At end of changelist"));

    let mut empty_host = setup_host_with_text(
        Uri::mem("test/changelist_empty.txt").unwrap_or_else(|e| panic!("uri: {e}")),
        "hello",
    );
    type_str(&mut empty_host, "g;", 10);
    assert_eq!(empty_host.status_message(), Some("E664: changelist is empty"));
}

#[test]
fn fold_commands_and_visual_projection() {
    let uri = Uri::mem("test/folds.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(
        uri,
        "fn outer() {\n    fn inner() {\n        let a = 1;\n        let b = 2;\n    }\n    let c = 3;\n}\nlet tail = 4;\n",
    );

    let folds_for_active = |h: &HostBootstrap| -> Vec<(usize, usize)> {
        h.workspace()
            .active_view()
            .map(|v| {
                v.folds()
                    .iter()
                    .map(|f| (f.start_line, f.end_line))
                    .collect()
            })
            .unwrap_or_default()
    };

    // `zf2j` on line 1 creates fold `(1, 3)`
    type_str(&mut host, "jzf2j", 10);
    assert_eq!(folds_for_active(&host), vec![(1, 3)]);

    // Verify VisualProjection hides lines 2..=3 under summary row at line 1
    {
        let view = host
            .workspace()
            .active_view()
            .unwrap_or_else(|| panic!("active view"));
        let buf = host
            .workspace()
            .buffer(view.buffer_id)
            .unwrap_or_else(|| panic!("active buffer"));
        let proj = view.project_viewport(buf);
        assert!(proj.logical_to_visual(buf, 1, 0).is_some());
        assert!(proj.logical_to_visual(buf, 2, 0).is_none());
        assert!(proj.logical_to_visual(buf, 3, 0).is_none());
        assert!(proj.logical_to_visual(buf, 4, 0).is_some());
        let summary_row = proj
            .rows
            .iter()
            .find(|r| r.logical_line == 1)
            .unwrap_or_else(|| panic!("row 1"));
        assert!(summary_row.is_folded_summary);
        assert_eq!(summary_row.folded_line_count, 2);
    }

    // `zo` opens fold `(1, 3)`, `zc` re-closes it, `za` toggles open then closed
    type_str(&mut host, "zo", 20);
    assert_eq!(folds_for_active(&host), Vec::<(usize, usize)>::new());
    type_str(&mut host, "zc", 30);
    assert_eq!(folds_for_active(&host), vec![(1, 3)]);
    type_str(&mut host, "za", 40);
    assert_eq!(folds_for_active(&host), Vec::<(usize, usize)>::new());
    type_str(&mut host, "za", 50);
    assert_eq!(folds_for_active(&host), vec![(1, 3)]);

    // `zR` opens all folds (`ViewState::folds` empty), and `za` can re-close remembered fold
    type_str(&mut host, "zR", 60);
    assert_eq!(folds_for_active(&host), Vec::<(usize, usize)>::new());
    type_str(&mut host, "za", 70);
    assert_eq!(folds_for_active(&host), vec![(1, 3)]);

    // `zM` closes all brace folds: outer `(0, 6)` and inner `(1, 4)`
    type_str(&mut host, "zR", 80);
    type_str(&mut host, "zM", 90);
    let closed_all = folds_for_active(&host);
    assert!(closed_all.iter().any(|&(s, e)| s == 0 && e == 6));
    assert!(closed_all.iter().any(|&(s, _)| s == 1));

    // `:foldopen` and `:foldclose` on outer fold line 0
    type_str(&mut host, "gg:foldopen\n", 100);
    assert!(!folds_for_active(&host).iter().any(|&(s, _)| s == 0));
    type_str(&mut host, ":foldclose\n", 110);
    assert!(folds_for_active(&host).iter().any(|&(s, e)| s == 0 && e == 6));

    // Visual `zf` and `:fold`
    type_str(&mut host, "zR", 120);
    type_str(&mut host, "2GVjzf", 130);
    assert_eq!(folds_for_active(&host), vec![(1, 2)]);
    type_str(&mut host, "zR:4,6fold\n", 140);
    assert_eq!(folds_for_active(&host), vec![(3, 5)]);

    // Indent-based `zM` / `zR` / `za` on Python-style indented blocks
    let py_uri = Uri::mem("test/indent_folds.py").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut py_host = setup_host_with_text(
        py_uri,
        "def foo():\n    x = 1\n    y = 2\nprint(foo())\n",
    );
    type_str(&mut py_host, "zM", 10);
    assert_eq!(folds_for_active(&py_host), vec![(0, 2)]);
    type_str(&mut py_host, "za", 20);
    assert_eq!(folds_for_active(&py_host), Vec::<(usize, usize)>::new());
    type_str(&mut py_host, "za", 30);
    assert_eq!(folds_for_active(&py_host), vec![(0, 2)]);
    type_str(&mut py_host, "zR", 40);
    assert_eq!(folds_for_active(&py_host), Vec::<(usize, usize)>::new());

    // Regression 1: Cross-buffer fold isolation when switching buffers in same view (`:bn` / `open_buffer`)
    let buf_a_uri = Uri::mem("test/fold_iso_a.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let buf_b_uri = Uri::mem("test/fold_iso_b.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut iso_host = setup_host_with_text(buf_a_uri.clone(), "a0\na1\na2\na3\n");
    let (buf_a_id, _) = iso_host
        .workspace()
        .active_view()
        .map(|v| (v.buffer_id, v.id))
        .unwrap_or_else(|| panic!("active view"));
    type_str(&mut iso_host, "zf2jzo", 10);
    assert_eq!(folds_for_active(&iso_host), Vec::<(usize, usize)>::new());
    // Switch same view to buffer B (no braces, no indent folds, no explicit folds)
    let _ = iso_host.open_buffer(buf_b_uri.clone(), "b0\nb1\nb2\nb3\n", None, None, 20);
    type_str(&mut iso_host, "zc", 30);
    assert_eq!(folds_for_active(&iso_host), Vec::<(usize, usize)>::new());
    type_str(&mut iso_host, "zM", 40);
    assert_eq!(folds_for_active(&iso_host), Vec::<(usize, usize)>::new());
    // Switching back to buffer A retains buffer A's remembered fold and `on_buffer_close` prunes it
    type_str(&mut iso_host, ":bn\n", 50);
    type_str(&mut iso_host, "zc", 60);
    assert_eq!(folds_for_active(&iso_host), vec![(0, 2)]);
    iso_host
        .notify_buffer_closed(buf_a_id, &buf_a_uri, 70)
        .unwrap_or_else(|e| panic!("notify_buffer_closed: {e}"));

    // Regression 2: `zf{motion}` / `zf{textobj}` does not pollute dot-repeat (`.`)
    let dot_uri = Uri::mem("test/fold_dot.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut dot_host = setup_host_with_text(dot_uri, "hello world\nfoo\nbar\nbaz\n");
    type_str(&mut dot_host, "x", 10); // deletes 'h'
    assert_eq!(active_text(&dot_host), "ello world\nfoo\nbar\nbaz\n");
    type_str(&mut dot_host, "zf2jzfip", 20);
    type_str(&mut dot_host, ".", 30); // still repeats `x`, deleting 'e'!
    assert_eq!(active_text(&dot_host), "llo world\nfoo\nbar\nbaz\n");

    // Regression 3: Rust lifetimes (`'a`) in `discover_brace_folds` do not break `zM`
    let lt_uri = Uri::mem("test/fold_lifetime.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut lt_host = setup_host_with_text(
        lt_uri,
        "fn foo<'a>(s: &'a str) {\n    let c = '{';\n    let x = 1;\n}\n",
    );
    type_str(&mut lt_host, "zM", 10);
    assert_eq!(folds_for_active(&lt_host), vec![(0, 3)]);
}

#[test]
fn macros_record_append_count_replay_dot_dot_and_recursion_guard() {
    let uri = Uri::mem("test/macro.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "one\ntwo\nthree\nfour");

    // `qa` starts recording and sets `recording @a` status
    type_str(&mut host, "qa", 10);
    assert_eq!(host.status_message(), Some("recording @a"));

    // Record: insert `// ` at start of line, exit insert, move down
    type_str(&mut host, "I// \x1bj", 30);
    assert_eq!(host.status_message(), Some("recording @a"));

    // `q` stops recording and clears status
    type_str(&mut host, "q", 60);
    assert_eq!(host.status_message(), None);
    assert_eq!(active_text(&host), "// one\ntwo\nthree\nfour");

    // `[count]@a` replays macro `a` twice
    type_str(&mut host, "2@a", 80);
    assert_eq!(active_text(&host), "// one\n// two\n// three\nfour");

    // `@@` replays last macro (`@a`) on line 4
    type_str(&mut host, "@@", 100);
    assert_eq!(active_text(&host), "// one\n// two\n// three\n// four");

    // Uppercase `qA` appends to existing macro `a` (`A!` at end of line)
    type_str(&mut host, "ggqAA!\x1bq", 120);
    type_str(&mut host, "j@a", 150);
    assert_eq!(active_text(&host), "// one!\n// // two\n// three!\n// four");

    // Recursive macro `qb@bq` must terminate cleanly via recursion depth guard
    let uri2 = Uri::mem("test/rec.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host2 = setup_host_with_text(uri2, "abc");
    type_str(&mut host2, "qbl@bq", 10);
    type_str(&mut host2, "0@b", 30);
    assert!(
        host2.status_message().is_some(),
        "recursive macro must report recursion limit status"
    );

    // After hitting recursion limit, recording and replaying a new macro still works
    type_str(&mut host2, "qcA!\x1bq@c", 50);
    assert_eq!(active_text(&host2), "abc!!");

    // Even if a replayed intent fails with HostError::EffectRecursionLimit, replay_depth unwinds cleanly
    struct ErrorReplayPlugin;
    impl Plugin for ErrorReplayPlugin {
        fn id(&self) -> &'static str {
            "error_replay"
        }
        fn handle_command(
            &mut self,
            name: &str,
            _args: &[String],
            ctx: &mut PluginContext<'_>,
        ) -> PluginDispatch {
            if name == "test.loop_error" {
                ctx.queue_replay_intents(vec![EditIntent::Command {
                    name: "test.loop_error".to_owned(),
                    args: Vec::new(),
                }]);
                return PluginDispatch::Handled;
            }
            PluginDispatch::Pass
        }
    }
    let uri3 = Uri::mem("test/rec_err.txt").unwrap_or_else(|e| panic!("uri3: {e}"));
    let mut host3 = setup_host_with_text(uri3, "xyz");
    host3
        .register_plugin(Box::new(ErrorReplayPlugin), 0)
        .unwrap_or_else(|e| panic!("register error_replay: {e}"));
    type_str(&mut host3, "qa", 10);
    feed_keys(&mut host3, &[chord_key(KeyCode::F(2))], 20);
    type_str(&mut host3, "q", 30);
    let mut cfg = ConfigFile::default();
    cfg.keymaps.push(KeymapBinding {
        mode: "normal".to_owned(),
        sequence: "<F2>".to_owned(),
        command: "test.loop_error".to_owned(),
        args: Vec::new(),
    });
    host3
        .apply_config(cfg, 35)
        .unwrap_or_else(|e| panic!("apply_config: {e}"));
    feed_keys(&mut host3, &[chord_char('@')], 40);
    let err = host3.dispatch_intent(EditIntent::KeyChord(chord_char('a')), 50);
    assert!(err.is_err(), "expected EffectRecursionLimit error from replayed intent");
    // Macro recording & replay must still work (replay_depth did not leak)
    type_str(&mut host3, "qbA!\x1bq@b", 60);
    assert_eq!(active_text(&host3), "xyz!!");
}

#[test]
fn diff_close_clears_surviving_decorations_virtual_lines_and_guards_closed_orig_view() {
    let setup_diff_pair = || {
        let uri_a = Uri::mem("test/diff_close_a.txt").unwrap_or_else(|e| panic!("uri_a: {e}"));
        let uri_b = Uri::mem("test/diff_close_b.txt").unwrap_or_else(|e| panic!("uri_b: {e}"));
        let mut host = setup_host_with_text(uri_a, "keep\nonly_a\nchanged_a\n");
        let v_a = host.workspace().active_view_id().unwrap_or_else(|| panic!("v_a"));
        let buf_a = host.workspace().view(v_a).map(|v| v.buffer_id).unwrap_or_else(|| panic!("buf_a"));

        type_str(&mut host, ":vsp\n", 10);
        let v_b = host.workspace().active_view_id().unwrap_or_else(|| panic!("v_b"));
        let (buf_b, _) = host
            .open_buffer(uri_b, "keep\nchanged_b\n", None, None, 20)
            .unwrap_or_else(|e| panic!("open b: {e}"));

        type_str(&mut host, ":diffthis\n", 30);
        feed_keys(&mut host, &[chord_ctrl('w'), chord_char('h')], 40);
        type_str(&mut host, ":diffthis\n", 50);
        assert!(
            host.workspace().buffer(buf_a).is_some_and(|b| !b.decorations().is_empty()),
            "precondition: buf_a should have diff decorations"
        );
        assert!(
            host.workspace().view(v_b).is_some_and(|v| !v.virtual_lines().is_empty()),
            "precondition: v_b should have filler virtual lines for only_a"
        );
        (host, v_a, buf_a, v_b, buf_b)
    };

    // 1. `:q` on v_a clears decorations on buf_a and buf_b, and virtual lines on surviving v_b
    let (mut host1, v_a1, buf_a1, v_b1, buf_b1) = setup_diff_pair();
    type_str(&mut host1, ":q\n", 60);
    assert!(host1.workspace().view(v_a1).is_none());
    assert!(
        host1.workspace().buffer(buf_a1).is_some_and(|b| b.decorations().is_empty()),
        "buf_a decorations must be cleared after closing diff view via :q"
    );
    assert!(
        host1.workspace().buffer(buf_b1).is_some_and(|b| b.decorations().is_empty()),
        "buf_b decorations must be cleared after closing partner diff view via :q"
    );
    assert!(
        host1.workspace().view(v_b1).is_some_and(|v| v.virtual_lines().is_empty()),
        "surviving v_b virtual lines must be cleared after :q"
    );

    // 2. `<C-w>c` on v_a clears decorations & virtual lines on surviving v_b
    let (mut host2, v_a2, buf_a2, v_b2, buf_b2) = setup_diff_pair();
    feed_keys(&mut host2, &[chord_ctrl('w'), chord_char('c')], 60);
    assert!(host2.workspace().view(v_a2).is_none());
    assert!(host2.workspace().buffer(buf_a2).is_some_and(|b| b.decorations().is_empty()));
    assert!(host2.workspace().buffer(buf_b2).is_some_and(|b| b.decorations().is_empty()));
    assert!(host2.workspace().view(v_b2).is_some_and(|v| v.virtual_lines().is_empty()));

    // 3. `:tabc` and `:tabo` across tabs clear decorations & virtual lines on surviving view/buffer
    let uri_t1 = Uri::mem("test/diff_tab1.txt").unwrap_or_else(|e| panic!("uri_t1: {e}"));
    let uri_t2 = Uri::mem("test/diff_tab2.txt").unwrap_or_else(|e| panic!("uri_t2: {e}"));
    let mut host_tab = setup_host_with_text(uri_t1, "same\nleft_extra\n");
    let vt1 = host_tab.workspace().active_view_id().unwrap_or_else(|| panic!("vt1"));
    let bt1 = host_tab.workspace().view(vt1).map(|v| v.buffer_id).unwrap_or_else(|| panic!("bt1"));
    type_str(&mut host_tab, ":diffthis\n:tabnew\n", 10);
    let (bt2, _) = host_tab
        .open_buffer(uri_t2, "same\n", None, None, 20)
        .unwrap_or_else(|e| panic!("open t2: {e}"));
    let vt2 = host_tab.workspace().active_view_id().unwrap_or_else(|| panic!("vt2"));
    type_str(&mut host_tab, ":diffthis\n", 30);
    assert!(host_tab.workspace().view(vt2).is_some_and(|v| !v.virtual_lines().is_empty()));
    // `:tabo` while vt2 is active closes tab 1 (vt1) without changing active_view_id
    type_str(&mut host_tab, ":tabo\n", 40);
    assert!(host_tab.workspace().view(vt1).is_none());
    assert!(
        host_tab.workspace().buffer(bt1).is_some_and(|b| b.decorations().is_empty()),
        "bt1 decorations must clear after :tabo"
    );
    assert!(
        host_tab.workspace().buffer(bt2).is_some_and(|b| b.decorations().is_empty()),
        "bt2 decorations must clear after :tabo"
    );
    assert!(
        host_tab.workspace().view(vt2).is_some_and(|v| v.virtual_lines().is_empty()),
        "surviving vt2 virtual lines must clear after :tabo"
    );

    // 4. `:diffsplit` when orig_view_id closes before SystemResponse::Read returns safely aborts
    let uri_file_a = Uri::file("/tmp/diff_guard/a.txt").unwrap_or_else(|e| panic!("fa: {e}"));
    let uri_file_b = Uri::file("/tmp/diff_guard/b.txt").unwrap_or_else(|e| panic!("fb: {e}"));
    let mut host_ds = setup_host_with_text(uri_file_a, "alpha\n");
    let orig_vid = host_ds.workspace().active_view_id().unwrap_or_else(|| panic!("orig_vid"));
    type_str(&mut host_ds, ":vsp\n", 10);
    feed_keys(&mut host_ds, &[chord_ctrl('w'), chord_char('h')], 20);
    assert_eq!(host_ds.workspace().active_view_id(), Some(orig_vid));
    type_str(&mut host_ds, ":diffsplit b.txt\n", 30);
    let reqs = host_ds.drain_system_requests();
    let read_id = reqs
        .iter()
        .find_map(|env| match &env.request {
            SystemRequest::Read { uri } if uri == &uri_file_b => Some(env.id.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected Read for b.txt"));
    // Close orig_vid before Read arrives
    type_str(&mut host_ds, ":q\n", 40);
    assert!(host_ds.workspace().view(orig_vid).is_none());
    let rev_b = BaseRevision::new(5, "hb");
    host_ds
        .handle_system_response(
            SystemResponseEnvelope::new(
                Some(read_id),
                SystemResponse::Read {
                    uri: uri_file_b.clone(),
                    content: "beta\n".to_owned(),
                    base_revision: rev_b.clone(),
                    metadata: FileMetadata {
                        uri: uri_file_b.clone(),
                        byte_len: 5,
                        modified_unix_ms: None,
                        base_revision: Some(rev_b),
                        is_dir: false,
                        readonly: false,
                    },
                },
            ),
            50,
        )
        .unwrap_or_else(|e| panic!("stale diffsplit response should not fail: {e}"));
    assert!(
        host_ds.workspace().buffer_id_for_uri(&uri_file_b).is_none(),
        "aborted diffsplit must not open b.txt after orig_view_id closed"
    );
}

#[test]
fn hlsearch_and_spell_lifecycle_across_noh_transactions_and_cycle_buffer() {
    let uri_a = Uri::mem("test/hls_a.txt").unwrap_or_else(|e| panic!("uri_a: {e}"));
    let uri_b = Uri::mem("test/hls_b.txt").unwrap_or_else(|e| panic!("uri_b: {e}"));
    let mut host = setup_host_with_text(uri_a, "test helo test\n");
    let buf_a = host.workspace().active_view().map(|v| v.buffer_id).unwrap_or_else(|| panic!("buf_a"));
    let (buf_b, _) = host
        .open_buffer(uri_b, "world test wrld test\n", None, None, 10)
        .unwrap_or_else(|e| panic!("open b: {e}"));

    // Switch to A, search `/test`, enable `:set spell`
    type_str(&mut host, ":bp\n", 20);
    assert_eq!(host.workspace().active_view().map(|v| v.buffer_id), Some(buf_a));
    type_str(&mut host, "/test\n:set spell\n", 30);

    let search_decs = |h: &HostBootstrap, bid: BufferId| -> Vec<(usize, usize)> {
        h.workspace()
            .buffer(bid)
            .map(|b| {
                b.decorations()
                    .iter()
                    .filter(|d| d.namespace == "mode_vim.search")
                    .map(|d| (d.start_byte, d.end_byte))
                    .collect()
            })
            .unwrap_or_default()
    };
    let spell_decs = |h: &HostBootstrap, bid: BufferId| -> usize {
        h.workspace()
            .buffer(bid)
            .map(|b| b.decorations().iter().filter(|d| d.namespace == "mode_vim.spell").count())
            .unwrap_or(0)
    };

    assert_eq!(search_decs(&host, buf_a).len(), 2);
    assert_eq!(spell_decs(&host, buf_a), 1); // `helo`

    // `:bn` to B updates BOTH hlsearch and spell on B immediately
    type_str(&mut host, ":bn\n", 50);
    assert_eq!(host.workspace().active_view().map(|v| v.buffer_id), Some(buf_b));
    assert_eq!(search_decs(&host, buf_b).len(), 2, ":bn must refresh hlsearch on B");
    assert_eq!(spell_decs(&host, buf_b), 1, ":bn must refresh spell on B (`wrld`)");

    // `:noh` from B clears `mode_vim.search` across ALL open buffers (both A and B)
    type_str(&mut host, ":noh\n", 70);
    assert!(search_decs(&host, buf_b).is_empty(), ":noh must clear B");
    assert!(search_decs(&host, buf_a).is_empty(), ":noh must also clear non-active A");

    // Search again, then `:set nohls` from B also clears both A and B
    type_str(&mut host, "/test\n:bp\n:bn\n", 90);
    assert_eq!(search_decs(&host, buf_a).len(), 2);
    assert_eq!(search_decs(&host, buf_b).len(), 2);
    type_str(&mut host, ":set nohls\n", 110);
    assert!(search_decs(&host, buf_b).is_empty());
    assert!(search_decs(&host, buf_a).is_empty(), ":set nohls must clear non-active A");

    // `on_transaction` refreshes `receipt.buffer_id` even when it is NOT active_buffer()
    type_str(&mut host, ":set hls\n/test\n:bp\n:bn\n", 130);
    assert_eq!(search_decs(&host, buf_b).len(), 2);
    assert_eq!(search_decs(&host, buf_a).len(), 2);
    // While B is active, edit non-active A to add another `test`
    let tx_a = Transaction::builder(buf_a)
        .origin(EditOrigin::Plugin("external".to_owned()))
        .replace(0, 0, "test ")
        .build();
    host.apply_transaction(tx_a, 150)
        .unwrap_or_else(|e| panic!("apply_transaction on non-active buf_a: {e}"));
    assert_eq!(
        search_decs(&host, buf_a).len(),
        3,
        "on_transaction must refresh hlsearch on receipt.buffer_id (buf_a)"
    );
}

#[test]
fn visual_block_and_global_clipboard_macros_readonly_marks_and_dot_repeat() {
    let uri = Uri::mem("test/vblock_all.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut ws = Workspace::new();
    ws.open_buffer(uri, "abcd\nefgh\nijkl\n", None, None)
        .unwrap_or_else(|e| panic!("open: {e}"));
    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(ModeVimPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("register mode_vim: {e}"));
    host.register_plugin(Box::new(slimvim_plugins::ClipboardPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("register clipboard: {e}"));

    // 1. Visual Block `"+y` and `"+d` sync clipboard outbox
    feed_keys(&mut host, &[chord_ctrl('v')], 10);
    type_str(&mut host, "jl\"+y", 20);
    assert_eq!(host.take_clipboard_outbox(), vec!["ab\nef".to_owned()]);
    assert_eq!(host.clipboard_text(), "ab\nef");

    type_str(&mut host, "gg0", 30);
    feed_keys(&mut host, &[chord_ctrl('v')], 40);
    type_str(&mut host, "jl\"+d", 50);
    assert_eq!(active_text(&host), "cd\ngh\nijkl\n");
    assert_eq!(host.take_clipboard_outbox(), vec!["ab\nef".to_owned()]);

    // Undo, test Visual Block `"ay` clears macro slot `a`, and `".y` triggers E354
    type_str(&mut host, "u", 60);
    assert_eq!(active_text(&host), "abcd\nefgh\nijkl\n");

    let mut h_mac = setup_host_with_text(
        Uri::mem("test/vblock_macro_clear.txt").unwrap_or_else(|e| panic!("uri_mac: {e}")),
        "0123\n4567\n",
    );
    type_str(&mut h_mac, "qa$q0", 10);
    // `<C-v>j"ay` yanks `"0\n4"` into `"a` and clears recorded macro `$`
    feed_keys(&mut h_mac, &[chord_ctrl('v')], 20);
    type_str(&mut h_mac, "j\"ayll", 30);
    assert_eq!(active_sel(&h_mac).head, 2);
    // Replaying `@a` runs `"0\n4"` (moves to col 0 via `0`, NOT col 3 via old `$` macro)
    type_str(&mut h_mac, "@a", 40);
    assert_eq!(active_sel(&h_mac).head, 0);

    feed_keys(&mut host, &[chord_ctrl('v')], 100);
    type_str(&mut host, "\".y", 110);
    assert!(host.status_message().is_some_and(|m| m.contains("E354")));

    // 2. `:g/pat/y +` and `:g/pat/d +` sync clipboard outbox, and `:g/pat/d a` clears macro `a`
    type_str(&mut host, ":g/cd/y +\n", 120);
    assert_eq!(host.take_clipboard_outbox(), vec!["abcd\n".to_owned()]);
    type_str(&mut host, ":g/gh/d +\n", 130);
    assert_eq!(host.take_clipboard_outbox(), vec!["efgh\n".to_owned()]);
    assert_eq!(active_text(&host), "abcd\nijkl\n");
    type_str(&mut host, "qa$q0:g/ijkl/d a\n", 140);
    assert_eq!(active_text(&host), "abcd\n");
    // Replaying `@a` runs `"ijkl\n"` (instead of old `$` macro), proving `:g/ijkl/d a` cleared macro `a`
    type_str(&mut host, "@a", 150);
    assert_ne!(active_sel(&host).head, 3);

    // 3. `vim.escape` from Visual Block records `'<` and `'>` marks
    let uri_m = Uri::mem("test/vblock_marks.txt").unwrap_or_else(|e| panic!("uri_m: {e}"));
    let mut h_marks = setup_host_with_text(uri_m, "1234\n5678\n90ab");
    type_str(&mut h_marks, "ggl", 10);
    feed_keys(&mut h_marks, &[chord_ctrl('v')], 20);
    type_str(&mut h_marks, "jl", 30);
    h_marks
        .dispatch_command("vim.escape", &[], 40)
        .unwrap_or_else(|e| panic!("vim.escape: {e}"));
    assert_eq!(h_marks.active_mode(), "normal");
    type_str(&mut h_marks, "G$`<", 50);
    assert_eq!(active_sel(&h_marks).head, 1); // row 0 col 1
    type_str(&mut h_marks, "`>", 60);
    assert_eq!(active_sel(&h_marks).head, 7); // row 1 col 2 ('7')

    // 4. Charwise Visual `zf` does NOT overwrite dot-repeat `.`
    let uri_zf = Uri::mem("test/v_zf.txt").unwrap_or_else(|e| panic!("uri_zf: {e}"));
    let mut h_zf = setup_host_with_text(uri_zf, "hello world\nfoo\n");
    type_str(&mut h_zf, "x", 10);
    assert_eq!(active_text(&h_zf), "ello world\nfoo\n");
    type_str(&mut h_zf, "vllzf", 20);
    type_str(&mut h_zf, "0.", 30);
    assert_eq!(active_text(&h_zf), "llo world\nfoo\n");

    // 5. Dot-repeat `.` works for Visual Block `d`, `x`, `c`, `s`, `r`, `~`, `u`, `U`, `>`, `<`, `I`, `A`
    let uri_r = Uri::mem("test/vblock_dot.txt").unwrap_or_else(|e| panic!("uri_r: {e}"));
    // `d` and `x`
    let mut h_d = setup_host_with_text(uri_r.clone(), "123456\nabcdef\n");
    feed_keys(&mut h_d, &[chord_ctrl('v')], 10);
    type_str(&mut h_d, "jldll.", 20);
    assert_eq!(active_text(&h_d), "34\ncd\n");
    let mut h_x = setup_host_with_text(uri_r.clone(), "123456\nabcdef\n");
    feed_keys(&mut h_x, &[chord_ctrl('v')], 10);
    type_str(&mut h_x, "jlxll.", 20);
    assert_eq!(active_text(&h_x), "34\ncd\n");
    // `r`
    let mut h_rep = setup_host_with_text(uri_r.clone(), "123456\nabcdef\n");
    feed_keys(&mut h_rep, &[chord_ctrl('v')], 10);
    type_str(&mut h_rep, "jlrzll.", 20);
    assert_eq!(active_text(&h_rep), "zzzz56\nzzzzef\n");
    // `~`, `U`, `u`
    let mut h_case = setup_host_with_text(uri_r.clone(), "aBcDeF\nGhIjKl\n");
    feed_keys(&mut h_case, &[chord_ctrl('v')], 10);
    type_str(&mut h_case, "jl~ll.", 20);
    assert_eq!(active_text(&h_case), "AbCdeF\ngHiJKl\n");
    type_str(&mut h_case, "gg0", 30);
    feed_keys(&mut h_case, &[chord_ctrl('v')], 40);
    type_str(&mut h_case, "jlUll.", 50);
    assert_eq!(active_text(&h_case), "ABCDeF\nGHIJKl\n");
    type_str(&mut h_case, "gg0", 60);
    feed_keys(&mut h_case, &[chord_ctrl('v')], 70);
    type_str(&mut h_case, "jlull.", 80);
    assert_eq!(active_text(&h_case), "abcdeF\nghijKl\n");
    // `>`, `<`
    let mut h_ind = setup_host_with_text(uri_r.clone(), "one\ntwo\nthree\nfour\n");
    feed_keys(&mut h_ind, &[chord_ctrl('v')], 10);
    type_str(&mut h_ind, "j>2j0.", 20);
    assert_eq!(active_text(&h_ind), "    one\n    two\n    three\n    four\n");
    type_str(&mut h_ind, "gg0", 30);
    feed_keys(&mut h_ind, &[chord_ctrl('v')], 40);
    type_str(&mut h_ind, "j<2j0.", 50);
    assert_eq!(active_text(&h_ind), "one\ntwo\nthree\nfour\n");
    // `I` and `A` and `c` and `s`
    let mut h_ins = setup_host_with_text(uri_r.clone(), "aa bb\ncc dd\n");
    feed_keys(&mut h_ins, &[chord_ctrl('v')], 10);
    type_str(&mut h_ins, "jI[\x1b4l.", 20);
    assert_eq!(active_text(&h_ins), "[aa [bb\n[cc [dd\n");

    let mut h_app = setup_host_with_text(uri_r.clone(), "aa bb\ncc dd\n");
    feed_keys(&mut h_app, &[chord_ctrl('v')], 10);
    type_str(&mut h_app, "jlA]\x1b2l.", 20);
    assert_eq!(active_text(&h_app), "aa] bb]\ncc] dd]\n");

    let mut h_chg = setup_host_with_text(uri_r.clone(), "aa bb\ncc dd\n");
    feed_keys(&mut h_chg, &[chord_ctrl('v')], 10);
    type_str(&mut h_chg, "jlcX\x1b2l.", 20);
    assert_eq!(active_text(&h_chg), "X X\nX X\n");

    let mut h_s = setup_host_with_text(uri_r, "aa bb\ncc dd\n");
    feed_keys(&mut h_s, &[chord_ctrl('v')], 10);
    type_str(&mut h_s, "jlsX\x1b2l.", 20);
    assert_eq!(active_text(&h_s), "X X\nX X\n");
}

#[test]
fn loclist_targets_owning_view_and_guards_closed_view() {
    // 1. Loclist for non-active view `v1` opens existing buffer into `v1`, NOT active `v2`
    let uri_a = Uri::mem("test/loc_v1.txt").unwrap_or_else(|e| panic!("uri_a: {e}"));
    let uri_b = Uri::mem("test/loc_v2.txt").unwrap_or_else(|e| panic!("uri_b: {e}"));
    let uri_c = Uri::mem("test/loc_target.txt").unwrap_or_else(|e| panic!("uri_c: {e}"));

    let mut host = setup_host_with_text(uri_a, "alpha needle\n");
    let v1 = host.workspace().active_view_id().unwrap_or_else(|| panic!("v1"));
    let (buf_c, _) = host
        .open_buffer(uri_c.clone(), "other\nneedle here\n", None, None, 10)
        .unwrap_or_else(|e| panic!("open c: {e}"));
    // Switch v1 back to uri_a, then populate v1's loclist with `needle` (matches uri_a and uri_c)
    type_str(&mut host, ":bp\n", 15);
    type_str(&mut host, ":lgrep needle\n", 20);
    // Open `:vsp` as v2 displaying uri_b
    type_str(&mut host, ":vsp\n", 30);
    let v2 = host.workspace().active_view_id().unwrap_or_else(|| panic!("v2"));
    let (buf_b, _) = host
        .open_buffer(uri_b, "untouched v2\n", None, None, 40)
        .unwrap_or_else(|e| panic!("open b: {e}"));
    assert_ne!(v1, v2);

    // Open loclist on v1 (`:lopen`), then externally focus v2 while overlay is open, or select entry for uri_c
    // Even simpler: open `:lopen` on v1, move to second item (uri_c), and press Enter — first verify v1 gets uri_c!
    // Also test when v2 is active before jump: focus v1, :lopen, focus v2 via workspace? Let's test via SystemResponse::Read!
    let uri_d = Uri::file("/tmp/loc_guard/d.txt").unwrap_or_else(|e| panic!("uri_d: {e}"));
    // Use `:lgrep` on v_left with an unopened file:// URI via SearchMatch
    let uri_e = Uri::file("/tmp/loc_guard/e.txt").unwrap_or_else(|e| panic!("uri_e: {e}"));
    let mut ws3 = Workspace::new();
    let (_, v_left) = ws3
        .open_buffer(uri_d.clone(), "left\n", None, None)
        .unwrap_or_else(|e| panic!("open d: {e}"));
    let mut h3 = HostBootstrap::new(ws3);
    h3.register_plugin(Box::new(ModeVimPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("reg: {e}"));
    // Populate v_left's loclist with uri_e via :lgrep with workspace_root
    let root = Uri::file("/tmp/loc_guard").unwrap_or_else(|e| panic!("root: {e}"));
    let mut cfg = ConfigFile::default();
    cfg.plugin_settings.insert(
        "mode_vim".to_owned(),
        serde_json::json!({ "workspace_root": root.as_str() }),
    );
    h3.apply_config(cfg, 5).unwrap_or_else(|e| panic!("cfg: {e}"));
    type_str(&mut h3, ":lgrep target\n", 10);
    let search_req = h3
        .drain_system_requests()
        .into_iter()
        .find_map(|env| matches!(env.request, SystemRequest::Search { .. }).then_some(env.id))
        .unwrap_or_else(|| panic!("expected Search request"));
    h3.handle_system_response(
        SystemResponseEnvelope::new(
            Some(search_req.clone()),
            SystemResponse::SearchMatch(SearchMatch {
                uri: uri_e.clone(),
                line_number: 2,
                column: 0,
                byte_offset: 5,
                line_text: "target line 2".to_owned(),
                submatches: vec![SearchSubmatch { start: 0, end: 6 }],
            }),
        ),
        20,
    )
    .unwrap_or_else(|e| panic!("search match: {e}"));
    h3.handle_system_response(
        SystemResponseEnvelope::new(
            Some(search_req),
            SystemResponse::SearchDone {
                total_matches: 1,
                truncated: false,
            },
        ),
        25,
    )
    .unwrap_or_else(|e| panic!("search done: {e}"));

    // Jump to loclist item 1 (triggers Read for uri_e with target_view = Some(v_left)), then split & close v_left before Read arrives
    type_str(&mut h3, ":ll 1\n", 30);
    let read_id = h3
        .drain_system_requests()
        .into_iter()
        .find_map(|env| match &env.request {
            SystemRequest::Read { uri } if uri == &uri_e => Some(env.id),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected Read for uri_e"));
    type_str(&mut h3, ":vsp\n", 40);
    let v_right = h3.workspace().active_view_id().unwrap_or_else(|| panic!("v_right"));
    feed_keys(&mut h3, &[chord_ctrl('w'), chord_char('h')], 50);
    assert_eq!(h3.workspace().active_view_id(), Some(v_left));
    type_str(&mut h3, ":q\n", 60);
    assert!(h3.workspace().view(v_left).is_none());
    assert_eq!(h3.workspace().active_view_id(), Some(v_right));

    // Read response arrives for closed v_left -> must NOT error with ViewNotFound or open into v_right
    let rev_e = BaseRevision::new(14, "he");
    h3.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_id),
            SystemResponse::Read {
                uri: uri_e.clone(),
                content: "one\ntarget line 2\n".to_owned(),
                base_revision: rev_e.clone(),
                metadata: FileMetadata {
                    uri: uri_e.clone(),
                    byte_len: 18,
                    modified_unix_ms: None,
                    base_revision: Some(rev_e),
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        70,
    )
    .unwrap_or_else(|e| panic!("closed loclist target_view must not error: {e}"));
    assert!(
        h3.workspace().buffer_id_for_uri(&uri_e).is_none(),
        "aborted loclist jump must not open uri_e into v_right"
    );

    // Also test non-active existing target_view: v_left has loclist pointing to already-open buf_c, while v_right is active
    // Focus v1, open `:lopen` (which stores target = Loclist(v1)), then switch focus to v2 via host.workspace_mut().focus_view(v2), then press Down + Enter
    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('h')], 60);
    assert_eq!(host.workspace().active_view_id(), Some(v1));
    type_str(&mut host, ":lopen\n", 70);
    // Select item 2 (uri_c)
    feed_keys(&mut host, &[chord_char('j')], 80);
    // Simulate focus changing to v2 behind the overlay before pressing Enter
    host.workspace_mut()
        .focus_view(v2)
        .unwrap_or_else(|e| panic!("focus v2: {e}"));
    feed_keys(&mut host, &[chord_key(KeyCode::Enter)], 90);
    assert_eq!(
        host.workspace().view(v1).map(|v| v.buffer_id),
        Some(buf_c),
        "loclist jump must open buf_c in owning view v1"
    );
    assert_eq!(
        host.workspace().view(v2).map(|v| v.buffer_id),
        Some(buf_b),
        "loclist jump for v1 must NOT clobber v2's buffer"
    );
}

#[test]
fn quit_allows_closing_split_on_dirty_buffer_when_another_view_displays_it() {
    let uri_a = Uri::mem("test/quit_a.txt").unwrap_or_else(|e| panic!("uri_a: {e}"));
    let uri_b = Uri::mem("test/quit_b.txt").unwrap_or_else(|e| panic!("uri_b: {e}"));
    let mut host = setup_host_with_text(uri_a, "hello\n");
    let v1 = host.workspace().active_view_id().unwrap_or_else(|| panic!("v1"));

    // Split on the same buffer and dirty it
    type_str(&mut host, ":vsp\n", 10);
    let v2 = host.workspace().active_view_id().unwrap_or_else(|| panic!("v2"));
    assert_ne!(v1, v2);
    type_str(&mut host, "x", 20);
    assert!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .is_some_and(Buffer::is_dirty)
    );

    // `:q` succeeds on v2 because v1 still displays the dirty buffer
    type_str(&mut host, ":q\n", 30);
    assert!(host.workspace().view(v2).is_none(), ":q must close split v2");
    assert_eq!(host.workspace().active_view_id(), Some(v1));

    // Open a second tab on the SAME dirty buffer -> `:q` on tab 2 closes tab 2's view cleanly
    type_str(&mut host, ":tabnew\n", 40);
    let v3 = host.workspace().active_view_id().unwrap_or_else(|| panic!("v3"));
    assert_ne!(v1, v3);
    type_str(&mut host, ":q\n", 50);
    assert!(host.workspace().view(v3).is_none(), ":q must close v3 when v1 in another tab holds dirty buffer");

    // Now v1 is the ONLY view holding the dirty buffer; split v4 with DIFFERENT buffer uri_b
    type_str(&mut host, ":vsp\n", 60);
    host.open_buffer(uri_b, "clean\n", None, None, 70)
        .unwrap_or_else(|e| panic!("open b: {e}"));
    feed_keys(&mut host, &[chord_ctrl('w'), chord_char('h')], 80);
    assert_eq!(host.workspace().active_view_id(), Some(v1));
    // `:q` on v1 MUST fail with E37 because no other view holds the dirty buffer
    type_str(&mut host, ":q\n", 90);
    assert!(host.workspace().view(v1).is_some(), ":q must refuse closing sole view of dirty buffer");
    assert!(host.status_message().is_some_and(|m| m.contains("E37")));
}

#[test]
fn spell_avoids_empty_clear_transactions_and_guards_suggestion_revision() {
    let uri = Uri::mem("test/spell_opt.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "hello world\n");
    let buf_id = host.workspace().active_view().map(|v| v.buffer_id).unwrap_or_else(|| panic!("buf_id"));

    // Enable `:set spell` on a buffer with NO misspellings
    type_str(&mut host, ":set spell\n", 10);
    // Insert a space (still 0 misspellings): should produce ONLY 1 transaction (the edit), NOT an extra ClearNamespace tx!
    let rep = host
        .dispatch_intent(EditIntent::KeyChord(chord_char('i')), 20)
        .unwrap_or_else(|e| panic!("enter insert: {e}"));
    assert!(rep.transactions.is_empty());
    let rep_char = host
        .dispatch_intent(EditIntent::KeyChord(chord_char(' ')), 30)
        .unwrap_or_else(|e| panic!("type space: {e}"));
    assert_eq!(
        rep_char.transactions.len(),
        1,
        "spell must not queue empty ClearNamespace tx when no spell decorations exist/changed: {:?}",
        rep_char.transactions
    );
    feed_keys(&mut host, &[chord_key(KeyCode::Escape)], 40);

    // Put a misspelling `helo`, open `z=`, mutate buffer underneath, then press `<Enter>` -> must abort cleanly!
    type_str(&mut host, "cchelo world\x1b0", 50);
    type_str(&mut host, "z=", 70);
    assert!(host.active_overlay().is_some(), "z= overlay must be open");
    let text_before_enter = active_text(&host);
    // Mutate buffer underneath while suggestion overlay is open
    let external_tx = Transaction::builder(buf_id)
        .origin(EditOrigin::Plugin("external".to_owned()))
        .replace(0, 0, "PREFIX ")
        .build();
    host.apply_transaction(external_tx, 80)
        .unwrap_or_else(|e| panic!("external tx: {e}"));
    assert_eq!(active_text(&host), format!("PREFIX {text_before_enter}"));

    feed_keys(&mut host, &[chord_key(KeyCode::Enter)], 90);
    assert!(host.active_overlay().is_none(), "stale suggestion overlay must close");
    assert_eq!(
        active_text(&host),
        format!("PREFIX {text_before_enter}"),
        "stale suggestion must NOT apply over modified buffer revision"
    );
    assert!(
        host.status_message().is_some_and(|m| m.contains("aborted")),
        "expected abort status message, got {:?}",
        host.status_message()
    );
}

#[test]
fn set_scrolloff_keeps_viewport_margin() {
    let uri = Uri::mem("test/scrolloff.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut text = String::new();
    for i in 0..50 {
        if i > 0 {
            text.push('\n');
        }
        text.push_str(&format!("line_{i:02}"));
    }
    let mut host = setup_host_with_text(uri, &text);
    let scroll_line = |h: &HostBootstrap| {
        h.workspace()
            .active_view()
            .map(|v| v.viewport.scroll_line)
            .unwrap_or(999)
    };
    let cursor_line = |h: &HostBootstrap| {
        h.workspace()
            .active_view()
            .and_then(|v| {
                h.workspace()
                    .buffer(v.buffer_id)
                    .map(|b| b.rope().byte_to_line(active_sel(h).head))
            })
            .unwrap_or(999)
    };

    // Default height_rows = 24. Set scrolloff=3.
    type_str(&mut host, ":set scrolloff=3\n", 10);
    assert_eq!(scroll_line(&host), 0);

    // Move down to line 20 (24 - 1 - 3 = 20): scroll_line stays 0 (lines 21, 22, 23 visible below)
    type_str(&mut host, "20j", 20);
    assert_eq!(cursor_line(&host), 20);
    assert_eq!(scroll_line(&host), 0);

    // Move down 1 more line to line 21: scroll_line must advance to 1 to keep 3-line bottom margin
    type_str(&mut host, "j", 30);
    assert_eq!(cursor_line(&host), 21);
    assert_eq!(scroll_line(&host), 1);

    // Jump to EOF (`G`, line 49): scroll_line clamps at 50 - 24 = 26 (does not scroll past EOF)
    type_str(&mut host, "G", 40);
    assert_eq!(cursor_line(&host), 49);
    assert_eq!(scroll_line(&host), 26);

    // Move up to line 29 (26 + 3 = 29): scroll_line stays 26 (lines 26, 27, 28 visible above)
    type_str(&mut host, "20k", 50);
    assert_eq!(cursor_line(&host), 29);
    assert_eq!(scroll_line(&host), 26);

    // Move up 1 more line to line 28: scroll_line must move to 25 to keep 3-line top margin
    type_str(&mut host, "k", 60);
    assert_eq!(cursor_line(&host), 28);
    assert_eq!(scroll_line(&host), 25);
}

#[test]
fn ex_command_aliases_parse_and_viewport_options_sync() {
    assert_eq!(ExCommand::parse(":Ex"), ExCommand::Explore);
    assert_eq!(ExCommand::parse(":Explore"), ExCommand::Explore);
    assert_eq!(ExCommand::parse(":Settings"), ExCommand::Settings);
    assert_eq!(ExCommand::parse(":Commands"), ExCommand::Commands);
    assert_eq!(ExCommand::parse(":commands"), ExCommand::Commands);
    assert_eq!(ExCommand::parse(":Palette"), ExCommand::Commands);
    assert_eq!(ExCommand::parse(":palette"), ExCommand::Commands);
    assert_eq!(ExCommand::parse(":colorscheme"), ExCommand::Colorscheme(None));
    assert_eq!(
        ExCommand::parse(":colo tokyonight-night"),
        ExCommand::Colorscheme(Some("tokyonight-night".to_owned()))
    );

    let uri = Uri::mem("test/rnu_scrolloff.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(uri, "one\ntwo\nthree\nfour");

    type_str(&mut host, ":set rnu\n", 10);
    assert!(
        host.workspace()
            .active_view()
            .is_some_and(|v| v.viewport.relativenumber)
    );

    type_str(&mut host, ":set scrolloff=4\n", 20);
    assert_eq!(
        host.workspace()
            .active_view()
            .map(|v| v.viewport.scrolloff),
        Some(4)
    );

    type_str(&mut host, ":set nornu\n", 30);
    assert!(
        host.workspace()
            .active_view()
            .is_some_and(|v| !v.viewport.relativenumber)
    );
}

#[test]
fn new_buffer_commands_enew_new_vnew_and_edit_nonexistent() {
    assert_eq!(ExCommand::parse(":ene"), ExCommand::Enew { force: false });
    assert_eq!(ExCommand::parse(":enew"), ExCommand::Enew { force: false });
    assert_eq!(ExCommand::parse(":ene!"), ExCommand::Enew { force: true });
    assert_eq!(ExCommand::parse(":enew!"), ExCommand::Enew { force: true });
    assert_eq!(ExCommand::parse(":new"), ExCommand::New { path: None });
    assert_eq!(
        ExCommand::parse(":new foo.rs"),
        ExCommand::New {
            path: Some("foo.rs".to_owned())
        }
    );
    assert_eq!(ExCommand::parse(":vne"), ExCommand::Vnew { path: None });
    assert_eq!(ExCommand::parse(":vnew"), ExCommand::Vnew { path: None });
    assert_eq!(
        ExCommand::parse(":vnew bar.ts"),
        ExCommand::Vnew {
            path: Some("bar.ts".to_owned())
        }
    );

    let base_uri = Uri::parse("file:///workspace/init.txt").unwrap_or_else(|e| panic!("uri: {e}"));
    let mut host = setup_host_with_text(base_uri.clone(), "initial");

    // `:enew` on clean buffer opens mem://untitled-1
    type_str(&mut host, ":enew\n", 10);
    let u1 = Uri::mem("untitled-1").unwrap_or_else(|e| panic!("u1: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.uri()),
        Some(&u1)
    );
    assert_eq!(active_text(&host), "");
    assert_eq!(host.status_message(), Some("New buffer"));

    // Dirty the buffer; `:enew` without `!` must be blocked with E37
    type_str(&mut host, "iunsaved\x1b", 40);
    assert!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .is_some_and(Buffer::is_dirty)
    );
    type_str(&mut host, ":enew\n", 70);
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.uri()),
        Some(&u1)
    );
    assert_eq!(
        host.status_message(),
        Some("E37: No write since last change (add ! to override)")
    );

    // `:enew!` overrides dirty check and opens mem://untitled-2
    type_str(&mut host, ":enew!\n", 100);
    let u2 = Uri::mem("untitled-2").unwrap_or_else(|e| panic!("u2: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.uri()),
        Some(&u2)
    );

    // `:new` creates a split with mem://untitled-3 without clobbering the previous view's buffer
    let prev_view = host.workspace().active_view_id().unwrap_or_else(|| panic!("active view"));
    type_str(&mut host, ":new\n", 130);
    let u3 = Uri::mem("untitled-3").unwrap_or_else(|e| panic!("u3: {e}"));
    let new_view = host.workspace().active_view_id().unwrap_or_else(|| panic!("new view"));
    assert_ne!(new_view, prev_view);
    assert_eq!(
        host.workspace()
            .view(prev_view)
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.uri()),
        Some(&u2)
    );
    assert_eq!(
        host.workspace()
            .view(new_view)
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.uri()),
        Some(&u3)
    );

    // `:vnew` creates a vertical split with mem://untitled-4
    type_str(&mut host, ":vnew\n", 160);
    let u4 = Uri::mem("untitled-4").unwrap_or_else(|e| panic!("u4: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.uri()),
        Some(&u4)
    );
    assert_eq!(host.workspace().view_count(), 3);

    // `:e /workspace/fresh.rs` where file does not exist on disk -> ErrorCode::NotFound opens clean empty buffer
    type_str(&mut host, ":e /workspace/fresh.rs\n", 200);
    let reqs = host.drain_system_requests();
    assert_eq!(reqs.len(), 1);
    let read_req = reqs.first().unwrap_or_else(|| panic!("read req"));
    let fresh_uri = Uri::parse("file:///workspace/fresh.rs").unwrap_or_else(|e| panic!("fresh: {e}"));
    assert!(matches!(
        &read_req.request,
        SystemRequest::Read { uri } if uri == &fresh_uri
    ));
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_req.id.clone()),
            SystemResponse::Error(slimvim_protocol::ProtocolError {
                code: slimvim_protocol::ErrorCode::NotFound,
                message: "not found".to_owned(),
                retryable: false,
            }),
        ),
        240,
    )
    .unwrap_or_else(|e| panic!("notfound resp: {e}"));

    let fresh_buf = host
        .workspace()
        .active_view()
        .and_then(|v| host.workspace().buffer(v.buffer_id))
        .unwrap_or_else(|| panic!("fresh buf"));
    assert_eq!(fresh_buf.uri(), &fresh_uri);
    assert!(!fresh_buf.is_dirty());
    assert_eq!(fresh_buf.text(), "");
    assert_eq!(fresh_buf.base_revision(), None);
    assert!(fresh_buf.syntax().is_some());
    assert_eq!(host.status_message(), Some("\"/workspace/fresh.rs\" [New File]"));

    // `:vnew /workspace/split_new.rs` splits and handles NotFound
    let before_vnew_view = host.workspace().active_view_id().unwrap_or_else(|| panic!("v"));
    type_str(&mut host, ":vnew /workspace/split_new.rs\n", 280);
    let vnew_view = host.workspace().active_view_id().unwrap_or_else(|| panic!("v2"));
    assert_ne!(vnew_view, before_vnew_view);
    assert_eq!(
        host.workspace()
            .view(before_vnew_view)
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.uri()),
        Some(&fresh_uri)
    );
    let vnew_reqs = host.drain_system_requests();
    assert_eq!(vnew_reqs.len(), 1);
    let vnew_req = vnew_reqs.first().unwrap_or_else(|| panic!("vnew req"));
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(vnew_req.id.clone()),
            SystemResponse::Error(slimvim_protocol::ProtocolError {
                code: slimvim_protocol::ErrorCode::NotFound,
                message: "missing".to_owned(),
                retryable: false,
            }),
        ),
        310,
    )
    .unwrap_or_else(|e| panic!("vnew notfound: {e}"));
    let split_new_uri =
        Uri::parse("file:///workspace/split_new.rs").unwrap_or_else(|e| panic!("split_new: {e}"));
    assert_eq!(
        host.workspace()
            .view(vnew_view)
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.uri()),
        Some(&split_new_uri)
    );
}

#[test]
fn write_path_saveas_reanchors_mem_buffer_and_ex_prefill() {
    assert_eq!(
        ExCommand::parse(":w out.rs"),
        ExCommand::Write {
            path: Some("out.rs".to_owned())
        }
    );
    assert_eq!(
        ExCommand::parse(":write out.rs"),
        ExCommand::Write {
            path: Some("out.rs".to_owned())
        }
    );
    assert_eq!(
        ExCommand::parse(":wq out.rs"),
        ExCommand::WriteQuit {
            path: Some("out.rs".to_owned())
        }
    );
    assert_eq!(
        ExCommand::parse(":sav copy.rs"),
        ExCommand::SaveAs {
            path: "copy.rs".to_owned()
        }
    );
    assert_eq!(
        ExCommand::parse(":saveas copy.rs"),
        ExCommand::SaveAs {
            path: "copy.rs".to_owned()
        }
    );

    let mem_uri = Uri::mem("untitled-1").unwrap_or_else(|e| panic!("mem: {e}"));
    let mut host = setup_host_with_text(mem_uri.clone(), "");
    let mut cfg = ConfigFile::default();
    cfg.plugin_settings.insert(
        "mode_vim".to_owned(),
        serde_json::json!({ "workspace_root": "file:///workspace" }),
    );
    host.apply_config(cfg, 1)
        .unwrap_or_else(|e| panic!("apply config: {e}"));

    type_str(&mut host, "ifn main() {}\x1b", 10);

    // `:w` without path on mem:// shows E32 and sends no WriteCas
    type_str(&mut host, ":w\n", 40);
    assert!(host.drain_system_requests().is_empty());
    assert_eq!(
        host.status_message(),
        Some("E32: No file name (use :w <path>)")
    );

    // `vim.ex_prefill` opens command line pre-populated with "w "
    host.dispatch_command("vim.ex_prefill", &["w ".to_owned()], 60)
        .unwrap_or_else(|e| panic!("ex_prefill: {e}"));
    assert_eq!(host.active_mode(), "command");
    let ov = host.active_overlay().unwrap_or_else(|| panic!("overlay"));
    assert_eq!(ov.prompt, ":");
    assert_eq!(ov.input, "w ");

    // Completing the path with `out.rs\n` writes to file:///workspace/out.rs
    type_str(&mut host, "out.rs\n", 80);
    let reqs = host.drain_system_requests();
    assert_eq!(reqs.len(), 1);
    let req = reqs.first().unwrap_or_else(|| panic!("write req"));
    let out_uri = Uri::parse("file:///workspace/out.rs").unwrap_or_else(|e| panic!("out: {e}"));
    assert!(matches!(
        &req.request,
        SystemRequest::WriteCas {
            uri,
            expected_base: None,
            content
        } if uri == &out_uri && content == "fn main() {}"
    ));

    let rev1 = BaseRevision::new(12, "hash1");
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(req.id.clone()),
            SystemResponse::WriteCasOk {
                uri: out_uri.clone(),
                base_revision: rev1.clone(),
                metadata: FileMetadata {
                    uri: out_uri.clone(),
                    byte_len: 12,
                    modified_unix_ms: None,
                    base_revision: Some(rev1.clone()),
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        120,
    )
    .unwrap_or_else(|e| panic!("write ok: {e}"));

    assert_eq!(host.workspace().buffer_id_for_uri(&mem_uri), None);
    let out_buf_id = host
        .workspace()
        .buffer_id_for_uri(&out_uri)
        .unwrap_or_else(|| panic!("out_uri not indexed"));
    let out_buf = host
        .workspace()
        .buffer(out_buf_id)
        .unwrap_or_else(|| panic!("out_buf missing"));
    assert_eq!(out_buf.uri(), &out_uri);
    assert!(!out_buf.is_dirty());
    assert_eq!(out_buf.base_revision(), Some(&rev1));
    assert!(out_buf.syntax().is_some());

    // Subsequent `:w` uses the new URI and new BaseRevision
    type_str(&mut host, "A;\x1b:w\n", 150);
    let reqs2 = host.drain_system_requests();
    assert_eq!(reqs2.len(), 1);
    let req2 = reqs2.first().unwrap_or_else(|| panic!("write req2"));
    assert!(matches!(
        &req2.request,
        SystemRequest::WriteCas {
            uri,
            expected_base: Some(base),
            content
        } if uri == &out_uri && base == &rev1 && content == "fn main() {};"
    ));

    let rev2 = BaseRevision::new(13, "hash2");
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(req2.id.clone()),
            SystemResponse::WriteCasOk {
                uri: out_uri.clone(),
                base_revision: rev2.clone(),
                metadata: FileMetadata {
                    uri: out_uri.clone(),
                    byte_len: 13,
                    modified_unix_ms: None,
                    base_revision: Some(rev2.clone()),
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        180,
    )
    .unwrap_or_else(|e| panic!("write ok2: {e}"));

    // `:saveas copy.txt` writes with expected_base: None and re-anchors buffer URI
    type_str(&mut host, ":saveas copy.txt\n", 210);
    let reqs3 = host.drain_system_requests();
    assert_eq!(reqs3.len(), 1);
    let req3 = reqs3.first().unwrap_or_else(|| panic!("saveas req"));
    let copy_uri = Uri::parse("file:///workspace/copy.txt").unwrap_or_else(|e| panic!("copy: {e}"));
    assert!(matches!(
        &req3.request,
        SystemRequest::WriteCas {
            uri,
            expected_base: None,
            content
        } if uri == &copy_uri && content == "fn main() {};"
    ));

    let rev3 = BaseRevision::new(13, "hash3");
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(req3.id.clone()),
            SystemResponse::WriteCasOk {
                uri: copy_uri.clone(),
                base_revision: rev3.clone(),
                metadata: FileMetadata {
                    uri: copy_uri.clone(),
                    byte_len: 13,
                    modified_unix_ms: None,
                    base_revision: Some(rev3.clone()),
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        240,
    )
    .unwrap_or_else(|e| panic!("saveas ok: {e}"));

    assert_eq!(host.workspace().buffer_id_for_uri(&out_uri), None);
    let copy_buf = host
        .workspace()
        .buffer(out_buf_id)
        .unwrap_or_else(|| panic!("copy buf"));
    assert_eq!(copy_buf.uri(), &copy_uri);
    assert!(!copy_buf.is_dirty());
    assert_eq!(copy_buf.base_revision(), Some(&rev3));
    assert!(copy_buf.syntax().is_none());

    // `:wq out2.txt` on a split `mem://` buffer renames buffer, marks clean, and closes split
    type_str(&mut host, ":new\n", 260);
    assert_eq!(host.workspace().view_count(), 2);
    type_str(&mut host, "isplit text\x1b:wq out2.txt\n", 290);
    let reqs4 = host.drain_system_requests();
    assert_eq!(reqs4.len(), 1);
    let req4 = reqs4.first().unwrap_or_else(|| panic!("wq req4"));
    let out2_uri = Uri::parse("file:///workspace/out2.txt").unwrap_or_else(|e| panic!("out2: {e}"));
    let rev4 = BaseRevision::new(10, "hash4");
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(req4.id.clone()),
            SystemResponse::WriteCasOk {
                uri: out2_uri.clone(),
                base_revision: rev4.clone(),
                metadata: FileMetadata {
                    uri: out2_uri.clone(),
                    byte_len: 10,
                    modified_unix_ms: None,
                    base_revision: Some(rev4.clone()),
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        330,
    )
    .unwrap_or_else(|e| panic!("wq ok4: {e}"));
    assert_eq!(host.workspace().view_count(), 1);
    let out2_id = host
        .workspace()
        .buffer_id_for_uri(&out2_uri)
        .unwrap_or_else(|| panic!("out2_uri missing"));
    let out2_buf = host
        .workspace()
        .buffer(out2_id)
        .unwrap_or_else(|| panic!("out2_buf missing"));
    assert!(!out2_buf.is_dirty());
    assert_eq!(out2_buf.base_revision(), Some(&rev4));

    // `:saveas` onto an already-open buffer's URI is rejected with E139 before sending WriteCas
    type_str(&mut host, ":saveas out2.txt\n", 360);
    assert!(host.drain_system_requests().is_empty());
    assert!(
        host.status_message()
            .is_some_and(|m| m.starts_with("E139: File is loaded in another buffer"))
    );
}
