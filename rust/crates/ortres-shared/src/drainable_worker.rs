#![allow(dead_code)]
//! Port of `packages/shared/src/DrainableWorker.ts`.

use std::future::{Future, poll_fn};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::Poll;

use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinHandle};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

struct Shared {
    outstanding: watch::Sender<usize>,
    closed: AtomicBool,
}

impl Shared {
    fn decrement(&self, count: usize) {
        self.outstanding
            .send_modify(|outstanding| *outstanding = outstanding.saturating_sub(count));
    }
}

/// `DrainableWorker<A>`.
pub struct DrainableWorker<A> {
    shared: Arc<Shared>,
    sender: Mutex<Option<UnboundedSender<A>>>,
    cancel: watch::Sender<bool>,
    task: Mutex<Option<JoinHandle<()>>>,
    abort: Mutex<Option<AbortHandle>>,
}

async fn cancelled(receiver: &mut watch::Receiver<bool>) {
    let _ = receiver.wait_for(|closed| *closed).await;
}

/// Runs what `process` made of one item. Its failure or panic is logged and ends only the item;
/// `Err(None)` is an interruption.
async fn run_item<Fut>(item: std::thread::Result<Fut>)
where
    Fut: Future<Output = Result<(), Option<String>>> + Send,
{
    let panicked = || Err(Some("the item panicked".to_owned()));
    let ended = match item {
        Ok(item) => {
            let mut item = pin!(item);
            poll_fn(|context| {
                let polled = AssertUnwindSafe(|| item.as_mut().poll(context));
                catch_unwind(polled).unwrap_or_else(|_| Poll::Ready(panicked()))
            })
            .await
        }
        Err(_) => panicked(),
    };
    if let Err(Some(cause)) = ended {
        tracing::error!(cause, "DrainableWorker item failed");
    }
}

async fn run<A, F, Fut>(
    process: F,
    shared: Arc<Shared>,
    mut receiver: UnboundedReceiver<A>,
    mut cancel: watch::Receiver<bool>,
) where
    A: Send + 'static,
    F: Fn(A) -> Fut + Send + 'static,
    Fut: Future<Output = Result<(), Option<String>>> + Send + 'static,
{
    loop {
        tokio::select! {
            biased;
            _ = cancelled(&mut cancel) => break,
            item = receiver.recv() => {
                let Some(item) = item else {
                    break;
                };
                let item = catch_unwind(AssertUnwindSafe(|| process(item)));
                let is_cancelled = tokio::select! {
                    biased;
                    _ = cancelled(&mut cancel) => true,
                    () = run_item(item) => false,
                };
                shared.decrement(1);
                if is_cancelled {
                    break;
                }
            }
        }
    }
    // The items that no longer run are counted. Once closed, `recv` also waits for a send that has
    // begun, which `try_recv` takes for an empty queue.
    receiver.close();
    while receiver.recv().await.is_some() {
        shared.decrement(1);
    }
}

/// `makeDrainableWorker`.
pub fn make_drainable_worker<A, F, Fut>(process: F) -> DrainableWorker<A>
where
    A: Send + 'static,
    F: Fn(A) -> Fut + Send + 'static,
    Fut: Future<Output = Result<(), Option<String>>> + Send + 'static,
{
    let (sender, receiver) = mpsc::unbounded_channel();
    let (outstanding, _) = watch::channel(0usize);
    let (cancel, cancel_receiver) = watch::channel(false);
    let shared = Arc::new(Shared {
        outstanding,
        closed: AtomicBool::new(false),
    });
    let task = tokio::spawn(run(process, Arc::clone(&shared), receiver, cancel_receiver));
    let abort = task.abort_handle();
    DrainableWorker {
        shared,
        sender: Mutex::new(Some(sender)),
        cancel,
        task: Mutex::new(Some(task)),
        abort: Mutex::new(Some(abort)),
    }
}

impl<A> DrainableWorker<A> {
    pub fn enqueue(&self, item: A) -> bool {
        if self.shared.closed.load(Ordering::SeqCst) {
            return false;
        }
        let Some(sender) = lock(&self.sender).as_ref().cloned() else {
            return false;
        };
        // Counted before it is sent: the worker can finish an item before `send` returns.
        self.shared
            .outstanding
            .send_modify(|outstanding| *outstanding += 1);
        if sender.send(item).is_err() {
            self.shared.decrement(1);
            return false;
        }
        true
    }

    pub async fn drain(&self) {
        let mut outstanding = self.shared.outstanding.subscribe();
        let _ = outstanding.wait_for(|count| *count == 0).await;
    }

    async fn close(&self) {
        if self.shared.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.cancel.send(true);
        let sender = lock(&self.sender).take();
        drop(sender);
        let task = lock(&self.task).take();
        if let Some(task) = task {
            let _ = task.await;
        }
        if let Some(abort) = lock(&self.abort).take() {
            abort.abort();
        }
    }
}

impl<A> Drop for DrainableWorker<A> {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        let _ = self.cancel.send(true);
        let sender = lock(&self.sender).take();
        drop(sender);
        if let Some(abort) = lock(&self.abort).take() {
            abort.abort();
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::pin::Pin;
    use std::task::{Context, Wake, Waker};
    use std::time::Duration;

    use tracing::field::{Field, Visit};
    use tracing::span;

    use super::*;

    /// Far more than a drain needs, so that only one that hangs reaches it.
    const HANGS_AFTER: Duration = Duration::from_secs(20);

    /// The `cause` of each error logged on this thread.
    #[derive(Clone, Default)]
    struct Logged(Arc<Mutex<Vec<String>>>);

    impl Visit for Logged {
        fn record_str(&mut self, field: &Field, value: &str) {
            if field.name() == "cause" {
                lock(&self.0).push(value.to_owned());
            }
        }

        fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
    }

    impl tracing::Subscriber for Logged {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }

        fn record(&self, _: &span::Id, _: &span::Record<'_>) {}

        fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            if *event.metadata().level() == tracing::Level::ERROR {
                event.record(&mut self.clone());
            }
        }

        fn enter(&self, _: &span::Id) {}

        fn exit(&self, _: &span::Id) {}
    }

    #[tokio::test]
    async fn logs_a_failed_or_defective_item_and_keeps_processing_later_items() {
        let logged = Logged::default();
        // With one subscriber alive, a log call that another test's thread reaches first is off for
        // good.
        let _second = tracing::Dispatch::new(Logged::default());
        let _logging = tracing::subscriber::set_default(logged.clone());
        let processed = Arc::new(Mutex::new(Vec::<String>::new()));
        let processed_for_worker = Arc::clone(&processed);
        let worker = make_drainable_worker(move |item: String| {
            assert!(item != "throw", "thrown before there is a future");
            let processed = Arc::clone(&processed_for_worker);
            async move {
                match item.as_str() {
                    "fail" => Err(Some("typed failure".to_owned())),
                    "die" => panic!("defect"),
                    "interrupt" => Err(None),
                    _ => {
                        lock(&processed).push(item);
                        Ok(())
                    }
                }
            }
        });
        for item in ["fail", "die", "throw", "interrupt", "ok"] {
            assert!(worker.enqueue(item.to_owned()));
        }
        tokio::time::timeout(HANGS_AFTER, worker.drain())
            .await
            .expect("an item that panics is uncounted");
        assert_eq!(*lock(&processed), ["ok"]);
        let panicked = "the item panicked";
        assert_eq!(*lock(&logged.0), ["typed failure", panicked, panicked]);
        assert!(worker.enqueue("ok".to_owned()));
        worker.drain().await;
        assert_eq!(*lock(&processed), ["ok", "ok"]);
    }

    #[tokio::test]
    async fn stops_quietly_when_its_scope_closes_during_an_item() {
        let logged = Logged::default();
        let _second = tracing::Dispatch::new(Logged::default());
        let _logging = tracing::subscriber::set_default(logged.clone());
        let processed = Arc::new(Mutex::new(Vec::<String>::new()));
        let processed_for_worker = Arc::clone(&processed);
        let started = Arc::new(tokio::sync::Notify::new());
        let started_for_worker = Arc::clone(&started);
        let worker = make_drainable_worker(move |item: String| {
            let processed = Arc::clone(&processed_for_worker);
            let started = Arc::clone(&started_for_worker);
            async move {
                lock(&processed).push(item);
                started.notify_one();
                std::future::pending::<Result<(), Option<String>>>().await
            }
        });
        worker.enqueue("block".to_owned());
        worker.enqueue("later".to_owned());
        started.notified().await;
        worker.close().await;
        assert_eq!(*lock(&processed), vec!["block".to_owned()]);
        assert!(lock(&logged.0).is_empty());
        assert!(!worker.enqueue("after close".to_owned()));
        tokio::time::timeout(Duration::from_millis(100), worker.drain())
            .await
            .expect("drain resolves immediately after close");
        assert_eq!(*lock(&processed), vec!["block".to_owned()]);
    }

    #[tokio::test]
    async fn waits_for_work_enqueued_during_active_processing_before_draining() {
        let processed = Arc::new(Mutex::new(Vec::<String>::new()));
        let processed_for_worker = Arc::clone(&processed);
        let first_started = Arc::new(tokio::sync::Notify::new());
        let release_first = Arc::new(tokio::sync::Notify::new());
        let second_started = Arc::new(tokio::sync::Notify::new());
        let release_second = Arc::new(tokio::sync::Notify::new());
        let (first_started_w, release_first_w, second_started_w, release_second_w) = (
            Arc::clone(&first_started),
            Arc::clone(&release_first),
            Arc::clone(&second_started),
            Arc::clone(&release_second),
        );
        let worker = make_drainable_worker(move |item: String| {
            let processed = Arc::clone(&processed_for_worker);
            let first_started = Arc::clone(&first_started_w);
            let release_first = Arc::clone(&release_first_w);
            let second_started = Arc::clone(&second_started_w);
            let release_second = Arc::clone(&release_second_w);
            async move {
                if item == "first" {
                    first_started.notify_one();
                    release_first.notified().await;
                }
                if item == "second" {
                    second_started.notify_one();
                    release_second.notified().await;
                }
                lock(&processed).push(item);
                Ok(())
            }
        });
        worker.enqueue("first".to_owned());
        first_started.notified().await;
        let drain_worker = &worker;
        let drained = async move {
            drain_worker.drain().await;
        };
        tokio::pin!(drained);
        worker.enqueue("second".to_owned());
        release_first.notify_one();
        second_started.notified().await;
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut drained)
                .await
                .is_err(),
            "drain must wait while work remains"
        );
        release_second.notify_one();
        drained.await;
        assert_eq!(
            *lock(&processed),
            vec!["first".to_owned(), "second".to_owned()]
        );
    }

    /// Runs a worker inside the call that wakes it, like a thread that is quicker than `enqueue`.
    struct RunsAtOnce(Mutex<Option<Pin<Box<dyn Future<Output = ()> + Send>>>>);

    impl Wake for RunsAtOnce {
        fn wake(self: Arc<Self>) {
            let Some(mut worker) = lock(&self.0).take() else {
                return;
            };
            let waker = Waker::from(Arc::clone(&self));
            let polled = worker.as_mut().poll(&mut Context::from_waker(&waker));
            if polled.is_pending() {
                *lock(&self.0) = Some(worker);
            }
        }
    }

    #[tokio::test]
    async fn counts_an_item_before_the_worker_can_end_it() {
        let (sender, receiver) = mpsc::unbounded_channel();
        let (cancel, cancel_receiver) = watch::channel(false);
        let shared = Arc::new(Shared {
            outstanding: watch::Sender::new(0),
            closed: AtomicBool::new(false),
        });
        let processed = Arc::new(Mutex::new(0));
        let process = {
            let processed = Arc::clone(&processed);
            move |()| {
                *lock(&processed) += 1;
                async { Ok(()) }
            }
        };
        let running = run(process, Arc::clone(&shared), receiver, cancel_receiver);
        Arc::new(RunsAtOnce(Mutex::new(Some(Box::pin(running))))).wake();
        let worker = DrainableWorker {
            shared,
            sender: Mutex::new(Some(sender)),
            cancel,
            task: Mutex::new(None),
            abort: Mutex::new(None),
        };
        assert!(worker.enqueue(()));
        assert_eq!(*lock(&processed), 1, "the item ended inside `enqueue`");
        tokio::time::timeout(HANGS_AFTER, worker.drain())
            .await
            .expect("an item that has ended is not counted");
    }

    /// Enqueues inside the call that wakes it.
    struct EnqueuesAtOnce {
        worker: Arc<DrainableWorker<()>>,
        accepted: Mutex<Vec<bool>>,
    }

    impl Wake for EnqueuesAtOnce {
        fn wake(self: Arc<Self>) {
            let accepted = self.worker.enqueue(());
            lock(&self.accepted).push(accepted);
        }
    }

    #[tokio::test]
    async fn refuses_an_item_that_comes_as_the_worker_ends() {
        let worker = Arc::new(make_drainable_worker(|()| async { Ok(()) }));
        let enqueues = Arc::new(EnqueuesAtOnce {
            worker: Arc::clone(&worker),
            accepted: Mutex::default(),
        });
        // `run` lets go of `cancel`, which wakes this, after its last look at the queue and just
        // before it lets go of the queue.
        let mut ended = pin!(worker.cancel.closed());
        let waker = Waker::from(Arc::clone(&enqueues));
        let polled = ended.as_mut().poll(&mut Context::from_waker(&waker));
        assert!(polled.is_pending());
        // Without `closed`, like for an `enqueue` that has read it already.
        worker.cancel.send(true).unwrap();
        let task = lock(&worker.task).take().unwrap();
        task.await.unwrap();
        assert_eq!(*lock(&enqueues.accepted), [false]);
        tokio::time::timeout(HANGS_AFTER, worker.drain())
            .await
            .expect("an item that no longer runs is not counted");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn drains_after_a_close_that_races_an_enqueue() {
        for round in 0..2_000 {
            let worker = Arc::new(make_drainable_worker(|_: ()| async { Ok(()) }));
            let enqueuing = [(); 3].map(|()| {
                let worker = Arc::clone(&worker);
                std::thread::spawn(move || while worker.enqueue(()) {})
            });
            worker.close().await;
            for enqueuing in enqueuing {
                enqueuing.join().unwrap();
            }
            tokio::time::timeout(HANGS_AFTER, worker.drain())
                .await
                .unwrap_or_else(|_| panic!("an item is still counted after round {round}"));
        }
    }
}
