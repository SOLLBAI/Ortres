#![allow(dead_code)]
//! Port of `packages/shared/src/DrainableWorker.ts`.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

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
    errors: Mutex<Vec<String>>,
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
                let future = process(item);
                tokio::pin!(future);
                tokio::select! {
                    biased;
                    _ = cancelled(&mut cancel) => {
                        shared.decrement(1);
                        break;
                    }
                    result = &mut future => {
                        if let Err(Some(message)) = result {
                            lock(&shared.errors).push(message);
                        }
                        shared.decrement(1);
                    }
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
        errors: Mutex::new(Vec::new()),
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

    fn logged_errors(&self) -> Vec<String> {
        lock(&self.shared.errors).clone()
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
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn logs_a_failed_or_defective_item_and_keeps_processing_later_items() {
        let processed = Arc::new(Mutex::new(Vec::<String>::new()));
        let processed_for_worker = Arc::clone(&processed);
        let worker = make_drainable_worker(move |item: String| {
            let processed = Arc::clone(&processed_for_worker);
            async move {
                match item.as_str() {
                    "fail" => Err(Some("typed failure".to_owned())),
                    "die" => Err(Some("defect".to_owned())),
                    "interrupt" => Err(None),
                    _ => {
                        lock(&processed).push(item);
                        Ok(())
                    }
                }
            }
        });
        worker.enqueue("fail".to_owned());
        worker.enqueue("die".to_owned());
        worker.enqueue("interrupt".to_owned());
        worker.enqueue("ok".to_owned());
        worker.drain().await;
        assert_eq!(*lock(&processed), vec!["ok".to_owned()]);
        assert_eq!(
            worker.logged_errors(),
            vec!["typed failure".to_owned(), "defect".to_owned()]
        );
    }

    #[tokio::test]
    async fn stops_quietly_when_its_scope_closes_during_an_item() {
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
        assert!(worker.logged_errors().is_empty());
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

    /// Far more than a drain needs, so that only one that hangs reaches it.
    const HANGS_AFTER: Duration = Duration::from_secs(20);

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn drains_after_many_items_that_end_at_once() {
        let worker = make_drainable_worker(|_: usize| async { Ok(()) });
        for item in 0..200_000 {
            assert!(worker.enqueue(item));
        }
        tokio::time::timeout(HANGS_AFTER, worker.drain())
            .await
            .expect("every item is counted before the worker ends it");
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
