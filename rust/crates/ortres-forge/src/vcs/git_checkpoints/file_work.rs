//! File work that is too large for ortresd's one runtime thread.

use std::sync::mpsc;

/// Waits for the work that holds the other end.
struct Ended(mpsc::Receiver<()>);

impl Drop for Ended {
    fn drop(&mut self) {
        let _ = self.0.recv();
    }
}

/// Runs `work` in `spawn_blocking`, which a dropped future does not stop: the drop waits until the
/// work is over, so what cleans up after a capture never races with it. The error is a panic.
pub(super) async fn off_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<T> {
    let (running, ended) = mpsc::channel();
    let task = tokio::task::spawn_blocking(move || {
        let _running = running;
        work()
    });
    let _ended = Ended(ended);
    Ok(task.await?)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[tokio::test]
    async fn answers_what_the_work_returns_and_reports_a_panic() {
        assert_eq!(off_thread(|| 7).await.unwrap(), 7);
        assert!(off_thread(|| panic!("broken")).await.is_err());
    }

    #[tokio::test]
    async fn a_drop_waits_until_the_work_is_over() {
        let over = Arc::new(AtomicBool::new(false));
        let (started, starts) = tokio::sync::oneshot::channel();
        let (release, released) = mpsc::channel::<()>();
        let mut work = Box::pin(off_thread({
            let over = over.clone();
            move || {
                let _ = started.send(());
                let _ = released.recv();
                over.store(true, Ordering::SeqCst);
            }
        }));
        tokio::select! {
            _ = &mut work => panic!("the work cannot end yet"),
            started = starts => started.unwrap(),
        }
        std::thread::spawn(move || drop(release));
        drop(work);
        assert!(over.load(Ordering::SeqCst));
    }
}
