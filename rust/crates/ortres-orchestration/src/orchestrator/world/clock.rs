use std::sync::Mutex;
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::sync::oneshot;

use crate::provider_session_manager::ProviderSessionClock;

#[derive(Default)]
struct ClockState {
    now: i64,
    sleepers: Vec<(i64, oneshot::Sender<()>)>,
}

/// `TestClock`: moves only when the test says so.
#[derive(Default)]
pub struct WorldClock(Mutex<ClockState>);

impl WorldClock {
    /// Moves the clock and wakes who slept until then. Let them run with `World::settled`.
    pub fn set(&self, now: i64) {
        let mut state = self.0.lock().unwrap();
        state.now = now;
        let (due, asleep) = std::mem::take(&mut state.sleepers)
            .into_iter()
            .partition(|(deadline, _)| *deadline <= now);
        state.sleepers = asleep;
        let mut due: Vec<_> = due;
        due.sort_by_key(|(deadline, _)| *deadline);
        for (_, sleeper) in due {
            let _ = sleeper.send(());
        }
    }
}

impl ProviderSessionClock for WorldClock {
    fn now(&self) -> i64 {
        self.0.lock().unwrap().now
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
