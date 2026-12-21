use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use slimvim_protocol::{
    ErrorCode, JSONRPC_VERSION, LspStreamChunk, ProtocolError, RequestId, SystemRequest,
    SystemRequestEnvelope, SystemResponse, SystemResponseEnvelope,
};
use tokio::sync::{broadcast, mpsc};

use crate::provider::{SystemError, SystemProvider, WriteCasResult};

const BRIDGE_CHANNEL_CAP: usize = 512;

/// Bridges `HostBootstrap::drain_system_requests` / `handle_system_response` envelopes
/// to any `Arc<dyn SystemProvider>` implementation.
pub struct SystemBridge {
    provider: Arc<dyn SystemProvider>,
    outbound_tx: mpsc::Sender<SystemResponseEnvelope>,
    outbound_rx: mpsc::Receiver<SystemResponseEnvelope>,
    active_streams: Arc<Mutex<HashMap<RequestId, RequestId>>>,
    active_tasks: Arc<Mutex<HashMap<RequestId, tokio::task::AbortHandle>>>,
    event_forwarder: tokio::task::AbortHandle,
}

impl SystemBridge {
    #[must_use]
    pub fn new(provider: Arc<dyn SystemProvider>) -> Self {
        let (outbound_tx, outbound_rx) = mpsc::channel(BRIDGE_CHANNEL_CAP);
        let mut events_rx = provider.subscribe_events();
        let events_outbound = outbound_tx.clone();

        let event_forwarder = tokio::spawn(async move {
            loop {
                match events_rx.recv().await {
                    Ok(ev) => {
                        let env = SystemResponseEnvelope::new(None, ev.into_response());
                        if events_outbound.send(env).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        })
        .abort_handle();

        Self {
            provider,
            outbound_tx,
            outbound_rx,
            active_streams: Arc::new(Mutex::new(HashMap::new())),
            active_tasks: Arc::new(Mutex::new(HashMap::new())),
            event_forwarder,
        }
    }

    pub fn dispatch_envelope(&self, envelope: SystemRequestEnvelope) {
        let provider = Arc::clone(&self.provider);
        let outbound_tx = self.outbound_tx.clone();
        let active_streams = Arc::clone(&self.active_streams);
        let active_tasks = Arc::clone(&self.active_tasks);
        let host_id = envelope.id.clone();
        let task_key = host_id.clone();

        let join_handle = tokio::spawn(async move {
            dispatch_envelope_inner(
                provider.as_ref(),
                envelope,
                &active_streams,
                &outbound_tx,
            )
            .await;
            let mut guard = active_tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(&task_key);
        });

        let mut guard = self
            .active_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(prev) = guard.insert(host_id, join_handle.abort_handle()) {
            prev.abort();
        }
    }

    pub fn dispatch_all(&self, envelopes: impl IntoIterator<Item = SystemRequestEnvelope>) {
        for env in envelopes {
            self.dispatch_envelope(env);
        }
    }

    pub fn drain_responses(&mut self) -> Vec<SystemResponseEnvelope> {
        let mut out = Vec::new();
        while let Ok(env) = self.outbound_rx.try_recv() {
            out.push(env);
        }
        out
    }

    pub async fn recv_response(&mut self) -> Option<SystemResponseEnvelope> {
        self.outbound_rx.recv().await
    }
}

impl Drop for SystemBridge {
    fn drop(&mut self) {
        self.event_forwarder.abort();
        let mut guard = self
            .active_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (_, handle) in guard.drain() {
            handle.abort();
        }
    }
}

async fn dispatch_envelope_inner(
    provider: &dyn SystemProvider,
    envelope: SystemRequestEnvelope,
    active_streams: &Mutex<HashMap<RequestId, RequestId>>,
    outbound_tx: &mpsc::Sender<SystemResponseEnvelope>,
) {
    let req_id = envelope.id;
    if envelope.jsonrpc != JSONRPC_VERSION {
        let _ = outbound_tx
            .send(SystemResponseEnvelope::new(
                Some(req_id),
                SystemResponse::Error(ProtocolError {
                    code: ErrorCode::InvalidRequest,
                    message: format!("unsupported jsonrpc version: {}", envelope.jsonrpc),
                    retryable: false,
                }),
            ))
            .await;
        return;
    }

    match envelope.request {
        SystemRequest::Search {
            query,
            root,
            case_sensitive,
            max_results,
        } => {
            forward_stream(
                provider.search(query, root, case_sensitive, max_results).await,
                req_id,
                active_streams,
                outbound_tx,
            )
            .await;
        }
        SystemRequest::Exec { command, args, cwd } => {
            forward_stream(
                provider.exec(command, args, cwd).await,
                req_id,
                active_streams,
                outbound_tx,
            )
            .await;
        }
        SystemRequest::Cancel { target_id } => {
            let provider_target = {
                let mut guard = active_streams
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.remove(&target_id).unwrap_or_else(|| target_id.clone())
            };
            let resp = match provider.cancel(&provider_target).await {
                Ok(_) => SystemResponse::Canceled { target_id },
                Err(err) => SystemResponse::Error(err.to_protocol_error()),
            };
            let _ = outbound_tx
                .send(SystemResponseEnvelope::new(Some(req_id), resp))
                .await;
        }
        other => {
            let resp = dispatch_unary(provider, other)
                .await
                .unwrap_or_else(|err| SystemResponse::Error(err.to_protocol_error()));
            let _ = outbound_tx
                .send(SystemResponseEnvelope::new(Some(req_id), resp))
                .await;
        }
    }
}

async fn forward_stream(
    stream_res: Result<crate::provider::SystemStream, SystemError>,
    req_id: RequestId,
    active_streams: &Mutex<HashMap<RequestId, RequestId>>,
    outbound_tx: &mpsc::Sender<SystemResponseEnvelope>,
) {
    let mut stream = match stream_res {
        Ok(s) => s,
        Err(err) => {
            let _ = outbound_tx
                .send(SystemResponseEnvelope::new(
                    Some(req_id),
                    SystemResponse::Error(err.to_protocol_error()),
                ))
                .await;
            return;
        }
    };
    {
        let mut guard = active_streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(req_id.clone(), stream.request_id().clone());
    }
    while let Some(item) = stream.recv().await {
        match item {
            Ok(resp) => {
                if outbound_tx
                    .send(SystemResponseEnvelope::new(Some(req_id.clone()), resp))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            Err(SystemError::Canceled) => break,
            Err(err) => {
                let _ = outbound_tx
                    .send(SystemResponseEnvelope::new(
                        Some(req_id.clone()),
                        SystemResponse::Error(err.to_protocol_error()),
                    ))
                    .await;
                break;
            }
        }
    }
    let mut guard = active_streams
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.remove(&req_id);
}

async fn dispatch_unary(
    provider: &dyn SystemProvider,
    request: SystemRequest,
) -> Result<SystemResponse, SystemError> {
    match request {
        SystemRequest::Stat { uri } => Ok(SystemResponse::Stat(provider.stat(&uri).await?)),
        SystemRequest::Read { uri } => {
            let res = provider.read(&uri).await?;
            Ok(SystemResponse::Read {
                uri: res.uri,
                content: res.content,
                base_revision: res.base_revision,
                metadata: res.metadata,
            })
        }
        SystemRequest::WriteCas {
            uri,
            expected_base,
            content,
        } => match provider.write_cas(&uri, expected_base, &content).await? {
            WriteCasResult::Ok {
                uri,
                base_revision,
                metadata,
            } => Ok(SystemResponse::WriteCasOk {
                uri,
                base_revision,
                metadata,
            }),
            WriteCasResult::Conflict(info) => Ok(SystemResponse::WriteCasConflict(info)),
        },
        SystemRequest::List { uri, recursive } => {
            let res = provider.list(&uri, recursive).await?;
            Ok(SystemResponse::List {
                uri: res.uri,
                entries: res.entries,
            })
        }
        SystemRequest::Rename { from, to } => {
            let res = provider.rename(&from, &to).await?;
            Ok(SystemResponse::RenameOk {
                from: res.from,
                to: res.to,
            })
        }
        SystemRequest::Remove { uri } => Ok(SystemResponse::RemoveOk {
            uri: provider.remove(&uri).await?,
        }),
        SystemRequest::Watch { uri, recursive } => Ok(SystemResponse::WatchAck {
            uri: provider.watch(&uri, recursive).await?,
        }),
        SystemRequest::Unwatch { uri } => Ok(SystemResponse::UnwatchAck {
            uri: provider.unwatch(&uri).await?,
        }),
        SystemRequest::LspStreamStart(req) => Ok(SystemResponse::LspStreamStarted {
            stream_id: provider.lsp_stream_start(req).await?,
        }),
        SystemRequest::LspStreamChunk(chunk) => {
            let stream_id = chunk.stream_id;
            provider.lsp_stream_chunk(chunk).await?;
            Ok(SystemResponse::LspStreamChunk(LspStreamChunk {
                stream_id,
                payload: String::new(),
                is_stderr: false,
            }))
        }
        SystemRequest::LspStreamCancel(cancel) => Ok(SystemResponse::LspStreamCanceled {
            stream_id: provider.lsp_stream_cancel(cancel).await?,
        }),
        SystemRequest::GetConfig => {
            Ok(SystemResponse::Config(Box::new(provider.get_config().await?)))
        }
        SystemRequest::Search { .. }
        | SystemRequest::Exec { .. }
        | SystemRequest::Cancel { .. } => Err(SystemError::UnexpectedResponse(
            "unexpected streaming/cancel branch in unary dispatcher".to_owned(),
        )),
    }
}
