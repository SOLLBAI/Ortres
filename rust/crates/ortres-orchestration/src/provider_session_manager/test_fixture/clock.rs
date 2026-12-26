//! `TestClock`, and the `Deferred` and `Queue` of the cases.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::sync::{Notify, oneshot, watch};

use super::super::ProviderSessionClock;

/// How long a case waits in real time before it fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(20);

/// Lets every task run until it waits for the clock, a latch or a queue. Nothing in the fixture
/// needs another thread, so a fixed number of turns is enough.
pub(in super::super) async fn settle() {
    for _ in 0..300 {
        tokio::task::yield_now().await;
    }
}

#[derive(Default)]
struct ClockState {
    now: i64,
    sleepers: Vec<(i64, oneshot::Sender<()>)>,
}

/// Starts at the epoch and moves only when the test says so.
#[derive(Default)]
pub(in super::super) struct TestClock(Mutex<ClockState>);

impl TestClock {
    pub(in super::super) fn now(&self) -> i64 {
        self.0.lock().unwrap().now
    }

    /// `TestClock.adjust`: wakes the sleepers in the order of their deadlines, and lets each finish
    /// what it does before the next.
    pub(in super::super) async fn adjust(&self, duration_ms: i64) {
        settle().await;
        let target = self.now() + duration_ms;
        while let Some(sleeper) = self.next_sleeper(target) {
            let _ = sleeper.send(());
            settle().await;
        }
        self.0.lock().unwrap().now = target;
        settle().await;
    }

    fn next_sleeper(&self, target: i64) -> Option<oneshot::Sender<()>> {
        let mut state = self.0.lock().unwrap();
        state.sleepers.retain(|(_, sleeper)| !sleeper.is_closed());
        let due = state.sleepers.iter().enumerate();
        let (index, deadline) = (due.map(|(index, (deadline, _))| (index, *deadline)))
            .min_by_key(|(_, deadline)| *deadline)?;
        if deadline > target {
            return None;
        }
        state.now = state.now.max(deadline);
        Some(state.sleepers.remove(index).1)
    }
}

impl ProviderSessionClock for TestClock {
    fn now(&self) -> i64 {
        Self::now(self)
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        let (wake, woken) = oneshot::channel();
        let mut state = self.0.lock().unwrap();
        let deadline = state.now + i64::try_from(duration.as_millis()).unwrap();
        state.sleepers.push((deadline, wake));
        Box::pin(async move {
            let _ = woken.await;
        })
    }
}

/// A `Deferred<void>`.
#[derive(Debug, Clone)]
pub(in super::super) struct Latch(Arc<watch::Sender<bool>>);

impl Default for Latch {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(false)))
    }
}

impl Latch {
    pub(in super::super) fn open(&self) {
        self.0.send_replace(true);
    }

    pub(in super::super) fn is_open(&self) -> bool {
        *self.0.borrow()
    }

    pub(in super::super) fn wait(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut opened = self.0.subscribe();
        async move {
            let opened = tokio::time::timeout(PATIENCE, opened.wait_for(|open| *open)).await;
            drop(opened.expect("nothing opened the latch").unwrap());
        }
    }
}

/// `{ armed, paused }`: stops the first call for good once it is armed.
#[derive(Debug, Default)]
pub(in super::super) struct Pause {
    armed: AtomicBool,
    pub(in super::super) paused: Latch,
}

impl Pause {
    pub(in super::super) fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    pub(in super::super) async fn hold_if_armed(&self) {
        if self.armed.swap(false, Ordering::SeqCst) {
            self.paused.open();
            std::future::pending::<()>().await;
        }
    }
}

/// An unbounded `Queue` with one consumer at a time.
#[derive(Debug)]
pub(in super::super) struct Queue<T>(Arc<(Mutex<VecDeque<T>>, Notify)>);

impl<T> Clone for Queue<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Default for Queue<T> {
    fn default() -> Self {
        Self(Arc::new((Mutex::default(), Notify::new())))
    }
}

impl<T> Queue<T> {
    pub(in super::super) fn offer(&self, item: T) {
        self.0.0.lock().unwrap().push_back(item);
        self.0.1.notify_one();
    }

    pub(in super::super) fn poll(&self) -> Option<T> {
        self.0.0.lock().unwrap().pop_front()
    }

    /// Waits as long as it takes, unlike [`Self::take`].
    pub(super) async fn next(&self) -> T {
        loop {
            if let Some(item) = self.poll() {
                return item;
            }
            self.0.1.notified().await;
        }
    }

    pub(in super::super) async fn take(&self) -> T {
        let taken = tokio::time::timeout(PATIENCE, self.next()).await;
        taken.expect("nothing was offered to the queue")
    }

    pub(in super::super) fn take_all(&self) -> Vec<T> {
        self.0.0.lock().unwrap().drain(..).collect()
    }
}
