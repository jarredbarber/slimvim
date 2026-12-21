use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use slimvim_protocol::{
    BaseRevision, ConfigFile, FileMetadata, LspStreamCancel, LspStreamChunk, LspStreamStart,
    RequestId, SystemRequest, SystemRequestEnvelope, SystemResponse, SystemResponseEnvelope, Uri,
};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tracing::{debug, warn};

use crate::provider::{
    BoxFuture, ListResult, ReadResult, RenameResult, SystemError, SystemEvent, SystemProvider,
    SystemStream, WriteCasResult,
};
use crate::{DEFAULT_MAX_FILE_BYTES, ws_payload_limit};

const OUTBOUND_CHANNEL_CAP: usize = 512;
pub const STREAM_CHANNEL_CAP: usize = 256;
const EVENTS_CHANNEL_CAP: usize = 512;

enum PendingEntry {
    Unary(oneshot::Sender<Result<SystemResponse, SystemError>>),
    Stream(mpsc::Sender<Result<SystemResponse, SystemError>>),
}

#[derive(Default)]
struct PendingState {
    entries: HashMap<RequestId, PendingEntry>,
    disconnected: Option<String>,
}

/// Remote WebSocket `SystemProvider` connecting to `slimvim-daemon`.
pub struct SystemClient {
    outbound_tx: mpsc::Sender<String>,
    pending: Arc<Mutex<PendingState>>,
    events_tx: broadcast::Sender<SystemEvent>,
    next_id: AtomicU64,
    reader_abort: tokio::task::AbortHandle,
    writer_abort: tokio::task::AbortHandle,
}

impl SystemClient {
    pub async fn connect(url: &str) -> Result<Self, SystemError> {
        Self::connect_with_max_file_bytes(url, DEFAULT_MAX_FILE_BYTES).await
    }

    pub async fn connect_with_max_file_bytes(
        url: &str,
        max_file_bytes: u64,
    ) -> Result<Self, SystemError> {
        let limit = ws_payload_limit(max_file_bytes);

        let ws_config = WebSocketConfig::default()
            .max_message_size(Some(limit))
            .max_frame_size(Some(limit));

        let (ws_stream, _resp) =
            tokio_tungstenite::connect_async_with_config(url, Some(ws_config), false)
                .await
                .map_err(|err| SystemError::Transport(format!("WebSocket connect failed: {err}")))?;

        let (mut ws_sink, mut ws_rx) = ws_stream.split();
        let (outbound_tx, mut outbound_rx) = mpsc::channel::<String>(OUTBOUND_CHANNEL_CAP);
        let (events_tx, _) = broadcast::channel::<SystemEvent>(EVENTS_CHANNEL_CAP);
        let pending = Arc::new(Mutex::new(PendingState::default()));

        let writer_pending = Arc::clone(&pending);
        let writer_handle = tokio::spawn(async move {
            let mut close_reason = "WebSocket writer closed".to_owned();
            while let Some(text) = outbound_rx.recv().await {
                if let Err(err) = ws_sink.send(Message::Text(text.into())).await {
                    close_reason = format!("WebSocket write failed: {err}");
                    break;
                }
            }
            fail_all_pending(&writer_pending, &close_reason);
        });

        let reader_pending = Arc::clone(&pending);
        let reader_events = events_tx.clone();
        let reader_handle = tokio::spawn(async move {
            let close_reason = loop {
                match ws_rx.next().await {
                    Some(Ok(Message::Text(txt))) => {
                        let envelope: SystemResponseEnvelope = match serde_json::from_str(&txt) {
                            Ok(env) => env,
                            Err(err) => {
                                warn!("ignoring malformed response envelope: {err}");
                                continue;
                            }
                        };
                        handle_inbound_envelope(envelope, &reader_pending, &reader_events);
                    }
                    Some(Ok(Message::Close(_))) => {
                        break "WebSocket closed by server".to_owned();
                    }
                    Some(Ok(
                        Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_),
                    )) => {}
                    Some(Err(err)) => {
                        break format!("WebSocket read error: {err}");
                    }
                    None => {
                        break "WebSocket stream ended".to_owned();
                    }
                }
            };
            fail_all_pending(&reader_pending, &close_reason);
        });

        Ok(Self {
            outbound_tx,
            pending,
            events_tx,
            next_id: AtomicU64::new(1),
            reader_abort: reader_handle.abort_handle(),
            writer_abort: writer_handle.abort_handle(),
        })
    }

    fn next_request_id(&self) -> RequestId {
        RequestId::Number(self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    async fn send_unary(&self, request: SystemRequest) -> Result<SystemResponse, SystemError> {
        let req_id = self.next_request_id();
        let envelope = SystemRequestEnvelope::new(req_id.clone(), request);
        let text = serde_json::to_string(&envelope)
            .map_err(|err| SystemError::Transport(format!("failed to serialize request: {err}")))?;

        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(reason) = guard.disconnected.as_ref() {
                return Err(SystemError::Disconnected(reason.clone()));
            }
            guard.entries.insert(req_id.clone(), PendingEntry::Unary(tx));
        }

        if self.outbound_tx.send(text).await.is_err() {
            let mut guard = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.entries.remove(&req_id);
            let reason = guard
                .disconnected
                .clone()
                .unwrap_or_else(|| "WebSocket writer closed".to_owned());
            return Err(SystemError::Disconnected(reason));
        }

        rx.await
            .map_err(|_| SystemError::Disconnected("WebSocket disconnected".to_owned()))?
    }

    async fn send_stream(&self, request: SystemRequest) -> Result<SystemStream, SystemError> {
        let req_id = self.next_request_id();
        let envelope = SystemRequestEnvelope::new(req_id.clone(), request);
        let text = serde_json::to_string(&envelope)
            .map_err(|err| SystemError::Transport(format!("failed to serialize request: {err}")))?;

        // Reserve 1 extra slot so slow-consumer overflow or terminal cancellation
        // can deliver an explicit error without awaiting on a full channel.
        let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAP + 1);
        {
            let mut guard = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(reason) = guard.disconnected.as_ref() {
                return Err(SystemError::Disconnected(reason.clone()));
            }
            guard
                .entries
                .insert(req_id.clone(), PendingEntry::Stream(tx));
        }

        if self.outbound_tx.send(text).await.is_err() {
            let mut guard = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.entries.remove(&req_id);
            let reason = guard
                .disconnected
                .clone()
                .unwrap_or_else(|| "WebSocket writer closed".to_owned());
            return Err(SystemError::Disconnected(reason));
        }

        Ok(SystemStream::new(req_id, rx))
    }
}

impl Drop for SystemClient {
    fn drop(&mut self) {
        let drained = {
            let mut guard = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.disconnected.is_none() {
                guard.disconnected = Some("SystemClient dropped".to_owned());
            }
            std::mem::take(&mut guard.entries)
        };
        for (_, entry) in drained {
            match entry {
                PendingEntry::Unary(tx) => {
                    let _ = tx.send(Err(SystemError::Disconnected(
                        "SystemClient dropped".to_owned(),
                    )));
                }
                PendingEntry::Stream(tx) => {
                    let _ = tx.try_send(Err(SystemError::Disconnected(
                        "SystemClient dropped".to_owned(),
                    )));
                }
            }
        }
        self.reader_abort.abort();
        self.writer_abort.abort();
    }
}

fn handle_inbound_envelope(
    envelope: SystemResponseEnvelope,
    pending: &Arc<Mutex<PendingState>>,
    events_tx: &broadcast::Sender<SystemEvent>,
) {
    let Some(req_id) = envelope.id else {
        match envelope.response {
            SystemResponse::WatchEvent(ev) => {
                let _ = events_tx.send(SystemEvent::Watch(ev));
            }
            SystemResponse::LspStreamChunk(chunk) => {
                let _ = events_tx.send(SystemEvent::LspStreamChunk(chunk));
            }
            SystemResponse::LspStreamExit(exit) => {
                let _ = events_tx.send(SystemEvent::LspStreamExit(exit));
            }
            other => {
                debug!("ignoring unsolicited response without request id: {other:?}");
            }
        }
        return;
    };

    let is_terminal = matches!(
        envelope.response,
        SystemResponse::SearchDone { .. }
            | SystemResponse::ExecDone { .. }
            | SystemResponse::Canceled { .. }
            | SystemResponse::Error(_)
    );

    enum Action {
        Unary(oneshot::Sender<Result<SystemResponse, SystemError>>),
        Stream(mpsc::Sender<Result<SystemResponse, SystemError>>),
        Missing,
    }

    let action = {
        let mut guard = pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.entries.get(&req_id) {
            Some(PendingEntry::Unary(_)) => match guard.entries.remove(&req_id) {
                Some(PendingEntry::Unary(tx)) => Action::Unary(tx),
                _ => Action::Missing,
            },
            Some(PendingEntry::Stream(tx)) => {
                let cloned = tx.clone();
                if is_terminal {
                    guard.entries.remove(&req_id);
                }
                Action::Stream(cloned)
            }
            None => Action::Missing,
        }
    };

    match action {
        Action::Unary(tx) => {
            let _ = tx.send(Ok(envelope.response));
        }
        Action::Stream(tx) => {
            if tx.capacity() <= 1 && !is_terminal {
                warn!("stream {req_id:?} consumer lagged; tearing down stream");
                let _ = tx.try_send(Err(SystemError::Transport(format!(
                    "stream {req_id:?} slow consumer overflow (exceeded {STREAM_CHANNEL_CAP} buffered messages)"
                ))));
                let mut guard = pending
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.entries.remove(&req_id);
            } else if let Err(err) = tx.try_send(Ok(envelope.response)) {
                match err {
                    mpsc::error::TrySendError::Full(_) => {
                        warn!("stream {req_id:?} channel full; tearing down stream");
                    }
                    mpsc::error::TrySendError::Closed(_) => {
                        debug!("stream {req_id:?} receiver dropped; removing pending entry");
                    }
                }
                let mut guard = pending
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.entries.remove(&req_id);
            }
        }
        Action::Missing => {
            debug!("received response for unknown/completed request id {req_id:?}");
        }
    }
}

fn fail_all_pending(pending: &Arc<Mutex<PendingState>>, reason: &str) {
    let drained = {
        let mut guard = pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.disconnected.is_none() {
            guard.disconnected = Some(reason.to_owned());
        }
        std::mem::take(&mut guard.entries)
    };

    for (_, entry) in drained {
        let err = SystemError::Disconnected(reason.to_owned());
        match entry {
            PendingEntry::Unary(tx) => {
                let _ = tx.send(Err(err));
            }
            PendingEntry::Stream(tx) => {
                let _ = tx.try_send(Err(err));
            }
        }
    }
}

fn unexpected(expected: &str, actual: SystemResponse) -> SystemError {
    match actual {
        SystemResponse::Error(err) => SystemError::from_protocol(err),
        other => SystemError::UnexpectedResponse(format!("expected {expected}, got {other:?}")),
    }
}

impl SystemProvider for SystemClient {
    fn stat<'a>(&'a self, uri: &'a Uri) -> BoxFuture<'a, Result<FileMetadata, SystemError>> {
        let uri = uri.clone();
        Box::pin(async move {
            match self.send_unary(SystemRequest::Stat { uri }).await? {
                SystemResponse::Stat(meta) => Ok(meta),
                other => Err(unexpected("Stat", other)),
            }
        })
    }

    fn read<'a>(&'a self, uri: &'a Uri) -> BoxFuture<'a, Result<ReadResult, SystemError>> {
        let uri = uri.clone();
        Box::pin(async move {
            match self.send_unary(SystemRequest::Read { uri }).await? {
                SystemResponse::Read {
                    uri,
                    content,
                    base_revision,
                    metadata,
                } => Ok(ReadResult {
                    uri,
                    content,
                    base_revision,
                    metadata,
                }),
                other => Err(unexpected("Read", other)),
            }
        })
    }

    fn write_cas<'a>(
        &'a self,
        uri: &'a Uri,
        expected_base: Option<BaseRevision>,
        content: &'a str,
    ) -> BoxFuture<'a, Result<WriteCasResult, SystemError>> {
        let uri = uri.clone();
        let content = content.to_owned();
        Box::pin(async move {
            match self
                .send_unary(SystemRequest::WriteCas {
                    uri,
                    expected_base,
                    content,
                })
                .await?
            {
                SystemResponse::WriteCasOk {
                    uri,
                    base_revision,
                    metadata,
                } => Ok(WriteCasResult::Ok {
                    uri,
                    base_revision,
                    metadata,
                }),
                SystemResponse::WriteCasConflict(info) => Ok(WriteCasResult::Conflict(info)),
                other => Err(unexpected("WriteCas", other)),
            }
        })
    }

    fn list<'a>(
        &'a self,
        uri: &'a Uri,
        recursive: bool,
    ) -> BoxFuture<'a, Result<ListResult, SystemError>> {
        let uri = uri.clone();
        Box::pin(async move {
            match self
                .send_unary(SystemRequest::List { uri, recursive })
                .await?
            {
                SystemResponse::List { uri, entries } => Ok(ListResult { uri, entries }),
                other => Err(unexpected("List", other)),
            }
        })
    }

    fn rename<'a>(
        &'a self,
        from: &'a Uri,
        to: &'a Uri,
    ) -> BoxFuture<'a, Result<RenameResult, SystemError>> {
        let from = from.clone();
        let to = to.clone();
        Box::pin(async move {
            match self
                .send_unary(SystemRequest::Rename { from, to })
                .await?
            {
                SystemResponse::RenameOk { from, to } => Ok(RenameResult { from, to }),
                other => Err(unexpected("RenameOk", other)),
            }
        })
    }

    fn remove<'a>(&'a self, uri: &'a Uri) -> BoxFuture<'a, Result<Uri, SystemError>> {
        let uri = uri.clone();
        Box::pin(async move {
            match self.send_unary(SystemRequest::Remove { uri }).await? {
                SystemResponse::RemoveOk { uri } => Ok(uri),
                other => Err(unexpected("RemoveOk", other)),
            }
        })
    }

    fn watch<'a>(
        &'a self,
        uri: &'a Uri,
        recursive: bool,
    ) -> BoxFuture<'a, Result<Uri, SystemError>> {
        let uri = uri.clone();
        Box::pin(async move {
            match self
                .send_unary(SystemRequest::Watch { uri, recursive })
                .await?
            {
                SystemResponse::WatchAck { uri } => Ok(uri),
                other => Err(unexpected("WatchAck", other)),
            }
        })
    }

    fn unwatch<'a>(&'a self, uri: &'a Uri) -> BoxFuture<'a, Result<Uri, SystemError>> {
        let uri = uri.clone();
        Box::pin(async move {
            match self.send_unary(SystemRequest::Unwatch { uri }).await? {
                SystemResponse::UnwatchAck { uri } => Ok(uri),
                other => Err(unexpected("UnwatchAck", other)),
            }
        })
    }

    fn search(
        &self,
        query: String,
        root: Option<Uri>,
        case_sensitive: bool,
        max_results: Option<u32>,
    ) -> BoxFuture<'_, Result<SystemStream, SystemError>> {
        Box::pin(async move {
            self.send_stream(SystemRequest::Search {
                query,
                root,
                case_sensitive,
                max_results,
            })
            .await
        })
    }

    fn exec(
        &self,
        command: String,
        args: Vec<String>,
        cwd: Option<Uri>,
    ) -> BoxFuture<'_, Result<SystemStream, SystemError>> {
        Box::pin(async move {
            self.send_stream(SystemRequest::Exec { command, args, cwd })
                .await
        })
    }

    fn lsp_stream_start(&self, req: LspStreamStart) -> BoxFuture<'_, Result<u64, SystemError>> {
        Box::pin(async move {
            match self.send_unary(SystemRequest::LspStreamStart(req)).await? {
                SystemResponse::LspStreamStarted { stream_id } => Ok(stream_id),
                other => Err(unexpected("LspStreamStarted", other)),
            }
        })
    }

    fn lsp_stream_chunk(&self, chunk: LspStreamChunk) -> BoxFuture<'_, Result<(), SystemError>> {
        Box::pin(async move {
            match self.send_unary(SystemRequest::LspStreamChunk(chunk)).await? {
                SystemResponse::LspStreamChunk(_) => Ok(()),
                other => Err(unexpected("LspStreamChunk", other)),
            }
        })
    }

    fn lsp_stream_cancel(
        &self,
        cancel: LspStreamCancel,
    ) -> BoxFuture<'_, Result<u64, SystemError>> {
        Box::pin(async move {
            match self.send_unary(SystemRequest::LspStreamCancel(cancel)).await? {
                SystemResponse::LspStreamCanceled { stream_id } => Ok(stream_id),
                other => Err(unexpected("LspStreamCanceled", other)),
            }
        })
    }

    fn get_config(&self) -> BoxFuture<'_, Result<ConfigFile, SystemError>> {
        Box::pin(async move {
            match self.send_unary(SystemRequest::GetConfig).await? {
                SystemResponse::Config(cfg) => Ok(*cfg),
                other => Err(unexpected("Config", other)),
            }
        })
    }

    fn cancel<'a>(
        &'a self,
        target_id: &'a RequestId,
    ) -> BoxFuture<'a, Result<RequestId, SystemError>> {
        let target_id = target_id.clone();
        Box::pin(async move {
            let resp = self
                .send_unary(SystemRequest::Cancel {
                    target_id: target_id.clone(),
                })
                .await?;
            match resp {
                SystemResponse::Canceled { target_id: canceled_id } => {
                    let removed = {
                        let mut guard = self
                            .pending
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.entries.remove(&target_id)
                    };
                    if let Some(entry) = removed {
                        match entry {
                            PendingEntry::Unary(tx) => {
                                let _ = tx.send(Err(SystemError::Canceled));
                            }
                            PendingEntry::Stream(tx) => {
                                let _ = tx.try_send(Err(SystemError::Canceled));
                            }
                        }
                    }
                    Ok(canceled_id)
                }
                other => Err(unexpected("Canceled", other)),
            }
        })
    }

    fn subscribe_events(&self) -> broadcast::Receiver<SystemEvent> {
        self.events_tx.subscribe()
    }
}
