use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;

/// Default grace period before aborting a canceled background task.
pub const CANCEL_REAP_TIMEOUT: Duration = Duration::from_secs(2);

/// Signals `true` on a `watch::Sender<bool>` when dropped, even on early return or panic.
pub struct DoneGuard(watch::Sender<bool>);

impl DoneGuard {
    #[must_use]
    pub const fn new(tx: watch::Sender<bool>) -> Self {
        Self(tx)
    }
}

impl Drop for DoneGuard {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

/// Exposes the monotonic spawn token of a tracked task entry so cleanup guards
/// never remove a newer replacement entry under the same key.
pub trait TaskToken {
    fn token(&self) -> u64;
}

/// Removes `key` from `map` on drop only if the stored entry still matches `token`.
pub struct TokenCleanupGuard<K, V>
where
    K: Eq + Hash,
    V: TaskToken,
{
    map: Arc<Mutex<HashMap<K, V>>>,
    key: K,
    token: u64,
}

impl<K, V> TokenCleanupGuard<K, V>
where
    K: Eq + Hash,
    V: TaskToken,
{
    #[must_use]
    pub fn new(map: Arc<Mutex<HashMap<K, V>>>, key: K, token: u64) -> Self {
        Self { map, key, token }
    }
}

impl<K, V> Drop for TokenCleanupGuard<K, V>
where
    K: Eq + Hash,
    V: TaskToken,
{
    fn drop(&mut self) {
        let mut guard = self
            .map
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard
            .get(&self.key)
            .is_some_and(|entry| entry.token() == self.token)
        {
            guard.remove(&self.key);
        }
    }
}

/// Bookkeeping record for a cancelable, reapable background task.
pub struct TrackedTask<Extra = ()> {
    pub token: u64,
    pub cancel_tx: watch::Sender<bool>,
    pub done_rx: watch::Receiver<bool>,
    pub abort_handle: tokio::task::AbortHandle,
    pub extra: Extra,
}

impl<Extra> TaskToken for TrackedTask<Extra> {
    fn token(&self) -> u64 {
        self.token
    }
}

impl<Extra> TrackedTask<Extra> {
    /// Requests cooperative cancellation and waits up to `timeout` for completion
    /// before aborting the task.
    pub async fn cancel_and_reap(&mut self, timeout: Duration) {
        let _ = self.cancel_tx.send(true);
        if tokio::time::timeout(timeout, self.done_rx.wait_for(|&done| done))
            .await
            .is_err()
        {
            self.abort_handle.abort();
        }
    }

    /// Requests cooperative cancellation and aborts the task synchronously.
    pub fn cancel_and_abort(&self) {
        let _ = self.cancel_tx.send(true);
        self.abort_handle.abort();
    }
}

/// Drains `tasks` and synchronously cancels + aborts every tracked task.
pub fn cancel_all_tracked_sync<K, Extra>(tasks: &Mutex<HashMap<K, TrackedTask<Extra>>>) {
    let mut guard = tasks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for (_, task) in guard.drain() {
        task.cancel_and_abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Entry(u64);

    impl TaskToken for Entry {
        fn token(&self) -> u64 {
            self.0
        }
    }

    #[test]
    fn done_guard_marks_watch_channel_on_drop() {
        let (tx, rx) = watch::channel(false);
        assert!(!*rx.borrow());
        {
            let _guard = DoneGuard::new(tx);
        }
        assert!(*rx.borrow());
    }

    #[test]
    fn token_cleanup_guard_removes_only_matching_token() {
        let map = Arc::new(Mutex::new(HashMap::new()));
        map.lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(1_u64, Entry(10));

        let stale_guard = TokenCleanupGuard::new(Arc::clone(&map), 1_u64, 10);
        // Simulate a replacement task taking over key 1 with token 11.
        map.lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(1_u64, Entry(11));

        drop(stale_guard);
        assert_eq!(
            map.lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&1_u64)
                .map(|e| e.0),
            Some(11)
        );

        let current_guard = TokenCleanupGuard::new(Arc::clone(&map), 1_u64, 11);
        drop(current_guard);
        assert!(map.lock().unwrap_or_else(|p| p.into_inner()).is_empty());
    }
}
