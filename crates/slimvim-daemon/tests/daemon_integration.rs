#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use futures_util::{SinkExt, StreamExt};
use slimvim_daemon::{
    AppState, DEFAULT_MAX_FILE_BYTES, DaemonConfig, HEALTH_ROUTE, WS_ROUTE, build_router,
};
use slimvim_protocol::{
    BaseRevision, ConfigFile, ErrorCode, LspStreamCancel, LspStreamChunk, LspStreamExit,
    LspStreamStart, RequestId, SystemRequest, SystemRequestEnvelope, SystemResponse,
    SystemResponseEnvelope, ThemeAppearance, Uri, WatchEvent,
};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{self, Message};

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct TestServer {
    addr: SocketAddr,
    canon_root: PathBuf,
    state: AppState,
    _workspace: TempDir,
    _handle: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self._handle.abort();
    }
}

async fn spawn_daemon(config_fn: impl FnOnce(&mut DaemonConfig)) -> TestServer {
    let workspace = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let canon_root = std::fs::canonicalize(workspace.path())
        .unwrap_or_else(|e| panic!("canonicalize tempdir: {e}"));

    let mut cfg = DaemonConfig::new(workspace.path().to_path_buf());
    config_fn(&mut cfg);

    let state = AppState::new(cfg).unwrap_or_else(|e| panic!("app state: {e}"));
    let router = build_router(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind 127.0.0.1:0: {e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("local_addr: {e}"));

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    TestServer {
        addr,
        canon_root,
        state,
        _workspace: workspace,
        _handle: handle,
    }
}

fn file_uri(path: &Path) -> Uri {
    Uri::file(&path.to_string_lossy()).unwrap_or_else(|e| panic!("Uri::file({path:?}): {e}"))
}

async fn connect_ws_with_headers(
    addr: SocketAddr,
    origin: Option<&str>,
    host: Option<&str>,
) -> Result<WsStream, u16> {
    let url = format!("ws://{addr}{WS_ROUTE}");
    let mut req = url
        .into_client_request()
        .unwrap_or_else(|e| panic!("client request: {e}"));
    if let Some(orig) = origin {
        let val = orig
            .parse()
            .unwrap_or_else(|e| panic!("header value {orig}: {e}"));
        req.headers_mut().insert("Origin", val);
    }
    if let Some(host_val) = host {
        let val = host_val
            .parse()
            .unwrap_or_else(|e| panic!("host header value {host_val}: {e}"));
        req.headers_mut().insert("Host", val);
    }

    match tokio_tungstenite::connect_async(req).await {
        Ok((stream, _resp)) => Ok(stream),
        Err(tungstenite::Error::Http(resp)) => Err(resp.status().as_u16()),
        Err(other) => panic!("unexpected ws connect error: {other}"),
    }
}

async fn connect_ws(addr: SocketAddr, origin: Option<&str>) -> Result<WsStream, u16> {
    connect_ws_with_headers(addr, origin, None).await
}

async fn rpc_call(ws: &mut WsStream, id: u64, request: SystemRequest) -> SystemResponse {
    let env = SystemRequestEnvelope::new(RequestId::Number(id), request);
    let text = serde_json::to_string(&env).unwrap_or_else(|e| panic!("serialize req: {e}"));
    ws.send(Message::Text(text.into()))
        .await
        .unwrap_or_else(|e| panic!("ws send: {e}"));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let msg = tokio::time::timeout_at(deadline, ws.next())
            .await
            .unwrap_or_else(|_| panic!("timeout waiting for response id {id}"))
            .unwrap_or_else(|| panic!("ws stream ended"))
            .unwrap_or_else(|e| panic!("ws recv error: {e}"));

        if let Message::Text(txt) = msg {
            let resp_env: SystemResponseEnvelope = serde_json::from_str(&txt)
                .unwrap_or_else(|e| panic!("decode response {txt}: {e}"));
            if resp_env.id == Some(RequestId::Number(id)) {
                return resp_env.response;
            }
        }
    }
}

async fn send_rpc(ws: &mut WsStream, id: u64, request: SystemRequest) {
    let env = SystemRequestEnvelope::new(RequestId::Number(id), request);
    let text = serde_json::to_string(&env).unwrap_or_else(|e| panic!("serialize req: {e}"));
    ws.send(Message::Text(text.into()))
        .await
        .unwrap_or_else(|e| panic!("ws send: {e}"));
}

async fn recv_response_for_id(
    ws: &mut WsStream,
    id: u64,
    timeout: Duration,
) -> Option<SystemResponse> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let msg = tokio::time::timeout(remaining, ws.next())
            .await
            .ok()?
            .transpose()
            .ok()??;
        if let Message::Text(txt) = msg {
            let resp_env: SystemResponseEnvelope = serde_json::from_str(&txt)
                .unwrap_or_else(|e| panic!("decode response {txt}: {e}"));
            if resp_env.id == Some(RequestId::Number(id)) {
                return Some(resp_env.response);
            }
        }
    }
}

async fn rpc_stream_call(ws: &mut WsStream, id: u64, request: SystemRequest) -> Vec<SystemResponse> {
    send_rpc(ws, id, request).await;
    let mut responses = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let resp = tokio::time::timeout(remaining, recv_response_for_id(ws, id, remaining))
            .await
            .unwrap_or_else(|_| panic!("timeout waiting for stream id {id}"))
            .unwrap_or_else(|| panic!("stream ended before terminal response for id {id}"));
        let terminal = matches!(
            resp,
            SystemResponse::SearchDone { .. }
                | SystemResponse::ExecDone { .. }
                | SystemResponse::Canceled { .. }
                | SystemResponse::Error(_)
        );
        responses.push(resp);
        if terminal {
            return responses;
        }
    }
}

async fn recv_watch_event(
    ws: &mut WsStream,
    timeout: Duration,
    mut predicate: impl FnMut(&WatchEvent) -> bool,
) -> Option<WatchEvent> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let Ok(Some(Ok(msg))) = tokio::time::timeout(remaining, ws.next()).await else {
            return None;
        };
        if let Message::Text(txt) = msg {
            let Ok(env) = serde_json::from_str::<SystemResponseEnvelope>(&txt) else {
                continue;
            };
            if let SystemResponse::WatchEvent(ev) = env.response
                && predicate(&ev)
            {
                return Some(ev);
            }
        }
    }
}

#[tokio::test]
async fn health_endpoint_returns_ok_and_workspace_metadata() {
    let srv = spawn_daemon(|_| {}).await;
    let url = format!("http://{}{HEALTH_ROUTE}", srv.addr);
    let resp = reqwest::get(&url)
        .await
        .unwrap_or_else(|e| panic!("GET /health: {e}"));
    assert_eq!(resp.status().as_u16(), 200);
    let body: serde_json::Value = resp
        .json()
        .await
        .unwrap_or_else(|e| panic!("health json: {e}"));
    assert_eq!(body.get("status").and_then(|v| v.as_str()), Some("ok"));
    assert_eq!(
        body.get("max_file_bytes").and_then(|v| v.as_u64()),
        Some(DEFAULT_MAX_FILE_BYTES)
    );
    assert_eq!(
        body.get("workspace_root").and_then(|v| v.as_str()),
        Some(srv.canon_root.to_string_lossy().as_ref())
    );
}

#[tokio::test]
async fn ws_origin_guard_rejects_null_and_evil_and_allows_localhost_and_configured() {
    let srv = spawn_daemon(|cfg| {
        cfg.allowed_origins = vec!["https://slimvim.jbarb.io".to_owned()];
    })
    .await;

    assert_eq!(connect_ws(srv.addr, Some("null")).await.err(), Some(403));
    assert_eq!(connect_ws(srv.addr, Some("NULL")).await.err(), Some(403));
    assert_eq!(
        connect_ws(srv.addr, Some("https://evil.example"))
            .await
            .err(),
        Some(403)
    );
    assert_eq!(
        connect_ws(srv.addr, Some("http://localhost.evil.com"))
            .await
            .err(),
        Some(403)
    );
    assert_eq!(
        connect_ws(srv.addr, Some("http://127.0.0.1.evil.com:8086"))
            .await
            .err(),
        Some(403)
    );

    let local_origin = format!("http://127.0.0.1:{}", srv.addr.port());
    assert!(connect_ws(srv.addr, Some(&local_origin)).await.is_ok());
    assert!(connect_ws(srv.addr, Some("http://localhost:5173")).await.is_ok());
    assert!(
        connect_ws(srv.addr, Some("https://slimvim.jbarb.io"))
            .await
            .is_ok()
    );
    assert!(connect_ws(srv.addr, None).await.is_ok());
}

#[tokio::test]
async fn path_guard_and_file_crud_enforce_workspace_containment() {
    let srv = spawn_daemon(|_| {}).await;
    let outside = TempDir::new().unwrap_or_else(|e| panic!("outside tempdir: {e}"));
    let outside_file = outside.path().join("secret.txt");
    std::fs::write(&outside_file, "top secret").unwrap_or_else(|e| panic!("write outside: {e}"));

    let sub_dir = srv.canon_root.join("src");
    std::fs::create_dir_all(&sub_dir).unwrap_or_else(|e| panic!("mkdir src: {e}"));
    let main_rs = sub_dir.join("main.rs");
    std::fs::write(&main_rs, "fn main() {}\n").unwrap_or_else(|e| panic!("write main.rs: {e}"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(&outside_file, srv.canon_root.join("escape_file.txt"))
            .unwrap_or_else(|e| panic!("symlink escape_file: {e}"));
        symlink(outside.path(), srv.canon_root.join("escape_dir"))
            .unwrap_or_else(|e| panic!("symlink escape_dir: {e}"));
        symlink(&main_rs, srv.canon_root.join("alias_main.rs"))
            .unwrap_or_else(|e| panic!("symlink alias_main: {e}"));
    }

    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws connect failed: {code}"));

    // Non-file:// URI rejected
    let mem_uri = Uri::mem("scratch").unwrap_or_else(|e| panic!("mem uri: {e}"));
    match rpc_call(&mut ws, 1, SystemRequest::Read { uri: mem_uri }).await {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::InvalidRequest),
        other => panic!("expected Error for mem://, got {other:?}"),
    }

    // Traversal `..` rejected
    let traversal_uri = Uri::file(&format!("{}/../secret.txt", srv.canon_root.display()))
        .unwrap_or_else(|e| panic!("traversal uri: {e}"));
    match rpc_call(&mut ws, 2, SystemRequest::Read { uri: traversal_uri }).await {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::PathOutsideRoot),
        other => panic!("expected PathOutsideRoot for traversal, got {other:?}"),
    }

    // Absolute out-of-root rejected
    match rpc_call(
        &mut ws,
        3,
        SystemRequest::Read {
            uri: file_uri(&outside_file),
        },
    )
    .await
    {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::PathOutsideRoot),
        other => panic!("expected PathOutsideRoot for outside file, got {other:?}"),
    }

    // Escaping symlinks rejected (both file and directory)
    #[cfg(unix)]
    {
        match rpc_call(
            &mut ws,
            4,
            SystemRequest::Read {
                uri: file_uri(&srv.canon_root.join("escape_file.txt")),
            },
        )
        .await
        {
            SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::PathOutsideRoot),
            other => panic!("expected PathOutsideRoot for escape_file, got {other:?}"),
        }

        match rpc_call(
            &mut ws,
            5,
            SystemRequest::Stat {
                uri: file_uri(&srv.canon_root.join("escape_dir/secret.txt")),
            },
        )
        .await
        {
            SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::PathOutsideRoot),
            other => panic!("expected PathOutsideRoot for escape_dir, got {other:?}"),
        }

        // Missing file inside escaping dir also yields PathOutsideRoot (no existence leak)
        match rpc_call(
            &mut ws,
            6,
            SystemRequest::Stat {
                uri: file_uri(&srv.canon_root.join("escape_dir/nonexistent.txt")),
            },
        )
        .await
        {
            SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::PathOutsideRoot),
            other => panic!("expected PathOutsideRoot for missing inside escape_dir, got {other:?}"),
        }

        // WriteCas through escaping symlink dir rejected
        match rpc_call(
            &mut ws,
            7,
            SystemRequest::WriteCas {
                uri: file_uri(&srv.canon_root.join("escape_dir/pwn.txt")),
                expected_base: None,
                content: "pwn".to_owned(),
            },
        )
        .await
        {
            SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::PathOutsideRoot),
            other => panic!("expected PathOutsideRoot for write_cas escape, got {other:?}"),
        }
        assert!(!outside.path().join("pwn.txt").exists());

        // Internal symlink succeeds
        match rpc_call(
            &mut ws,
            8,
            SystemRequest::Read {
                uri: file_uri(&srv.canon_root.join("alias_main.rs")),
            },
        )
        .await
        {
            SystemResponse::Read { content, .. } => assert_eq!(content, "fn main() {}\n"),
            other => panic!("expected Read ok for internal symlink, got {other:?}"),
        }
    }

    // Missing file inside root yields NotFound
    match rpc_call(
        &mut ws,
        9,
        SystemRequest::Stat {
            uri: file_uri(&srv.canon_root.join("does_not_exist.rs")),
        },
    )
    .await
    {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::NotFound),
        other => panic!("expected NotFound, got {other:?}"),
    }

    // List root (non-recursive) excludes escaping symlinks
    match rpc_call(
        &mut ws,
        10,
        SystemRequest::List {
            uri: file_uri(&srv.canon_root),
            recursive: false,
        },
    )
    .await
    {
        SystemResponse::List { entries, .. } => {
            let paths: Vec<&str> = entries.iter().map(|e| e.uri.path()).collect();
            assert!(!paths.iter().any(|p| p.contains("escape")));
            assert!(paths.iter().any(|p| p.ends_with("/src")));
        }
        other => panic!("expected List, got {other:?}"),
    }

    // List recursive includes src/main.rs
    match rpc_call(
        &mut ws,
        11,
        SystemRequest::List {
            uri: file_uri(&srv.canon_root),
            recursive: true,
        },
    )
    .await
    {
        SystemResponse::List { entries, .. } => {
            let paths: Vec<&str> = entries.iter().map(|e| e.uri.path()).collect();
            assert!(paths.iter().any(|p| p.ends_with("/src/main.rs")));
        }
        other => panic!("expected recursive List, got {other:?}"),
    }

    // Rename & Remove
    let renamed = sub_dir.join("lib.rs");
    match rpc_call(
        &mut ws,
        12,
        SystemRequest::Rename {
            from: file_uri(&main_rs),
            to: file_uri(&renamed),
        },
    )
    .await
    {
        SystemResponse::RenameOk { .. } => {}
        other => panic!("expected RenameOk, got {other:?}"),
    }
    assert!(!main_rs.exists());
    assert!(renamed.exists());

    match rpc_call(
        &mut ws,
        13,
        SystemRequest::Remove {
            uri: file_uri(&renamed),
        },
    )
    .await
    {
        SystemResponse::RemoveOk { .. } => {}
        other => panic!("expected RemoveOk, got {other:?}"),
    }
    assert!(!renamed.exists());
}

#[tokio::test]
async fn write_cas_handles_create_update_mtime_touch_and_conflict() {
    let srv = spawn_daemon(|_| {}).await;
    let target = srv.canon_root.join("doc.txt");
    let uri = file_uri(&target);

    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws connect: {code}"));

    // 1. Create new file with expected_base: None
    let rev1 = match rpc_call(
        &mut ws,
        1,
        SystemRequest::WriteCas {
            uri: uri.clone(),
            expected_base: None,
            content: "hello v1\n".to_owned(),
        },
    )
    .await
    {
        SystemResponse::WriteCasOk {
            base_revision,
            metadata,
            ..
        } => {
            assert_eq!(base_revision.byte_len, 9);
            assert_eq!(metadata.byte_len, 9);
            base_revision
        }
        other => panic!("expected WriteCasOk on create, got {other:?}"),
    };

    // 2. Read confirms content and BaseRevision
    match rpc_call(&mut ws, 2, SystemRequest::Read { uri: uri.clone() }).await {
        SystemResponse::Read {
            content,
            base_revision,
            ..
        } => {
            assert_eq!(content, "hello v1\n");
            assert_eq!(base_revision, rev1);
        }
        other => panic!("expected Read, got {other:?}"),
    }

    // 3. Touch mtime on disk with identical bytes -> NO conflict!
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&target)
        .unwrap_or_else(|e| panic!("open for touch: {e}"));
    let bumped = SystemTime::now() + Duration::from_secs(10);
    file.set_modified(bumped)
        .unwrap_or_else(|e| panic!("set_modified: {e}"));
    drop(file);

    let rev2 = match rpc_call(
        &mut ws,
        3,
        SystemRequest::WriteCas {
            uri: uri.clone(),
            expected_base: Some(rev1.clone()),
            content: "hello v2\n".to_owned(),
        },
    )
    .await
    {
        SystemResponse::WriteCasOk { base_revision, .. } => {
            assert_ne!(base_revision, rev1);
            base_revision
        }
        other => panic!("expected WriteCasOk after mtime-only touch, got {other:?}"),
    };

    // 4. External disk modification -> Conflict metadata only, disk unchanged
    std::fs::write(&target, "external edit!\n")
        .unwrap_or_else(|e| panic!("external write: {e}"));

    match rpc_call(
        &mut ws,
        4,
        SystemRequest::WriteCas {
            uri: uri.clone(),
            expected_base: Some(rev2.clone()),
            content: "my conflicting edit\n".to_owned(),
        },
    )
    .await
    {
        SystemResponse::WriteCasConflict(conflict) => {
            assert!(conflict.exists);
            assert_eq!(conflict.expected_base, Some(rev2));
            let current = conflict
                .current_base
                .unwrap_or_else(|| panic!("expected current_base"));
            assert_eq!(current.byte_len, 15);
            assert!(!conflict.message.contains("external edit"));
        }
        other => panic!("expected WriteCasConflict, got {other:?}"),
    }
    let disk_after =
        std::fs::read_to_string(&target).unwrap_or_else(|e| panic!("read disk: {e}"));
    assert_eq!(disk_after, "external edit!\n");

    // 5. Creating with expected_base: None when file already exists -> Conflict
    match rpc_call(
        &mut ws,
        5,
        SystemRequest::WriteCas {
            uri: uri.clone(),
            expected_base: None,
            content: "overwrite?".to_owned(),
        },
    )
    .await
    {
        SystemResponse::WriteCasConflict(conflict) => {
            assert!(conflict.exists);
            assert_eq!(conflict.expected_base, None);
            assert!(conflict.current_base.is_some());
        }
        other => panic!("expected WriteCasConflict on clobber, got {other:?}"),
    }

    // 6. Updating when file was deleted externally -> Conflict(exists: false)
    std::fs::remove_file(&target).unwrap_or_else(|e| panic!("remove file: {e}"));
    match rpc_call(
        &mut ws,
        6,
        SystemRequest::WriteCas {
            uri,
            expected_base: Some(BaseRevision::new(15, "00")),
            content: "ghost".to_owned(),
        },
    )
    .await
    {
        SystemResponse::WriteCasConflict(conflict) => {
            assert!(!conflict.exists);
            assert_eq!(conflict.current_base, None);
        }
        other => panic!("expected WriteCasConflict on deleted target, got {other:?}"),
    }
}

#[tokio::test]
async fn read_and_write_cas_reject_binary_and_files_exceeding_16mb() {
    let srv = spawn_daemon(|_| {}).await;
    let bin_path = srv.canon_root.join("blob.bin");
    std::fs::write(&bin_path, [0xff_u8, 0xfe, 0x00, 0x80])
        .unwrap_or_else(|e| panic!("write bin: {e}"));

    let big_path = srv.canon_root.join("huge.txt");
    let over_cap = (DEFAULT_MAX_FILE_BYTES as usize) + 1;
    let big_bytes = vec![b'a'; over_cap];
    std::fs::write(&big_path, &big_bytes).unwrap_or_else(|e| panic!("write big: {e}"));

    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws connect: {code}"));

    match rpc_call(
        &mut ws,
        1,
        SystemRequest::Read {
            uri: file_uri(&bin_path),
        },
    )
    .await
    {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::BinaryFile),
        other => panic!("expected BinaryFile error, got {other:?}"),
    }

    match rpc_call(
        &mut ws,
        2,
        SystemRequest::Read {
            uri: file_uri(&big_path),
        },
    )
    .await
    {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::FileTooLarge),
        other => panic!("expected FileTooLarge error on read, got {other:?}"),
    }

    let huge_str = "b".repeat(over_cap);
    let new_big = srv.canon_root.join("new_huge.txt");
    match rpc_call(
        &mut ws,
        3,
        SystemRequest::WriteCas {
            uri: file_uri(&new_big),
            expected_base: None,
            content: huge_str,
        },
    )
    .await
    {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::FileTooLarge),
        other => panic!("expected FileTooLarge error on write_cas, got {other:?}"),
    }
    assert!(!new_big.exists());
}

#[tokio::test]
async fn watch_emits_created_modified_renamed_and_removed_events() {
    let srv = spawn_daemon(|_| {}).await;
    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws connect: {code}"));

    let root_uri = file_uri(&srv.canon_root);
    match rpc_call(
        &mut ws,
        1,
        SystemRequest::Watch {
            uri: root_uri.clone(),
            recursive: true,
        },
    )
    .await
    {
        SystemResponse::WatchAck { uri } => assert_eq!(uri, root_uri),
        other => panic!("expected WatchAck, got {other:?}"),
    }

    // Give watcher a brief moment to settle
    tokio::time::sleep(Duration::from_millis(100)).await;

    let watched_file = srv.canon_root.join("watched.txt");
    let watched_uri = file_uri(&watched_file);
    std::fs::write(&watched_file, "one\n").unwrap_or_else(|e| panic!("create watched: {e}"));

    let ev_created = recv_watch_event(&mut ws, Duration::from_secs(3), |ev| {
        matches!(ev, WatchEvent::Created { uri, .. } if uri == &watched_uri)
    })
    .await;
    assert!(ev_created.is_some(), "expected WatchEvent::Created");

    // Modify
    tokio::time::sleep(Duration::from_millis(50)).await;
    std::fs::write(&watched_file, "one\ntwo\n").unwrap_or_else(|e| panic!("modify watched: {e}"));
    let ev_modified = recv_watch_event(&mut ws, Duration::from_secs(3), |ev| {
        matches!(ev, WatchEvent::Modified { uri, .. } if uri == &watched_uri)
    })
    .await;
    assert!(ev_modified.is_some(), "expected WatchEvent::Modified");

    // Rename
    tokio::time::sleep(Duration::from_millis(50)).await;
    let moved_file = srv.canon_root.join("moved.txt");
    let moved_uri = file_uri(&moved_file);
    std::fs::rename(&watched_file, &moved_file).unwrap_or_else(|e| panic!("rename watched: {e}"));

    let ev_moved = recv_watch_event(&mut ws, Duration::from_secs(3), |ev| {
        matches!(ev, WatchEvent::Created { uri, .. } if uri == &moved_uri)
    })
    .await;
    assert!(ev_moved.is_some(), "expected WatchEvent::Created for renamed target");

    // Remove
    tokio::time::sleep(Duration::from_millis(50)).await;
    std::fs::remove_file(&moved_file).unwrap_or_else(|e| panic!("remove moved: {e}"));
    let ev_removed = recv_watch_event(&mut ws, Duration::from_secs(3), |ev| {
        matches!(ev, WatchEvent::Removed { uri } if uri == &moved_uri)
    })
    .await;
    assert!(ev_removed.is_some(), "expected WatchEvent::Removed");

    // Unwatch
    match rpc_call(&mut ws, 2, SystemRequest::Unwatch { uri: root_uri }).await {
        SystemResponse::UnwatchAck { .. } => {}
        other => panic!("expected UnwatchAck, got {other:?}"),
    }
}

#[tokio::test]
async fn ws_close_cleans_up_watchers_without_explicit_unwatch() {
    let srv = spawn_daemon(|_| {}).await;
    let root_uri = file_uri(&srv.canon_root);

    let mut ws1 = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws1 connect: {code}"));
    let mut ws2 = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws2 connect: {code}"));

    match rpc_call(
        &mut ws1,
        1,
        SystemRequest::Watch {
            uri: root_uri.clone(),
            recursive: true,
        },
    )
    .await
    {
        SystemResponse::WatchAck { .. } => {}
        other => panic!("ws1 expected WatchAck, got {other:?}"),
    }

    match rpc_call(
        &mut ws2,
        1,
        SystemRequest::Watch {
            uri: root_uri,
            recursive: false,
        },
    )
    .await
    {
        SystemResponse::WatchAck { .. } => {}
        other => panic!("ws2 expected WatchAck, got {other:?}"),
    }

    assert_eq!(srv.state.watch_manager.connection_count(), 2);
    assert_eq!(srv.state.watch_manager.watched_path_count(), 1);

    // Close ws1 without calling Unwatch; ws2 must still keep the shared path watched.
    let _ = ws1.close(None).await;
    drop(ws1);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while srv.state.watch_manager.connection_count() != 1
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(srv.state.watch_manager.connection_count(), 1);
    assert_eq!(srv.state.watch_manager.watched_path_count(), 1);

    // Verify ws2 still receives events on the shared watch.
    let probe = srv.canon_root.join("after_ws1_close.txt");
    let probe_uri = file_uri(&probe);
    std::fs::write(&probe, "still watched\n").unwrap_or_else(|e| panic!("write probe: {e}"));
    let ev = recv_watch_event(&mut ws2, Duration::from_secs(3), |ev| {
        matches!(ev, WatchEvent::Created { uri, .. } if uri == &probe_uri)
    })
    .await;
    assert!(ev.is_some(), "ws2 must still receive WatchEvent after ws1 closes");

    // Close ws2 without calling Unwatch; both connections and watched_paths must drop to 0.
    let _ = ws2.close(None).await;
    drop(ws2);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while (srv.state.watch_manager.connection_count() != 0
        || srv.state.watch_manager.watched_path_count() != 0)
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(srv.state.watch_manager.connection_count(), 0);
    assert_eq!(srv.state.watch_manager.watched_path_count(), 0);
}

#[tokio::test]
async fn static_dir_serving_returns_index_and_fallback() {
    let static_tmp = TempDir::new().unwrap_or_else(|e| panic!("static tempdir: {e}"));
    let index_html = "<!doctype html><html><body>slimvim</body></html>";
    std::fs::write(static_tmp.path().join("index.html"), index_html)
        .unwrap_or_else(|e| panic!("write index.html: {e}"));

    let static_path = static_tmp.path().to_path_buf();
    let srv = spawn_daemon(|cfg| {
        cfg.static_dir = Some(static_path);
    })
    .await;

    let resp = reqwest::get(format!("http://{}/", srv.addr))
        .await
        .unwrap_or_else(|e| panic!("GET /: {e}"));
    assert_eq!(resp.status().as_u16(), 200);
    let body = resp.text().await.unwrap_or_else(|e| panic!("text: {e}"));
    assert_eq!(body, index_html);

    let fallback = reqwest::get(format!("http://{}/some/spa/route", srv.addr))
        .await
        .unwrap_or_else(|e| panic!("GET fallback: {e}"));
    assert_eq!(fallback.status().as_u16(), 200);
    let fb_body = fallback
        .text()
        .await
        .unwrap_or_else(|e| panic!("fallback text: {e}"));
    assert_eq!(fb_body, index_html);
}

#[tokio::test]
async fn get_config_loads_workspace_files_falls_back_to_default_and_rejects_malformed() {
    let srv = spawn_daemon(|_| {}).await;
    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|s| panic!("ws connect failed: {s}"));

    // 1. Default fallback when no config file exists.
    let resp = rpc_call(&mut ws, 1, SystemRequest::GetConfig).await;
    assert_eq!(resp, SystemResponse::Config(Box::default()));

    // 2. Valid JSON config (`slimvim.json`).
    let json_path = srv.canon_root.join("slimvim.json");
    std::fs::write(
        &json_path,
        r##"{"enabled_plugins":["mode_touch"],"theme":{"appearance":"light","background":"#fff"}}"##,
    )
    .unwrap_or_else(|e| panic!("write slimvim.json: {e}"));
    let resp = rpc_call(&mut ws, 2, SystemRequest::GetConfig).await;
    match resp {
        SystemResponse::Config(cfg) => {
            assert_eq!(cfg.enabled_plugins, vec!["mode_touch"]);
            assert_eq!(cfg.theme.appearance, ThemeAppearance::Light);
            assert_eq!(cfg.theme.background, "#fff");
            assert_eq!(cfg.version, ConfigFile::default().version);
        }
        other => panic!("expected Config response, got {other:?}"),
    }

    // 3. `.slimvim.toml` takes precedence over `slimvim.json`.
    let toml_path = srv.canon_root.join(".slimvim.toml");
    std::fs::write(
        &toml_path,
        r##"
enabled_plugins = ["mode_vim", "lsp_client"]
[theme]
name = "workspace-toml"
"##,
    )
    .unwrap_or_else(|e| panic!("write .slimvim.toml: {e}"));
    let resp = rpc_call(&mut ws, 3, SystemRequest::GetConfig).await;
    match resp {
        SystemResponse::Config(cfg) => {
            assert_eq!(cfg.enabled_plugins, vec!["mode_vim", "lsp_client"]);
            assert_eq!(cfg.theme.name, "workspace-toml");
        }
        other => panic!("expected Config response, got {other:?}"),
    }

    // 4. Malformed config syntax returns ErrorCode::InvalidRequest.
    std::fs::write(&toml_path, "version = 99\n")
        .unwrap_or_else(|e| panic!("write malformed .slimvim.toml: {e}"));
    let resp = rpc_call(&mut ws, 4, SystemRequest::GetConfig).await;
    match resp {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::InvalidRequest),
        other => panic!("expected InvalidRequest error, got {other:?}"),
    }
    std::fs::remove_file(&toml_path).unwrap_or_else(|e| panic!("rm .slimvim.toml: {e}"));
    std::fs::remove_file(&json_path).unwrap_or_else(|e| panic!("rm slimvim.json: {e}"));

    // 5. Symlinked config outside workspace root is rejected via path_guard.
    #[cfg(unix)]
    {
        let outside_dir = TempDir::new().unwrap_or_else(|e| panic!("outside tempdir: {e}"));
        let outside_cfg = outside_dir.path().join("evil.toml");
        std::fs::write(&outside_cfg, "enabled_plugins = [\"evil\"]\n")
            .unwrap_or_else(|e| panic!("write outside cfg: {e}"));
        std::os::unix::fs::symlink(&outside_cfg, &toml_path)
            .unwrap_or_else(|e| panic!("symlink: {e}"));

        let resp = rpc_call(&mut ws, 5, SystemRequest::GetConfig).await;
        match resp {
            SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::PathOutsideRoot),
            other => panic!("expected PathOutsideRoot error, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn ws_origin_guard_normalizes_default_ports_against_host_header() {
    let srv = spawn_daemon(|_| {}).await;

    assert!(
        connect_ws_with_headers(srv.addr, Some("https://editor.example"), Some("editor.example:443"))
            .await
            .is_ok()
    );
    assert!(
        connect_ws_with_headers(srv.addr, Some("https://editor.example:443"), Some("editor.example"))
            .await
            .is_ok()
    );
    assert!(
        connect_ws_with_headers(srv.addr, Some("http://editor.example"), Some("editor.example:80"))
            .await
            .is_ok()
    );
    assert!(
        connect_ws_with_headers(srv.addr, Some("http://editor.example:80"), Some("editor.example"))
            .await
            .is_ok()
    );
    assert_eq!(
        connect_ws_with_headers(srv.addr, Some("https://editor.example:80"), Some("editor.example"))
            .await
            .err(),
        Some(403)
    );
    assert_eq!(
        connect_ws_with_headers(srv.addr, Some("https://editor.example"), Some("editor.example:8443"))
            .await
            .err(),
        Some(403)
    );
}

#[tokio::test]
async fn concurrent_write_cas_over_ws_serializes_per_path_and_returns_conflict() {
    let srv = spawn_daemon(|_| {}).await;
    let target = srv.canon_root.join("concurrent.txt");
    let uri = file_uri(&target);

    let mut ws1 = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws1 connect: {code}"));
    let mut ws2 = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws2 connect: {code}"));

    let base_rev = match rpc_call(
        &mut ws1,
        1,
        SystemRequest::WriteCas {
            uri: uri.clone(),
            expected_base: None,
            content: "base content\n".to_owned(),
        },
    )
    .await
    {
        SystemResponse::WriteCasOk { base_revision, .. } => base_revision,
        other => panic!("expected WriteCasOk on setup, got {other:?}"),
    };

    let (resp1, resp2) = tokio::join!(
        rpc_call(
            &mut ws1,
            2,
            SystemRequest::WriteCas {
                uri: uri.clone(),
                expected_base: Some(base_rev.clone()),
                content: "from client 1\n".to_owned(),
            },
        ),
        rpc_call(
            &mut ws2,
            2,
            SystemRequest::WriteCas {
                uri: uri.clone(),
                expected_base: Some(base_rev.clone()),
                content: "from client 2\n".to_owned(),
            },
        ),
    );

    let (winner_content, winner_rev) = match (resp1, resp2) {
        (
            SystemResponse::WriteCasOk { base_revision, .. },
            SystemResponse::WriteCasConflict(conflict),
        ) => {
            assert!(conflict.exists);
            assert_eq!(conflict.expected_base, Some(base_rev));
            assert_eq!(conflict.current_base, Some(base_revision.clone()));
            ("from client 1\n", base_revision)
        }
        (
            SystemResponse::WriteCasConflict(conflict),
            SystemResponse::WriteCasOk { base_revision, .. },
        ) => {
            assert!(conflict.exists);
            assert_eq!(conflict.expected_base, Some(base_rev));
            assert_eq!(conflict.current_base, Some(base_revision.clone()));
            ("from client 2\n", base_revision)
        }
        (r1, r2) => panic!("expected one WriteCasOk and one WriteCasConflict, got {r1:?} and {r2:?}"),
    };

    let disk = std::fs::read_to_string(&target).unwrap_or_else(|e| panic!("read target: {e}"));
    assert_eq!(disk, winner_content);

    match rpc_call(&mut ws1, 3, SystemRequest::Read { uri }).await {
        SystemResponse::Read {
            content,
            base_revision,
            ..
        } => {
            assert_eq!(content, winner_content);
            assert_eq!(base_revision, winner_rev);
        }
        other => panic!("expected Read, got {other:?}"),
    }
}

#[tokio::test]
async fn search_streams_rg_matches_and_respects_case_and_max_results() {
    let srv = spawn_daemon(|_| {}).await;
    let src_dir = srv.canon_root.join("src");
    std::fs::create_dir_all(&src_dir).unwrap_or_else(|e| panic!("mkdir src: {e}"));
    let file_a = src_dir.join("alpha.rs");
    let file_b = src_dir.join("beta.rs");
    std::fs::write(&file_a, "let Needle = 1;\nlet needle = 2;\n")
        .unwrap_or_else(|e| panic!("write alpha: {e}"));
    std::fs::write(&file_b, "fn use_needle() { let x = \"--flag\"; }\n")
        .unwrap_or_else(|e| panic!("write beta: {e}"));

    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws connect: {code}"));

    // Case-sensitive search for "needle" should find 2 matches (line 2 of alpha.rs, line 1 of beta.rs).
    let res_sensitive = rpc_stream_call(
        &mut ws,
        1,
        SystemRequest::Search {
            query: "needle".to_owned(),
            root: None,
            case_sensitive: true,
            max_results: None,
        },
    )
    .await;
    let matches_sensitive: Vec<_> = res_sensitive
        .iter()
        .filter_map(|r| match r {
            SystemResponse::SearchMatch(m) => Some(m),
            _ => None,
        })
        .collect();
    assert_eq!(matches_sensitive.len(), 2, "got {res_sensitive:?}");
    assert!(matches!(
        res_sensitive.last(),
        Some(SystemResponse::SearchDone {
            total_matches: 2,
            truncated: false
        })
    ));

    // Case-insensitive search with max_results: Some(2) should truncate at 2 out of 3 matches.
    let res_truncated = rpc_stream_call(
        &mut ws,
        2,
        SystemRequest::Search {
            query: "needle".to_owned(),
            root: Some(file_uri(&src_dir)),
            case_sensitive: false,
            max_results: Some(2),
        },
    )
    .await;
    let matches_truncated: Vec<_> = res_truncated
        .iter()
        .filter_map(|r| match r {
            SystemResponse::SearchMatch(m) => Some(m),
            _ => None,
        })
        .collect();
    assert_eq!(matches_truncated.len(), 2, "got {res_truncated:?}");
    assert!(matches!(
        res_truncated.last(),
        Some(SystemResponse::SearchDone {
            total_matches: 2,
            truncated: true
        })
    ));

    // Leading-dash query must pass `--` before query so rg does not treat it as a flag.
    let res_dash = rpc_stream_call(
        &mut ws,
        3,
        SystemRequest::Search {
            query: "--flag".to_owned(),
            root: None,
            case_sensitive: true,
            max_results: None,
        },
    )
    .await;
    let matches_dash: Vec<_> = res_dash
        .iter()
        .filter_map(|r| match r {
            SystemResponse::SearchMatch(m) => Some(m),
            _ => None,
        })
        .collect();
    assert_eq!(matches_dash.len(), 1, "got {res_dash:?}");
    let first_dash = matches_dash.first().unwrap_or_else(|| panic!("missing dash match"));
    assert_eq!(first_dash.uri, file_uri(&file_b));
    assert_eq!(first_dash.line_number, 1);
    assert!(!first_dash.submatches.is_empty());
}

#[tokio::test]
async fn search_fallback_walk_works_when_rg_missing_and_skips_ignored_binary_and_oversized() {
    let srv = spawn_daemon(|cfg| {
        cfg.max_file_bytes = 256;
        cfg.rg_bin = "__slimvim_missing_rg_binary_for_test__".to_owned();
    })
    .await;

    std::fs::write(srv.canon_root.join("good.txt"), "First line\nFind NEEDLE here\n")
        .unwrap_or_else(|e| panic!("write good: {e}"));
    std::fs::write(srv.canon_root.join("binary.bin"), b"needle\0\xff\xfe")
        .unwrap_or_else(|e| panic!("write bin: {e}"));
    std::fs::write(srv.canon_root.join("huge.txt"), "needle ".repeat(80))
        .unwrap_or_else(|e| panic!("write huge: {e}"));

    for skipped_dir in [".git", "node_modules", "target", ".hg", ".svn"] {
        let dir = srv.canon_root.join(skipped_dir);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir {skipped_dir}: {e}"));
        std::fs::write(dir.join("ignored.txt"), "needle inside ignored dir\n")
            .unwrap_or_else(|e| panic!("write ignored: {e}"));
    }

    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws connect: {code}"));

    let res = rpc_stream_call(
        &mut ws,
        10,
        SystemRequest::Search {
            query: "needle".to_owned(),
            root: None,
            case_sensitive: false,
            max_results: Some(10),
        },
    )
    .await;

    let hits: Vec<_> = res
        .iter()
        .filter_map(|r| match r {
            SystemResponse::SearchMatch(m) => Some(m),
            _ => None,
        })
        .collect();
    assert_eq!(hits.len(), 1, "expected only good.txt match, got {res:?}");
    let m = hits.first().unwrap_or_else(|| panic!("missing hit"));
    assert_eq!(m.uri, file_uri(&srv.canon_root.join("good.txt")));
    assert_eq!(m.line_number, 2);
    assert_eq!(m.column, 5);
    assert_eq!(m.byte_offset, 11);
    assert_eq!(m.line_text, "Find NEEDLE here");
    assert_eq!(m.submatches.len(), 1);
    let sub = m.submatches.first().unwrap_or_else(|| panic!("missing submatch"));
    assert_eq!(sub.start, 5);
    assert_eq!(sub.end, 11);
    assert!(matches!(
        res.last(),
        Some(SystemResponse::SearchDone {
            total_matches: 1,
            truncated: false
        })
    ));
}

#[tokio::test]
async fn search_and_exec_reject_outside_root_traversal_and_escaping_symlinks() {
    let outside = TempDir::new().unwrap_or_else(|e| panic!("outside tempdir: {e}"));
    std::fs::write(outside.path().join("secret.txt"), "needle secret\n")
        .unwrap_or_else(|e| panic!("write secret: {e}"));

    let srv = spawn_daemon(|_| {}).await;
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), srv.canon_root.join("escape_link"))
        .unwrap_or_else(|e| panic!("symlink: {e}"));

    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws connect: {code}"));

    let outside_uri = file_uri(outside.path());
    let traversal_uri = Uri::file(&format!("{}/../outside", srv.canon_root.display()))
        .unwrap_or_else(|e| panic!("traversal uri: {e}"));
    let symlink_uri = file_uri(&srv.canon_root.join("escape_link"));

    for (req_id, bad_root) in [
        (1, outside_uri.clone()),
        (2, traversal_uri.clone()),
        #[cfg(unix)]
        (3, symlink_uri.clone()),
    ] {
        let resp = rpc_call(
            &mut ws,
            req_id,
            SystemRequest::Search {
                query: "needle".to_owned(),
                root: Some(bad_root),
                case_sensitive: false,
                max_results: None,
            },
        )
        .await;
        assert!(
            matches!(
                resp,
                SystemResponse::Error(ref err) if err.code == ErrorCode::PathOutsideRoot
            ),
            "expected PathOutsideRoot for Search, got {resp:?}"
        );
    }

    for (req_id, bad_cwd) in [
        (11, outside_uri),
        (12, traversal_uri),
        #[cfg(unix)]
        (13, symlink_uri),
    ] {
        let resp = rpc_call(
            &mut ws,
            req_id,
            SystemRequest::Exec {
                command: "echo".to_owned(),
                args: vec!["hi".to_owned()],
                cwd: Some(bad_cwd),
            },
        )
        .await;
        assert!(
            matches!(
                resp,
                SystemResponse::Error(ref err) if err.code == ErrorCode::PathOutsideRoot
            ),
            "expected PathOutsideRoot for Exec, got {resp:?}"
        );
    }
}

#[tokio::test]
async fn exec_streams_stdout_stderr_and_exit_code() {
    let srv = spawn_daemon(|_| {}).await;
    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws connect: {code}"));

    let res = rpc_stream_call(
        &mut ws,
        1,
        SystemRequest::Exec {
            command: "sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                "printf 'out-1\\n'; printf 'err-1\\n' >&2; exit 7".to_owned(),
            ],
            cwd: None,
        },
    )
    .await;

    let mut combined_stdout = String::new();
    let mut combined_stderr = String::new();
    for item in &res {
        if let SystemResponse::ExecOutput { stdout, stderr } = item {
            combined_stdout.push_str(stdout);
            combined_stderr.push_str(stderr);
        }
    }
    assert_eq!(combined_stdout, "out-1\n");
    assert_eq!(combined_stderr, "err-1\n");
    assert!(matches!(
        res.last(),
        Some(SystemResponse::ExecDone { exit_code: Some(7) })
    ));
}

#[tokio::test]
async fn cancel_aborts_active_search_and_exec_and_reaps_child() {
    let srv = spawn_daemon(|_| {}).await;
    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws connect: {code}"));

    // 1. Start a long-running exec that writes a PID file so we can verify termination & reaping.
    let pid_file = srv.canon_root.join("child.pid");
    let script = format!(
        "echo $$ > \"{}\"; exec sleep 30",
        pid_file.display()
    );
    send_rpc(
        &mut ws,
        100,
        SystemRequest::Exec {
            command: "sh".to_owned(),
            args: vec!["-c".to_owned(), script],
            cwd: None,
        },
    )
    .await;

    // Wait briefly until child writes its PID file.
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
    let pid = pid.unwrap_or_else(|| panic!("child process never wrote pid file"));

    let cancel_resp = rpc_call(
        &mut ws,
        101,
        SystemRequest::Cancel {
            target_id: RequestId::Number(100),
        },
    )
    .await;
    assert_eq!(
        cancel_resp,
        SystemResponse::Canceled {
            target_id: RequestId::Number(100)
        }
    );

    // Verify no ExecDone arrives for canceled request 100.
    let extra = recv_response_for_id(&mut ws, 100, Duration::from_millis(150)).await;
    assert!(
        extra.is_none(),
        "did not expect ExecDone after cancellation, got {extra:?}"
    );

    // Verify process is terminated and reaped (kill -0 returns non-zero).
    let out = std::process::Command::new("kill")
        .args(["-0", &pid])
        .output()
        .unwrap_or_else(|e| panic!("kill -0: {e}"));
    assert!(
        !out.status.success(),
        "child pid {pid} should not still be alive"
    );

    // 2. Verify empty search query and invalid/control-char exec command are rejected cleanly.
    let empty_search = rpc_call(
        &mut ws,
        150,
        SystemRequest::Search {
            query: String::new(),
            root: None,
            case_sensitive: false,
            max_results: None,
        },
    )
    .await;
    assert!(matches!(
        empty_search,
        SystemResponse::Error(ref err) if err.code == ErrorCode::InvalidRequest
    ));

    let bad_exec = rpc_call(
        &mut ws,
        151,
        SystemRequest::Exec {
            command: "echo\nbad".to_owned(),
            args: Vec::new(),
            cwd: None,
        },
    )
    .await;
    assert!(matches!(
        bad_exec,
        SystemResponse::Error(ref err) if err.code == ErrorCode::InvalidRequest
    ));

    // 3. Verify valid cwd inside workspace root works.
    let sub_dir = srv.canon_root.join("sub_cwd");
    std::fs::create_dir_all(&sub_dir).unwrap_or_else(|e| panic!("mkdir sub_cwd: {e}"));
    let cwd_res = rpc_stream_call(
        &mut ws,
        152,
        SystemRequest::Exec {
            command: "pwd".to_owned(),
            args: Vec::new(),
            cwd: Some(file_uri(&sub_dir)),
        },
    )
    .await;
    let pwd_out: String = cwd_res
        .iter()
        .filter_map(|r| match r {
            SystemResponse::ExecOutput { stdout, .. } => Some(stdout.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(pwd_out.trim(), sub_dir.to_string_lossy());
    assert!(matches!(
        cwd_res.last(),
        Some(SystemResponse::ExecDone { exit_code: Some(0) })
    ));

    // 2. Also test canceling a slow fallback walk search.
    let srv_walk = spawn_daemon(|cfg| {
        cfg.rg_bin = "__slimvim_missing_rg_binary_for_test__".to_owned();
    })
    .await;
    for i in 0..30 {
        std::fs::write(
            srv_walk.canon_root.join(format!("f_{i}.txt")),
            "needle line\n".repeat(100),
        )
        .unwrap_or_else(|e| panic!("write f_{i}: {e}"));
    }
    let mut ws2 = connect_ws(srv_walk.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws2 connect: {code}"));
    send_rpc(
        &mut ws2,
        200,
        SystemRequest::Search {
            query: "needle".to_owned(),
            root: None,
            case_sensitive: false,
            max_results: None,
        },
    )
    .await;
    let cancel_walk = rpc_call(
        &mut ws2,
        201,
        SystemRequest::Cancel {
            target_id: RequestId::Number(200),
        },
    )
    .await;
    assert_eq!(
        cancel_walk,
        SystemResponse::Canceled {
            target_id: RequestId::Number(200)
        }
    );
}

#[tokio::test]
async fn exec_missing_command_and_output_cap_return_expected_errors() {
    let srv = spawn_daemon(|_| {}).await;
    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws connect: {code}"));

    // 1. Missing executable -> ErrorCode::NotFound
    let missing_resp = rpc_call(
        &mut ws,
        1,
        SystemRequest::Exec {
            command: "__slimvim_nonexistent_exec_binary_for_test__".to_owned(),
            args: Vec::new(),
            cwd: None,
        },
    )
    .await;
    assert!(
        matches!(
            missing_resp,
            SystemResponse::Error(ref err) if err.code == ErrorCode::NotFound
        ),
        "expected ErrorCode::NotFound, got {missing_resp:?}"
    );

    // 2. Output exceeding MAX_EXEC_OUTPUT_BYTES (4 MiB) -> ErrorCode::FileTooLarge
    let cap_res = rpc_stream_call(
        &mut ws,
        2,
        SystemRequest::Exec {
            command: "sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                "head -c 4300000 /dev/zero | tr '\\0' 'a'".to_owned(),
            ],
            cwd: None,
        },
    )
    .await;
    assert!(
        matches!(
            cap_res.last(),
            Some(SystemResponse::Error(err)) if err.code == ErrorCode::FileTooLarge
        ),
        "expected terminal ErrorCode::FileTooLarge, got {:?}",
        cap_res.last()
    );
}

#[tokio::test]
async fn search_with_zero_max_results_returns_truncated_without_matches() {
    let srv = spawn_daemon(|_| {}).await;
    std::fs::write(srv.canon_root.join("sample.txt"), "needle one\nneedle two\n")
        .unwrap_or_else(|e| panic!("write sample.txt: {e}"));

    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|code| panic!("ws connect: {code}"));

    let res = rpc_stream_call(
        &mut ws,
        1,
        SystemRequest::Search {
            query: "needle".to_owned(),
            root: None,
            case_sensitive: false,
            max_results: Some(0),
        },
    )
    .await;

    let match_count = res
        .iter()
        .filter(|r| matches!(r, SystemResponse::SearchMatch(_)))
        .count();
    assert_eq!(match_count, 0, "expected 0 matches, got {res:?}");
    assert_eq!(
        res.last(),
        Some(&SystemResponse::SearchDone {
            total_matches: 0,
            truncated: true,
        })
    );
}

async fn recv_lsp_event_until<T>(
    ws: &mut WsStream,
    timeout: Duration,
    mut map_fn: impl FnMut(SystemResponse) -> Option<T>,
) -> Option<T> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let Ok(Some(Ok(msg))) = tokio::time::timeout(remaining, ws.next()).await else {
            return None;
        };
        if let Message::Text(txt) = msg {
            let Ok(env) = serde_json::from_str::<SystemResponseEnvelope>(&txt) else {
                continue;
            };
            if env.id.is_none()
                && let Some(matched) = map_fn(env.response)
            {
                return Some(matched);
            }
        }
    }
}

#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
        .is_ok_and(|out| out.status.success())
}

#[tokio::test]
async fn lsp_stream_start_validates_command_root_uri_containment_and_duplicate_stream_ids() {
    let srv = spawn_daemon(|_| {}).await;
    let outside = TempDir::new().unwrap_or_else(|e| panic!("outside tempdir: {e}"));

    let sub_dir = srv.canon_root.join("pkg");
    std::fs::create_dir_all(&sub_dir).unwrap_or_else(|e| panic!("mkdir pkg: {e}"));
    let regular_file = sub_dir.join("lib.rs");
    std::fs::write(&regular_file, "pub fn x() {}\n").unwrap_or_else(|e| panic!("write file: {e}"));

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.path(), srv.canon_root.join("escape_ws"))
            .unwrap_or_else(|e| panic!("symlink: {e}"));
    }

    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|c| panic!("ws connect: {c}"));

    // Invalid commands
    for (req_id, bad_cmd) in [(1, ""), (2, "   "), (3, "bad\0cmd"), (4, "bad\ncmd")] {
        match rpc_call(
            &mut ws,
            req_id,
            SystemRequest::LspStreamStart(LspStreamStart {
                stream_id: 1,
                language_id: "rust".to_owned(),
                command: bad_cmd.to_owned(),
                args: Vec::new(),
                root_uri: None,
            }),
        )
        .await
        {
            SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::InvalidRequest),
            other => panic!("expected InvalidRequest for cmd {bad_cmd:?}, got {other:?}"),
        }
    }

    // Non-file:// root_uri rejected
    let mem_uri = Uri::mem("ws").unwrap_or_else(|e| panic!("mem uri: {e}"));
    match rpc_call(
        &mut ws,
        5,
        SystemRequest::LspStreamStart(LspStreamStart {
            stream_id: 1,
            language_id: "rust".to_owned(),
            command: "python3".to_owned(),
            args: Vec::new(),
            root_uri: Some(mem_uri),
        }),
    )
    .await
    {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::InvalidRequest),
        other => panic!("expected InvalidRequest for mem:// root_uri, got {other:?}"),
    }

    // Out-of-root and traversal root_uri rejected with PathOutsideRoot
    match rpc_call(
        &mut ws,
        6,
        SystemRequest::LspStreamStart(LspStreamStart {
            stream_id: 1,
            language_id: "rust".to_owned(),
            command: "python3".to_owned(),
            args: Vec::new(),
            root_uri: Some(file_uri(outside.path())),
        }),
    )
    .await
    {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::PathOutsideRoot),
        other => panic!("expected PathOutsideRoot for outside root_uri, got {other:?}"),
    }

    let traversal_uri = Uri::file(&format!("{}/../outside", srv.canon_root.display()))
        .unwrap_or_else(|e| panic!("traversal uri: {e}"));
    match rpc_call(
        &mut ws,
        7,
        SystemRequest::LspStreamStart(LspStreamStart {
            stream_id: 1,
            language_id: "rust".to_owned(),
            command: "python3".to_owned(),
            args: Vec::new(),
            root_uri: Some(traversal_uri),
        }),
    )
    .await
    {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::PathOutsideRoot),
        other => panic!("expected PathOutsideRoot for traversal root_uri, got {other:?}"),
    }

    #[cfg(unix)]
    {
        match rpc_call(
            &mut ws,
            8,
            SystemRequest::LspStreamStart(LspStreamStart {
                stream_id: 1,
                language_id: "rust".to_owned(),
                command: "python3".to_owned(),
                args: Vec::new(),
                root_uri: Some(file_uri(&srv.canon_root.join("escape_ws"))),
            }),
        )
        .await
        {
            SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::PathOutsideRoot),
            other => panic!("expected PathOutsideRoot for escaping symlink, got {other:?}"),
        }
    }

    // Regular file as root_uri rejected with InvalidRequest
    match rpc_call(
        &mut ws,
        9,
        SystemRequest::LspStreamStart(LspStreamStart {
            stream_id: 1,
            language_id: "rust".to_owned(),
            command: "python3".to_owned(),
            args: Vec::new(),
            root_uri: Some(file_uri(&regular_file)),
        }),
    )
    .await
    {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::InvalidRequest),
        other => panic!("expected InvalidRequest for file root_uri, got {other:?}"),
    }

    // Valid subdir root_uri spawns inside resolved root and rejects duplicate active stream_id
    match rpc_call(
        &mut ws,
        10,
        SystemRequest::LspStreamStart(LspStreamStart {
            stream_id: 77,
            language_id: "rust".to_owned(),
            command: "python3".to_owned(),
            args: vec![
                "-u".to_owned(),
                "-c".to_owned(),
                "import os, time; print(os.getcwd(), flush=True); time.sleep(5)".to_owned(),
            ],
            root_uri: Some(file_uri(&sub_dir)),
        }),
    )
    .await
    {
        SystemResponse::LspStreamStarted { stream_id } => assert_eq!(stream_id, 77),
        other => panic!("expected LspStreamStarted, got {other:?}"),
    }

    let cwd_chunk = recv_lsp_event_until(&mut ws, Duration::from_secs(3), |resp| match resp {
        SystemResponse::LspStreamChunk(chunk) if chunk.stream_id == 77 && !chunk.is_stderr => {
            Some(chunk.payload)
        }
        _ => None,
    })
    .await
    .unwrap_or_else(|| panic!("expected stdout cwd chunk"));
    assert_eq!(cwd_chunk.trim(), sub_dir.to_string_lossy());

    // Duplicate stream_id while active rejected
    match rpc_call(
        &mut ws,
        11,
        SystemRequest::LspStreamStart(LspStreamStart {
            stream_id: 77,
            language_id: "rust".to_owned(),
            command: "python3".to_owned(),
            args: vec!["-c".to_owned(), "pass".to_owned()],
            root_uri: None,
        }),
    )
    .await
    {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::InvalidRequest),
        other => panic!("expected InvalidRequest for duplicate stream_id, got {other:?}"),
    }
}

#[tokio::test]
async fn lsp_stream_bidirectional_utf8_chunking_stderr_and_exit() {
    let srv = spawn_daemon(|_| {}).await;
    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|c| panic!("ws connect: {c}"));

    // Python mock stdio child:
    // 1. Writes stderr log
    // 2. Writes multi-byte UTF-8 emoji 🦀 split across two raw os.write(1, ...) calls
    // 3. Reads Content-Length frame from stdin, echoes response, and exits 0
    let py_script = r#"
import os, sys, time
os.write(2, b"mock-lsp-stderr\n")
crab = "🦀".encode("utf-8")
os.write(1, b"PRE:" + crab[:2])
time.sleep(0.05)
os.write(1, crab[2:] + b":POST\n")
hdr = b""
while not hdr.endswith(b"\r\n\r\n"):
    b = sys.stdin.buffer.read(1)
    if not b:
        sys.exit(1)
    hdr += b
clen = int(hdr.decode("ascii").split(":")[1].strip())
body = sys.stdin.buffer.read(clen).decode("utf-8")
resp = ('{"jsonrpc":"2.0","id":1,"result":{"echo":' + body + '}}').encode("utf-8")
os.write(1, f"Content-Length: {len(resp)}\r\n\r\n".encode("ascii") + resp)
"#;

    match rpc_call(
        &mut ws,
        1,
        SystemRequest::LspStreamStart(LspStreamStart {
            stream_id: 42,
            language_id: "rust".to_owned(),
            command: "python3".to_owned(),
            args: vec!["-u".to_owned(), "-c".to_owned(), py_script.to_owned()],
            root_uri: None,
        }),
    )
    .await
    {
        SystemResponse::LspStreamStarted { stream_id } => assert_eq!(stream_id, 42),
        other => panic!("expected LspStreamStarted, got {other:?}"),
    }

    // Reject client chunk with is_stderr: true or unknown stream_id
    match rpc_call(
        &mut ws,
        2,
        SystemRequest::LspStreamChunk(LspStreamChunk {
            stream_id: 42,
            payload: "bad".to_owned(),
            is_stderr: true,
        }),
    )
    .await
    {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::InvalidRequest),
        other => panic!("expected InvalidRequest for is_stderr=true, got {other:?}"),
    }

    match rpc_call(
        &mut ws,
        3,
        SystemRequest::LspStreamChunk(LspStreamChunk {
            stream_id: 9999,
            payload: "missing".to_owned(),
            is_stderr: false,
        }),
    )
    .await
    {
        SystemResponse::Error(err) => assert_eq!(err.code, ErrorCode::NotFound),
        other => panic!("expected NotFound for unknown stream_id, got {other:?}"),
    }

    // Send framed multi-byte UTF-8 JSON-RPC payload split across two LspStreamChunks
    let body = "{\"msg\":\"hello 🦀\"}";
    let framed = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
    let mid = framed.len() / 2;
    let first_half = framed.get(..mid).unwrap_or("").to_owned();
    let second_half = framed.get(mid..).unwrap_or("").to_owned();

    send_rpc(
        &mut ws,
        4,
        SystemRequest::LspStreamChunk(LspStreamChunk {
            stream_id: 42,
            payload: first_half,
            is_stderr: false,
        }),
    )
    .await;
    send_rpc(
        &mut ws,
        5,
        SystemRequest::LspStreamChunk(LspStreamChunk {
            stream_id: 42,
            payload: second_half,
            is_stderr: false,
        }),
    )
    .await;

    let mut stdout_acc = String::new();
    let mut stderr_acc = String::new();
    let mut exit_ev: Option<LspStreamExit> = None;
    let mut ack_4 = false;
    let mut ack_5 = false;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && (exit_ev.is_none() || !ack_4 || !ack_5) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(Some(Ok(Message::Text(txt)))) = tokio::time::timeout(remaining, ws.next()).await
        else {
            break;
        };
        let Ok(env) = serde_json::from_str::<SystemResponseEnvelope>(&txt) else {
            continue;
        };
        if let Some(id) = env.id {
            match (id, env.response) {
                (RequestId::Number(4), SystemResponse::LspStreamChunk(ack)) => {
                    assert_eq!(ack.stream_id, 42);
                    assert!(ack.payload.is_empty());
                    assert!(!ack.is_stderr);
                    ack_4 = true;
                }
                (RequestId::Number(5), SystemResponse::LspStreamChunk(ack)) => {
                    assert_eq!(ack.stream_id, 42);
                    assert!(ack.payload.is_empty());
                    assert!(!ack.is_stderr);
                    ack_5 = true;
                }
                _ => {}
            }
            continue;
        }
        match env.response {
            SystemResponse::LspStreamChunk(chunk) if chunk.stream_id == 42 => {
                if chunk.is_stderr {
                    stderr_acc.push_str(&chunk.payload);
                } else {
                    assert!(!chunk.payload.contains('\u{FFFD}'));
                    stdout_acc.push_str(&chunk.payload);
                }
            }
            SystemResponse::LspStreamExit(exit) if exit.stream_id == 42 => {
                exit_ev = Some(exit);
            }
            _ => {}
        }
    }

    assert!(ack_4, "missing LspStreamChunk ack for request 4");
    assert!(ack_5, "missing LspStreamChunk ack for request 5");

    assert!(stderr_acc.contains("mock-lsp-stderr"), "stderr: {stderr_acc:?}");
    assert!(stdout_acc.contains("PRE:🦀:POST\n"), "stdout: {stdout_acc:?}");
    assert!(stdout_acc.contains("\"msg\":\"hello 🦀\""), "stdout: {stdout_acc:?}");
    assert_eq!(
        exit_ev,
        Some(LspStreamExit {
            stream_id: 42,
            exit_code: Some(0),
            reason: None,
        })
    );
}

#[cfg(unix)]
#[tokio::test]
async fn lsp_stream_cancel_and_ws_disconnect_kill_and_reap_child_processes() {
    let srv = spawn_daemon(|_| {}).await;
    let pid_file_1 = srv.canon_root.join("child1.pid");
    let pid_file_2 = srv.canon_root.join("child2.pid");

    let mut ws = connect_ws(srv.addr, None)
        .await
        .unwrap_or_else(|c| panic!("ws connect: {c}"));

    let script = "import os, sys, time; open(sys.argv[1], 'w').write(str(os.getpid())); time.sleep(60)";

    match rpc_call(
        &mut ws,
        1,
        SystemRequest::LspStreamStart(LspStreamStart {
            stream_id: 101,
            language_id: "rust".to_owned(),
            command: "python3".to_owned(),
            args: vec![
                "-u".to_owned(),
                "-c".to_owned(),
                script.to_owned(),
                pid_file_1.to_string_lossy().into_owned(),
            ],
            root_uri: None,
        }),
    )
    .await
    {
        SystemResponse::LspStreamStarted { stream_id } => assert_eq!(stream_id, 101),
        other => panic!("expected LspStreamStarted 101, got {other:?}"),
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let pid1: u32 = loop {
        if let Ok(raw) = std::fs::read_to_string(&pid_file_1)
            && let Ok(p) = raw.trim().parse::<u32>()
        {
            break p;
        }
        assert!(tokio::time::Instant::now() < deadline, "timeout waiting for child1 pid");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(is_pid_alive(pid1));

    match rpc_call(
        &mut ws,
        2,
        SystemRequest::LspStreamCancel(LspStreamCancel { stream_id: 101 }),
    )
    .await
    {
        SystemResponse::LspStreamCanceled { stream_id } => assert_eq!(stream_id, 101),
        other => panic!("expected LspStreamCanceled, got {other:?}"),
    }
    assert!(!is_pid_alive(pid1), "child1 pid {pid1} should be killed and reaped");

    // Start second child and drop WebSocket without explicit cancel
    match rpc_call(
        &mut ws,
        3,
        SystemRequest::LspStreamStart(LspStreamStart {
            stream_id: 102,
            language_id: "rust".to_owned(),
            command: "python3".to_owned(),
            args: vec![
                "-u".to_owned(),
                "-c".to_owned(),
                script.to_owned(),
                pid_file_2.to_string_lossy().into_owned(),
            ],
            root_uri: None,
        }),
    )
    .await
    {
        SystemResponse::LspStreamStarted { stream_id } => assert_eq!(stream_id, 102),
        other => panic!("expected LspStreamStarted 102, got {other:?}"),
    }

    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(3);
    let pid2: u32 = loop {
        if let Ok(raw) = std::fs::read_to_string(&pid_file_2)
            && let Ok(p) = raw.trim().parse::<u32>()
        {
            break p;
        }
        assert!(tokio::time::Instant::now() < deadline2, "timeout waiting for child2 pid");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(is_pid_alive(pid2));

    let _ = ws.close(None).await;
    drop(ws);

    let reap_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while is_pid_alive(pid2) {
        assert!(
            tokio::time::Instant::now() < reap_deadline,
            "child2 pid {pid2} should be killed and reaped on WS disconnect"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn system_client_lsp_stream_roundtrip_and_cancel_against_live_daemon() {
    use slimvim_system::{SystemClient, SystemEvent, SystemProvider};

    let srv = spawn_daemon(|_| {}).await;
    let url = format!("ws://{}{WS_ROUTE}", srv.addr);
    let client = SystemClient::connect(&url)
        .await
        .unwrap_or_else(|e| panic!("SystemClient::connect: {e}"));
    let mut events = client.subscribe_events();

    let py_script = r#"
import sys
while True:
    hdr = b""
    while not hdr.endswith(b"\r\n\r\n"):
        b = sys.stdin.buffer.read(1)
        if not b:
            sys.exit(0)
        hdr += b
    clen = int(hdr.decode("ascii").split(":")[1].strip())
    body = sys.stdin.buffer.read(clen).decode("utf-8")
    resp = ('{"echo":' + body + '}').encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {len(resp)}\r\n\r\n".encode("ascii") + resp)
    sys.stdout.buffer.flush()
"#;

    let started = client
        .lsp_stream_start(LspStreamStart {
            stream_id: 707,
            language_id: "rust".to_owned(),
            command: "python3".to_owned(),
            args: vec!["-u".to_owned(), "-c".to_owned(), py_script.to_owned()],
            root_uri: None,
        })
        .await
        .unwrap_or_else(|e| panic!("lsp_stream_start: {e}"));
    assert_eq!(started, 707);

    let body = "{\"ping\":1}";
    let framed = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
    tokio::time::timeout(
        Duration::from_secs(3),
        client.lsp_stream_chunk(LspStreamChunk {
            stream_id: 707,
            payload: framed,
            is_stderr: false,
        }),
    )
    .await
    .unwrap_or_else(|_| panic!("lsp_stream_chunk timed out waiting for daemon ack"))
    .unwrap_or_else(|e| panic!("lsp_stream_chunk failed: {e}"));

    let mut stdout_acc = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !stdout_acc.contains("{\"echo\":{\"ping\":1}}")
    {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, events.recv()).await {
            Ok(Ok(SystemEvent::LspStreamChunk(chunk)))
                if chunk.stream_id == 707 && !chunk.is_stderr =>
            {
                stdout_acc.push_str(&chunk.payload);
            }
            Ok(Ok(_)) => {}
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            _ => break,
        }
    }
    assert!(
        stdout_acc.contains("{\"echo\":{\"ping\":1}}"),
        "expected echoed LSP payload, got {stdout_acc:?}"
    );

    let canceled = client
        .lsp_stream_cancel(LspStreamCancel { stream_id: 707 })
        .await
        .unwrap_or_else(|e| panic!("lsp_stream_cancel: {e}"));
    assert_eq!(canceled, 707);
}
