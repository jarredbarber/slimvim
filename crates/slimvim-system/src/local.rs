use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use slimvim_protocol::{
    BaseRevision, ConfigFile, ErrorCode, FileMetadata, LspStreamCancel, LspStreamChunk,
    LspStreamStart, ProtocolError, RequestId, SystemResponse, SystemResponseEnvelope, Uri,
    WatchEvent,
};
use tokio::sync::{broadcast, mpsc, watch};

use crate::config_service::load_workspace_config;
use crate::exec_service::{ExecParams, run_exec};
use crate::file_service::FileService;
use crate::lsp_service::LspStreamManager;
use crate::provider::{
    BoxFuture, ListResult, ReadResult, RenameResult, SystemError, SystemEvent, SystemProvider,
    SystemStream, WriteCasResult,
};
use crate::search_service::{SearchParams, run_search};
use crate::watch_service::WatchManager;

const LOCAL_WATCH_CONN_ID: u64 = 1;
const WATCH_CHANNEL_CAP: usize = 256;
const STREAM_CHANNEL_CAP: usize = 256;
const CANCEL_REAP_TIMEOUT: Duration = Duration::from_secs(2);

struct ActiveTask {
    token: u64,
    cancel_tx: watch::Sender<bool>,
    done_rx: watch::Receiver<bool>,
    stream_tx: mpsc::Sender<Result<SystemResponse, SystemError>>,
    abort_handle: tokio::task::AbortHandle,
}

struct DoneGuard(watch::Sender<bool>);

impl Drop for DoneGuard {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

struct TaskCleanupGuard {
    active_tasks: Arc<Mutex<HashMap<RequestId, ActiveTask>>>,
    req_id: RequestId,
    token: u64,
}

impl Drop for TaskCleanupGuard {
    fn drop(&mut self) {
        let mut guard = self
            .active_tasks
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

/// In-process `SystemProvider` executing directly against the local filesystem and host processes.
pub struct LocalSystem {
    file_service: FileService,
    watch_manager: WatchManager,
    lsp_manager: LspStreamManager,
    events_tx: broadcast::Sender<SystemEvent>,
    watch_forwarder: tokio::task::AbortHandle,
    active_tasks: Arc<Mutex<HashMap<RequestId, ActiveTask>>>,
    next_id: AtomicU64,
    next_task_token: AtomicU64,
    rg_bin: String,
}

impl LocalSystem {
    pub fn new(workspace_root: &Path, max_file_bytes: u64) -> Result<Self, SystemError> {
        let file_service = FileService::new(workspace_root, max_file_bytes)?;
        let watch_manager = WatchManager::new(file_service.clone())
            .map_err(|err| SystemError::Transport(format!("failed to initialize watcher: {err}")))?;
        let (events_tx, _) = broadcast::channel(512);
        let (watch_tx, mut watch_rx) = mpsc::channel::<WatchEvent>(WATCH_CHANNEL_CAP);
        watch_manager.register_connection(LOCAL_WATCH_CONN_ID, watch_tx);

        let events_clone = events_tx.clone();
        let watch_forwarder = tokio::spawn(async move {
            while let Some(ev) = watch_rx.recv().await {
                let _ = events_clone.send(SystemEvent::Watch(ev));
            }
        })
        .abort_handle();

        let lsp_manager =
            LspStreamManager::new(file_service.canon_root().to_path_buf(), events_tx.clone());

        Ok(Self {
            file_service,
            watch_manager,
            lsp_manager,
            events_tx,
            watch_forwarder,
            active_tasks: Arc::new(Mutex::new(HashMap::new())),
            next_id: AtomicU64::new(1),
            next_task_token: AtomicU64::new(1),
            rg_bin: "rg".to_owned(),
        })
    }

    #[must_use]
    pub fn with_rg_bin(mut self, rg_bin: impl Into<String>) -> Self {
        self.rg_bin = rg_bin.into();
        self
    }

    #[must_use]
    pub fn canon_root(&self) -> &Path {
        self.file_service.canon_root()
    }

    #[must_use]
    pub const fn file_service(&self) -> &FileService {
        &self.file_service
    }

    #[must_use]
    pub const fn watch_manager(&self) -> &WatchManager {
        &self.watch_manager
    }

    #[must_use]
    pub const fn lsp_manager(&self) -> &LspStreamManager {
        &self.lsp_manager
    }

    #[must_use]
    pub fn active_task_count(&self) -> usize {
        self.active_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    fn next_request_id(&self) -> RequestId {
        RequestId::Number(self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    async fn run_blocking<F, T>(&self, f: F) -> Result<T, SystemError>
    where
        F: FnOnce(FileService, WatchManager) -> Result<T, SystemError> + Send + 'static,
        T: Send + 'static,
    {
        let fs = self.file_service.clone();
        let wm = self.watch_manager.clone();
        tokio::task::spawn_blocking(move || f(fs, wm))
            .await
            .map_err(|err| {
                SystemError::from_protocol(ProtocolError {
                    code: ErrorCode::Internal,
                    message: format!("blocking task failed: {err}"),
                    retryable: false,
                })
            })?
    }

    fn spawn_stream_task<F, Fut>(&self, make_future: F) -> SystemStream
    where
        F: FnOnce(
                RequestId,
                mpsc::Sender<SystemResponseEnvelope>,
                watch::Receiver<bool>,
            ) -> Fut
            + Send
            + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let req_id = self.next_request_id();
        let token = self.next_task_token.fetch_add(1, Ordering::Relaxed);
        let (outbound_tx, mut outbound_rx) =
            mpsc::channel::<SystemResponseEnvelope>(STREAM_CHANNEL_CAP);
        let (stream_tx, stream_rx) =
            mpsc::channel::<Result<SystemResponse, SystemError>>(STREAM_CHANNEL_CAP);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (done_tx, done_rx) = watch::channel(false);

        let stream_tx_forward = stream_tx.clone();
        let active_tasks = Arc::clone(&self.active_tasks);
        let id_for_task = req_id.clone();

        let mut guard = self
            .active_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let join_handle = tokio::spawn(async move {
            let _done = DoneGuard(done_tx);
            let _cleanup = TaskCleanupGuard {
                active_tasks,
                req_id: id_for_task.clone(),
                token,
            };
            let fut = make_future(id_for_task, outbound_tx, cancel_rx);
            let forwarder = async move {
                while let Some(env) = outbound_rx.recv().await {
                    if stream_tx_forward.send(Ok(env.response)).await.is_err() {
                        break;
                    }
                }
            };
            tokio::join!(fut, forwarder);
        });

        guard.insert(
            req_id.clone(),
            ActiveTask {
                token,
                cancel_tx,
                done_rx,
                stream_tx,
                abort_handle: join_handle.abort_handle(),
            },
        );
        drop(guard);

        SystemStream::new(req_id, stream_rx)
    }
}

impl Drop for LocalSystem {
    fn drop(&mut self) {
        self.watch_manager
            .unregister_connection(LOCAL_WATCH_CONN_ID);
        self.lsp_manager.cancel_all_sync();
        self.watch_forwarder.abort();
        let mut guard = self
            .active_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (_, task) in guard.drain() {
            let _ = task.cancel_tx.send(true);
            task.abort_handle.abort();
        }
    }
}

impl SystemProvider for LocalSystem {
    fn stat<'a>(&'a self, uri: &'a Uri) -> BoxFuture<'a, Result<FileMetadata, SystemError>> {
        let uri = uri.clone();
        Box::pin(async move {
            self.run_blocking(move |fs, _| match fs.stat(&uri)? {
                SystemResponse::Stat(meta) => Ok(meta),
                other => Err(SystemError::UnexpectedResponse(format!(
                    "expected Stat response, got {other:?}"
                ))),
            })
            .await
        })
    }

    fn read<'a>(&'a self, uri: &'a Uri) -> BoxFuture<'a, Result<ReadResult, SystemError>> {
        let uri = uri.clone();
        Box::pin(async move {
            self.run_blocking(move |fs, _| match fs.read(&uri)? {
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
                other => Err(SystemError::UnexpectedResponse(format!(
                    "expected Read response, got {other:?}"
                ))),
            })
            .await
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
            self.run_blocking(
                move |fs, _| match fs.write_cas(&uri, expected_base, &content)? {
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
                    other => Err(SystemError::UnexpectedResponse(format!(
                        "expected WriteCas response, got {other:?}"
                    ))),
                },
            )
            .await
        })
    }

    fn list<'a>(
        &'a self,
        uri: &'a Uri,
        recursive: bool,
    ) -> BoxFuture<'a, Result<ListResult, SystemError>> {
        let uri = uri.clone();
        Box::pin(async move {
            self.run_blocking(move |fs, _| match fs.list(&uri, recursive)? {
                SystemResponse::List { uri, entries } => Ok(ListResult { uri, entries }),
                other => Err(SystemError::UnexpectedResponse(format!(
                    "expected List response, got {other:?}"
                ))),
            })
            .await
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
            self.run_blocking(move |fs, _| match fs.rename(&from, &to)? {
                SystemResponse::RenameOk { from, to } => Ok(RenameResult { from, to }),
                other => Err(SystemError::UnexpectedResponse(format!(
                    "expected RenameOk response, got {other:?}"
                ))),
            })
            .await
        })
    }

    fn remove<'a>(&'a self, uri: &'a Uri) -> BoxFuture<'a, Result<Uri, SystemError>> {
        let uri = uri.clone();
        Box::pin(async move {
            self.run_blocking(move |fs, _| match fs.remove(&uri)? {
                SystemResponse::RemoveOk { uri } => Ok(uri),
                other => Err(SystemError::UnexpectedResponse(format!(
                    "expected RemoveOk response, got {other:?}"
                ))),
            })
            .await
        })
    }

    fn watch<'a>(
        &'a self,
        uri: &'a Uri,
        recursive: bool,
    ) -> BoxFuture<'a, Result<Uri, SystemError>> {
        let uri = uri.clone();
        Box::pin(async move {
            self.run_blocking(move |_, wm| Ok(wm.watch(LOCAL_WATCH_CONN_ID, &uri, recursive)?))
                .await
        })
    }

    fn unwatch<'a>(&'a self, uri: &'a Uri) -> BoxFuture<'a, Result<Uri, SystemError>> {
        let uri = uri.clone();
        Box::pin(async move {
            self.run_blocking(move |_, wm| Ok(wm.unwatch(LOCAL_WATCH_CONN_ID, &uri)?))
                .await
        })
    }

    fn search(
        &self,
        query: String,
        root: Option<Uri>,
        case_sensitive: bool,
        max_results: Option<u32>,
    ) -> BoxFuture<'_, Result<SystemStream, SystemError>> {
        let fs = self.file_service.clone();
        let rg_bin = self.rg_bin.clone();
        Box::pin(async move {
            let stream = self.spawn_stream_task(move |req_id, outbound_tx, cancel_rx| {
                run_search(
                    fs,
                    rg_bin,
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
            });
            Ok(stream)
        })
    }

    fn exec(
        &self,
        command: String,
        args: Vec<String>,
        cwd: Option<Uri>,
    ) -> BoxFuture<'_, Result<SystemStream, SystemError>> {
        let fs = self.file_service.clone();
        Box::pin(async move {
            let stream = self.spawn_stream_task(move |req_id, outbound_tx, cancel_rx| {
                run_exec(
                    fs,
                    ExecParams { command, args, cwd },
                    req_id,
                    outbound_tx,
                    cancel_rx,
                )
            });
            Ok(stream)
        })
    }

    fn lsp_stream_start(&self, req: LspStreamStart) -> BoxFuture<'_, Result<u64, SystemError>> {
        Box::pin(async move { self.lsp_manager.start(req).await })
    }

    fn lsp_stream_chunk(&self, chunk: LspStreamChunk) -> BoxFuture<'_, Result<(), SystemError>> {
        Box::pin(async move { self.lsp_manager.send_chunk(chunk).await })
    }

    fn lsp_stream_cancel(
        &self,
        cancel: LspStreamCancel,
    ) -> BoxFuture<'_, Result<u64, SystemError>> {
        Box::pin(async move { self.lsp_manager.cancel(cancel).await })
    }

    fn get_config(&self) -> BoxFuture<'_, Result<ConfigFile, SystemError>> {
        Box::pin(async move {
            self.run_blocking(|fs, _| load_workspace_config(fs.canon_root()).map_err(Into::into))
                .await
        })
    }

    fn cancel<'a>(
        &'a self,
        target_id: &'a RequestId,
    ) -> BoxFuture<'a, Result<RequestId, SystemError>> {
        let target_id = target_id.clone();
        Box::pin(async move {
            let active = {
                let mut guard = self
                    .active_tasks
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.remove(&target_id)
            };

            if let Some(mut task) = active {
                let _ = task.cancel_tx.send(true);
                if tokio::time::timeout(CANCEL_REAP_TIMEOUT, task.done_rx.wait_for(|&done| done))
                    .await
                    .is_err()
                {
                    task.abort_handle.abort();
                }
                let _ = task.stream_tx.send(Err(SystemError::Canceled)).await;
            }

            Ok(target_id)
        })
    }

    fn subscribe_events(&self) -> broadcast::Receiver<SystemEvent> {
        self.events_tx.subscribe()
    }
}
