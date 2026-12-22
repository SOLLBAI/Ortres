//! Finds a machine that slept. The TypeScript clients learn it from the page or app lifecycle;
//! a native window has no such event on every platform, so a slow timer compares the wall clock
//! with the time it asked to wait.

use crate::supervisor::reducer::ConnectionWakeup;
use std::time::{Duration, SystemTime};

const CHECK_EVERY: Duration = Duration::from_secs(5);
/// `MOBILE_LONG_BACKGROUND_AFTER_MS`: past this a suspended socket is suspect.
const LONG_SUSPENSION: Duration = Duration::from_secs(10);

fn slept(waited: Duration) -> bool {
    waited.saturating_sub(CHECK_EVERY) >= LONG_SUSPENSION
}

/// Runs until dropped, calling `wake` after each long suspension.
pub(super) async fn watch_for_sleep(wake: impl Fn(ConnectionWakeup)) {
    loop {
        let before = SystemTime::now();
        tokio::time::sleep(CHECK_EVERY).await;
        if slept(before.elapsed().unwrap_or_default()) {
            wake(ConnectionWakeup::ApplicationActiveLong);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_long_gap_counts_as_sleep() {
        assert!(!slept(Duration::from_secs(5)));
        assert!(!slept(Duration::from_secs(14)));
        assert!(slept(Duration::from_secs(15)));
        assert!(slept(Duration::from_secs(3_600)));
    }
}
