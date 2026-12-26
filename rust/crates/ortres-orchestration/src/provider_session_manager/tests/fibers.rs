//! Work that outlives, or cleans up after, the caller that is dropped.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::FutureExt;
use ortres_shared::keyed_lock;

use super::super::fibers::{FiberScope, OwnedWork, Stopped};
use super::super::test_fixture::{Latch, settle};
use super::*;

type Log = Arc<Mutex<Vec<&'static str>>>;

fn log(log: &Log, line: &'static str) {
    log.lock().unwrap().push(line);
}

#[tokio::test]
async fn work_whose_caller_is_dropped_cleans_up_in_place() {
    let owned = OwnedWork::new();
    let (lines, started) = (Log::default(), Latch::default());
    let work = owned.run({
        let (lines, started) = (Arc::clone(&lines), started.clone());
        move |interrupt| async move {
            started.open();
            let step: Result<(), Stopped<()>> = interrupt.run(std::future::pending()).await;
            assert_eq!(step, Err(Stopped::Interrupted));
            settle().await;
            log(&lines, "cleaned up");
        }
    });
    let caller = tokio::spawn(work);
    started.wait().await;
    caller.abort();
    owned.settled().await;
    assert_eq!(*lines.lock().unwrap(), ["cleaned up"]);
}

#[tokio::test]
async fn a_step_that_ended_counts_as_done_and_the_next_one_does_not_start() {
    let owned = OwnedWork::new();
    let (started, end) = (Latch::default(), Latch::default());
    let work = owned.run({
        let (started, end) = (started.clone(), end.clone());
        move |interrupt| async move {
            started.open();
            interrupt.run::<_, ()>(end.wait()).await
        }
    });
    let caller = tokio::spawn(work);
    started.wait().await;
    settle().await;
    // The step and the interrupt are there at the same time.
    end.open();
    owned.interrupt_all();
    assert_eq!(caller.await.unwrap(), Ok(()));

    let owned = OwnedWork::new();
    owned.interrupt_all();
    let steps = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&steps);
    let work = owned.run(move |interrupt| async move {
        let step = async { counted.fetch_add(1, Ordering::SeqCst) };
        interrupt.run::<_, ()>(step).await
    });
    assert_eq!(work.await, Err(Stopped::Interrupted));
    assert_eq!(steps.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_interrupt_stops_the_wait_for_a_lock_but_not_the_work_under_it() {
    let owned = OwnedWork::new();
    let lock = Arc::new(keyed_lock::make::<String>());
    let (lines, entered, leave) = (Log::default(), Latch::default(), Latch::default());
    let hold = |name: &'static str| {
        let (lines, entered, leave) = (Arc::clone(&lines), entered.clone(), leave.clone());
        let lock = Arc::clone(&lock);
        owned.run(move |interrupt| async move {
            let work = async {
                log(&lines, name);
                entered.open();
                leave.wait().await;
                Ok::<_, Stopped<()>>(name)
            };
            interrupt.locked(&lock, "key".to_owned(), work).await
        })
    };
    let first = tokio::spawn(hold("first"));
    entered.wait().await;
    let second = tokio::spawn(hold("second"));
    settle().await;
    owned.interrupt_all();
    assert_eq!(second.await.unwrap(), Err(Stopped::Interrupted));
    leave.open();
    assert_eq!(first.await.unwrap(), Ok("first"));
    assert_eq!(*lines.lock().unwrap(), ["first"]);
}

#[tokio::test]
async fn an_interrupted_fiber_has_ended_when_the_interrupt_returns() {
    struct Ended(Log);
    impl Drop for Ended {
        fn drop(&mut self) {
            log(&self.0, "ended");
        }
    }
    let scope = FiberScope::new();
    let lines = Log::default();
    let ended = Ended(Arc::clone(&lines));
    let fiber = scope.fork(async move {
        let _ended = ended;
        std::future::pending::<()>().await;
    });
    settle().await;
    fiber.interrupt().await;
    assert_eq!(*lines.lock().unwrap(), ["ended"]);

    let last = scope.fork(std::future::pending());
    assert!(!fiber.is(&last));
    scope.close().await;
    assert!(last.join().now_or_never().is_some());
    let late = Arc::clone(&lines);
    let fiber = scope.fork(async move { log(&late, "ran after the close") });
    fiber.join().await;
    assert_eq!(*lines.lock().unwrap(), ["ended"]);
}
