#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use tokio::sync::broadcast;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewAgentTurnChange {
    pub thread_id: String,
    pub active: bool,
}

struct Turns {
    by_thread: HashMap<String, HashSet<u64>>,
    next_token: u64,
}

struct Inner {
    turns: Mutex<Turns>,
    changes: broadcast::Sender<PreviewAgentTurnChange>,
}

/// Whether an agent turn runs on a thread, model thinking included, so its preview tab
/// stays focused between tool calls. Background commands outlive the turn and do not count.
#[derive(Clone)]
pub struct PreviewAgentActivity {
    inner: Arc<Inner>,
}

impl PreviewAgentActivity {
    fn lock(&self) -> MutexGuard<'_, Turns> {
        match self.inner.turns.lock() {
            Ok(turns) => turns,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Marks the thread active until the returned effect runs; it runs at most once.
    pub fn begin(&self, thread_id: &str) -> impl FnOnce() + Send + use<> {
        // A token per turn, so overlapping turns on one thread end only when the last does.
        let (token, was_inactive) = {
            let mut turns = self.lock();
            let next_token = turns.next_token.wrapping_add(1);
            turns.next_token = next_token;
            let was_inactive = !turns.by_thread.contains_key(thread_id);
            turns
                .by_thread
                .entry(thread_id.to_owned())
                .or_default()
                .insert(next_token);
            (next_token, was_inactive)
        };
        if was_inactive {
            let _ = self.inner.changes.send(PreviewAgentTurnChange {
                thread_id: thread_id.to_owned(),
                active: true,
            });
        }
        let activity = self.clone();
        let thread_id = thread_id.to_owned();
        move || activity.release(&thread_id, token)
    }

    fn release(&self, thread_id: &str, token: u64) {
        let mut turns = self.lock();
        let Some(tokens) = turns.by_thread.get_mut(thread_id) else {
            return;
        };
        if !tokens.remove(&token) || !tokens.is_empty() {
            return;
        }
        turns.by_thread.remove(thread_id);
        drop(turns);
        let _ = self.inner.changes.send(PreviewAgentTurnChange {
            thread_id: thread_id.to_owned(),
            active: false,
        });
    }

    pub fn active(&self, thread_id: &str) -> bool {
        self.lock().by_thread.contains_key(thread_id)
    }

    /// Each thread's transitions between no turn and some turn, from subscription on.
    pub fn changes(&self) -> broadcast::Receiver<PreviewAgentTurnChange> {
        self.inner.changes.subscribe()
    }
}

pub fn make() -> PreviewAgentActivity {
    let (changes, _) = broadcast::channel(1024);
    PreviewAgentActivity {
        inner: Arc::new(Inner {
            turns: Mutex::new(Turns {
                by_thread: HashMap::new(),
                next_token: 0,
            }),
            changes,
        }),
    }
}

/// The turns of this process's agents.
pub fn shared() -> PreviewAgentActivity {
    static SHARED: LazyLock<PreviewAgentActivity> = LazyLock::new(make);
    SHARED.clone()
}

/// The `layer` value: an activity service with its own change channel.
pub fn layer() -> PreviewAgentActivity {
    make()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn change(thread_id: &str, active: bool) -> PreviewAgentTurnChange {
        PreviewAgentTurnChange {
            thread_id: thread_id.to_owned(),
            active,
        }
    }

    #[test]
    fn marks_a_thread_active_until_its_release_runs() {
        let activity = layer();
        let mut changes = activity.changes();
        assert!(!activity.active("thread-1"));
        let release = activity.begin("thread-1");
        assert!(activity.active("thread-1"));
        assert_eq!(changes.try_recv(), Ok(change("thread-1", true)));

        release();
        assert!(!activity.active("thread-1"));
        assert_eq!(changes.try_recv(), Ok(change("thread-1", false)));
    }

    #[test]
    fn overlapping_turns_end_only_when_the_last_release_runs() {
        let activity = make();
        let mut changes = activity.changes();
        let first = activity.begin("thread-1");
        let second = activity.begin("thread-1");
        assert!(activity.active("thread-1"));
        assert_eq!(changes.try_recv(), Ok(change("thread-1", true)));
        assert!(changes.try_recv().is_err());

        first();
        assert!(activity.active("thread-1"));
        assert!(changes.try_recv().is_err());

        second();
        assert!(!activity.active("thread-1"));
        assert_eq!(changes.try_recv(), Ok(change("thread-1", false)));
    }

    #[test]
    fn a_release_runs_at_most_once_and_only_affects_its_own_thread() {
        let activity = make();
        let mut changes = activity.changes();
        let other_release = activity.begin("thread-2");
        let release = activity.begin("thread-1");
        assert_eq!(changes.try_recv(), Ok(change("thread-2", true)));
        assert_eq!(changes.try_recv(), Ok(change("thread-1", true)));

        release();
        assert_eq!(changes.try_recv(), Ok(change("thread-1", false)));
        // Re-running the release closure would need ownership; a second token-free release is a no-op.
        activity.release("thread-1", u64::MAX);
        assert!(changes.try_recv().is_err());
        assert!(!activity.active("thread-1"));
        assert!(activity.active("thread-2"));

        other_release();
        assert!(!activity.active("thread-2"));
        assert_eq!(changes.try_recv(), Ok(change("thread-2", false)));
    }

    #[test]
    fn changes_are_only_delivered_from_subscription_on() {
        let activity = make();
        let first = activity.begin("thread-1");
        let mut changes = activity.changes();
        assert!(changes.try_recv().is_err());
        let release = activity.begin("thread-1");
        assert!(changes.try_recv().is_err());
        release();
        assert!(changes.try_recv().is_err());
        first();
        assert_eq!(changes.try_recv(), Ok(change("thread-1", false)));
        assert!(!activity.active("thread-1"));
    }
}
