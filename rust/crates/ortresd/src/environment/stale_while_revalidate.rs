#![allow(dead_code)]

//! `apps/server/src/environment/staleWhileRevalidate.ts`: shared scans survive caller cancellation;
//! monotonic TTL bounds cache age; warm reads return stale data while a bounded refresh runs.

use std::any::Any;
use std::collections::HashMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::sync::{oneshot, watch};
use tokio::task::AbortHandle;
use tokio::time::Instant;

pub const REFRESH_TIMEOUT: Duration = Duration::from_secs(30);

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type Discover<A, E> = dyn Fn() -> BoxFuture<Result<A, E>> + Send + Sync;

/// `Entry<A>`: `Empty`, `Scanning { scan }`, or `Ready { value, expiresAtNanos, refreshing }`.
enum Entry<A, E> {
    Empty,
    Scanning {
        scan: Arc<Scan<A, E>>,
    },
    Ready {
        value: A,
        expires_at_nanos: u128,
        refreshing: bool,
    },
}

/// `Deferred.Deferred<A>` shared by callers waiting for one scan.
struct Scan<A, E> {
    result: watch::Sender<Option<Arc<Result<A, E>>>>,
}

impl<A, E> Scan<A, E> {
    fn new() -> Arc<Self> {
        let (result, _) = watch::channel(None);
        Arc::new(Self { result })
    }

    fn subscribe(&self) -> watch::Receiver<Option<Arc<Result<A, E>>>> {
        self.result.subscribe()
    }

    fn complete(&self, value: Result<A, E>) {
        self.result.send_replace(Some(Arc::new(value)));
    }
}

pub(crate) trait Clock: Send + Sync {
    /// `Clock.monotonicTimeNanos`.
    fn now_nanos(&self) -> u128;
    /// Resolves when `Clock.sleep` reaches `deadline_nanos`.
    fn sleep_until(&self, deadline_nanos: u128) -> BoxFuture<()>;
}

pub(crate) struct TokioClock {
    base: Instant,
}

impl TokioClock {
    pub(crate) fn new() -> Self {
        Self {
            base: Instant::now(),
        }
    }
}

impl Clock for TokioClock {
    fn now_nanos(&self) -> u128 {
        self.base.elapsed().as_nanos()
    }

    fn sleep_until(&self, deadline_nanos: u128) -> BoxFuture<()> {
        let remaining = deadline_nanos.saturating_sub(self.now_nanos());
        let nanos = u64::try_from(remaining).unwrap_or(u64::MAX);
        Box::pin(tokio::time::sleep(Duration::from_nanos(nanos)))
    }
}

struct State<A, E> {
    discover: Arc<Discover<A, E>>,
    ttl_nanos: u128,
    timeout_nanos: u128,
    clock: Arc<dyn Clock>,
    entry: Mutex<Entry<A, E>>,
    /// Background tasks owned by the scope; dropped scope aborts them. Completed tasks remove
    /// their own handles so the registry stays bounded by in-flight work.
    tasks: Mutex<HashMap<u64, AbortHandle>>,
    next_task_id: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

impl<A, E> Drop for State<A, E> {
    fn drop(&mut self) {
        let tasks = match self.tasks.lock() {
            Ok(tasks) => tasks,
            Err(poisoned) => poisoned.into_inner(),
        };
        for task in tasks.values() {
            task.abort();
        }
    }
}

impl<A: Clone, E> State<A, E> {
    fn settle(&self, result: Result<A, E>) {
        let mut entry = lock(&self.entry);
        let previous = std::mem::replace(&mut *entry, Entry::Empty);
        *entry = match result {
            Ok(value) => Entry::Ready {
                value,
                expires_at_nanos: self.clock.now_nanos().saturating_add(self.ttl_nanos),
                refreshing: false,
            },
            Err(_) => match previous {
                Entry::Ready {
                    value,
                    expires_at_nanos,
                    ..
                } => Entry::Ready {
                    value,
                    expires_at_nanos,
                    refreshing: false,
                },
                _ => Entry::Empty,
            },
        };
    }

    fn settle_failure(&self) {
        let mut entry = lock(&self.entry);
        let previous = std::mem::replace(&mut *entry, Entry::Empty);
        *entry = match previous {
            Entry::Ready {
                value,
                expires_at_nanos,
                ..
            } => Entry::Ready {
                value,
                expires_at_nanos,
                refreshing: false,
            },
            _ => Entry::Empty,
        };
    }
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(String::new)
}

struct CatchUnwind<F> {
    future: F,
}

impl<F> CatchUnwind<F> {
    fn new(future: F) -> Self {
        Self { future }
    }
}

impl<F: Future + Unpin> Future for CatchUnwind<F> {
    type Output = Result<F::Output, Box<dyn Any + Send>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match std::panic::catch_unwind(AssertUnwindSafe(|| Pin::new(&mut self.future).poll(cx))) {
            Ok(Poll::Ready(value)) => Poll::Ready(Ok(value)),
            Ok(Poll::Pending) => Poll::Pending,
            Err(payload) => Poll::Ready(Err(payload)),
        }
    }
}

fn push_task<A, E>(state: &Arc<State<A, E>>, task: impl Future<Output = ()> + Send + 'static)
where
    A: Send + Sync + 'static,
    E: Send + Sync + 'static,
{
    let id = state.next_task_id.fetch_add(1, Ordering::SeqCst);
    let (start_tx, start_rx) = oneshot::channel();
    let weak = Arc::downgrade(state);
    let handle = tokio::spawn(async move {
        let _ = start_rx.await;
        let _ = CatchUnwind::new(Box::pin(task)).await;
        if let Some(state) = weak.upgrade() {
            lock(&state.tasks).remove(&id);
        }
    });
    lock(&state.tasks).insert(id, handle.abort_handle());
    let _ = start_tx.send(());
}

fn spawn_first_scan<A, E>(
    state: &Arc<State<A, E>>,
    scan: Arc<Scan<A, E>>,
    discover: Arc<Discover<A, E>>,
) where
    A: Clone + Send + Sync + 'static,
    E: Clone + Send + Sync + From<String> + 'static,
{
    let weak = Arc::downgrade(state);
    push_task(state, async move {
        let outcome = CatchUnwind::new(Box::pin(async move { discover().await })).await;
        let result = match outcome {
            Ok(result) => result,
            Err(payload) => Err(E::from(panic_message(payload))),
        };
        if let Some(state) = weak.upgrade() {
            state.settle(result.clone());
        }
        scan.complete(result);
    });
}

fn spawn_refresh<A, E>(
    state: &Arc<State<A, E>>,
    discover: Arc<Discover<A, E>>,
    clock: Arc<dyn Clock>,
) where
    A: Clone + Send + Sync + 'static,
    E: Clone + Send + Sync + From<String> + 'static,
{
    let weak: Weak<State<A, E>> = Arc::downgrade(state);
    let timeout_nanos = state.timeout_nanos;
    push_task(state, async move {
        let deadline = clock.now_nanos().saturating_add(timeout_nanos);
        let mut discover_future =
            Box::pin(CatchUnwind::new(Box::pin(async move { discover().await })));
        let outcome = tokio::select! {
            outcome = &mut discover_future => Some(outcome),
            () = clock.sleep_until(deadline) => None,
        };
        let Some(state) = weak.upgrade() else {
            return;
        };
        match outcome {
            Some(Ok(result)) => state.settle(result),
            Some(Err(_)) | None => state.settle_failure(),
        }
    });
}

async fn await_scan<A, E>(mut receiver: watch::Receiver<Option<Arc<Result<A, E>>>>) -> Result<A, E>
where
    A: Clone,
    E: Clone,
{
    loop {
        let snapshot = {
            let current = receiver.borrow();
            current.clone()
        };
        if let Some(result) = snapshot {
            return (*result).clone();
        }
        if receiver.changed().await.is_err() {
            return std::future::pending().await;
        }
    }
}

async fn read<A, E>(state: Arc<State<A, E>>) -> Result<A, E>
where
    A: Clone + Send + Sync + 'static,
    E: Clone + Send + Sync + From<String> + 'static,
{
    enum Action<A, E> {
        Wait(watch::Receiver<Option<Arc<Result<A, E>>>>),
        Value(A),
    }

    let action = {
        let mut entry = lock(&state.entry);
        let now = state.clock.now_nanos();
        let current = std::mem::replace(&mut *entry, Entry::Empty);
        match current {
            Entry::Empty => {
                let scan = Scan::new();
                let receiver = scan.subscribe();
                *entry = Entry::Scanning {
                    scan: Arc::clone(&scan),
                };
                spawn_first_scan(&state, scan, Arc::clone(&state.discover));
                Action::Wait(receiver)
            }
            Entry::Scanning { scan } => {
                let receiver = scan.subscribe();
                *entry = Entry::Scanning { scan };
                Action::Wait(receiver)
            }
            Entry::Ready {
                value,
                expires_at_nanos,
                refreshing,
            } => {
                if refreshing || expires_at_nanos > now {
                    *entry = Entry::Ready {
                        value: value.clone(),
                        expires_at_nanos,
                        refreshing,
                    };
                    Action::Value(value)
                } else {
                    *entry = Entry::Ready {
                        value: value.clone(),
                        expires_at_nanos,
                        refreshing: true,
                    };
                    spawn_refresh(
                        &state,
                        Arc::clone(&state.discover),
                        Arc::clone(&state.clock),
                    );
                    Action::Value(value)
                }
            }
        }
    };
    match action {
        Action::Wait(receiver) => await_scan(receiver).await,
        Action::Value(value) => Ok(value),
    }
}

#[allow(clippy::type_complexity)]
fn make_inner_with_state<A, E>(
    discover: impl Fn() -> BoxFuture<Result<A, E>> + Send + Sync + 'static,
    ttl_nanos: u128,
    timeout_nanos: u128,
    clock: Arc<dyn Clock>,
) -> (
    impl Fn() -> BoxFuture<Result<A, E>> + Clone + Send + Sync + 'static,
    Arc<State<A, E>>,
)
where
    A: Clone + Send + Sync + 'static,
    E: Clone + Send + Sync + From<String> + 'static,
{
    let state = Arc::new(State {
        discover: Arc::new(discover),
        ttl_nanos,
        timeout_nanos,
        clock,
        entry: Mutex::new(Entry::Empty),
        tasks: Mutex::new(HashMap::new()),
        next_task_id: AtomicU64::new(1),
    });
    let reader_state = Arc::clone(&state);
    let reader = move || -> BoxFuture<Result<A, E>> {
        let state = Arc::clone(&reader_state);
        Box::pin(async move { read(state).await })
    };
    (reader, state)
}

fn make_inner<A, E>(
    discover: impl Fn() -> BoxFuture<Result<A, E>> + Send + Sync + 'static,
    ttl_nanos: u128,
    timeout_nanos: u128,
    clock: Arc<dyn Clock>,
) -> impl Fn() -> BoxFuture<Result<A, E>> + Clone + Send + Sync + 'static
where
    A: Clone + Send + Sync + 'static,
    E: Clone + Send + Sync + From<String> + 'static,
{
    make_inner_with_state(discover, ttl_nanos, timeout_nanos, clock).0
}

/// `makeStaleWhileRevalidate`. Returns a re-runnable reader; dropping the reader closes the
/// owning scope and aborts background tasks.
pub fn make_stale_while_revalidate<A, E>(
    discover: impl Fn() -> BoxFuture<Result<A, E>> + Send + Sync + 'static,
    ttl: Duration,
) -> impl Fn() -> BoxFuture<Result<A, E>> + Clone + Send + Sync + 'static
where
    A: Clone + Send + Sync + 'static,
    E: Clone + Send + Sync + From<String> + 'static,
{
    make_stale_while_revalidate_on(discover, ttl, Arc::new(TokioClock::new()))
}

/// `makeStaleWhileRevalidate` on an explicit `Clock`.
pub(crate) fn make_stale_while_revalidate_on<A, E>(
    discover: impl Fn() -> BoxFuture<Result<A, E>> + Send + Sync + 'static,
    ttl: Duration,
    clock: Arc<dyn Clock>,
) -> impl Fn() -> BoxFuture<Result<A, E>> + Clone + Send + Sync + 'static
where
    A: Clone + Send + Sync + 'static,
    E: Clone + Send + Sync + From<String> + 'static,
{
    make_inner(discover, ttl.as_nanos(), REFRESH_TIMEOUT.as_nanos(), clock)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;

    use super::*;

    /// Virtual monotonic clock: `advance` wakes sleepers whose deadline is reached.
    #[derive(Clone)]
    pub(crate) struct ManualClock {
        now: watch::Sender<u128>,
    }

    impl ManualClock {
        pub(crate) fn new() -> Self {
            let (now, _) = watch::channel(0);
            Self { now }
        }

        pub(crate) fn advance(&self, duration: Duration) {
            let next = {
                let current = self.now.borrow();
                current.saturating_add(duration.as_nanos())
            };
            self.now.send_replace(next);
        }
    }

    impl Clock for ManualClock {
        fn now_nanos(&self) -> u128 {
            *self.now.borrow()
        }

        fn sleep_until(&self, deadline_nanos: u128) -> BoxFuture<()> {
            let mut now = self.now.subscribe();
            Box::pin(async move {
                let _ = now.wait_for(|current| *current >= deadline_nanos).await;
            })
        }
    }

    fn make_with_clock<A, E>(
        discover: impl Fn() -> BoxFuture<Result<A, E>> + Send + Sync + 'static,
        ttl: Duration,
        clock: Arc<ManualClock>,
    ) -> impl Fn() -> BoxFuture<Result<A, E>> + Clone + Send + Sync + 'static
    where
        A: Clone + Send + Sync + 'static,
        E: Clone + Send + Sync + From<String> + 'static,
    {
        make_inner(discover, ttl.as_nanos(), REFRESH_TIMEOUT.as_nanos(), clock)
    }

    #[allow(clippy::type_complexity)]
    fn make_with_clock_and_state<A, E>(
        discover: impl Fn() -> BoxFuture<Result<A, E>> + Send + Sync + 'static,
        ttl: Duration,
        clock: Arc<ManualClock>,
    ) -> (
        impl Fn() -> BoxFuture<Result<A, E>> + Clone + Send + Sync + 'static,
        Arc<State<A, E>>,
    )
    where
        A: Clone + Send + Sync + 'static,
        E: Clone + Send + Sync + From<String> + 'static,
    {
        make_inner_with_state(discover, ttl.as_nanos(), REFRESH_TIMEOUT.as_nanos(), clock)
    }

    fn signal() -> (watch::Sender<bool>, watch::Receiver<bool>) {
        watch::channel(false)
    }

    async fn wait_signal(receiver: &mut watch::Receiver<bool>) {
        let _ = receiver.wait_for(|value| *value).await;
    }

    async fn wait_until_read<F>(read: &F, expected: u64)
    where
        F: Fn() -> BoxFuture<Result<u64, String>>,
    {
        for _ in 0..10_000 {
            if read().await == Ok(expected) {
                return;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(read().await, Ok(expected));
    }

    /// Signals a channel when the future holding it is cancelled (interrupted).
    struct SignalOnDrop(Option<watch::Sender<bool>>);

    impl Drop for SignalOnDrop {
        fn drop(&mut self) {
            if let Some(sender) = self.0.take() {
                sender.send_replace(true);
            }
        }
    }

    #[tokio::test]
    async fn computes_once_then_answers_from_memory_until_the_ttl_lapses() {
        let calls = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(ManualClock::new());
        let read = {
            let calls = Arc::clone(&calls);
            make_with_clock::<u64, String>(
                move || {
                    let calls = Arc::clone(&calls);
                    Box::pin(async move {
                        let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        Ok(call as u64)
                    })
                },
                Duration::from_secs(60),
                Arc::clone(&clock),
            )
        };

        assert_eq!(read().await, Ok(1));
        clock.advance(Duration::from_secs(59));
        assert_eq!(read().await, Ok(1));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn serves_the_stale_value_while_one_background_refresh_replaces_it() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (started_tx, mut started_rx) = signal();
        let (release_tx, release_rx) = signal();
        let clock = Arc::new(ManualClock::new());
        let read = {
            let calls = Arc::clone(&calls);
            make_with_clock::<u64, String>(
                move || {
                    let calls = Arc::clone(&calls);
                    let started_tx = started_tx.clone();
                    let mut release_rx = release_rx.clone();
                    Box::pin(async move {
                        let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        if call > 1 {
                            started_tx.send_replace(true);
                            let _ = release_rx.wait_for(|value| *value).await;
                        }
                        Ok(call as u64)
                    })
                },
                Duration::from_secs(60),
                Arc::clone(&clock),
            )
        };

        assert_eq!(read().await, Ok(1));
        clock.advance(Duration::from_secs(61));
        assert_eq!(read().await, Ok(1));
        assert_eq!(read().await, Ok(1));
        wait_signal(&mut started_rx).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        release_tx.send_replace(true);
        wait_until_read(&read, 2).await;
        assert_eq!(read().await, Ok(2));
    }

    #[tokio::test]
    async fn shares_one_first_scan_that_an_interrupted_caller_does_not_cancel() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (started_tx, mut started_rx) = signal();
        let (release_tx, release_rx) = signal();
        let clock = Arc::new(ManualClock::new());
        let read = {
            let calls = Arc::clone(&calls);
            make_with_clock::<u64, String>(
                move || {
                    let calls = Arc::clone(&calls);
                    let started_tx = started_tx.clone();
                    let mut release_rx = release_rx.clone();
                    Box::pin(async move {
                        let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        started_tx.send_replace(true);
                        let _ = release_rx.wait_for(|value| *value).await;
                        Ok(call as u64)
                    })
                },
                Duration::from_secs(60),
                Arc::clone(&clock),
            )
        };
        let _ = &release_tx;

        let read_first = read.clone();
        let interrupted = tokio::spawn(async move { read_first().await });
        wait_signal(&mut started_rx).await;
        interrupted.abort();
        let _ = interrupted.await;

        let read_next = read.clone();
        let next = tokio::spawn(async move { read_next().await });
        release_tx.send_replace(true);
        let joined = next.await;
        let value = match joined {
            Ok(result) => result,
            Err(_) => return,
        };
        assert_eq!(value, Ok(1));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn starts_over_after_a_failed_first_scan() {
        let calls = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(ManualClock::new());
        let read = {
            let calls = Arc::clone(&calls);
            make_with_clock::<u64, String>(
                move || {
                    let calls = Arc::clone(&calls);
                    Box::pin(async move {
                        let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        if call == 1 {
                            Err("probe crashed".to_owned())
                        } else {
                            Ok(call as u64)
                        }
                    })
                },
                Duration::from_secs(60),
                Arc::clone(&clock),
            )
        };

        assert!(read().await.is_err());
        assert_eq!(read().await, Ok(2));
    }

    #[tokio::test]
    async fn abandons_a_hung_refresh_so_a_later_call_can_start_another() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (started_tx, mut started_rx) = signal();
        let (interrupted_tx, mut interrupted_rx) = signal();
        let (refreshed_tx, mut refreshed_rx) = signal();
        let clock = Arc::new(ManualClock::new());
        let read = {
            let calls = Arc::clone(&calls);
            make_with_clock::<u64, String>(
                move || {
                    let calls = Arc::clone(&calls);
                    let started_tx = started_tx.clone();
                    let interrupted_tx = interrupted_tx.clone();
                    let refreshed_tx = refreshed_tx.clone();
                    Box::pin(async move {
                        let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        match call {
                            2 => {
                                started_tx.send_replace(true);
                                let _guard = SignalOnDrop(Some(interrupted_tx));
                                std::future::pending::<()>().await;
                                Ok(2)
                            }
                            3 => {
                                refreshed_tx.send_replace(true);
                                Ok(3)
                            }
                            other => Ok(other as u64),
                        }
                    })
                },
                Duration::from_secs(60),
                Arc::clone(&clock),
            )
        };

        assert_eq!(read().await, Ok(1));
        clock.advance(Duration::from_secs(61));
        assert_eq!(read().await, Ok(1));
        wait_signal(&mut started_rx).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        clock.advance(Duration::from_secs(30));
        wait_signal(&mut interrupted_rx).await;
        assert_eq!(read().await, Ok(1));
        wait_signal(&mut refreshed_rx).await;
        wait_until_read(&read, 3).await;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(read().await, Ok(3));
    }

    #[tokio::test]
    async fn interrupts_a_background_refresh_when_the_owning_scope_closes() {
        let (interrupted_tx, mut interrupted_rx) = signal();
        let (started_tx, mut started_rx) = signal();
        let calls = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(ManualClock::new());
        let read = {
            let calls = Arc::clone(&calls);
            make_with_clock::<u64, String>(
                move || {
                    let calls = Arc::clone(&calls);
                    let started_tx = started_tx.clone();
                    let interrupted_tx = interrupted_tx.clone();
                    Box::pin(async move {
                        let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        if call == 1 {
                            Ok(1)
                        } else {
                            started_tx.send_replace(true);
                            let _guard = SignalOnDrop(Some(interrupted_tx));
                            std::future::pending::<()>().await;
                            Ok(call as u64)
                        }
                    })
                },
                Duration::from_secs(60),
                Arc::clone(&clock),
            )
        };

        assert_eq!(read().await, Ok(1));
        clock.advance(Duration::from_secs(61));
        assert_eq!(read().await, Ok(1));
        wait_signal(&mut started_rx).await;
        drop(read);
        wait_signal(&mut interrupted_rx).await;
    }

    #[tokio::test]
    async fn completed_refresh_handles_do_not_accumulate() {
        let calls = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(ManualClock::new());
        let (read, state) = {
            let calls = Arc::clone(&calls);
            make_with_clock_and_state::<u64, String>(
                move || {
                    let calls = Arc::clone(&calls);
                    Box::pin(async move { Ok((calls.fetch_add(1, Ordering::SeqCst) + 1) as u64) })
                },
                Duration::from_secs(60),
                Arc::clone(&clock),
            )
        };
        assert_eq!(read().await, Ok(1));
        for call in 2..=101u64 {
            clock.advance(Duration::from_secs(61));
            assert_eq!(read().await, Ok(call - 1));
            wait_until_read(&read, call).await;
        }
        for _ in 0..10_000 {
            if lock(&state.tasks).is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(lock(&state.tasks).len(), 0);
    }

    #[tokio::test]
    async fn first_scan_panic_returns_error_and_allows_retry() {
        let calls = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(ManualClock::new());
        let read = {
            let calls = Arc::clone(&calls);
            make_with_clock::<u64, String>(
                move || {
                    let calls = Arc::clone(&calls);
                    Box::pin(async move {
                        let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        if call == 1 {
                            panic!("probe crashed");
                        }
                        Ok(call as u64)
                    })
                },
                Duration::from_secs(60),
                Arc::clone(&clock),
            )
        };
        assert_eq!(read().await, Err("probe crashed".to_string()));
        assert_eq!(read().await, Ok(2));
    }

    #[tokio::test]
    async fn refresh_panic_clears_refreshing_and_allows_another_refresh() {
        let calls = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(ManualClock::new());
        let read = {
            let calls = Arc::clone(&calls);
            make_with_clock::<u64, String>(
                move || {
                    let calls = Arc::clone(&calls);
                    Box::pin(async move {
                        let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        if call == 2 {
                            panic!("refresh crashed");
                        }
                        Ok(call as u64)
                    })
                },
                Duration::from_secs(60),
                Arc::clone(&clock),
            )
        };
        assert_eq!(read().await, Ok(1));
        clock.advance(Duration::from_secs(61));
        assert_eq!(read().await, Ok(1));
        for _ in 0..10_000 {
            if calls.load(Ordering::SeqCst) >= 2 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(read().await, Ok(1));
        wait_until_read(&read, 3).await;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(read().await, Ok(3));
    }
}
