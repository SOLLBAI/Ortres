//! A stop that comes while the threads of a server without Node are starting.

use tokio::sync::{Mutex, MutexGuard, watch};

const STOPS: &str = "the server stops";

/// Lets one start through at a time, and none after the stop.
#[derive(Default)]
pub struct StartGate {
    starting: Mutex<()>,
    closed: watch::Sender<bool>,
}

impl StartGate {
    /// The start holds what this returns until everything it started can be stopped.
    pub async fn enter(&self) -> Result<MutexGuard<'_, ()>, String> {
        let starting = self.starting.lock().await;
        self.check()?;
        Ok(starting)
    }

    /// For a start that has written nothing yet: `Err` once the server stops.
    pub fn check(&self) -> Result<(), String> {
        if *self.closed.borrow() {
            Err(STOPS.to_owned())
        } else {
            Ok(())
        }
    }

    /// `work` of a start, given up when the server stops.
    pub async fn unless_closed<T>(
        &self,
        work: impl Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        let mut changes = self.closed.subscribe();
        let closed = async {
            let _ = changes.wait_for(|closed| *closed).await;
        };
        tokio::select! {
            done = work => done,
            () = closed => Err(STOPS.to_owned()),
        }
    }

    pub fn close(&self) {
        self.closed.send_replace(true);
    }

    /// Returns once the start that was under way when the gate closed has ended. An open gate does
    /// not wait.
    pub async fn settled(&self) {
        if self.check().is_err() {
            drop(self.starting.lock().await);
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::pin::pin;

    use futures::FutureExt as _;
    use pretty_assertions::assert_eq;

    use super::*;

    #[tokio::test]
    async fn a_stop_waits_for_the_start_under_way_and_lets_no_other_through() {
        let gate = StartGate::default();
        let starting = gate.enter().await.unwrap();
        gate.settled().await;
        gate.close();
        let mut settled = pin!(gate.settled());
        assert!(settled.as_mut().now_or_never().is_none());
        // One that has written nothing gives up by itself.
        assert_eq!(gate.check(), Err(STOPS.to_owned()));
        let mut second = pin!(gate.enter());
        assert!(second.as_mut().now_or_never().is_none());
        drop(starting);
        settled.await;
        assert!(second.await.is_err());
        assert!(gate.enter().await.is_err());
    }

    #[tokio::test]
    async fn a_start_that_waits_gives_up() {
        let gate = StartGate::default();
        assert_eq!(gate.unless_closed(async { Ok(1) }).await, Ok(1));
        let mut waiting = pin!(gate.unless_closed(std::future::pending::<Result<(), String>>()));
        assert!(waiting.as_mut().now_or_never().is_none());
        gate.close();
        assert_eq!(waiting.await, Err(STOPS.to_owned()));
    }
}
