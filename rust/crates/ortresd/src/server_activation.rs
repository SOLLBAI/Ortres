#![allow(dead_code)]
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// `ServerActivation`: an optional hook awaited before a parked fiber starts its effect.
pub type ServerActivation =
    Option<Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>>;

/// `forkParkedFiber`: forks a scoped task; with an activation hook the task first signals that it
/// is parked, then awaits the activation, then runs the effect. Returns once the fork is parked.
pub async fn fork_parked_fiber<A, E>(
    activation: ServerActivation,
    effect: impl Future<Output = Result<A, E>> + Send + 'static,
) -> JoinHandle<Result<A, E>>
where
    A: Send + 'static,
    E: Send + 'static,
{
    let Some(activation) = activation else {
        return tokio::spawn(effect);
    };
    let (parked_tx, parked_rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        // Deferred.succeed(parked, undefined).pipe(andThen(activation), andThen(effect))
        let _ = parked_tx.send(());
        activation().await;
        effect.await
    });
    let _ = parked_rx.await;
    handle
}

/// `forkParked`: like `fork_parked_fiber`, discarding the fiber handle.
pub async fn fork_parked<A, E>(
    activation: ServerActivation,
    effect: impl Future<Output = Result<A, E>> + Send + 'static,
) where
    A: Send + 'static,
    E: Send + 'static,
{
    let _handle = fork_parked_fiber(activation, effect).await;
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use pretty_assertions::assert_eq;
    use tokio::sync::Notify;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

    #[tokio::test]
    async fn forks_without_activation_immediately() -> TestResult {
        let handle = fork_parked_fiber(None, async { Ok::<u8, String>(7) }).await;
        assert_eq!(handle.await?, Ok(7));
        Ok(())
    }

    #[tokio::test]
    async fn waits_for_the_activation_before_starting_the_effect() -> TestResult {
        let release = Arc::new(Notify::new());
        let activation_started = Arc::new(AtomicBool::new(false));
        let effect_started = Arc::new(AtomicBool::new(false));
        let hook: Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync> = {
            let release = Arc::clone(&release);
            let activation_started = Arc::clone(&activation_started);
            Arc::new(move || {
                let release = Arc::clone(&release);
                let activation_started = Arc::clone(&activation_started);
                Box::pin(async move {
                    activation_started.store(true, Ordering::SeqCst);
                    release.notified().await;
                })
            })
        };
        let effect_started_for_effect = Arc::clone(&effect_started);
        let handle = fork_parked_fiber(Some(hook), async move {
            effect_started_for_effect.store(true, Ordering::SeqCst);
            Ok::<u8, String>(7)
        })
        .await;
        tokio::task::yield_now().await;
        assert_eq!(effect_started.load(Ordering::SeqCst), false);
        release.notify_one();
        assert_eq!(handle.await?, Ok(7));
        assert_eq!(activation_started.load(Ordering::SeqCst), true);
        assert_eq!(effect_started.load(Ordering::SeqCst), true);
        Ok(())
    }

    #[tokio::test]
    async fn fork_parked_returns_after_parking_without_waiting_for_activation() -> TestResult {
        let release = Arc::new(Notify::new());
        let effect_done = Arc::new(Notify::new());
        let parked = Arc::new(AtomicBool::new(false));
        let effect_done_for_effect = Arc::clone(&effect_done);
        let hook: Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync> = {
            let release = Arc::clone(&release);
            let parked = Arc::clone(&parked);
            Arc::new(move || {
                let release = Arc::clone(&release);
                let parked = Arc::clone(&parked);
                Box::pin(async move {
                    release.notified().await;
                    parked.store(true, Ordering::SeqCst);
                })
            })
        };
        fork_parked(Some(hook), async move {
            effect_done_for_effect.notify_one();
            Ok::<u8, String>(1)
        })
        .await;
        assert_eq!(parked.load(Ordering::SeqCst), false);
        release.notify_one();
        tokio::task::yield_now().await;
        let waited =
            tokio::time::timeout(std::time::Duration::from_secs(1), effect_done.notified()).await;
        assert!(waited.is_ok());
        assert_eq!(parked.load(Ordering::SeqCst), true);
        Ok(())
    }
}
