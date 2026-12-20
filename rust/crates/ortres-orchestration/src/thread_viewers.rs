//! Port of `apps/server/src/orchestration-v2/ThreadViewers.ts`.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

/// `ThreadViewers`: counts the clients viewing each thread. A view is held until the returned
/// guard (the enclosing `Scope.Scope` in TS) is dropped.
pub struct ThreadViewers {
    viewers: Mutex<HashMap<String, usize>>,
}

impl ThreadViewers {
    fn viewers(&self) -> MutexGuard<'_, HashMap<String, usize>> {
        self.viewers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `view`: counts a client viewing `thread_id` until the returned guard drops.
    pub fn view(&self, thread_id: &str) -> impl Drop + '_ {
        {
            let mut viewers = self.viewers();
            let count = viewers.entry(thread_id.to_string()).or_insert(0);
            *count += 1;
        }
        Viewer {
            viewers: self,
            thread_id: thread_id.to_string(),
        }
    }

    /// `isViewed`.
    pub fn is_viewed(&self, thread_id: &str) -> bool {
        self.viewers().contains_key(thread_id)
    }
}

/// `Effect.acquireRelease` release side: decrements the count and forgets the thread at zero.
struct Viewer<'a> {
    viewers: &'a ThreadViewers,
    thread_id: String,
}

impl Drop for Viewer<'_> {
    fn drop(&mut self) {
        let mut viewers = self.viewers.viewers();
        let remaining = viewers
            .get(&self.thread_id)
            .copied()
            .unwrap_or(1)
            .saturating_sub(1);
        if remaining > 0 {
            viewers.insert(self.thread_id.clone(), remaining);
        } else {
            viewers.remove(&self.thread_id);
        }
    }
}

/// `layer`: a fresh viewer map.
pub fn layer() -> ThreadViewers {
    ThreadViewers {
        viewers: Mutex::new(HashMap::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_starts_with_no_viewed_threads() {
        let viewers = layer();
        assert!(!viewers.is_viewed("thread:1"));
    }

    #[test]
    fn view_counts_a_thread_until_every_guard_drops() {
        let viewers = layer();
        let first = viewers.view("thread:1");
        assert!(viewers.is_viewed("thread:1"));
        let second = viewers.view("thread:1");
        assert!(viewers.is_viewed("thread:1"));
        drop(first);
        assert!(viewers.is_viewed("thread:1"));
        drop(second);
        assert!(!viewers.is_viewed("thread:1"));
    }

    #[test]
    fn dropping_a_view_forgets_only_that_thread() {
        let viewers = layer();
        let first = viewers.view("thread:1");
        let other = viewers.view("thread:2");
        drop(first);
        assert!(!viewers.is_viewed("thread:1"));
        assert!(viewers.is_viewed("thread:2"));
        drop(other);
        assert!(!viewers.is_viewed("thread:2"));
    }
}
