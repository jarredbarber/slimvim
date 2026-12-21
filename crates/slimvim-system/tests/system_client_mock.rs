#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use slimvim_protocol::{
    LspStreamCancel, LspStreamChunk, LspStreamExit, LspStreamStart, RequestId, SearchMatch,
    SearchSubmatch, SystemRequest, SystemRequestEnvelope, SystemResponse, SystemResponseEnvelope,
    Uri,
};
use slimvim_system::{SystemClient, SystemError, SystemEvent, SystemProvider};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

async fn send_env(
    ws: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    env: SystemResponseEnvelope,
) {
    let json = serde_json::to_string(&env).unwrap_or_else(|e| panic!("serialize: {e}"));
    ws.send(Message::Text(json.into()))
        .await
        .unwrap_or_else(|e| panic!("send ws: {e}"));
}

#[tokio::test]
async fn system_client_handles_streaming_lsp_events_and_disconnect() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind: {e}"));
    let addr = listener.local_addr().unwrap_or_else(|e| panic!("addr: {e}"));

    let server_task = tokio::spawn(async move {
        let (stream, _) = listener
            .accept()
            .await
            .unwrap_or_else(|e| panic!("accept: {e}"));
        let mut ws = tokio_tungstenite::accept_async(stream)
            .await
            .unwrap_or_else(|e| panic!("ws accept: {e}"));

        while let Some(Ok(msg)) = ws.next().await {
            let Message::Text(txt) = msg else {
                continue;
            };
            let req_env: SystemRequestEnvelope =
                serde_json::from_str(&txt).unwrap_or_else(|e| panic!("decode req: {e}"));
            match req_env.request {
                SystemRequest::Search { .. } => {
                    send_env(
                        &mut ws,
                        SystemResponseEnvelope::new(
                            Some(req_env.id.clone()),
                            SystemResponse::SearchMatch(SearchMatch {
                                uri: Uri::file("/tmp/a.rs").unwrap_or_else(|e| panic!("uri: {e}")),
                                line_number: 3,
                                column: 0,
                                byte_offset: 20,
                                line_text: "needle".to_owned(),
                                submatches: vec![SearchSubmatch { start: 0, end: 6 }],
                            }),
                        ),
                    )
                    .await;
                    send_env(
                        &mut ws,
                        SystemResponseEnvelope::new(
                            Some(req_env.id),
                            SystemResponse::SearchDone {
                                total_matches: 1,
                                truncated: false,
                            },
                        ),
                    )
                    .await;
                }
                SystemRequest::Exec { .. } => {
                    send_env(
                        &mut ws,
                        SystemResponseEnvelope::new(
                            Some(req_env.id.clone()),
                            SystemResponse::ExecOutput {
                                stdout: "ok\n".to_owned(),
                                stderr: String::new(),
                            },
                        ),
                    )
                    .await;
                    send_env(
                        &mut ws,
                        SystemResponseEnvelope::new(
                            Some(req_env.id),
                            SystemResponse::ExecDone { exit_code: Some(0) },
                        ),
                    )
                    .await;
                }
                SystemRequest::LspStreamStart(start) => {
                    let stream_id = start.stream_id;
                    send_env(
                        &mut ws,
                        SystemResponseEnvelope::new(
                            Some(req_env.id),
                            SystemResponse::LspStreamStarted { stream_id },
                        ),
                    )
                    .await;
                }
                SystemRequest::LspStreamChunk(chunk) => {
                    let stream_id = chunk.stream_id;
                    let echoed = format!("ack:{}", chunk.payload);
                    send_env(
                        &mut ws,
                        SystemResponseEnvelope::new(
                            Some(req_env.id),
                            SystemResponse::LspStreamChunk(LspStreamChunk {
                                stream_id,
                                payload: String::new(),
                                is_stderr: false,
                            }),
                        ),
                    )
                    .await;
                    send_env(
                        &mut ws,
                        SystemResponseEnvelope::new(
                            None,
                            SystemResponse::LspStreamChunk(LspStreamChunk {
                                stream_id,
                                payload: echoed,
                                is_stderr: false,
                            }),
                        ),
                    )
                    .await;
                }
                SystemRequest::LspStreamCancel(cancel) => {
                    let stream_id = cancel.stream_id;
                    send_env(
                        &mut ws,
                        SystemResponseEnvelope::new(
                            Some(req_env.id),
                            SystemResponse::LspStreamCanceled { stream_id },
                        ),
                    )
                    .await;
                    send_env(
                        &mut ws,
                        SystemResponseEnvelope::new(
                            None,
                            SystemResponse::LspStreamExit(LspStreamExit {
                                stream_id,
                                exit_code: Some(0),
                                reason: Some("canceled".to_owned()),
                            }),
                        ),
                    )
                    .await;
                }
                SystemRequest::GetConfig => {
                    // Drop the socket without responding to simulate abrupt disconnect!
                    let _ = ws.close(None).await;
                    break;
                }
                SystemRequest::Cancel { target_id } => {
                    send_env(
                        &mut ws,
                        SystemResponseEnvelope::new(
                            Some(req_env.id),
                            SystemResponse::Canceled { target_id },
                        ),
                    )
                    .await;
                }
                _ => {}
            }
        }
    });

    let url = format!("ws://{addr}/ws");
    let client = SystemClient::connect(&url)
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"));
    let mut events = client.subscribe_events();

    let search = client
        .search("needle".to_owned(), None, false, None)
        .await
        .unwrap_or_else(|e| panic!("search: {e}"))
        .collect_search()
        .await
        .unwrap_or_else(|e| panic!("collect_search: {e}"));
    assert_eq!(search.total_matches, 1);

    let exec = client
        .exec("echo".to_owned(), vec!["ok".to_owned()], None)
        .await
        .unwrap_or_else(|e| panic!("exec: {e}"))
        .collect_exec()
        .await
        .unwrap_or_else(|e| panic!("collect_exec: {e}"));
    assert_eq!(exec.stdout, "ok\n");
    assert_eq!(exec.exit_code, Some(0));

    let sid = client
        .lsp_stream_start(LspStreamStart {
            stream_id: 11,
            language_id: "rust".to_owned(),
            command: "rust-analyzer".to_owned(),
            args: Vec::new(),
            root_uri: None,
        })
        .await
        .unwrap_or_else(|e| panic!("lsp start: {e}"));
    assert_eq!(sid, 11);

    client
        .lsp_stream_chunk(LspStreamChunk {
            stream_id: 11,
            payload: "ping".to_owned(),
            is_stderr: false,
        })
        .await
        .unwrap_or_else(|e| panic!("lsp chunk: {e}"));

    let ev_chunk = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap_or_else(|e| panic!("timeout: {e}"))
        .unwrap_or_else(|e| panic!("recv: {e}"));
    assert!(matches!(
        ev_chunk,
        SystemEvent::LspStreamChunk(ref c) if c.stream_id == 11 && c.payload == "ack:ping"
    ));

    let canceled_sid = client
        .lsp_stream_cancel(LspStreamCancel { stream_id: 11 })
        .await
        .unwrap_or_else(|e| panic!("lsp cancel: {e}"));
    assert_eq!(canceled_sid, 11);

    let ev_exit = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap_or_else(|e| panic!("timeout: {e}"))
        .unwrap_or_else(|e| panic!("recv: {e}"));
    assert!(matches!(
        ev_exit,
        SystemEvent::LspStreamExit(ref ex) if ex.stream_id == 11 && ex.exit_code == Some(0)
    ));

    // Cancel request roundtrip
    let cancel_res = client
        .cancel(&RequestId::Number(999))
        .await
        .unwrap_or_else(|e| panic!("cancel: {e}"));
    assert_eq!(cancel_res, RequestId::Number(999));

    // Pending request fails cleanly on server disconnect
    let err = client
        .get_config()
        .await
        .err()
        .unwrap_or_else(|| panic!("expected disconnect error"));
    assert!(
        matches!(err, SystemError::Disconnected(_)),
        "expected Disconnected, got {err:?}"
    );

    let _ = server_task.await;
}
