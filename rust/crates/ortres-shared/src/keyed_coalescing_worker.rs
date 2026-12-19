#![allow(dead_code)]

//! Keyed coalescing worker, ported from
//! `packages/shared/src/KeyedCoalescingWorker.ts`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use tokio::sync::watch;
use tokio::task::JoinHandle;

/// `KeyedCoalescingWorkerState`.
pub struct KeyedCoalescingWorkerState<K, V> {
    pub latest_by_key: HashMap<K, V>,
    pub queued_keys: HashSet<K>,
    pub active_keys: HashSet<K>,
}

struct WorkerInnerState<K, V> {
    state: KeyedCoalescingWorkerState<K, V>,
    queue: VecDeque<K>,
}

type BoxedProcessFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;
type BoxedProcess<K, V> = Arc<dyn Fn(K, V) -> BoxedProcessFuture + Send + Sync>;
type BoxedMerge<V> = Arc<dyn Fn(V, V) -> V + Send + Sync>;

struct Inner<K, V> {
    state: Mutex<WorkerInnerState<K, V>>,
    process: BoxedProcess<K, V>,
    merge: BoxedMerge<V>,
    changes: watch::Sender<u64>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl<K, V> Drop for Inner<K, V> {
    fn drop(&mut self) {
        if let Some(task) = lock(&self.task).take() {
            task.abort();
        }
    }
}

/// `KeyedCoalescingWorker`.
pub struct KeyedCoalescingWorker<K, V> {
    inner: Arc<Inner<K, V>>,
}

impl<K, V> Clone for KeyedCoalescingWorker<K, V> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn notify_changed<K, V>(inner: &Inner<K, V>) {
    inner.changes.send_modify(|version| {
        *version = version.wrapping_add(1);
    });
}
fn complete_key<K: Eq + std::hash::Hash + Clone, V>(inner: &Inner<K, V>, key: K) {
    {
        let mut guard = lock(&inner.state);
        guard.state.active_keys.remove(&key);
        if guard.state.latest_by_key.contains_key(&key) && !guard.state.queued_keys.contains(&key) {
            guard.state.queued_keys.insert(key.clone());
            guard.queue.push_back(key);
        }
    }
    notify_changed(inner);
}
async fn run_worker<K, V>(weak: Weak<Inner<K, V>>)
where
    K: Eq + std::hash::Hash + Clone + Send + Sync + 'static,
    V: Send + 'static,
{
    let mut receiver = match weak.upgrade() {
        Some(inner) => inner.changes.subscribe(),
        None => return,
    };
    loop {
        let Some(inner) = weak.upgrade() else {
            return;
        };
        let popped = {
            let mut guard = lock(&inner.state);
            match guard.queue.pop_front() {
                Some(key) => {
                    guard.state.queued_keys.remove(&key);
                    match guard.state.latest_by_key.remove(&key) {
                        Some(value) => {
                            guard.state.active_keys.insert(key.clone());
                            Some(Some((key, value)))
                        }
                        None => Some(None),
                    }
                }
                None => None,
            }
        };
        match popped {
            None => {
                drop(inner);
                if receiver.changed().await.is_err() {
                    return;
                }
            }
            Some(None) => {
                notify_changed(&inner);
            }
            Some(Some((key, value))) => {
                let process = Arc::clone(&inner.process);
                drop(inner);
                let future = process(key.clone(), value);
                future.await;
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                complete_key(&inner, key);
            }
        }
    }
}

/// `makeKeyedCoalescingWorker`.
pub fn make_keyed_coalescing_worker<K, V, E, Merge, Process, Fut>(
    merge: Merge,
    process: Process,
) -> KeyedCoalescingWorker<K, V>
where
    K: Eq + std::hash::Hash + Clone + Send + Sync + 'static,
    V: Send + 'static,
    E: Send + 'static,
    Merge: Fn(V, V) -> V + Send + Sync + 'static,
    Process: Fn(K, V) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), E>> + Send + 'static,
{
    let merge: BoxedMerge<V> = Arc::new(merge);
    let process: BoxedProcess<K, V> = Arc::new(move |key, value| {
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| process(key, value)));
        Box::pin(async move {
            if let Ok(future) = result {
                let _ = future.await;
            }
        })
    });
    let state = WorkerInnerState {
        state: KeyedCoalescingWorkerState {
            latest_by_key: HashMap::new(),
            queued_keys: HashSet::new(),
            active_keys: HashSet::new(),
        },
        queue: VecDeque::new(),
    };
    let (changes, _) = watch::channel(0);
    let inner = Arc::new(Inner {
        state: Mutex::new(state),
        process,
        merge,
        changes,
        task: Mutex::new(None),
    });
    let weak = Arc::downgrade(&inner);
    let handle = tokio::spawn(run_worker(weak));
    *lock(&inner.task) = Some(handle);
    KeyedCoalescingWorker { inner }
}

impl<K, V> KeyedCoalescingWorker<K, V>
where
    K: Eq + std::hash::Hash + Clone,
{
    /// `enqueue`.
    pub fn enqueue(&self, key: K, value: V) {
        let should_offer = {
            let mut guard = lock(&self.inner.state);
            let latest = match guard.state.latest_by_key.remove(&key) {
                Some(existing) => (self.inner.merge)(existing, value),
                None => value,
            };
            guard.state.latest_by_key.insert(key.clone(), latest);
            if guard.state.queued_keys.contains(&key) || guard.state.active_keys.contains(&key) {
                false
            } else {
                guard.state.queued_keys.insert(key.clone());
                guard.queue.push_back(key);
                true
            }
        };
        if should_offer {
            notify_changed(&self.inner);
        }
    }

    /// `drainKey`.
    pub async fn drain_key(&self, key: K) {
        let mut receiver = self.inner.changes.subscribe();
        loop {
            {
                let guard = lock(&self.inner.state);
                if !guard.state.latest_by_key.contains_key(&key)
                    && !guard.state.queued_keys.contains(&key)
                    && !guard.state.active_keys.contains(&key)
                {
                    return;
                }
            }
            if receiver.changed().await.is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::OnceLock;

    use tokio::sync::watch;

    use super::*;

    fn gate() -> (watch::Sender<bool>, watch::Receiver<bool>) {
        let (sender, receiver) = watch::channel(false);
        (sender, receiver)
    }

    async fn wait_gate(receiver: &mut watch::Receiver<bool>) {
        let _ = receiver.wait_for(|done| *done).await;
    }

    fn processed_strings(processed: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        processed.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn lets_a_queued_key_drain_before_a_continuously_updated_key_finishes() {
        let processed = Arc::new(Mutex::new(Vec::new()));
        let (busy_started_tx, mut busy_started_rx) = gate();
        let (release_busy_tx, release_busy_rx) = gate();
        let worker_cell: Arc<OnceLock<KeyedCoalescingWorker<String, i32>>> =
            Arc::new(OnceLock::new());
        let processed_clone = Arc::clone(&processed);
        let worker_cell_clone = Arc::clone(&worker_cell);
        let busy_started_tx = Arc::new(Mutex::new(Some(busy_started_tx)));
        let busy_started_tx_clone = Arc::clone(&busy_started_tx);
        let worker = make_keyed_coalescing_worker(
            |_current: i32, next: i32| next,
            move |key: String, value: i32| {
                let processed = Arc::clone(&processed_clone);
                let worker_cell = Arc::clone(&worker_cell_clone);
                let busy_started_tx = Arc::clone(&busy_started_tx_clone);
                let mut release_busy_rx = release_busy_rx.clone();
                Box::pin(async move {
                    processed.lock().unwrap().push(format!("{key}:{value}"));
                    if key != "busy" {
                        return Ok(());
                    }
                    if value == 1 {
                        if let Some(sender) = busy_started_tx.lock().unwrap().take() {
                            let _ = sender.send(true);
                        }
                        wait_gate(&mut release_busy_rx).await;
                    }
                    if value < 4 {
                        worker_cell.get().unwrap().enqueue(key, value + 1);
                    }
                    Ok::<(), ()>(())
                })
            },
        );
        let _ = worker_cell.set(worker.clone());
        worker.enqueue("busy".to_string(), 1);
        wait_gate(&mut busy_started_rx).await;
        worker.enqueue("quiet".to_string(), 1);
        let _ = release_busy_tx.send(true);
        worker.drain_key("quiet".to_string()).await;
        worker.drain_key("busy".to_string()).await;
        assert_eq!(
            processed_strings(&processed),
            vec!["busy:1", "quiet:1", "busy:2", "busy:3", "busy:4"]
        );
    }

    #[tokio::test]
    async fn merges_updates_while_waiting_behind_another_key_and_drains_the_merged_batch() {
        let processed = Arc::new(Mutex::new(Vec::new()));
        let (busy_started_tx, mut busy_started_rx) = gate();
        let (release_busy_tx, release_busy_rx) = gate();
        let (quiet_started_tx, mut quiet_started_rx) = gate();
        let (release_quiet_tx, release_quiet_rx) = gate();
        let (merged_started_tx, mut merged_started_rx) = gate();
        let (release_merged_tx, release_merged_rx) = gate();
        let busy_started_tx = Arc::new(Mutex::new(Some(busy_started_tx)));
        let quiet_started_tx = Arc::new(Mutex::new(Some(quiet_started_tx)));
        let merged_started_tx = Arc::new(Mutex::new(Some(merged_started_tx)));
        let processed_clone = Arc::clone(&processed);
        let worker = make_keyed_coalescing_worker(
            |current: String, next: String| format!("{current}+{next}"),
            move |key: String, value: String| {
                let processed = Arc::clone(&processed_clone);
                let busy_started_tx = Arc::clone(&busy_started_tx);
                let quiet_started_tx = Arc::clone(&quiet_started_tx);
                let merged_started_tx = Arc::clone(&merged_started_tx);
                let mut release_busy_rx = release_busy_rx.clone();
                let mut release_quiet_rx = release_quiet_rx.clone();
                let mut release_merged_rx = release_merged_rx.clone();
                Box::pin(async move {
                    processed.lock().unwrap().push(format!("{key}:{value}"));
                    if value == "first" {
                        if let Some(sender) = busy_started_tx.lock().unwrap().take() {
                            let _ = sender.send(true);
                        }
                        wait_gate(&mut release_busy_rx).await;
                    } else if key == "quiet" {
                        if let Some(sender) = quiet_started_tx.lock().unwrap().take() {
                            let _ = sender.send(true);
                        }
                        wait_gate(&mut release_quiet_rx).await;
                    } else if value == "a+b+c" {
                        if let Some(sender) = merged_started_tx.lock().unwrap().take() {
                            let _ = sender.send(true);
                        }
                        wait_gate(&mut release_merged_rx).await;
                    }
                    Ok::<(), ()>(())
                })
            },
        );
        worker.enqueue("busy".to_string(), "first".to_string());
        wait_gate(&mut busy_started_rx).await;
        worker.enqueue("quiet".to_string(), "quiet".to_string());
        worker.enqueue("busy".to_string(), "a".to_string());
        let _ = release_busy_tx.send(true);
        wait_gate(&mut quiet_started_rx).await;
        assert_eq!(
            processed_strings(&processed),
            vec!["busy:first", "quiet:quiet"]
        );
        worker.enqueue("busy".to_string(), "b".to_string());
        worker.enqueue("busy".to_string(), "c".to_string());

        let (drained_tx, mut drained_rx) = gate();
        let worker_clone = worker.clone();
        let drain_task = tokio::spawn(async move {
            worker_clone.drain_key("busy".to_string()).await;
            let _ = drained_tx.send(true);
        });
        tokio::task::yield_now().await;
        assert!(!*drained_rx.borrow());
        let _ = release_quiet_tx.send(true);
        wait_gate(&mut merged_started_rx).await;
        assert!(!*drained_rx.borrow());
        let _ = release_merged_tx.send(true);
        wait_gate(&mut drained_rx).await;
        drain_task.await.unwrap();
        worker.drain_key("quiet".to_string()).await;
        assert_eq!(
            processed_strings(&processed),
            vec!["busy:first", "quiet:quiet", "busy:a+b+c"]
        );
    }

    #[tokio::test]
    async fn waits_for_latest_work_enqueued_during_active_processing_before_draining_the_key() {
        let processed = Arc::new(Mutex::new(Vec::new()));
        let (first_started_tx, mut first_started_rx) = gate();
        let (release_first_tx, release_first_rx) = gate();
        let (second_started_tx, mut second_started_rx) = gate();
        let (release_second_tx, release_second_rx) = gate();
        let first_started_tx = Arc::new(Mutex::new(Some(first_started_tx)));
        let second_started_tx = Arc::new(Mutex::new(Some(second_started_tx)));
        let processed_clone = Arc::clone(&processed);
        let worker = make_keyed_coalescing_worker(
            |_current: String, next: String| next,
            move |key: String, value: String| {
                let processed = Arc::clone(&processed_clone);
                let first_started_tx = Arc::clone(&first_started_tx);
                let second_started_tx = Arc::clone(&second_started_tx);
                let mut release_first_rx = release_first_rx.clone();
                let mut release_second_rx = release_second_rx.clone();
                Box::pin(async move {
                    processed.lock().unwrap().push(format!("{key}:{value}"));
                    if value == "first" {
                        if let Some(sender) = first_started_tx.lock().unwrap().take() {
                            let _ = sender.send(true);
                        }
                        wait_gate(&mut release_first_rx).await;
                    }
                    if value == "second" {
                        if let Some(sender) = second_started_tx.lock().unwrap().take() {
                            let _ = sender.send(true);
                        }
                        wait_gate(&mut release_second_rx).await;
                    }
                    Ok::<(), ()>(())
                })
            },
        );
        worker.enqueue("terminal-1".to_string(), "first".to_string());
        wait_gate(&mut first_started_rx).await;

        let (drained_tx, mut drained_rx) = gate();
        let worker_clone = worker.clone();
        let drain_task = tokio::spawn(async move {
            worker_clone.drain_key("terminal-1".to_string()).await;
            let _ = drained_tx.send(true);
        });

        worker.enqueue("terminal-1".to_string(), "second".to_string());
        let _ = release_first_tx.send(true);
        wait_gate(&mut second_started_rx).await;
        assert!(!*drained_rx.borrow());

        let _ = release_second_tx.send(true);
        wait_gate(&mut drained_rx).await;
        drain_task.await.unwrap();
        assert_eq!(
            processed_strings(&processed),
            vec!["terminal-1:first", "terminal-1:second"]
        );
    }

    #[tokio::test]
    async fn requeues_pending_work_for_a_key_after_a_processor_failure_and_keeps_draining() {
        let processed = Arc::new(Mutex::new(Vec::new()));
        let (first_started_tx, mut first_started_rx) = gate();
        let (release_failure_tx, release_failure_rx) = gate();
        let (second_processed_tx, mut second_processed_rx) = gate();
        let first_started_tx = Arc::new(Mutex::new(Some(first_started_tx)));
        let second_processed_tx = Arc::new(Mutex::new(Some(second_processed_tx)));
        let processed_clone = Arc::clone(&processed);
        let worker = make_keyed_coalescing_worker(
            |_current: String, next: String| next,
            move |key: String, value: String| {
                let processed = Arc::clone(&processed_clone);
                let first_started_tx = Arc::clone(&first_started_tx);
                let second_processed_tx = Arc::clone(&second_processed_tx);
                let mut release_failure_rx = release_failure_rx.clone();
                Box::pin(async move {
                    processed.lock().unwrap().push(format!("{key}:{value}"));
                    if value == "first" {
                        if let Some(sender) = first_started_tx.lock().unwrap().take() {
                            let _ = sender.send(true);
                        }
                        wait_gate(&mut release_failure_rx).await;
                        return Err("boom".to_string());
                    }
                    if value == "second" {
                        if let Some(sender) = second_processed_tx.lock().unwrap().take() {
                            let _ = sender.send(true);
                        }
                    }
                    Ok::<(), String>(())
                })
            },
        );
        worker.enqueue("terminal-1".to_string(), "first".to_string());
        wait_gate(&mut first_started_rx).await;
        worker.enqueue("terminal-2".to_string(), "quiet".to_string());
        worker.enqueue("terminal-1".to_string(), "second".to_string());
        let _ = release_failure_tx.send(true);
        wait_gate(&mut second_processed_rx).await;
        worker.drain_key("terminal-1".to_string()).await;
        assert_eq!(
            processed_strings(&processed),
            vec!["terminal-1:first", "terminal-2:quiet", "terminal-1:second"]
        );
    }

    #[tokio::test]
    async fn keeps_processing_and_releases_the_key_when_a_processor_throws_before_returning_an_effect()
     {
        let processed = Arc::new(Mutex::new(Vec::new()));
        let processed_clone = Arc::clone(&processed);
        let worker = make_keyed_coalescing_worker(
            |_current: String, next: String| next,
            move |key: String, value: String| {
                if value == "broken" {
                    panic!("processor construction failed");
                }
                let processed = Arc::clone(&processed_clone);
                Box::pin(async move {
                    processed.lock().unwrap().push(format!("{key}:{value}"));
                    Ok::<(), ()>(())
                })
            },
        );
        worker.enqueue("first".to_string(), "broken".to_string());
        worker.enqueue("second".to_string(), "healthy".to_string());
        worker.drain_key("first".to_string()).await;
        worker.drain_key("second".to_string()).await;
        worker.enqueue("first".to_string(), "recovered".to_string());
        worker.drain_key("first".to_string()).await;
        assert_eq!(
            processed_strings(&processed),
            vec!["second:healthy", "first:recovered"]
        );
    }
}
