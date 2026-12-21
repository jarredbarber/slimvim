use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use notify::event::{ModifyKind, RenameMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use slimvim_protocol::{Uri, WatchEvent};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::file_service::{FileService, FileServiceError};
use crate::path_guard::{
    PathGuardError, resolve_candidate_within_canon_root, resolve_removed_within_canon_root,
    resolve_target_within_canon_root,
};

const NOTIFY_CHANNEL_CAP: usize = 1_024;

#[derive(Debug, Default)]
struct PathWatchCounts {
    non_recursive: usize,
    recursive: usize,
}

impl PathWatchCounts {
    fn desired_mode(&self) -> Option<RecursiveMode> {
        if self.recursive > 0 {
            Some(RecursiveMode::Recursive)
        } else if self.non_recursive > 0 {
            Some(RecursiveMode::NonRecursive)
        } else {
            None
        }
    }

    fn increment(&mut self, recursive: bool) {
        if recursive {
            self.recursive = self.recursive.saturating_add(1);
        } else {
            self.non_recursive = self.non_recursive.saturating_add(1);
        }
    }

    fn decrement(&mut self, recursive: bool) {
        if recursive {
            self.recursive = self.recursive.saturating_sub(1);
        } else {
            self.non_recursive = self.non_recursive.saturating_sub(1);
        }
    }
}

struct WatchedPathEntry {
    counts: PathWatchCounts,
    active_mode: RecursiveMode,
}

struct ConnectionSubscription {
    tx: mpsc::Sender<WatchEvent>,
    watches: HashMap<PathBuf, bool>,
}

struct WatchRegistry {
    watcher: RecommendedWatcher,
    watched_paths: HashMap<PathBuf, WatchedPathEntry>,
    connections: HashMap<u64, ConnectionSubscription>,
}

/// Workspace-contained `notify` watcher manager dispatching `WatchEvent`s per WebSocket session.
#[derive(Clone)]
pub struct WatchManager {
    canon_root: PathBuf,
    registry: Arc<Mutex<WatchRegistry>>,
}

impl WatchManager {
    pub fn new(file_service: FileService) -> Result<Self, notify::Error> {
        let canon_root = file_service.canon_root().to_path_buf();
        let (tx, rx) = mpsc::channel::<notify::Result<Event>>(NOTIFY_CHANNEL_CAP);

        let watcher = notify::recommended_watcher(move |res| {
            let _ = tx.blocking_send(res);
        })?;

        let registry = Arc::new(Mutex::new(WatchRegistry {
            watcher,
            watched_paths: HashMap::new(),
            connections: HashMap::new(),
        }));

        let weak_registry = Arc::downgrade(&registry);
        let bg_root = canon_root.clone();
        let bg_file_service = file_service;
        tokio::spawn(async move {
            run_watch_loop(rx, bg_root, bg_file_service, weak_registry).await;
        });

        Ok(Self {
            canon_root,
            registry,
        })
    }

    pub fn register_connection(&self, conn_id: u64, tx: mpsc::Sender<WatchEvent>) {
        let mut guard = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.connections.insert(
            conn_id,
            ConnectionSubscription {
                tx,
                watches: HashMap::new(),
            },
        );
    }

    pub fn unregister_connection(&self, conn_id: u64) {
        let mut guard = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(conn) = guard.connections.remove(&conn_id) else {
            return;
        };
        for (path, recursive) in conn.watches {
            decrement_watched_path(&mut guard, &path, recursive);
        }
    }

    pub fn watch(
        &self,
        conn_id: u64,
        uri: &Uri,
        recursive: bool,
    ) -> Result<Uri, FileServiceError> {
        if !uri.is_file() {
            return Err(FileServiceError::UnsupportedScheme);
        }
        let canon_path =
            resolve_candidate_within_canon_root(&self.canon_root, Path::new(uri.path()))?;
        let _ = std::fs::metadata(&canon_path)?;

        let mut guard = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let Some(conn) = guard.connections.get(&conn_id) else {
            return Err(FileServiceError::Io(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "connection closed before watch registration",
            )));
        };

        let prev_recursive = conn.watches.get(&canon_path).copied();

        if prev_recursive == Some(recursive) {
            return FileService::path_to_uri(&canon_path);
        }

        if let Some(old_rec) = prev_recursive {
            decrement_watched_path(&mut guard, &canon_path, old_rec);
        }

        increment_watched_path(&mut guard, &canon_path, recursive).map_err(|err| {
            // Roll back previous state if re-adding fails.
            if let Some(old_rec) = prev_recursive {
                let _ = increment_watched_path(&mut guard, &canon_path, old_rec);
            }
            FileServiceError::Io(std::io::Error::other(err.to_string()))
        })?;

        if let Some(conn) = guard.connections.get_mut(&conn_id) {
            conn.watches.insert(canon_path.clone(), recursive);
        }

        FileService::path_to_uri(&canon_path)
    }

    #[must_use]
    pub fn connection_count(&self) -> usize {
        self.registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .connections
            .len()
    }

    #[must_use]
    pub fn watched_path_count(&self) -> usize {
        self.registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .watched_paths
            .len()
    }

    pub fn unwatch(&self, conn_id: u64, uri: &Uri) -> Result<Uri, FileServiceError> {
        if !uri.is_file() {
            return Err(FileServiceError::UnsupportedScheme);
        }
        let target = resolve_target_within_canon_root(&self.canon_root, Path::new(uri.path()))
            .or_else(|err| match err {
                PathGuardError::NotFound => {
                    resolve_removed_within_canon_root(&self.canon_root, Path::new(uri.path()))
                }
                other => Err(other),
            })?;

        let mut guard = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some(conn) = guard.connections.get_mut(&conn_id)
            && let Some(recursive) = conn.watches.remove(&target)
        {
            decrement_watched_path(&mut guard, &target, recursive);
        }

        FileService::path_to_uri(&target)
    }
}

fn increment_watched_path(
    registry: &mut WatchRegistry,
    path: &Path,
    recursive: bool,
) -> Result<(), notify::Error> {
    if let Some(entry) = registry.watched_paths.get_mut(path) {
        entry.counts.increment(recursive);
        if let Some(desired) = entry.counts.desired_mode()
            && desired != entry.active_mode
        {
            let _ = registry.watcher.unwatch(path);
            registry.watcher.watch(path, desired)?;
            entry.active_mode = desired;
        }
        return Ok(());
    }

    let mode = if recursive {
        RecursiveMode::Recursive
    } else {
        RecursiveMode::NonRecursive
    };
    registry.watcher.watch(path, mode)?;
    let mut counts = PathWatchCounts::default();
    counts.increment(recursive);
    registry.watched_paths.insert(
        path.to_path_buf(),
        WatchedPathEntry {
            counts,
            active_mode: mode,
        },
    );
    Ok(())
}

fn decrement_watched_path(registry: &mut WatchRegistry, path: &Path, recursive: bool) {
    let Some(entry) = registry.watched_paths.get_mut(path) else {
        return;
    };
    entry.counts.decrement(recursive);
    match entry.counts.desired_mode() {
        None => {
            let _ = registry.watcher.unwatch(path);
            registry.watched_paths.remove(path);
        }
        Some(desired) if desired != entry.active_mode => {
            let _ = registry.watcher.unwatch(path);
            if registry.watcher.watch(path, desired).is_ok() {
                entry.active_mode = desired;
            }
        }
        Some(_) => {}
    }
}

async fn run_watch_loop(
    mut rx: mpsc::Receiver<notify::Result<Event>>,
    canon_root: PathBuf,
    file_service: FileService,
    weak_registry: Weak<Mutex<WatchRegistry>>,
) {
    while let Some(res) = rx.recv().await {
        let Some(registry) = weak_registry.upgrade() else {
            break;
        };

        let event = match res {
            Ok(ev) => ev,
            Err(err) => {
                warn!("notify watcher error: {err}");
                continue;
            }
        };

        if matches!(event.kind, EventKind::Access(_) | EventKind::Other) {
            continue;
        }

        let root_clone = canon_root.clone();
        let fs_clone = file_service.clone();
        let mapped = tokio::task::spawn_blocking(move || {
            map_notify_event(&root_clone, &fs_clone, &event)
        })
        .await
        .unwrap_or_default();

        if mapped.is_empty() {
            continue;
        }

        let deliveries = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            collect_deliveries(&guard, &mapped)
        };

        for (tx, ev) in deliveries {
            if let Err(err) = tx.try_send(ev) {
                debug!("dropping watch event for slow/closed connection: {err}");
            }
        }
    }
}

fn collect_deliveries(
    registry: &WatchRegistry,
    events: &[(PathBuf, WatchEvent)],
) -> Vec<(mpsc::Sender<WatchEvent>, WatchEvent)> {
    let mut out = Vec::new();
    for conn in registry.connections.values() {
        let mut seen_uris: HashSet<String> = HashSet::new();
        for (ev_path, ev) in events {
            let matched = conn.watches.iter().any(|(watched, recursive)| {
                matches_watch(watched, *recursive, ev_path)
            });
            if matched && seen_uris.insert(format!("{ev:?}")) {
                out.push((conn.tx.clone(), ev.clone()));
            }
        }
    }
    out
}

fn matches_watch(watched_path: &Path, recursive: bool, event_path: &Path) -> bool {
    if event_path == watched_path {
        return true;
    }
    if recursive {
        event_path.starts_with(watched_path)
    } else {
        event_path.parent() == Some(watched_path)
    }
}

fn map_notify_event(
    canon_root: &Path,
    file_service: &FileService,
    event: &Event,
) -> Vec<(PathBuf, WatchEvent)> {
    let mut out = Vec::new();
    match event.kind {
        EventKind::Create(_) => {
            for path in &event.paths {
                if let Some(item) = build_created(canon_root, file_service, path) {
                    out.push(item);
                }
            }
        }
        EventKind::Remove(_) => {
            for path in &event.paths {
                if let Some(item) = build_removed(canon_root, path) {
                    out.push(item);
                }
            }
        }
        EventKind::Modify(ModifyKind::Name(rename_mode)) => match rename_mode {
            RenameMode::Both => {
                if let Some(from) = event.paths.first()
                    && let Some(item) = build_removed(canon_root, from)
                {
                    out.push(item);
                }
                if let Some(to) = event.paths.get(1)
                    && let Some(item) = build_created(canon_root, file_service, to)
                {
                    out.push(item);
                }
            }
            RenameMode::From => {
                for path in &event.paths {
                    if let Some(item) = build_removed(canon_root, path) {
                        out.push(item);
                    }
                }
            }
            RenameMode::To => {
                for path in &event.paths {
                    if let Some(item) = build_created(canon_root, file_service, path) {
                        out.push(item);
                    }
                }
            }
            RenameMode::Any | RenameMode::Other => {
                for path in &event.paths {
                    match resolve_candidate_within_canon_root(canon_root, path) {
                        Ok(canon) => {
                            if let Some(item) = build_created_from_canon(file_service, canon) {
                                out.push(item);
                            }
                        }
                        Err(PathGuardError::NotFound) => {
                            if let Some(item) = build_removed(canon_root, path) {
                                out.push(item);
                            }
                        }
                        Err(_) => {}
                    }
                }
            }
        },
        EventKind::Modify(_) => {
            for path in &event.paths {
                if let Ok(canon) = resolve_candidate_within_canon_root(canon_root, path)
                    && let Ok(uri) = FileService::path_to_uri(&canon)
                {
                    let metadata = file_service.stat_canon(&canon).ok();
                    out.push((canon, WatchEvent::Modified { uri, metadata }));
                }
            }
        }
        EventKind::Access(_) | EventKind::Any | EventKind::Other => {}
    }
    out
}

fn build_created(
    canon_root: &Path,
    file_service: &FileService,
    path: &Path,
) -> Option<(PathBuf, WatchEvent)> {
    let canon = resolve_candidate_within_canon_root(canon_root, path).ok()?;
    build_created_from_canon(file_service, canon)
}

fn build_created_from_canon(
    file_service: &FileService,
    canon: PathBuf,
) -> Option<(PathBuf, WatchEvent)> {
    let uri = FileService::path_to_uri(&canon).ok()?;
    let metadata = file_service.stat_canon(&canon).ok();
    Some((canon, WatchEvent::Created { uri, metadata }))
}

fn build_removed(canon_root: &Path, path: &Path) -> Option<(PathBuf, WatchEvent)> {
    let canon = resolve_removed_within_canon_root(canon_root, path).ok()?;
    let uri = FileService::path_to_uri(&canon).ok()?;
    Some((canon, WatchEvent::Removed { uri }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn watch_after_unregister_connection_does_not_leak_watcher() {
        let dir = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let fs = FileService::new(dir.path(), 1024 * 1024)
            .unwrap_or_else(|e| panic!("file service: {e}"));
        let wm = WatchManager::new(fs.clone()).unwrap_or_else(|e| panic!("watch manager: {e}"));
        let root_uri =
            FileService::path_to_uri(fs.canon_root()).unwrap_or_else(|e| panic!("uri: {e}"));

        let (tx, _rx) = mpsc::channel(8);
        wm.register_connection(42, tx);
        assert_eq!(wm.connection_count(), 1);
        wm.unregister_connection(42);
        assert_eq!(wm.connection_count(), 0);

        let res = wm.watch(42, &root_uri, true);
        assert!(res.is_err());
        assert_eq!(
            wm.watched_path_count(),
            0,
            "watch() for disconnected conn must not leak into watched_paths"
        );
    }
}
