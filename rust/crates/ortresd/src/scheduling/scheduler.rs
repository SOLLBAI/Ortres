#![allow(dead_code)]
//! Ported from `apps/server/src/scheduling/Scheduler.ts`.

use std::collections::BTreeMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::FutureExt;
use tokio::sync::Semaphore;
use tokio::task::AbortHandle;

use crate::server_activation::{ServerActivation, fork_parked_fiber};

const TICK_INTERVAL: Duration = Duration::from_secs(5);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

struct Sources {
    next_id: u64,
    by_id: BTreeMap<u64, Arc<Source>>,
}

struct Source {
    run_due_work: Box<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>,
    permit: Arc<Semaphore>,
    in_flight: Mutex<Option<AbortHandle>>,
    parked: Mutex<Option<AbortHandle>>,
}

struct Inner {
    sources: Arc<Mutex<Sources>>,
    activation: ServerActivation,
    ticker: AbortHandle,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.ticker.abort();
    }
}

/// `Scheduler`: periodic per-source due-work runner.
#[derive(Clone)]
pub struct Scheduler {
    inner: Arc<Inner>,
}

struct SchedulerRegistration {
    scheduler: Scheduler,
    id: u64,
    source: Arc<Source>,
}

impl Drop for SchedulerRegistration {
    fn drop(&mut self) {
        lock(&self.scheduler.inner.sources).by_id.remove(&self.id);
        if let Some(handle) = lock(&self.source.parked).take() {
            handle.abort();
        }
        if let Some(handle) = lock(&self.source.in_flight).take() {
            handle.abort();
        }
    }
}

fn invoke_source(source: &Arc<Source>) {
    let Ok(permit) = Arc::clone(&source.permit).try_acquire_owned() else {
        return;
    };
    let future = (source.run_due_work)();
    let handle = tokio::spawn(async move {
        let _permit = permit;
        future.await;
    });
    *lock(&source.in_flight) = Some(handle.abort_handle());
}

fn tick(sources: &Arc<Mutex<Sources>>) {
    let current: Vec<Arc<Source>> = {
        let state = lock(sources);
        state.by_id.values().cloned().collect()
    };
    for source in current {
        invoke_source(&source);
    }
}

/// `make`: a scheduler that ticks every 5 seconds after `activation` (if any).
pub async fn make(activation: ServerActivation) -> Scheduler {
    let sources = Arc::new(Mutex::new(Sources {
        next_id: 0,
        by_id: BTreeMap::new(),
    }));
    let ticker_sources = Arc::clone(&sources);
    let ticker = fork_parked_fiber::<(), ()>(activation.clone(), async move {
        loop {
            tokio::time::sleep(TICK_INTERVAL).await;
            tick(&ticker_sources);
        }
    })
    .await
    .abort_handle();
    Scheduler {
        inner: Arc::new(Inner {
            sources,
            activation,
            ticker,
        }),
    }
}

/// `layer`: the service construction, without Effect's Layer wrapper.
pub async fn layer(activation: ServerActivation) -> Scheduler {
    make(activation).await
}

impl Scheduler {
    /// `register`: runs `run_due_work` immediately and every tick while the returned scope guard
    /// is held. Dropping the guard unregisters the source and interrupts its in-flight work.
    pub async fn register<E, F, Fut>(&self, name: &str, run_due_work: F) -> impl Drop + 'static
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
    {
        let name = name.to_string();
        let run_due_work = Arc::new(run_due_work);
        let run: Box<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync> =
            Box::new(move || {
                let run_due_work = Arc::clone(&run_due_work);
                let name = name.clone();
                Box::pin(async move {
                    let outcome = AssertUnwindSafe(async { run_due_work().await })
                        .catch_unwind()
                        .await;
                    if !matches!(outcome, Ok(Ok(()))) {
                        eprintln!("Scheduler source failed: {name}");
                    }
                })
            });
        let (id, source) = {
            let mut state = lock(&self.inner.sources);
            let id = state.next_id;
            state.next_id += 1;
            let source = Arc::new(Source {
                run_due_work: run,
                permit: Arc::new(Semaphore::new(1)),
                in_flight: Mutex::new(None),
                parked: Mutex::new(None),
            });
            state.by_id.insert(id, Arc::clone(&source));
            (id, source)
        };
        let source_for_initial = Arc::clone(&source);
        let parked = fork_parked_fiber::<(), ()>(self.inner.activation.clone(), async move {
            invoke_source(&source_for_initial);
            Ok::<(), ()>(())
        })
        .await;
        *lock(&source.parked) = Some(parked.abort_handle());
        SchedulerRegistration {
            scheduler: self.clone(),
            id,
            source,
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::{Notify, mpsc, watch};

    use super::*;

    struct NotifyOnDrop(Arc<Notify>);

    impl Drop for NotifyOnDrop {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }

    fn fixture_failure() -> Result<(), &'static str> {
        Err("fixture failure")
    }

    // TS: keeps other sources running after a source defects
    #[tokio::test]
    async fn keeps_other_sources_running_after_a_source_defects() {
        let scheduler = layer(None).await;
        let (receipts_tx, mut receipts_rx) = mpsc::unbounded_channel::<String>();

        let broken_tx = receipts_tx.clone();
        let _broken = scheduler
            .register("broken", move || {
                let tx = broken_tx.clone();
                async move {
                    let _ = tx.send("broken".to_string());
                    fixture_failure().expect("fixture failure");
                    Ok::<(), ()>(())
                }
            })
            .await;

        let healthy_tx = receipts_tx.clone();
        let _healthy = scheduler
            .register("healthy", move || {
                let tx = healthy_tx.clone();
                async move {
                    let _ = tx.send("healthy".to_string());
                    Ok::<(), ()>(())
                }
            })
            .await;

        for tick_index in 0..3 {
            let timeout = if tick_index == 0 {
                Duration::from_secs(2)
            } else {
                Duration::from_secs(7)
            };
            let mut receipts = Vec::new();
            for _ in 0..2 {
                let receipt = tokio::time::timeout(timeout, receipts_rx.recv())
                    .await
                    .expect("receipt")
                    .expect("receipt value");
                receipts.push(receipt);
            }
            receipts.sort();
            assert_eq!(receipts, vec!["broken".to_string(), "healthy".to_string()]);
        }
    }

    // TS: does not overlap slow work or hold up another source
    #[tokio::test]
    async fn does_not_overlap_slow_work_or_hold_up_another_source() {
        let scheduler = layer(None).await;
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let runs = Arc::new(AtomicUsize::new(0));
        let (receipts_tx, mut receipts_rx) = mpsc::unbounded_channel::<()>();

        let slow_started = Arc::clone(&started);
        let slow_release = Arc::clone(&release);
        let slow_runs = Arc::clone(&runs);
        let _slow = scheduler
            .register("slow", move || {
                let started = Arc::clone(&slow_started);
                let release = Arc::clone(&slow_release);
                let runs = Arc::clone(&slow_runs);
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    started.notify_one();
                    release.notified().await;
                    Ok::<(), ()>(())
                }
            })
            .await;

        let healthy_tx = receipts_tx.clone();
        let _healthy = scheduler
            .register("healthy", move || {
                let tx = healthy_tx.clone();
                async move {
                    let _ = tx.send(());
                    Ok::<(), ()>(())
                }
            })
            .await;

        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .expect("slow started");
        tokio::time::timeout(Duration::from_secs(2), receipts_rx.recv())
            .await
            .expect("healthy initial receipt")
            .expect("receipt value");

        for _ in 0..2 {
            tokio::time::timeout(Duration::from_secs(7), receipts_rx.recv())
                .await
                .expect("healthy tick receipt")
                .expect("receipt value");
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        release.notify_one();
        tokio::time::timeout(Duration::from_secs(7), receipts_rx.recv())
            .await
            .expect("healthy receipt after release")
            .expect("receipt value");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while runs.load(Ordering::SeqCst) < 2 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    // TS: unregisters closed sources and interrupts their in-flight work
    #[tokio::test]
    async fn unregisters_closed_sources_and_interrupts_their_in_flight_work() {
        let scheduler = layer(None).await;
        let started = Arc::new(Notify::new());
        let stopped = Arc::new(Notify::new());
        let runs = Arc::new(AtomicUsize::new(0));

        let scoped_started = Arc::clone(&started);
        let scoped_stopped = Arc::clone(&stopped);
        let scoped_runs = Arc::clone(&runs);
        let registration = scheduler
            .register("scoped", move || {
                let started = Arc::clone(&scoped_started);
                let stopped = Arc::clone(&scoped_stopped);
                let runs = Arc::clone(&scoped_runs);
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    started.notify_one();
                    let _stopped = NotifyOnDrop(stopped);
                    std::future::pending::<()>().await;
                    Ok::<(), ()>(())
                }
            })
            .await;

        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .expect("scoped source started");
        drop(registration);
        tokio::time::timeout(Duration::from_secs(2), stopped.notified())
            .await
            .expect("scoped source stopped");

        let (receipts_tx, mut receipts_rx) = mpsc::unbounded_channel::<()>();
        let _remaining = scheduler
            .register("remaining", move || {
                let tx = receipts_tx.clone();
                async move {
                    let _ = tx.send(());
                    Ok::<(), ()>(())
                }
            })
            .await;
        tokio::time::timeout(Duration::from_secs(2), receipts_rx.recv())
            .await
            .expect("remaining initial receipt")
            .expect("receipt value");
        tokio::time::timeout(Duration::from_secs(7), receipts_rx.recv())
            .await
            .expect("remaining tick receipt")
            .expect("receipt value");
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    // TS: holds due work and the clock until startup recovery activates the server
    #[tokio::test]
    async fn holds_due_work_and_the_clock_until_startup_recovery_activates_the_server() {
        let (activation_tx, activation_rx) = watch::channel(false);
        let hook: ServerActivation = Some(Arc::new(move || {
            let mut activation_rx = activation_rx.clone();
            Box::pin(async move {
                let _ = activation_rx.wait_for(|activated| *activated).await;
            })
        }));
        let scheduler = layer(hook).await;
        let runs = Arc::new(AtomicUsize::new(0));
        let ran = Arc::new(Notify::new());

        let due_runs = Arc::clone(&runs);
        let due_ran = Arc::clone(&ran);
        let _due = scheduler
            .register("due", move || {
                let runs = Arc::clone(&due_runs);
                let ran = Arc::clone(&due_ran);
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    ran.notify_one();
                    Ok::<(), ()>(())
                }
            })
            .await;

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        activation_tx.send(true).expect("activate server");
        tokio::time::timeout(Duration::from_secs(2), ran.notified())
            .await
            .expect("due source ran");
        assert!(runs.load(Ordering::SeqCst) >= 1);
    }
}
