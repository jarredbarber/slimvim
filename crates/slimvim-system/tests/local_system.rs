#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use slimvim_protocol::{
    ErrorCode, LspStreamCancel, LspStreamChunk, LspStreamStart, SystemResponse, ThemeAppearance,
    Uri, WatchEvent,
};
use slimvim_system::{
    LocalSystem, SystemError, SystemEvent, SystemProvider, WriteCasResult,
};
use tempfile::TempDir;

fn file_uri(path: &Path) -> Uri {
    Uri::file(&path.to_string_lossy()).unwrap_or_else(|e| panic!("Uri::file({path:?}): {e}"))
}

async fn recv_matching_event<T>(
    rx: &mut tokio::sync::broadcast::Receiver<SystemEvent>,
    timeout: Duration,
    mut map_fn: impl FnMut(&SystemEvent) -> Option<T>,
) -> Option<T> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(ev)) => {
                if let Some(matched) = map_fn(&ev) {
                    return Some(matched);
                }
            }
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            _ => return None,
        }
    }
}

#[tokio::test]
async fn local_system_crud_write_cas_binary_size_cap_and_path_guard() {
    let dir = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let outside = TempDir::new().unwrap_or_else(|e| panic!("outside tempdir: {e}"));
    let outside_file = outside.path().join("secret.txt");
    std::fs::write(&outside_file, "secret\n").unwrap_or_else(|e| panic!("write secret: {e}"));

    let local: Arc<dyn SystemProvider> =
        Arc::new(LocalSystem::new(dir.path(), 64).unwrap_or_else(|e| panic!("LocalSystem: {e}")));
    let canon_root = std::fs::canonicalize(dir.path()).unwrap_or_else(|e| panic!("canon: {e}"));

    // PathOutsideRoot rejections: .., absolute outside root, escaping symlink
    let traversal_uri = Uri::parse(&format!("file://{}/../secret.txt", canon_root.display()))
        .unwrap_or_else(|e| panic!("uri: {e}"));
    let err = local
        .read(&traversal_uri)
        .await
        .err()
        .unwrap_or_else(|| panic!("expected traversal error"));
    assert_eq!(err.error_code(), ErrorCode::PathOutsideRoot);

    let outside_uri = file_uri(&outside_file);
    let err = local
        .stat(&outside_uri)
        .await
        .err()
        .unwrap_or_else(|| panic!("expected outside-root error"));
    assert_eq!(err.error_code(), ErrorCode::PathOutsideRoot);

    #[cfg(unix)]
    {
        let link = canon_root.join("escape_link.txt");
        std::os::unix::fs::symlink(&outside_file, &link)
            .unwrap_or_else(|e| panic!("symlink: {e}"));
        let err = local
            .read(&file_uri(&link))
            .await
            .err()
            .unwrap_or_else(|| panic!("expected symlink escape error"));
        assert_eq!(err.error_code(), ErrorCode::PathOutsideRoot);
    }

    // write_cas create
    let target = canon_root.join("hello.txt");
    let target_uri = file_uri(&target);
    let rev1 = match local
        .write_cas(&target_uri, None, "hello\n")
        .await
        .unwrap_or_else(|e| panic!("write_cas create: {e}"))
    {
        WriteCasResult::Ok { base_revision, .. } => base_revision,
        WriteCasResult::Conflict(c) => panic!("unexpected conflict: {c:?}"),
    };

    // stat & read
    let st = local
        .stat(&target_uri)
        .await
        .unwrap_or_else(|e| panic!("stat: {e}"));
    assert_eq!(st.byte_len, 6);
    assert_eq!(st.base_revision.as_ref(), Some(&rev1));

    let rd = local
        .read(&target_uri)
        .await
        .unwrap_or_else(|e| panic!("read: {e}"));
    assert_eq!(rd.content, "hello\n");
    assert_eq!(rd.base_revision, rev1);

    // mtime-only touch does not trigger conflict
    let file_handle = std::fs::OpenOptions::new()
        .write(true)
        .open(&target)
        .unwrap_or_else(|e| panic!("open: {e}"));
    file_handle
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(2))
        .unwrap_or_else(|e| panic!("set_modified: {e}"));
    drop(file_handle);

    let rev2 = match local
        .write_cas(&target_uri, Some(rev1.clone()), "world\n")
        .await
        .unwrap_or_else(|e| panic!("write_cas update after mtime touch: {e}"))
    {
        WriteCasResult::Ok { base_revision, .. } => base_revision,
        WriteCasResult::Conflict(c) => panic!("unexpected conflict after mtime touch: {c:?}"),
    };
    assert_ne!(rev1, rev2);

    // Stale expected_base returns WriteCasResult::Conflict without clobbering disk
    let conflict = local
        .write_cas(&target_uri, Some(rev1), "clobber\n")
        .await
        .unwrap_or_else(|e| panic!("write_cas stale: {e}"));
    match conflict {
        WriteCasResult::Conflict(info) => {
            assert!(info.exists);
            assert_eq!(info.current_base, Some(rev2));
        }
        WriteCasResult::Ok { .. } => panic!("expected WriteCasResult::Conflict"),
    }
    assert_eq!(
        std::fs::read_to_string(&target).unwrap_or_else(|e| panic!("read disk: {e}")),
        "world\n"
    );

    // list, rename, remove
    let listed = local
        .list(&file_uri(&canon_root), false)
        .await
        .unwrap_or_else(|e| panic!("list: {e}"));
    assert!(listed.entries.iter().any(|e| e.uri == target_uri));

    let renamed = canon_root.join("renamed.txt");
    let renamed_uri = file_uri(&renamed);
    let ren = local
        .rename(&target_uri, &renamed_uri)
        .await
        .unwrap_or_else(|e| panic!("rename: {e}"));
    assert_eq!(ren.from, target_uri);
    assert_eq!(ren.to, renamed_uri);

    let removed = local
        .remove(&renamed_uri)
        .await
        .unwrap_or_else(|e| panic!("remove: {e}"));
    assert_eq!(removed, renamed_uri);
    assert!(!renamed.exists());

    // Binary file rejection & max_file_bytes cap
    let bin_path = canon_root.join("bin.dat");
    std::fs::write(&bin_path, [0xff_u8, 0xfe, 0x00, 0x01])
        .unwrap_or_else(|e| panic!("write bin: {e}"));
    let err = local
        .read(&file_uri(&bin_path))
        .await
        .err()
        .unwrap_or_else(|| panic!("expected binary rejection"));
    assert_eq!(err.error_code(), ErrorCode::BinaryFile);

    let big_path = canon_root.join("big.txt");
    std::fs::write(&big_path, "x".repeat(65)).unwrap_or_else(|e| panic!("write big: {e}"));
    let err = local
        .read(&file_uri(&big_path))
        .await
        .err()
        .unwrap_or_else(|| panic!("expected FileTooLarge"));
    assert_eq!(err.error_code(), ErrorCode::FileTooLarge);

    let err = local
        .write_cas(&file_uri(&canon_root.join("too_big.txt")), None, &"y".repeat(65))
        .await
        .err()
        .unwrap_or_else(|| panic!("expected write FileTooLarge"));
    assert_eq!(err.error_code(), ErrorCode::FileTooLarge);
}

#[tokio::test]
async fn local_system_watch_unwatch_and_drop_cleanup() {
    let dir = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let local = LocalSystem::new(dir.path(), 1024 * 1024)
        .unwrap_or_else(|e| panic!("LocalSystem: {e}"));
    let wm = local.watch_manager().clone();
    let mut events = local.subscribe_events();

    let root_uri = file_uri(local.canon_root());
    local
        .watch(&root_uri, true)
        .await
        .unwrap_or_else(|e| panic!("watch: {e}"));
    assert_eq!(wm.watched_path_count(), 1);
    assert_eq!(wm.connection_count(), 1);

    let watched_file = local.canon_root().join("watched.txt");
    let watched_uri = file_uri(&watched_file);

    std::fs::write(&watched_file, "v1\n").unwrap_or_else(|e| panic!("create file: {e}"));
    let created = recv_matching_event(&mut events, Duration::from_secs(5), |ev| match ev {
        SystemEvent::Watch(wev @ (WatchEvent::Created { uri, .. } | WatchEvent::Modified { uri, .. }))
            if uri == &watched_uri =>
        {
            Some(wev.clone())
        }
        _ => None,
    })
    .await;
    assert!(created.is_some(), "expected Created/Modified event");

    tokio::time::sleep(Duration::from_millis(120)).await;
    std::fs::write(&watched_file, "v2-modified\n").unwrap_or_else(|e| panic!("modify file: {e}"));
    let modified = recv_matching_event(&mut events, Duration::from_secs(5), |ev| match ev {
        SystemEvent::Watch(wev @ WatchEvent::Modified { uri, .. }) if uri == &watched_uri => {
            Some(wev.clone())
        }
        _ => None,
    })
    .await;
    assert!(modified.is_some(), "expected Modified event");

    std::fs::remove_file(&watched_file).unwrap_or_else(|e| panic!("remove file: {e}"));
    let removed = recv_matching_event(&mut events, Duration::from_secs(5), |ev| match ev {
        SystemEvent::Watch(wev @ WatchEvent::Removed { uri }) if uri == &watched_uri => {
            Some(wev.clone())
        }
        _ => None,
    })
    .await;
    assert!(removed.is_some(), "expected Removed event");

    local
        .unwatch(&root_uri)
        .await
        .unwrap_or_else(|e| panic!("unwatch: {e}"));
    assert_eq!(wm.watched_path_count(), 0);

    // Re-watch and verify Drop cleans up watcher and connection registration.
    local
        .watch(&root_uri, true)
        .await
        .unwrap_or_else(|e| panic!("re-watch: {e}"));
    assert_eq!(wm.watched_path_count(), 1);
    drop(local);
    assert_eq!(wm.watched_path_count(), 0);
    assert_eq!(wm.connection_count(), 0);
}

#[tokio::test]
async fn local_system_search_rg_fallback_exec_and_cancel_reaps_child() {
    let dir = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let src_dir = dir.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
    std::fs::write(src_dir.join("a.rs"), "fn alpha() {}\nfn Needle() {}\n")
        .unwrap_or_else(|e| panic!("write a.rs: {e}"));
    std::fs::write(src_dir.join("b.rs"), "fn needle_two() {}\n")
        .unwrap_or_else(|e| panic!("write b.rs: {e}"));
    let ignored_git = dir.path().join(".git");
    std::fs::create_dir_all(&ignored_git).unwrap_or_else(|e| panic!("mkdir .git: {e}"));
    std::fs::write(ignored_git.join("config"), "needle in git\n")
        .unwrap_or_else(|e| panic!("write .git/config: {e}"));

    // Search via rg
    let local_rg = LocalSystem::new(dir.path(), 1024 * 1024)
        .unwrap_or_else(|e| panic!("LocalSystem: {e}"));
    let res_ci = local_rg
        .search("needle".to_owned(), None, false, None)
        .await
        .unwrap_or_else(|e| panic!("search start: {e}"))
        .collect_search()
        .await
        .unwrap_or_else(|e| panic!("collect search: {e}"));
    assert_eq!(res_ci.total_matches, 2);
    assert!(!res_ci.truncated);

    let res_cs = local_rg
        .search("needle".to_owned(), None, true, Some(1))
        .await
        .unwrap_or_else(|e| panic!("search cs: {e}"))
        .collect_search()
        .await
        .unwrap_or_else(|e| panic!("collect cs: {e}"));
    assert_eq!(res_cs.total_matches, 1);

    // Forced missing-rg fallback
    let local_walk = LocalSystem::new(dir.path(), 1024 * 1024)
        .unwrap_or_else(|e| panic!("LocalSystem walk: {e}"))
        .with_rg_bin("__slimvim_missing_rg_for_test__");
    let walk_res = local_walk
        .search("needle".to_owned(), None, false, None)
        .await
        .unwrap_or_else(|e| panic!("walk search: {e}"))
        .collect_search()
        .await
        .unwrap_or_else(|e| panic!("walk collect: {e}"));
    assert_eq!(walk_res.total_matches, 2);

    // Exec streaming stdout, stderr, exit code
    let exec_res = local_rg
        .exec(
            "sh".to_owned(),
            vec![
                "-c".to_owned(),
                "printf 'out-1\\n'; printf 'err-1\\n' >&2; exit 5".to_owned(),
            ],
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("exec start: {e}"))
        .collect_exec()
        .await
        .unwrap_or_else(|e| panic!("exec collect: {e}"));
    assert_eq!(exec_res.stdout, "out-1\n");
    assert_eq!(exec_res.stderr, "err-1\n");
    assert_eq!(exec_res.exit_code, Some(5));

    // Cancel active exec & verify child process is killed and reaped
    let pid_file = local_rg.canon_root().join("exec_child.pid");
    let script = format!("echo $$ > \"{}\"; exec sleep 30", pid_file.display());
    let stream = local_rg
        .exec("sh".to_owned(), vec!["-c".to_owned(), script], None)
        .await
        .unwrap_or_else(|e| panic!("spawn long exec: {e}"));
    let exec_id = stream.request_id().clone();

    let mut pid: Option<String> = None;
    for _ in 0..40 {
        if let Ok(content) = std::fs::read_to_string(&pid_file) {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                pid = Some(trimmed.to_owned());
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pid = pid.unwrap_or_else(|| panic!("child never wrote pid file"));

    local_rg
        .cancel(&exec_id)
        .await
        .unwrap_or_else(|e| panic!("cancel exec: {e}"));
    assert!(matches!(
        stream.collect_exec().await,
        Err(SystemError::Canceled)
    ));

    let kill_check = std::process::Command::new("kill")
        .args(["-0", &pid])
        .output()
        .unwrap_or_else(|e| panic!("kill -0: {e}"));
    assert!(!kill_check.status.success(), "pid {pid} must be reaped");
}

#[tokio::test]
async fn local_system_lsp_stdio_streams_and_reaps_on_cancel_and_drop() {
    let dir = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let local = LocalSystem::new(dir.path(), 1024 * 1024)
        .unwrap_or_else(|e| panic!("LocalSystem: {e}"));
    let mut events = local.subscribe_events();

    // 1. Echo stdin -> stdout + stderr and exit cleanly on "quit"
    let started_id = local
        .lsp_stream_start(LspStreamStart {
            stream_id: 7,
            language_id: "rust".to_owned(),
            command: "sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                "while IFS= read -r line; do if [ \"$line\" = \"quit\" ]; then exit 3; fi; printf 'OUT:%s\\n' \"$line\"; printf 'ERR:%s\\n' \"$line\" >&2; done".to_owned(),
            ],
            root_uri: Some(file_uri(local.canon_root())),
        })
        .await
        .unwrap_or_else(|e| panic!("lsp_stream_start: {e}"));
    assert_eq!(started_id, 7);

    local
        .lsp_stream_chunk(LspStreamChunk {
            stream_id: 7,
            payload: "hello 🦀\n".to_owned(),
            is_stderr: false,
        })
        .await
        .unwrap_or_else(|e| panic!("lsp_stream_chunk: {e}"));

    let expected_out = "OUT:hello 🦀\n";
    let expected_err = "ERR:hello 🦀\n";
    let mut out_buf = String::new();
    let mut err_buf = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while out_buf != expected_out || err_buf != expected_err {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for stdout/stderr chunks: out={out_buf:?}, err={err_buf:?}"
        );
        match tokio::time::timeout(remaining, events.recv()).await {
            Ok(Ok(SystemEvent::LspStreamChunk(c))) if c.stream_id == 7 => {
                if c.is_stderr {
                    err_buf.push_str(&c.payload);
                } else {
                    out_buf.push_str(&c.payload);
                }
                assert!(
                    expected_out.starts_with(&out_buf),
                    "unexpected stdout chunk: {out_buf:?}"
                );
                assert!(
                    expected_err.starts_with(&err_buf),
                    "unexpected stderr chunk: {err_buf:?}"
                );
            }
            Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) | Err(_) => {
                panic!(
                    "failed waiting for stdout/stderr chunks: out={out_buf:?}, err={err_buf:?}"
                );
            }
        }
    }
    assert_eq!(out_buf, expected_out);
    assert_eq!(err_buf, expected_err);

    local
        .lsp_stream_chunk(LspStreamChunk {
            stream_id: 7,
            payload: "quit\n".to_owned(),
            is_stderr: false,
        })
        .await
        .unwrap_or_else(|e| panic!("lsp_stream_chunk quit: {e}"));

    let exit_code = recv_matching_event(&mut events, Duration::from_secs(5), |ev| match ev {
        SystemEvent::LspStreamExit(exit) if exit.stream_id == 7 => Some(exit.exit_code),
        _ => None,
    })
    .await;
    assert_eq!(exit_code, Some(Some(3)));

    // 2. Long-running LSP process reaped on lsp_stream_cancel
    let pid_file = local.canon_root().join("lsp_cancel.pid");
    let script = format!("echo $$ > \"{}\"; exec sleep 30", pid_file.display());
    local
        .lsp_stream_start(LspStreamStart {
            stream_id: 8,
            language_id: "rust".to_owned(),
            command: "sh".to_owned(),
            args: vec!["-c".to_owned(), script],
            root_uri: None,
        })
        .await
        .unwrap_or_else(|e| panic!("lsp start 8: {e}"));

    let mut pid: Option<String> = None;
    for _ in 0..40 {
        if let Ok(content) = std::fs::read_to_string(&pid_file) {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                pid = Some(trimmed.to_owned());
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pid = pid.unwrap_or_else(|| panic!("lsp child never wrote pid"));

    let canceled = local
        .lsp_stream_cancel(LspStreamCancel { stream_id: 8 })
        .await
        .unwrap_or_else(|e| panic!("lsp cancel 8: {e}"));
    assert_eq!(canceled, 8);

    let exit_ev = recv_matching_event(&mut events, Duration::from_secs(5), |ev| match ev {
        SystemEvent::LspStreamExit(exit) if exit.stream_id == 8 => Some(exit.clone()),
        _ => None,
    })
    .await;
    assert!(exit_ev.is_some());

    let kill_check = std::process::Command::new("kill")
        .args(["-0", &pid])
        .output()
        .unwrap_or_else(|e| panic!("kill -0: {e}"));
    assert!(!kill_check.status.success(), "lsp pid {pid} must be reaped");

    // 3. Long-running LSP process reaped on Drop
    let drop_pid_file = local.canon_root().join("lsp_drop.pid");
    let drop_script = format!("echo $$ > \"{}\"; exec sleep 30", drop_pid_file.display());
    local
        .lsp_stream_start(LspStreamStart {
            stream_id: 9,
            language_id: "rust".to_owned(),
            command: "sh".to_owned(),
            args: vec!["-c".to_owned(), drop_script],
            root_uri: None,
        })
        .await
        .unwrap_or_else(|e| panic!("lsp start 9: {e}"));

    let mut drop_pid: Option<String> = None;
    for _ in 0..40 {
        if let Ok(content) = std::fs::read_to_string(&drop_pid_file) {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                drop_pid = Some(trimmed.to_owned());
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let drop_pid = drop_pid.unwrap_or_else(|| panic!("lsp drop child never wrote pid"));

    drop(local);
    // Allow Tokio task abort + process reap to complete
    let mut alive = true;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let out = std::process::Command::new("kill")
            .args(["-0", &drop_pid])
            .output()
            .unwrap_or_else(|e| panic!("kill -0 drop: {e}"));
        if !out.status.success() {
            alive = false;
            break;
        }
    }
    assert!(!alive, "lsp drop pid {drop_pid} must be killed on Drop");
}

#[tokio::test]
async fn local_system_get_config_loads_toml_json_defaults_and_rejects_malformed() {
    let dir = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let local = LocalSystem::new(dir.path(), 1024 * 1024)
        .unwrap_or_else(|e| panic!("LocalSystem: {e}"));

    let default_cfg = local
        .get_config()
        .await
        .unwrap_or_else(|e| panic!("default config: {e}"));
    assert_eq!(default_cfg.version, 1);

    std::fs::write(
        dir.path().join(".slimvim.toml"),
        "version = 1\ndisabled_plugins = [\"picker\"]\n[theme]\nappearance = \"light\"\n",
    )
    .unwrap_or_else(|e| panic!("write .slimvim.toml: {e}"));
    let toml_cfg = local
        .get_config()
        .await
        .unwrap_or_else(|e| panic!("toml config: {e}"));
    assert_eq!(toml_cfg.disabled_plugins, vec!["picker".to_owned()]);
    assert_eq!(toml_cfg.theme.appearance, ThemeAppearance::Light);

    std::fs::remove_file(dir.path().join(".slimvim.toml"))
        .unwrap_or_else(|e| panic!("remove .slimvim.toml: {e}"));
    std::fs::write(
        dir.path().join(".slimvim.json"),
        r#"{"version":1,"enabled_plugins":["mode_vim"]}"#,
    )
    .unwrap_or_else(|e| panic!("write .slimvim.json: {e}"));
    let json_cfg = local
        .get_config()
        .await
        .unwrap_or_else(|e| panic!("json config: {e}"));
    assert_eq!(json_cfg.enabled_plugins, vec!["mode_vim".to_owned()]);

    std::fs::write(dir.path().join(".slimvim.json"), "{ invalid json")
        .unwrap_or_else(|e| panic!("write invalid json: {e}"));
    let err = local
        .get_config()
        .await
        .err()
        .unwrap_or_else(|| panic!("expected invalid config error"));
    assert_eq!(err.error_code(), ErrorCode::InvalidRequest);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_system_fast_exiting_lsp_and_exec_tasks_leave_no_stale_entries() {
    let dir = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let local = LocalSystem::new(dir.path(), 1024 * 1024)
        .unwrap_or_else(|e| panic!("LocalSystem: {e}"));
    let mut events = local.subscribe_events();

    // 1. Fast-exiting exec tasks (including immediate validation failure without OS spawn)
    for _ in 0..200 {
        let stream = local
            .exec(String::new(), Vec::new(), None)
            .await
            .unwrap_or_else(|e| panic!("exec invalid: {e}"));
        let res = stream.collect_exec().await;
        assert!(res.is_err(), "empty command should fail");
    }
    for _ in 0..20 {
        let stream = local
            .exec("sh".to_owned(), vec!["-c".to_owned(), "exit 0".to_owned()], None)
            .await
            .unwrap_or_else(|e| panic!("exec exit 0: {e}"));
        let res = stream
            .collect_exec()
            .await
            .unwrap_or_else(|e| panic!("collect exec: {e}"));
        assert_eq!(res.exit_code, Some(0));
    }

    // Allow spawned task futures to finish their final cleanup step.
    for _ in 0..20 {
        if local.active_task_count() == 0 {
            break;
        }
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        local.active_task_count(),
        0,
        "fast-exiting exec tasks must not leak entries in active_tasks"
    );

    // 2. Fast-exiting LSP streams must clean up and allow immediate stream_id reuse
    for _ in 0..20 {
        let started_id = local
            .lsp_stream_start(LspStreamStart {
                stream_id: 42,
                language_id: "rust".to_owned(),
                command: "sh".to_owned(),
                args: vec!["-c".to_owned(), "exit 0".to_owned()],
                root_uri: None,
            })
            .await
            .unwrap_or_else(|e| panic!("lsp_stream_start fast exit: {e}"));
        assert_eq!(started_id, 42);

        let exit = recv_matching_event(&mut events, Duration::from_secs(5), |ev| match ev {
            SystemEvent::LspStreamExit(exit) if exit.stream_id == 42 => Some(exit.clone()),
            _ => None,
        })
        .await;
        assert!(exit.is_some(), "expected LspStreamExit for stream 42");

        for _ in 0..20 {
            if local.lsp_manager().active_count() == 0 {
                break;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            local.lsp_manager().active_count(),
            0,
            "fast-exiting LSP stream must not leak active_count"
        );
    }
}

#[tokio::test]
async fn system_response_match_helper_works() {
    // Sanity compile check that SystemResponse variants are accessible.
    let _ = SystemResponse::RemoveOk {
        uri: Uri::mem("scratch").unwrap_or_else(|e| panic!("uri: {e}")),
    };
}
