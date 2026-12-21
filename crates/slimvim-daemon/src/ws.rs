use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::ws::{Message, WebSocket};
use axum::extract::{State, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use slimvim_protocol::{
    ErrorCode, JSONRPC_VERSION, LspStreamChunk, ProtocolError, RequestId, SystemRequest,
    SystemRequestEnvelope, SystemResponse, SystemResponseEnvelope, WatchEvent,
};
use slimvim_system::SystemEvent;
use slimvim_system::config_service::load_workspace_config_response;
use std::time::Duration;

use tokio::sync::{broadcast, mpsc, watch};
use tracing::debug;

use crate::AppState;
use crate::exec_service::{ExecParams, run_exec};
use crate::lsp_service::LspStreamManager;
use crate::search_service::{SearchParams, run_search};

const OUTBOUND_CHANNEL_CAP: usize = 512;
const WATCH_CHANNEL_CAP: usize = 256;
const LSP_EVENT_CHANNEL_CAP: usize = 512;
const LSP_STDIN_CHANNEL_CAP: usize = 512;
const CANCEL_REAP_TIMEOUT: Duration = Duration::from_secs(2);

struct ActiveTask {
    token: u64,
    cancel_tx: watch::Sender<bool>,
    done_rx: watch::Receiver<bool>,
    abort_handle: tokio::task::AbortHandle,
}

struct DoneGuard(watch::Sender<bool>);

impl Drop for DoneGuard {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

struct RequestCleanupGuard {
    active_requests: Arc<Mutex<HashMap<RequestId, ActiveTask>>>,
    req_id: RequestId,
    token: u64,
}

impl Drop for RequestCleanupGuard {
    fn drop(&mut self) {
        let mut guard = self
            .active_requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard
            .get(&self.req_id)
            .is_some_and(|entry| entry.token == self.token)
        {
            guard.remove(&self.req_id);
        }
    }
}

fn spawn_tracked_request<F, Fut>(
    active_requests: &Arc<Mutex<HashMap<RequestId, ActiveTask>>>,
    next_token: &AtomicU64,
    req_id: RequestId,
    make_future: F,
) where
    F: FnOnce(RequestId, watch::Receiver<bool>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let token = next_token.fetch_add(1, Ordering::Relaxed);
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let (done_tx, done_rx) = watch::channel(false);
    let active_clone = Arc::clone(active_requests);
    let id_for_task = req_id.clone();
    let fut = make_future(id_for_task.clone(), cancel_rx);

    let replaced = {
        let mut guard = active_requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let join_handle = tokio::spawn(async move {
            let _done = DoneGuard(done_tx);
            let _cleanup = RequestCleanupGuard {
                active_requests: active_clone,
                req_id: id_for_task,
                token,
            };
            fut.await;
        });
        guard.insert(
            req_id,
            ActiveTask {
                token,
                cancel_tx,
                done_rx,
                abort_handle: join_handle.abort_handle(),
            },
        )
    };
    if let Some(prev) = replaced {
        let _ = prev.cancel_tx.send(true);
        prev.abort_handle.abort();
    }
}

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, PartialEq, Eq)]
struct ParsedOrigin<'a> {
    scheme: &'a str,
    host: &'a str,
    port: Option<u16>,
}

fn parse_origin(raw: &str) -> Option<ParsedOrigin<'_>> {
    let trimmed = raw.trim();
    let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
    if trimmed.is_empty() {
        return None;
    }

    let (scheme_raw, rest) = trimmed.split_once("://")?;
    let scheme = if scheme_raw.eq_ignore_ascii_case("http") {
        "http"
    } else if scheme_raw.eq_ignore_ascii_case("https") {
        "https"
    } else {
        return None;
    };

    if rest.trim() != rest {
        return None;
    }
    let (host, port) = parse_host_authority(rest)?;

    Some(ParsedOrigin {
        scheme,
        host,
        port,
    })
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host.eq_ignore_ascii_case("[::1]")
}

fn effective_port(scheme: &str, port: Option<u16>) -> Option<u16> {
    port.or(match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    })
}

fn origin_matches(a: &ParsedOrigin<'_>, b: &ParsedOrigin<'_>) -> bool {
    a.scheme == b.scheme
        && a.host.eq_ignore_ascii_case(b.host)
        && effective_port(a.scheme, a.port) == effective_port(b.scheme, b.port)
}

fn parse_host_authority(raw_host: &str) -> Option<(&str, Option<u16>)> {
    let trimmed = raw_host.trim();
    if trimmed.is_empty()
        || trimmed.contains(['/', '?', '#', '@'])
        || trimmed.chars().any(char::is_whitespace)
    {
        return None;
    }
    if trimmed.starts_with('[') {
        let close = trimmed.find(']')?;
        let host = trimmed.get(..=close)?;
        let after = trimmed.get(close + 1..)?;
        if after.is_empty() {
            Some((host, None))
        } else if let Some(port_str) = after.strip_prefix(':') {
            Some((host, Some(port_str.parse::<u16>().ok()?)))
        } else {
            None
        }
    } else if let Some((h, p)) = trimmed.rsplit_once(':') {
        if h.is_empty() || h.contains(':') {
            return None;
        }
        Some((h, Some(p.parse::<u16>().ok()?)))
    } else {
        Some((trimmed, None))
    }
}

/// Validates the WebSocket upgrade `Origin` header.
///
/// Rejects opaque `"null"` origins, multiple `Origin` headers, and untrusted cross-origin
/// upgrades with `403 Forbidden`, while allowing absent `Origin` (non-browser clients),
/// loopback hosts, same-origin `Host` matches, and explicitly configured `allowed_origins`.
pub fn validate_ws_origin(
    headers: &HeaderMap,
    allowed_origins: &[String],
) -> Result<(), StatusCode> {
    let mut origin_iter = headers.get_all(header::ORIGIN).iter();
    let Some(raw_origin) = origin_iter.next() else {
        return Ok(());
    };
    if origin_iter.next().is_some() {
        return Err(StatusCode::FORBIDDEN);
    }
    let Ok(origin_str) = raw_origin.to_str() else {
        return Err(StatusCode::FORBIDDEN);
    };
    let trimmed = origin_str.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
        return Err(StatusCode::FORBIDDEN);
    }

    let Some(parsed) = parse_origin(trimmed) else {
        return Err(StatusCode::FORBIDDEN);
    };

    if is_loopback_host(parsed.host) {
        return Ok(());
    }

    if let Some(host_hdr) = headers.get(header::HOST).and_then(|v| v.to_str().ok())
        && let Some((req_host, req_port)) = parse_host_authority(host_hdr)
        && parsed.host.eq_ignore_ascii_case(req_host)
        && effective_port(parsed.scheme, parsed.port) == effective_port(parsed.scheme, req_port)
    {
        return Ok(());
    }

    if allowed_origins.iter().any(|allowed| {
        parse_origin(allowed).is_some_and(|allowed_parsed| origin_matches(&parsed, &allowed_parsed))
    }) {
        return Ok(());
    }

    Err(StatusCode::FORBIDDEN)
}

pub(crate) async fn ws_upgrade_handler(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Response {
    if let Err(status) = validate_ws_origin(&headers, &state.config.allowed_origins) {
        return (
            status,
            axum::Json(json!({ "error": "origin not allowed" })),
        )
            .into_response();
    }

    let ws_payload_limit = usize::try_from(state.config.max_file_bytes)
        .unwrap_or(usize::MAX)
        .saturating_mul(2)
        .max(32 * 1024 * 1024);

    ws.max_message_size(ws_payload_limit)
        .max_frame_size(ws_payload_limit)
        .on_upgrade(move |socket| serve_ws(socket, state))
        .into_response()
}

async fn serve_ws(socket: WebSocket, state: AppState) {
    let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let (mut ws_sender, mut ws_receiver) = socket.split();

    let (outbound_tx, mut outbound_rx) = mpsc::channel::<SystemResponseEnvelope>(OUTBOUND_CHANNEL_CAP);
    let (watch_tx, mut watch_rx) = mpsc::channel::<WatchEvent>(WATCH_CHANNEL_CAP);
    let (lsp_events_tx, mut lsp_events_rx) = broadcast::channel::<SystemEvent>(LSP_EVENT_CHANNEL_CAP);
    let lsp_manager = LspStreamManager::new(
        state.file_service.canon_root().to_path_buf(),
        lsp_events_tx,
    );
    let (lsp_stdin_tx, mut lsp_stdin_rx) =
        mpsc::channel::<(RequestId, LspStreamChunk)>(LSP_STDIN_CHANNEL_CAP);

    state.watch_manager.register_connection(conn_id, watch_tx);

    let writer_task = tokio::spawn(async move {
        while let Some(envelope) = outbound_rx.recv().await {
            let Ok(text) = serde_json::to_string(&envelope) else {
                continue;
            };
            if ws_sender.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    let watch_outbound = outbound_tx.clone();
    let watch_forwarder = tokio::spawn(async move {
        while let Some(ev) = watch_rx.recv().await {
            let env = SystemResponseEnvelope::new(None, SystemResponse::WatchEvent(ev));
            if watch_outbound.send(env).await.is_err() {
                break;
            }
        }
    });

    let lsp_outbound = outbound_tx.clone();
    let lsp_forwarder = tokio::spawn(async move {
        loop {
            match lsp_events_rx.recv().await {
                Ok(ev) => {
                    let env = SystemResponseEnvelope::new(None, ev.into_response());
                    if lsp_outbound.send(env).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let lsp_stdin_manager = lsp_manager.clone();
    let lsp_stdin_outbound = outbound_tx.clone();
    let lsp_stdin_task = tokio::spawn(async move {
        while let Some((req_id, chunk)) = lsp_stdin_rx.recv().await {
            if let Err(err) = lsp_stdin_manager.send_chunk(chunk).await {
                let _ = lsp_stdin_outbound
                    .send(SystemResponseEnvelope::new(
                        Some(req_id),
                        SystemResponse::Error(err.to_protocol_error()),
                    ))
                    .await;
            }
        }
    });

    let active_requests: Arc<Mutex<HashMap<RequestId, ActiveTask>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let next_task_token = AtomicU64::new(1);

    while let Some(msg_res) = ws_receiver.next().await {
        let msg = match msg_res {
            Ok(m) => m,
            Err(err) => {
                debug!("websocket receive error on conn {conn_id}: {err}");
                break;
            }
        };

        match msg {
            Message::Text(text) => {
                let envelope: SystemRequestEnvelope = match serde_json::from_str(&text) {
                    Ok(env) => env,
                    Err(err) => {
                        let _ = outbound_tx
                            .send(SystemResponseEnvelope::new(
                                None,
                                SystemResponse::Error(ProtocolError {
                                    code: ErrorCode::InvalidRequest,
                                    message: format!("invalid request JSON: {err}"),
                                    retryable: false,
                                }),
                            ))
                            .await;
                        continue;
                    }
                };

                if envelope.jsonrpc != JSONRPC_VERSION {
                    let _ = outbound_tx
                        .send(SystemResponseEnvelope::new(
                            Some(envelope.id),
                            SystemResponse::Error(ProtocolError {
                                code: ErrorCode::InvalidRequest,
                                message: format!(
                                    "unsupported jsonrpc version: {}",
                                    envelope.jsonrpc
                                ),
                                retryable: false,
                            }),
                        ))
                        .await;
                    continue;
                }

                let req_id = envelope.id;
                match envelope.request {
                    SystemRequest::Cancel { target_id } => {
                        let active_task = {
                            let mut guard = active_requests
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            guard.remove(&target_id)
                        };
                        if let Some(mut task) = active_task {
                            let _ = task.cancel_tx.send(true);
                            if tokio::time::timeout(
                                CANCEL_REAP_TIMEOUT,
                                task.done_rx.wait_for(|&done| done),
                            )
                            .await
                            .is_err()
                            {
                                task.abort_handle.abort();
                            }
                        }
                        let _ = outbound_tx
                            .send(SystemResponseEnvelope::new(
                                Some(req_id),
                                SystemResponse::Canceled { target_id },
                            ))
                            .await;
                    }
                    SystemRequest::LspStreamStart(start) => {
                        match lsp_manager.start_gated(start).await {
                            Ok((stream_id, ready_tx)) => {
                                let _ = outbound_tx
                                    .send(SystemResponseEnvelope::new(
                                        Some(req_id),
                                        SystemResponse::LspStreamStarted { stream_id },
                                    ))
                                    .await;
                                let _ = ready_tx.send(());
                            }
                            Err(err) => {
                                let _ = outbound_tx
                                    .send(SystemResponseEnvelope::new(
                                        Some(req_id),
                                        SystemResponse::Error(err.to_protocol_error()),
                                    ))
                                    .await;
                            }
                        }
                    }
                    SystemRequest::LspStreamChunk(chunk) => {
                        if chunk.is_stderr {
                            let _ = outbound_tx
                                .send(SystemResponseEnvelope::new(
                                    Some(req_id),
                                    SystemResponse::Error(ProtocolError {
                                        code: ErrorCode::InvalidRequest,
                                        message: "inbound LSP stdin chunk cannot have is_stderr=true"
                                            .to_owned(),
                                        retryable: false,
                                    }),
                                ))
                                .await;
                        } else if let Err(try_err) = lsp_stdin_tx.try_send((req_id.clone(), chunk)) {
                            let (code, message, retryable) = match try_err {
                                mpsc::error::TrySendError::Full(_) => (
                                    ErrorCode::IoError,
                                    "LSP stdin queue backpressure limit exceeded".to_owned(),
                                    true,
                                ),
                                mpsc::error::TrySendError::Closed(_) => (
                                    ErrorCode::InvalidRequest,
                                    "LSP stdin worker is closed".to_owned(),
                                    false,
                                ),
                            };
                            let _ = outbound_tx
                                .send(SystemResponseEnvelope::new(
                                    Some(req_id),
                                    SystemResponse::Error(ProtocolError {
                                        code,
                                        message,
                                        retryable,
                                    }),
                                ))
                                .await;
                        }
                    }
                    SystemRequest::LspStreamCancel(cancel) => {
                        let lsp_clone = lsp_manager.clone();
                        let outbound_clone = outbound_tx.clone();
                        spawn_tracked_request(
                            &active_requests,
                            &next_task_token,
                            req_id,
                            |id_for_task, _cancel_rx| async move {
                                let response = match lsp_clone.cancel(cancel).await {
                                    Ok(stream_id) => SystemResponse::LspStreamCanceled { stream_id },
                                    Err(err) => SystemResponse::Error(err.to_protocol_error()),
                                };
                                let _ = outbound_clone
                                    .send(SystemResponseEnvelope::new(Some(id_for_task), response))
                                    .await;
                            },
                        );
                    }
                    request => {
                        let state_clone = state.clone();
                        let outbound_clone = outbound_tx.clone();
                        spawn_tracked_request(
                            &active_requests,
                            &next_task_token,
                            req_id,
                            |id_for_task, cancel_rx| async move {
                                dispatch_request(
                                    &state_clone,
                                    conn_id,
                                    id_for_task,
                                    request,
                                    outbound_clone,
                                    cancel_rx,
                                )
                                .await;
                            },
                        );
                    }
                }
            }
            Message::Close(_) => break,
            Message::Binary(_) | Message::Ping(_) | Message::Pong(_) => {}
        }
    }

    state.watch_manager.unregister_connection(conn_id);
    drop(lsp_stdin_tx);
    lsp_stdin_task.abort();
    lsp_manager.shutdown_all().await;
    {
        let mut guard = active_requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (_, task) in guard.drain() {
            let _ = task.cancel_tx.send(true);
            task.abort_handle.abort();
        }
    }
    lsp_forwarder.abort();
    watch_forwarder.abort();
    writer_task.abort();
}

async fn dispatch_request(
    state: &AppState,
    conn_id: u64,
    req_id: RequestId,
    request: SystemRequest,
    outbound_tx: mpsc::Sender<SystemResponseEnvelope>,
    cancel_rx: watch::Receiver<bool>,
) {
    let fs = state.file_service.clone();
    let wm = state.watch_manager.clone();

    match request {
        SystemRequest::Search {
            query,
            root,
            case_sensitive,
            max_results,
        } => {
            run_search(
                fs,
                state.config.rg_bin.clone(),
                SearchParams {
                    query,
                    root,
                    case_sensitive,
                    max_results,
                },
                req_id,
                outbound_tx,
                cancel_rx,
            )
            .await;
            return;
        }
        SystemRequest::Exec { command, args, cwd } => {
            run_exec(
                fs,
                ExecParams { command, args, cwd },
                req_id,
                outbound_tx,
                cancel_rx,
            )
            .await;
            return;
        }
        _ => {}
    }

    let blocking_res = tokio::task::spawn_blocking(move || -> SystemResponse {
        let res = match request {
            SystemRequest::Stat { uri } => fs.stat(&uri),
            SystemRequest::Read { uri } => fs.read(&uri),
            SystemRequest::WriteCas {
                uri,
                expected_base,
                content,
            } => fs.write_cas(&uri, expected_base, &content),
            SystemRequest::List { uri, recursive } => fs.list(&uri, recursive),
            SystemRequest::Rename { from, to } => fs.rename(&from, &to),
            SystemRequest::Remove { uri } => fs.remove(&uri),
            SystemRequest::Watch { uri, recursive } => wm
                .watch(conn_id, &uri, recursive)
                .map(|canon_uri| SystemResponse::WatchAck { uri: canon_uri }),
            SystemRequest::Unwatch { uri } => wm
                .unwatch(conn_id, &uri)
                .map(|canon_uri| SystemResponse::UnwatchAck { uri: canon_uri }),
            SystemRequest::GetConfig => {
                return load_workspace_config_response(fs.canon_root());
            }
            SystemRequest::LspStreamStart(_)
            | SystemRequest::LspStreamChunk(_)
            | SystemRequest::LspStreamCancel(_) => {
                return SystemResponse::Error(ProtocolError {
                    code: ErrorCode::InvalidRequest,
                    message: "method is not implemented in this daemon phase".to_owned(),
                    retryable: false,
                });
            }
            SystemRequest::Search { .. }
            | SystemRequest::Exec { .. }
            | SystemRequest::Cancel { target_id: _ } => {
                return SystemResponse::Error(ProtocolError {
                    code: ErrorCode::Internal,
                    message: "unexpected request dispatch branch".to_owned(),
                    retryable: false,
                });
            }
        };
        res.unwrap_or_else(|err| SystemResponse::Error(err.to_protocol_error()))
    })
    .await;

    let response = match blocking_res {
        Ok(resp) => resp,
        Err(join_err) => SystemResponse::Error(ProtocolError {
            code: ErrorCode::Internal,
            message: format!("request execution failed: {join_err}"),
            retryable: false,
        }),
    };

    if !*cancel_rx.borrow() {
        let _ = outbound_tx
            .send(SystemResponseEnvelope::new(Some(req_id), response))
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn validate_ws_origin_accepts_and_rejects_correctly() {
        let allowed = vec!["https://slimvim.jbarb.io".to_owned()];

        let empty = HeaderMap::new();
        assert_eq!(validate_ws_origin(&empty, &allowed), Ok(()));

        let mut null_hdr = HeaderMap::new();
        null_hdr.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert_eq!(
            validate_ws_origin(&null_hdr, &allowed),
            Err(StatusCode::FORBIDDEN)
        );

        let mut evil_hdr = HeaderMap::new();
        evil_hdr.insert(header::ORIGIN, HeaderValue::from_static("https://evil.com"));
        assert_eq!(
            validate_ws_origin(&evil_hdr, &allowed),
            Err(StatusCode::FORBIDDEN)
        );

        let mut spoofed_localhost = HeaderMap::new();
        spoofed_localhost.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://localhost.evil.com"),
        );
        assert_eq!(
            validate_ws_origin(&spoofed_localhost, &allowed),
            Err(StatusCode::FORBIDDEN)
        );

        let mut userinfo_spoof = HeaderMap::new();
        userinfo_spoof.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://evil.com@localhost:8086"),
        );
        assert_eq!(
            validate_ws_origin(&userinfo_spoof, &allowed),
            Err(StatusCode::FORBIDDEN)
        );

        let mut loopback_hdr = HeaderMap::new();
        loopback_hdr.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://[::1]:5173"),
        );
        assert_eq!(validate_ws_origin(&loopback_hdr, &allowed), Ok(()));

        let mut allowed_hdr = HeaderMap::new();
        allowed_hdr.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://slimvim.jbarb.io/"),
        );
        assert_eq!(validate_ws_origin(&allowed_hdr, &allowed), Ok(()));

        let mut same_host_hdr = HeaderMap::new();
        same_host_hdr.insert(header::HOST, HeaderValue::from_static("editor.lan:8086"));
        same_host_hdr.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://editor.lan:8086"),
        );
        assert_eq!(validate_ws_origin(&same_host_hdr, &allowed), Ok(()));

        let mut dup_origin_hdr = HeaderMap::new();
        dup_origin_hdr.append(
            header::ORIGIN,
            HeaderValue::from_static("https://slimvim.jbarb.io"),
        );
        dup_origin_hdr.append(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        assert_eq!(
            validate_ws_origin(&dup_origin_hdr, &allowed),
            Err(StatusCode::FORBIDDEN)
        );
    }

    #[test]
    fn validate_ws_origin_normalizes_default_ports_against_host_header() {
        let allowed: Vec<String> = Vec::new();

        let cases = [
            ("https://editor.example", "editor.example:443", Ok(())),
            ("https://editor.example:443", "editor.example", Ok(())),
            ("http://editor.example", "editor.example:80", Ok(())),
            ("http://editor.example:80", "editor.example", Ok(())),
            (
                "https://[2001:db8::1]:443",
                "[2001:db8::1]",
                Ok(()),
            ),
            (
                "http://[2001:db8::1]",
                "[2001:db8::1]:80",
                Ok(()),
            ),
            (
                "https://editor.example:80",
                "editor.example",
                Err(StatusCode::FORBIDDEN),
            ),
            (
                "http://editor.example:443",
                "editor.example",
                Err(StatusCode::FORBIDDEN),
            ),
            (
                "https://editor.example",
                "editor.example:8443",
                Err(StatusCode::FORBIDDEN),
            ),
            (
                "http://editor.example:8086",
                "editor.example",
                Err(StatusCode::FORBIDDEN),
            ),
        ];

        for (origin, host, expected) in cases {
            let mut hdrs = HeaderMap::new();
            hdrs.insert(
                header::ORIGIN,
                HeaderValue::from_str(origin).unwrap_or_else(|e| panic!("origin {origin}: {e}")),
            );
            hdrs.insert(
                header::HOST,
                HeaderValue::from_str(host).unwrap_or_else(|e| panic!("host {host}: {e}")),
            );
            assert_eq!(
                validate_ws_origin(&hdrs, &allowed),
                expected,
                "origin={origin} host={host}"
            );
        }
    }

    #[test]
    fn parse_origin_handles_schemes_ipv6_ports_and_invalid_forms() {
        assert_eq!(
            parse_origin("HTTPS://Editor.Example:443/"),
            Some(ParsedOrigin {
                scheme: "https",
                host: "Editor.Example",
                port: Some(443),
            })
        );
        assert_eq!(
            parse_origin("http://[::1]:5173"),
            Some(ParsedOrigin {
                scheme: "http",
                host: "[::1]",
                port: Some(5173),
            })
        );
        assert_eq!(parse_origin("ws://example.com"), None);
        assert_eq!(parse_origin("http:// example.com"), None);
        assert_eq!(parse_origin("http://example.com /"), None);
        assert_eq!(parse_origin("http://example.com/path"), None);
        assert_eq!(parse_origin("http://user@example.com"), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn spawn_tracked_request_cleans_up_fast_and_replaced_tasks() {
        let active_requests: Arc<Mutex<HashMap<RequestId, ActiveTask>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let next_task_token = AtomicU64::new(1);

        let (tx, mut rx) = mpsc::channel::<u64>(256);
        for i in 1..=200_u64 {
            let tx_clone = tx.clone();
            spawn_tracked_request(
                &active_requests,
                &next_task_token,
                RequestId::Number(i),
                move |_, _| async move {
                    let _ = tx_clone.send(i).await;
                },
            );
        }
        drop(tx);
        let mut completed = 0_usize;
        while rx.recv().await.is_some() {
            completed = completed.saturating_add(1);
        }
        assert_eq!(completed, 200);

        for _ in 0..20 {
            let len = active_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len();
            if len == 0 {
                break;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            active_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len(),
            0
        );

        // Replacing an active RequestId must not allow the old task to remove the new one.
        let (done_tx, mut done_rx) = mpsc::channel::<()>(2);
        spawn_tracked_request(
            &active_requests,
            &next_task_token,
            RequestId::Number(777),
            |_, _| async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
            },
        );
        spawn_tracked_request(
            &active_requests,
            &next_task_token,
            RequestId::Number(777),
            move |_, _| async move {
                let _ = done_tx.send(()).await;
            },
        );
        let _ = done_rx.recv().await;
        for _ in 0..20 {
            let len = active_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len();
            if len == 0 {
                break;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            active_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len(),
            0
        );
    }
}
