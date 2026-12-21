#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use slimvim_core::{
    DeleteDirection, EditIntent, KeyChord, KeyCode, KeyModifiers, TextIntent, Workspace,
};
use slimvim_plugins::{
    FILE_BROWSER_OVERLAY_ID, FileBrowserPlugin, FocusTarget, HostBootstrap, ModeVimPlugin,
    OverlayKind,
};
use slimvim_protocol::{
    BaseRevision, ConfigFile, ErrorCode, FileMetadata, ProtocolError, RequestId, SystemRequest,
    SystemResponse, SystemResponseEnvelope, Uri,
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

fn file_uri(path: &str) -> Uri {
    Uri::file(path).unwrap_or_else(|e| panic!("file uri: {e}"))
}

fn make_meta(path: &str, is_dir: bool, byte_len: u64) -> FileMetadata {
    FileMetadata {
        uri: file_uri(path),
        byte_len,
        modified_unix_ms: None,
        base_revision: None,
        is_dir,
        readonly: false,
    }
}

fn test_host_with_root(root_path: &str) -> HostBootstrap {
    let mut ws = Workspace::new();
    ws.open_buffer(
        file_uri(&format!("{root_path}/main.rs")),
        "fn main() {}\n",
        Some(BaseRevision::new(13, "sha-main")),
        None,
    )
    .unwrap_or_else(|e| panic!("open buffer: {e}"));
    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(ModeVimPlugin::new()), 1)
        .unwrap_or_else(|e| panic!("register mode_vim: {e}"));
    host.register_plugin(
        Box::new(FileBrowserPlugin::new().with_root_uri(file_uri(root_path))),
        2,
    )
    .unwrap_or_else(|e| panic!("register file_browser: {e}"));
    host
}

fn pop_list_request(host: &mut HostBootstrap) -> (RequestId, Uri) {
    let reqs = host.drain_system_requests();
    for env in reqs {
        if let SystemRequest::List { uri, recursive } = env.request {
            assert!(!recursive, "file browser must use non-recursive List");
            return (env.id, uri);
        }
    }
    panic!("expected SystemRequest::List");
}

fn feed_list(host: &mut HostBootstrap, req_id: RequestId, dir: &str, entries: Vec<FileMetadata>, ts: u64) {
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(req_id),
            SystemResponse::List {
                uri: file_uri(dir),
                entries,
            },
        ),
        ts,
    )
    .unwrap_or_else(|e| panic!("handle List: {e}"));
}

#[test]
fn space_e_opens_sorts_dirs_first_navigates_and_clamps_at_workspace_root() {
    let mut host = test_host_with_root("/workspace");

    // Trigger `<Space> e` in normal mode
    host.dispatch_intent(EditIntent::KeyChord(char_chord(' ')), 10)
        .unwrap_or_else(|e| panic!("space: {e}"));
    host.dispatch_intent(EditIntent::KeyChord(char_chord('e')), 20)
        .unwrap_or_else(|e| panic!("e: {e}"));

    assert!(matches!(
        host.focus_target(),
        FocusTarget::Overlay(id) if id == FILE_BROWSER_OVERLAY_ID
    ));
    let (list_id, list_uri) = pop_list_request(&mut host);
    assert_eq!(list_uri, file_uri("/workspace"));

    feed_list(
        &mut host,
        list_id,
        "/workspace",
        vec![
            make_meta("/workspace/zebra.txt", false, 42),
            make_meta("/workspace/src", true, 0),
            make_meta("/workspace/alpha.rs", false, 128),
            make_meta("/workspace/docs", true, 0),
        ],
        30,
    );

    let overlay = host.active_overlay().unwrap_or_else(|| panic!("overlay"));
    assert_eq!(overlay.kind, OverlayKind::Modal);
    // At workspace root: no `../`, directories sorted first alphabetically, then files
    let labels: Vec<&str> = overlay.items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, vec!["docs/", "src/", "alpha.rs", "zebra.txt"]);
    let details: Vec<Option<&str>> = overlay.items.iter().map(|i| i.detail.as_deref()).collect();
    assert_eq!(
        details,
        vec![Some("dir"), Some("dir"), Some("128 B"), Some("42 B")]
    );

    // Move down to `src/` with `j`, enter directory with `<Enter>`
    host.dispatch_intent(EditIntent::KeyChord(char_chord('j')), 40)
        .unwrap_or_else(|e| panic!("j: {e}"));
    host.dispatch_intent(EditIntent::KeyChord(chord(KeyCode::Enter)), 50)
        .unwrap_or_else(|e| panic!("enter dir: {e}"));

    let (sub_list_id, sub_uri) = pop_list_request(&mut host);
    assert_eq!(sub_uri, file_uri("/workspace/src"));
    feed_list(
        &mut host,
        sub_list_id,
        "/workspace/src",
        vec![
            make_meta("/workspace/src/lib.rs", false, 256),
            make_meta("/workspace/src/nested", true, 0),
        ],
        60,
    );

    let sub_overlay = host.active_overlay().unwrap_or_else(|| panic!("sub overlay"));
    let sub_labels: Vec<&str> = sub_overlay.items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(sub_labels, vec!["../", "nested/", "lib.rs"]);

    // Navigate up with `-`
    host.dispatch_intent(EditIntent::KeyChord(char_chord('-')), 70)
        .unwrap_or_else(|e| panic!("-: {e}"));
    let (up_list_id, up_uri) = pop_list_request(&mut host);
    assert_eq!(up_uri, file_uri("/workspace"));
    feed_list(
        &mut host,
        up_list_id,
        "/workspace",
        vec![make_meta("/workspace/src", true, 0)],
        80,
    );

    // Pressing `-` or `<Backspace>` at workspace root must clamp and emit no List
    host.dispatch_intent(EditIntent::KeyChord(char_chord('-')), 90)
        .unwrap_or_else(|e| panic!("- at root: {e}"));
    host.dispatch_intent(EditIntent::KeyChord(chord(KeyCode::Backspace)), 100)
        .unwrap_or_else(|e| panic!("bs at root: {e}"));
    assert!(host.drain_system_requests().is_empty());

    // `q` closes the overlay
    host.dispatch_intent(EditIntent::KeyChord(char_chord('q')), 110)
        .unwrap_or_else(|e| panic!("q: {e}"));
    assert!(host.active_overlay().is_none());
    assert!(matches!(host.focus_target(), FocusTarget::BufferView(_)));
}

#[test]
fn filter_submode_edits_query_and_escape_exits_then_closes() {
    let mut host = test_host_with_root("/workspace");
    host.dispatch_command("file_browser.toggle", &[], 10)
        .unwrap_or_else(|e| panic!("toggle open: {e}"));
    let (list_id, _) = pop_list_request(&mut host);
    feed_list(
        &mut host,
        list_id,
        "/workspace",
        vec![
            make_meta("/workspace/Cargo.toml", false, 99),
            make_meta("/workspace/main.rs", false, 13),
            make_meta("/workspace/readme.md", false, 50),
        ],
        20,
    );

    // Enter `/` filter sub-mode and type "carg" then backspace
    host.dispatch_intent(EditIntent::KeyChord(char_chord('/')), 30)
        .unwrap_or_else(|e| panic!("/: {e}"));
    for c in ['c', 'a', 'r', 'g'] {
        host.dispatch_intent(EditIntent::KeyChord(char_chord(c)), 31)
            .unwrap_or_else(|e| panic!("type {c}: {e}"));
    }
    let filtered = host.active_overlay().unwrap_or_else(|| panic!("filtered"));
    assert_eq!(filtered.prompt, "/");
    assert_eq!(filtered.input, "carg");
    assert_eq!(
        filtered.items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
        vec!["Cargo.toml"]
    );

    // Backspace edits filter via KeyCode and TextIntent
    host.dispatch_intent(EditIntent::KeyChord(chord(KeyCode::Backspace)), 35)
        .unwrap_or_else(|e| panic!("bs: {e}"));
    assert_eq!(
        host.active_overlay().map(|o| o.input.as_str()),
        Some("car")
    );
    host.dispatch_intent(
        EditIntent::Text(TextIntent::Insert {
            text: "g".to_owned(),
        }),
        36,
    )
    .unwrap_or_else(|e| panic!("text insert: {e}"));
    assert_eq!(
        host.active_overlay().map(|o| o.input.as_str()),
        Some("carg")
    );
    host.dispatch_intent(
        EditIntent::Text(TextIntent::Delete {
            range: None,
            direction: DeleteDirection::Backward,
        }),
        37,
    )
    .unwrap_or_else(|e| panic!("text delete: {e}"));
    assert_eq!(
        host.active_overlay().map(|o| o.input.as_str()),
        Some("car")
    );

    // First `<Esc>` clears filter and exits filter mode while keeping overlay open
    host.dispatch_intent(EditIntent::KeyChord(chord(KeyCode::Escape)), 40)
        .unwrap_or_else(|e| panic!("esc filter: {e}"));
    let cleared = host.active_overlay().unwrap_or_else(|| panic!("cleared"));
    assert_eq!(cleared.input, "");
    assert_eq!(cleared.items.len(), 3);

    // Second `<Esc>` closes overlay
    host.dispatch_intent(EditIntent::KeyChord(chord(KeyCode::Escape)), 50)
        .unwrap_or_else(|e| panic!("esc close: {e}"));
    assert!(host.active_overlay().is_none());
}

#[test]
fn create_rename_and_delete_emit_system_requests_and_refresh() {
    let mut host = test_host_with_root("/workspace");
    host.dispatch_command("file_browser.open", &[], 10)
        .unwrap_or_else(|e| panic!("open: {e}"));
    let (list_id, _) = pop_list_request(&mut host);
    feed_list(
        &mut host,
        list_id,
        "/workspace",
        vec![make_meta("/workspace/main.rs", false, 13)],
        20,
    );

    // 1. Create file via `a` prompt -> WriteCas { expected_base: None, content: "" }
    host.dispatch_intent(EditIntent::KeyChord(char_chord('a')), 30)
        .unwrap_or_else(|e| panic!("a: {e}"));
    for c in "new.txt".chars() {
        host.dispatch_intent(EditIntent::KeyChord(char_chord(c)), 31)
            .unwrap_or_else(|e| panic!("type {c}: {e}"));
    }
    host.dispatch_intent(EditIntent::KeyChord(chord(KeyCode::Enter)), 32)
        .unwrap_or_else(|e| panic!("enter create: {e}"));

    let reqs = host.drain_system_requests();
    let create_req_id = match reqs.first() {
        Some(env) => match &env.request {
            SystemRequest::WriteCas {
                uri,
                expected_base,
                content,
            } => {
                assert_eq!(uri, &file_uri("/workspace/new.txt"));
                assert_eq!(expected_base, &None);
                assert_eq!(content, "");
                env.id.clone()
            }
            other => panic!("expected WriteCas, got {other:?}"),
        },
        None => panic!("expected WriteCas request"),
    };

    let created_base = BaseRevision::new(0, "sha-empty");
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(create_req_id),
            SystemResponse::WriteCasOk {
                uri: file_uri("/workspace/new.txt"),
                base_revision: created_base.clone(),
                metadata: make_meta("/workspace/new.txt", false, 0),
            },
        ),
        40,
    )
    .unwrap_or_else(|e| panic!("WriteCasOk: {e}"));

    // Refreshes listing and opens the newly created file
    let (refresh_id, refresh_uri) = pop_list_request(&mut host);
    assert_eq!(refresh_uri, file_uri("/workspace"));
    feed_list(
        &mut host,
        refresh_id,
        "/workspace",
        vec![
            make_meta("/workspace/main.rs", false, 13),
            make_meta("/workspace/new.txt", false, 0),
        ],
        45,
    );
    assert!(host.active_overlay().is_none());
    let active_buf_uri = host
        .workspace()
        .active_view()
        .and_then(|v| host.workspace().buffer(v.buffer_id))
        .map(|b| b.uri().clone());
    assert_eq!(active_buf_uri, Some(file_uri("/workspace/new.txt")));

    // 2. Re-open browser, select `new.txt`, press `r` to rename to `renamed.txt`
    host.dispatch_command("file_browser.open", &[], 50)
        .unwrap_or_else(|e| panic!("reopen: {e}"));
    let (list2, _) = pop_list_request(&mut host);
    feed_list(
        &mut host,
        list2,
        "/workspace",
        vec![
            make_meta("/workspace/main.rs", false, 13),
            make_meta("/workspace/new.txt", false, 0),
        ],
        55,
    );
    host.dispatch_command("file_browser.select_index", &["1".to_owned()], 56)
        .unwrap_or_else(|e| panic!("select 1: {e}"));
    host.dispatch_intent(EditIntent::KeyChord(char_chord('r')), 57)
        .unwrap_or_else(|e| panic!("r: {e}"));
    assert_eq!(
        host.active_overlay().map(|o| o.input.as_str()),
        Some("new.txt")
    );
    for _ in 0.."new.txt".len() {
        host.dispatch_intent(EditIntent::KeyChord(chord(KeyCode::Backspace)), 58)
            .unwrap_or_else(|e| panic!("bs rename: {e}"));
    }
    for c in "renamed.txt".chars() {
        host.dispatch_intent(EditIntent::KeyChord(char_chord(c)), 59)
            .unwrap_or_else(|e| panic!("type rename {c}: {e}"));
    }
    host.dispatch_intent(EditIntent::KeyChord(chord(KeyCode::Enter)), 60)
        .unwrap_or_else(|e| panic!("confirm rename: {e}"));

    let rename_reqs = host.drain_system_requests();
    let rename_req_id = match rename_reqs.first() {
        Some(env) => match &env.request {
            SystemRequest::Rename { from, to } => {
                assert_eq!(from, &file_uri("/workspace/new.txt"));
                assert_eq!(to, &file_uri("/workspace/renamed.txt"));
                env.id.clone()
            }
            other => panic!("expected Rename, got {other:?}"),
        },
        None => panic!("expected Rename request"),
    };
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(rename_req_id),
            SystemResponse::RenameOk {
                from: file_uri("/workspace/new.txt"),
                to: file_uri("/workspace/renamed.txt"),
            },
        ),
        65,
    )
    .unwrap_or_else(|e| panic!("RenameOk: {e}"));

    let (post_rename_list, _) = pop_list_request(&mut host);
    feed_list(
        &mut host,
        post_rename_list,
        "/workspace",
        vec![
            make_meta("/workspace/main.rs", false, 13),
            make_meta("/workspace/renamed.txt", false, 0),
        ],
        70,
    );

    // 3. Delete confirmation (`d` -> `n` cancels, `d` -> `y` removes & refreshes)
    host.dispatch_command("file_browser.select_index", &["1".to_owned()], 72)
        .unwrap_or_else(|e| panic!("select 1: {e}"));
    host.dispatch_intent(EditIntent::KeyChord(char_chord('d')), 73)
        .unwrap_or_else(|e| panic!("d: {e}"));
    assert!(
        host.active_overlay()
            .is_some_and(|o| o.prompt.contains("delete renamed.txt?"))
    );
    host.dispatch_intent(EditIntent::KeyChord(char_chord('n')), 74)
        .unwrap_or_else(|e| panic!("n cancel: {e}"));
    assert!(host.drain_system_requests().is_empty());

    host.dispatch_intent(EditIntent::KeyChord(char_chord('d')), 75)
        .unwrap_or_else(|e| panic!("d again: {e}"));
    host.dispatch_intent(EditIntent::KeyChord(char_chord('y')), 76)
        .unwrap_or_else(|e| panic!("y confirm: {e}"));

    let remove_reqs = host.drain_system_requests();
    let remove_req_id = match remove_reqs.first() {
        Some(env) => match &env.request {
            SystemRequest::Remove { uri } => {
                assert_eq!(uri, &file_uri("/workspace/renamed.txt"));
                env.id.clone()
            }
            other => panic!("expected Remove, got {other:?}"),
        },
        None => panic!("expected Remove request"),
    };
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(remove_req_id),
            SystemResponse::RemoveOk {
                uri: file_uri("/workspace/renamed.txt"),
            },
        ),
        80,
    )
    .unwrap_or_else(|e| panic!("RemoveOk: {e}"));
    let (post_remove_list, _) = pop_list_request(&mut host);
    feed_list(
        &mut host,
        post_remove_list,
        "/workspace",
        vec![make_meta("/workspace/main.rs", false, 13)],
        85,
    );
    assert_eq!(
        host.active_overlay().map(|o| o.items.len()),
        Some(1)
    );
}

#[test]
fn splits_s_and_v_open_selected_file_in_horizontal_and_vertical_splits() {
    let mut host = test_host_with_root("/workspace");
    assert_eq!(host.workspace().view_count(), 1);

    // Open browser and select `other.rs`, press `s` for horizontal split
    host.dispatch_command("file_browser.open", &[], 10)
        .unwrap_or_else(|e| panic!("open: {e}"));
    let (list_id, _) = pop_list_request(&mut host);
    feed_list(
        &mut host,
        list_id,
        "/workspace",
        vec![
            make_meta("/workspace/main.rs", false, 13),
            make_meta("/workspace/other.rs", false, 20),
        ],
        20,
    );
    host.dispatch_command("file_browser.scroll", &["1".to_owned()], 25)
        .unwrap_or_else(|e| panic!("scroll 1: {e}"));
    host.dispatch_intent(EditIntent::KeyChord(char_chord('s')), 30)
        .unwrap_or_else(|e| panic!("s split: {e}"));

    assert!(host.active_overlay().is_none());
    let read_reqs = host.drain_system_requests();
    let read_id = match read_reqs.first() {
        Some(env) => match &env.request {
            SystemRequest::Read { uri } => {
                assert_eq!(uri, &file_uri("/workspace/other.rs"));
                env.id.clone()
            }
            other => panic!("expected Read, got {other:?}"),
        },
        None => panic!("expected Read request"),
    };
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_id),
            SystemResponse::Read {
                uri: file_uri("/workspace/other.rs"),
                content: "pub fn other() {}\n".to_owned(),
                base_revision: BaseRevision::new(18, "sha-other"),
                metadata: make_meta("/workspace/other.rs", false, 18),
            },
        ),
        35,
    )
    .unwrap_or_else(|e| panic!("Read other.rs: {e}"));

    assert_eq!(host.workspace().view_count(), 2);
    let active_after_s = host
        .workspace()
        .active_view()
        .and_then(|v| host.workspace().buffer(v.buffer_id))
        .map(|b| b.uri().clone());
    assert_eq!(active_after_s, Some(file_uri("/workspace/other.rs")));

    // Open browser again, select already-open `main.rs`, press `v` for vertical split
    host.dispatch_command("file_browser.open", &[], 40)
        .unwrap_or_else(|e| panic!("open 2: {e}"));
    let (list2, _) = pop_list_request(&mut host);
    feed_list(
        &mut host,
        list2,
        "/workspace",
        vec![
            make_meta("/workspace/main.rs", false, 13),
            make_meta("/workspace/other.rs", false, 20),
        ],
        45,
    );
    host.dispatch_intent(EditIntent::KeyChord(char_chord('v')), 50)
        .unwrap_or_else(|e| panic!("v split: {e}"));
    assert_eq!(host.workspace().view_count(), 3);
    let active_after_v = host
        .workspace()
        .active_view()
        .and_then(|v| host.workspace().buffer(v.buffer_id))
        .map(|b| b.uri().clone());
    assert_eq!(active_after_v, Some(file_uri("/workspace/main.rs")));
}

#[test]
fn config_settings_and_system_errors_are_handled_cleanly() {
    let mut host = HostBootstrap::new(Workspace::new());
    host.register_plugin(Box::new(FileBrowserPlugin::new()), 1)
        .unwrap_or_else(|e| panic!("register: {e}"));

    let mut cfg = ConfigFile::default();
    cfg.plugin_settings.insert(
        "file_browser".to_owned(),
        serde_json::json!({ "workspace_root": "file:///configured/root" }),
    );
    host.apply_config(cfg, 2)
        .unwrap_or_else(|e| panic!("apply config: {e}"));

    host.dispatch_command("file_browser.open", &[], 3)
        .unwrap_or_else(|e| panic!("open: {e}"));
    let (list_id, uri) = pop_list_request(&mut host);
    assert_eq!(uri, file_uri("/configured/root"));

    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(list_id),
            SystemResponse::Error(ProtocolError {
                code: ErrorCode::IoError,
                message: "permission denied".to_owned(),
                retryable: false,
            }),
        ),
        4,
    )
    .unwrap_or_else(|e| panic!("error resp: {e}"));
    assert!(
        host.status_message()
            .is_some_and(|s| s.contains("permission denied"))
    );
}
