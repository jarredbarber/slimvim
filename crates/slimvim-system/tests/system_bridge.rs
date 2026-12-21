#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::sync::Arc;
use std::time::Duration;

use slimvim_protocol::{
    RequestId, SystemRequest, SystemRequestEnvelope, SystemResponse, SystemResponseEnvelope, Uri,
    WatchEvent,
};
use slimvim_system::{LocalSystem, SystemBridge, SystemProvider};
use tempfile::TempDir;

async fn recv_matching_envelope(
    bridge: &mut SystemBridge,
    timeout: Duration,
    mut pred: impl FnMut(&SystemResponseEnvelope) -> bool,
) -> Option<SystemResponseEnvelope> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        match tokio::time::timeout(remaining, bridge.recv_response()).await {
            Ok(Some(env)) if pred(&env) => return Some(env),
            Ok(Some(_)) => continue,
            _ => return None,
        }
    }
}

#[tokio::test]
async fn system_bridge_dispatches_envelopes_streams_and_unsolicited_events() {
    let dir = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let local: Arc<dyn SystemProvider> = Arc::new(
        LocalSystem::new(dir.path(), 1024 * 1024)
            .unwrap_or_else(|e| panic!("LocalSystem: {e}")),
    );
    let canon_root = std::fs::canonicalize(dir.path()).unwrap_or_else(|e| panic!("canon: {e}"));
    let root_uri = Uri::file(&canon_root.to_string_lossy()).unwrap_or_else(|e| panic!("uri: {e}"));

    let mut bridge = SystemBridge::new(Arc::clone(&local));

    // Write + Read
    let doc_path = canon_root.join("note.txt");
    let doc_uri = Uri::file(&doc_path.to_string_lossy()).unwrap_or_else(|e| panic!("uri: {e}"));

    bridge.dispatch_all([
        SystemRequestEnvelope::new(
            RequestId::Number(1),
            SystemRequest::WriteCas {
                uri: doc_uri.clone(),
                expected_base: None,
                content: "bridge hello\n".to_owned(),
            },
        ),
        SystemRequestEnvelope::new(RequestId::Number(2), SystemRequest::GetConfig),
    ]);

    let mut seen = std::collections::HashMap::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while seen.len() < 2 {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for responses 1 & 2");
        let env = tokio::time::timeout(remaining, bridge.recv_response())
            .await
            .unwrap_or_else(|e| panic!("timeout: {e}"))
            .unwrap_or_else(|| panic!("bridge closed"));
        if let Some(id) = env.id.clone() {
            seen.insert(id, env);
        }
    }
    let r1 = seen
        .remove(&RequestId::Number(1))
        .unwrap_or_else(|| panic!("expected response 1"));
    assert!(matches!(r1.response, SystemResponse::WriteCasOk { .. }));

    let r2 = seen
        .remove(&RequestId::Number(2))
        .unwrap_or_else(|| panic!("expected response 2"));
    assert!(matches!(r2.response, SystemResponse::Config(_)));

    // Watch + unsolicited WatchEvent
    bridge.dispatch_envelope(SystemRequestEnvelope::new(
        RequestId::Number(3),
        SystemRequest::Watch {
            uri: root_uri,
            recursive: true,
        },
    ));
    let r3 = recv_matching_envelope(&mut bridge, Duration::from_secs(5), |env| {
        env.id == Some(RequestId::Number(3))
    })
    .await
    .unwrap_or_else(|| panic!("expected WatchAck"));
    assert!(matches!(r3.response, SystemResponse::WatchAck { .. }));

    let watched = canon_root.join("from_disk.txt");
    let watched_uri =
        Uri::file(&watched.to_string_lossy()).unwrap_or_else(|e| panic!("watched uri: {e}"));
    std::fs::write(&watched, "disk\n").unwrap_or_else(|e| panic!("write disk: {e}"));

    let watch_env = recv_matching_envelope(&mut bridge, Duration::from_secs(5), |env| {
        env.id.is_none()
            && matches!(
                env.response,
                SystemResponse::WatchEvent(
                    WatchEvent::Created { ref uri, .. } | WatchEvent::Modified { ref uri, .. }
                ) if uri == &watched_uri
            )
    })
    .await;
    assert!(watch_env.is_some(), "expected unsolicited WatchEvent");

    // Exec + Cancel via SystemRequest::Cancel
    bridge.dispatch_envelope(SystemRequestEnvelope::new(
        RequestId::Number(10),
        SystemRequest::Exec {
            command: "sh".to_owned(),
            args: vec!["-c".to_owned(), "sleep 30".to_owned()],
            cwd: None,
        },
    ));
    tokio::time::sleep(Duration::from_millis(50)).await;
    bridge.dispatch_envelope(SystemRequestEnvelope::new(
        RequestId::Number(11),
        SystemRequest::Cancel {
            target_id: RequestId::Number(10),
        },
    ));
    let r11 = recv_matching_envelope(&mut bridge, Duration::from_secs(5), |env| {
        env.id == Some(RequestId::Number(11))
    })
    .await
    .unwrap_or_else(|| panic!("expected Canceled response"));
    assert_eq!(
        r11.response,
        SystemResponse::Canceled {
            target_id: RequestId::Number(10)
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn system_bridge_fast_completing_and_replaced_tasks_leave_no_stale_entries() {
    let dir = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let local: Arc<dyn SystemProvider> = Arc::new(
        LocalSystem::new(dir.path(), 1024 * 1024)
            .unwrap_or_else(|e| panic!("LocalSystem: {e}")),
    );
    let mut bridge = SystemBridge::new(local);

    // Rapid fast-completing invalid-version requests (no blocking work; finishes immediately)
    for i in 1..=200_u64 {
        let mut env = SystemRequestEnvelope::new(RequestId::Number(i), SystemRequest::GetConfig);
        env.jsonrpc = "1.0".to_owned();
        bridge.dispatch_envelope(env);
    }

    let mut responses = 0_usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while responses < 200 {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for 200 fast responses");
        let env = tokio::time::timeout(remaining, bridge.recv_response())
            .await
            .unwrap_or_else(|e| panic!("timeout: {e}"))
            .unwrap_or_else(|| panic!("bridge closed"));
        if env.id.is_some() {
            responses = responses.saturating_add(1);
        }
    }

    for _ in 0..20 {
        if bridge.active_task_count() == 0 {
            break;
        }
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        bridge.active_task_count(),
        0,
        "fast-completing bridge tasks must not leak entries in active_tasks"
    );

    // Replacing an active request with the same RequestId must not leak or clobber cleanup
    bridge.dispatch_envelope(SystemRequestEnvelope::new(
        RequestId::Number(999),
        SystemRequest::Exec {
            command: "sh".to_owned(),
            args: vec!["-c".to_owned(), "sleep 5".to_owned()],
            cwd: None,
        },
    ));
    let mut replacement =
        SystemRequestEnvelope::new(RequestId::Number(999), SystemRequest::GetConfig);
    replacement.jsonrpc = "1.0".to_owned();
    bridge.dispatch_envelope(replacement);

    let r = recv_matching_envelope(&mut bridge, Duration::from_secs(5), |env| {
        env.id == Some(RequestId::Number(999))
    })
    .await;
    assert!(r.is_some());

    for _ in 0..20 {
        if bridge.active_task_count() == 0 {
            break;
        }
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(bridge.active_task_count(), 0);
}
