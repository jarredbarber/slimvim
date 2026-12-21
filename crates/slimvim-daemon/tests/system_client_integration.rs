#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use slimvim_daemon::{AppState, DaemonConfig, WS_ROUTE, build_router};
use slimvim_protocol::{ErrorCode, ThemeAppearance, Uri, WatchEvent};
use slimvim_system::{SystemClient, SystemError, SystemEvent, SystemProvider, WriteCasResult};
use tempfile::TempDir;
use tokio::net::TcpListener;

struct TestServer {
    addr: SocketAddr,
    canon_root: PathBuf,
    _workspace: TempDir,
    handles: Vec<tokio::task::AbortHandle>,
    conn_handles: std::sync::Arc<std::sync::Mutex<Vec<tokio::task::AbortHandle>>>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        for h in &self.handles {
            h.abort();
        }
        let mut guard = self
            .conn_handles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for h in guard.drain(..) {
            h.abort();
        }
    }
}

async fn spawn_daemon() -> TestServer {
    let workspace = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let canon_root =
        std::fs::canonicalize(workspace.path()).unwrap_or_else(|e| panic!("canon: {e}"));
    let cfg = DaemonConfig::new(workspace.path().to_path_buf());
    let state = AppState::new(cfg).unwrap_or_else(|e| panic!("AppState: {e}"));
    let router = build_router(state);

    let daemon_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind daemon: {e}"));
    let daemon_addr = daemon_listener
        .local_addr()
        .unwrap_or_else(|e| panic!("daemon addr: {e}"));
    let daemon_handle = tokio::spawn(async move {
        let _ = axum::serve(daemon_listener, router).await;
    });

    // Proxy listener so dropping TestServer immediately severs active TCP/WS connections.
    let proxy_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind proxy: {e}"));
    let addr = proxy_listener
        .local_addr()
        .unwrap_or_else(|e| panic!("proxy addr: {e}"));
    let conn_handles = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let conn_handles_bg = std::sync::Arc::clone(&conn_handles);
    let proxy_handle = tokio::spawn(async move {
        while let Ok((mut client_io, _)) = proxy_listener.accept().await {
            let conn = tokio::spawn(async move {
                if let Ok(mut server_io) = tokio::net::TcpStream::connect(daemon_addr).await {
                    let _ = tokio::io::copy_bidirectional(&mut client_io, &mut server_io).await;
                }
            });
            let mut guard = conn_handles_bg
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.push(conn.abort_handle());
        }
    });

    TestServer {
        addr,
        canon_root,
        _workspace: workspace,
        handles: vec![daemon_handle.abort_handle(), proxy_handle.abort_handle()],
        conn_handles,
    }
}

fn file_uri(path: &Path) -> Uri {
    Uri::file(&path.to_string_lossy()).unwrap_or_else(|e| panic!("Uri::file({path:?}): {e}"))
}

async fn recv_watch_event(
    rx: &mut tokio::sync::broadcast::Receiver<SystemEvent>,
    timeout: Duration,
    mut pred: impl FnMut(&WatchEvent) -> bool,
) -> Option<WatchEvent> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(SystemEvent::Watch(ev))) if pred(&ev) => return Some(ev),
            Ok(Ok(_)) => continue,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            _ => return None,
        }
    }
}

#[tokio::test]
async fn system_client_integrates_with_live_daemon_crud_watch_search_exec_config_and_cancel() {
    let srv = spawn_daemon().await;
    let url = format!("ws://{}{WS_ROUTE}", srv.addr);
    let client = SystemClient::connect(&url)
        .await
        .unwrap_or_else(|e| panic!("SystemClient::connect: {e}"));
    let mut events = client.subscribe_events();

    // CRUD + WriteCasConflict
    let file_path = srv.canon_root.join("doc.txt");
    let file_u = file_uri(&file_path);

    let rev1 = match client
        .write_cas(&file_u, None, "line one\nneedle two\n")
        .await
        .unwrap_or_else(|e| panic!("write_cas create: {e}"))
    {
        WriteCasResult::Ok { base_revision, .. } => base_revision,
        WriteCasResult::Conflict(c) => panic!("unexpected conflict: {c:?}"),
    };

    let stat = client
        .stat(&file_u)
        .await
        .unwrap_or_else(|e| panic!("stat: {e}"));
    assert_eq!(stat.base_revision.as_ref(), Some(&rev1));

    let read = client
        .read(&file_u)
        .await
        .unwrap_or_else(|e| panic!("read: {e}"));
    assert_eq!(read.content, "line one\nneedle two\n");

    let rev2 = match client
        .write_cas(&file_u, Some(rev1.clone()), "updated\nneedle two\n")
        .await
        .unwrap_or_else(|e| panic!("write_cas update: {e}"))
    {
        WriteCasResult::Ok { base_revision, .. } => base_revision,
        WriteCasResult::Conflict(c) => panic!("unexpected conflict: {c:?}"),
    };

    let conflict = client
        .write_cas(&file_u, Some(rev1), "stale\n")
        .await
        .unwrap_or_else(|e| panic!("write_cas stale: {e}"));
    assert!(matches!(
        conflict,
        WriteCasResult::Conflict(info) if info.current_base == Some(rev2)
    ));

    let list = client
        .list(&file_uri(&srv.canon_root), false)
        .await
        .unwrap_or_else(|e| panic!("list: {e}"));
    assert!(list.entries.iter().any(|e| e.uri == file_u));

    let moved_path = srv.canon_root.join("moved.txt");
    let moved_u = file_uri(&moved_path);
    client
        .rename(&file_u, &moved_u)
        .await
        .unwrap_or_else(|e| panic!("rename: {e}"));

    // Search + Exec streaming against live daemon
    let search = client
        .search("needle".to_owned(), None, false, None)
        .await
        .unwrap_or_else(|e| panic!("search: {e}"))
        .collect_search()
        .await
        .unwrap_or_else(|e| panic!("collect_search: {e}"));
    assert_eq!(search.total_matches, 1);

    let exec = client
        .exec(
            "sh".to_owned(),
            vec!["-c".to_owned(), "printf 'hi\\n'".to_owned()],
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("exec: {e}"))
        .collect_exec()
        .await
        .unwrap_or_else(|e| panic!("collect_exec: {e}"));
    assert_eq!(exec.stdout, "hi\n");
    assert_eq!(exec.exit_code, Some(0));

    // Cancel active exec
    let mut long_exec = client
        .exec(
            "sh".to_owned(),
            vec!["-c".to_owned(), "sleep 30".to_owned()],
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("long exec: {e}"));
    let exec_id = long_exec.request_id().clone();
    let canceled_id = client
        .cancel(&exec_id)
        .await
        .unwrap_or_else(|e| panic!("cancel: {e}"));
    assert_eq!(canceled_id, exec_id);
    assert!(matches!(
        long_exec.recv().await,
        Some(Err(SystemError::Canceled)) | None
    ));

    // Watch + WatchEvent + Unwatch
    let root_u = file_uri(&srv.canon_root);
    client
        .watch(&root_u, true)
        .await
        .unwrap_or_else(|e| panic!("watch: {e}"));

    let watched_file = srv.canon_root.join("new_watch.txt");
    let watched_u = file_uri(&watched_file);
    std::fs::write(&watched_file, "watch me\n").unwrap_or_else(|e| panic!("write: {e}"));
    let ev = recv_watch_event(&mut events, Duration::from_secs(5), |wev| {
        wev.uri() == &watched_u
    })
    .await;
    assert!(ev.is_some(), "expected WatchEvent for {watched_u}");

    client
        .unwatch(&root_u)
        .await
        .unwrap_or_else(|e| panic!("unwatch: {e}"));

    client
        .remove(&moved_u)
        .await
        .unwrap_or_else(|e| panic!("remove: {e}"));

    // GetConfig
    std::fs::write(
        srv.canon_root.join(".slimvim.toml"),
        "version = 1\n[theme]\nappearance = \"light\"\n",
    )
    .unwrap_or_else(|e| panic!("write config: {e}"));
    let cfg = client
        .get_config()
        .await
        .unwrap_or_else(|e| panic!("get_config: {e}"));
    assert_eq!(cfg.theme.appearance, ThemeAppearance::Light);

    // Errors: PathOutsideRoot and BinaryFile
    let err = client
        .read(&Uri::file("/etc/passwd").unwrap_or_else(|e| panic!("uri: {e}")))
        .await
        .err()
        .unwrap_or_else(|| panic!("expected PathOutsideRoot"));
    assert_eq!(err.error_code(), ErrorCode::PathOutsideRoot);

    let bin_file = srv.canon_root.join("bin.dat");
    std::fs::write(&bin_file, [0xff_u8, 0x00, 0xfe]).unwrap_or_else(|e| panic!("write bin: {e}"));
    let err = client
        .read(&file_uri(&bin_file))
        .await
        .err()
        .unwrap_or_else(|| panic!("expected BinaryFile"));
    assert_eq!(err.error_code(), ErrorCode::BinaryFile);

    // Server shutdown / disconnect fails pending requests cleanly
    let mut stalled_exec = client
        .exec(
            "sh".to_owned(),
            vec![
                "-c".to_owned(),
                "printf 'started\\n'; exec sleep 30".to_owned(),
            ],
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("stalled exec: {e}"));
    // Wait until the daemon has spawned the child and sent the first chunk.
    let first = stalled_exec.recv().await;
    assert!(matches!(
        first,
        Some(Ok(slimvim_protocol::SystemResponse::ExecOutput { ref stdout, .. })) if stdout == "started\n"
    ));
    drop(srv);
    let disconnect_err = stalled_exec
        .collect_exec()
        .await
        .err()
        .unwrap_or_else(|| panic!("expected disconnect error"));
    assert!(
        matches!(disconnect_err, SystemError::Disconnected(_)),
        "expected Disconnected, got {disconnect_err:?}"
    );
}
