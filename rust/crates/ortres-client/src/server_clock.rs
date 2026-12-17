//! Per-environment server clock offsets and deadline checks, ported from
//! `packages/client-runtime/src/clock.ts`.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ServerClockSample {
    /// `serverTimeMs` (`undefined` → `None`).
    pub server_time_ms: Option<f64>,
    /// `requestedAtMs`.
    pub requested_at_ms: f64,
    /// `receivedAtMs`.
    pub received_at_ms: f64,
}

/// `serverClockOffsets`: how far each environment's clock runs ahead of this one.
#[derive(Debug, Clone, Default)]
pub struct ServerClocks {
    offsets: HashMap<String, f64>,
}

impl ServerClocks {
    pub fn new() -> Self {
        Self::default()
    }

    /// `recordServerClock`. The host stamped `serverTimeMs` between the request and its
    /// reply, so the offset lies within that window; keep the one nearest 0.
    pub fn record(&mut self, environment_id: &str, sample: ServerClockSample) {
        let Some(server_time_ms) = sample.server_time_ms else {
            self.offsets.remove(environment_id);
            return;
        };
        if !server_time_ms.is_finite() {
            self.offsets.remove(environment_id);
            return;
        }
        let offset = if server_time_ms > sample.received_at_ms {
            server_time_ms - sample.received_at_ms
        } else if server_time_ms < sample.requested_at_ms {
            server_time_ms - sample.requested_at_ms
        } else {
            0.0
        };
        self.offsets.insert(environment_id.to_string(), offset);
    }

    /// `observeServerTime`. A host timestamp is never in its own future, so it raises a stale
    /// negative offset without shifting a clock that already agrees.
    pub fn observe(&mut self, environment_id: &str, server_time_ms: f64, received_at_ms: f64) {
        let Some(current_offset) = self.offsets.get(environment_id).copied() else {
            return;
        };
        if !server_time_ms.is_finite() || !received_at_ms.is_finite() {
            return;
        }
        if received_at_ms + current_offset >= server_time_ms {
            return;
        }
        self.offsets
            .insert(environment_id.to_string(), server_time_ms - received_at_ms);
    }

    /// `toServerClock`: converts client epoch milliseconds to the environment's clock.
    pub fn to_server_clock(&self, environment_id: &str, client_ms: f64) -> f64 {
        client_ms + self.offsets.get(environment_id).copied().unwrap_or(0.0)
    }
}

/// `deadlineAfter(delayMs)` with `Date.now()` passed in as `now_ms`.
pub fn deadline_after(now_ms: f64, delay_ms: f64) -> f64 {
    now_ms + delay_ms
}

/// The snapshot of `deadlineStore(deadline_ms)` when nothing is subscribed:
/// `false` for `None` or a non-finite deadline, else `now_ms >= deadline_ms`.
pub fn deadline_passed(deadline_ms: Option<f64>, now_ms: f64) -> bool {
    match deadline_ms {
        Some(deadline_ms) => deadline_ms.is_finite() && now_ms >= deadline_ms,
        None => false,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::{ServerClockSample, ServerClocks, deadline_after, deadline_passed};

    const HOUR: f64 = 3_600_000.0;

    fn sample(
        server_time_ms: Option<f64>,
        requested_at_ms: f64,
        received_at_ms: f64,
    ) -> ServerClockSample {
        ServerClockSample {
            server_time_ms,
            requested_at_ms,
            received_at_ms,
        }
    }

    #[test]
    fn clock_ahead_of_the_client() {
        let mut clocks = ServerClocks::new();
        clocks.record("ahead", sample(Some(HOUR + 1_000.0), 900.0, 1_050.0));
        assert_eq!(clocks.to_server_clock("ahead", 2_050.0), HOUR + 2_000.0);
    }

    #[test]
    fn clock_behind_the_client() {
        let mut clocks = ServerClocks::new();
        clocks.record(
            "behind",
            sample(Some(1_000.0), HOUR + 900.0, HOUR + 1_050.0),
        );
        assert_eq!(clocks.to_server_clock("behind", HOUR + 1_900.0), 2_000.0);
    }

    #[test]
    fn clocks_that_agree_read_as_zero() {
        let mut clocks = ServerClocks::new();
        clocks.record("agree", sample(Some(5_000.0), 1_000.0, 9_000.0));
        assert_eq!(clocks.to_server_clock("agree", 12_345.0), 12_345.0);
    }

    #[test]
    fn observed_server_time_raises_a_stale_negative_offset() {
        let mut clocks = ServerClocks::new();
        clocks.record(
            "caught-up",
            sample(Some(1_000.0), 2.0 * HOUR + 900.0, 2.0 * HOUR + 1_050.0),
        );
        assert_eq!(
            clocks.to_server_clock("caught-up", 2.0 * HOUR + 10_050.0),
            10_150.0
        );
        clocks.observe("caught-up", 2.0 * HOUR + 10_000.0, 2.0 * HOUR + 10_050.0);
        assert_eq!(
            clocks.to_server_clock("caught-up", 2.0 * HOUR + 20_050.0),
            2.0 * HOUR + 20_000.0
        );
        clocks.observe("caught-up", 5_000.0, 2.0 * HOUR + 20_100.0);
        assert_eq!(
            clocks.to_server_clock("caught-up", 2.0 * HOUR + 20_050.0),
            2.0 * HOUR + 20_000.0
        );
        clocks.observe("unrecorded", HOUR, 1_000.0);
        assert_eq!(clocks.to_server_clock("unrecorded", 1_000.0), 1_000.0);
    }

    #[test]
    fn record_and_observe_sequence_for_one_environment() {
        let mut clocks = ServerClocks::new();
        let offset = |clocks: &ServerClocks| clocks.to_server_clock("x", 100.0);

        clocks.record("x", sample(Some(5_000.0), 1_000.0, 2_000.0));
        assert_eq!(offset(&clocks), 3_100.0);
        clocks.record("x", sample(None, 1_000.0, 2_000.0));
        assert_eq!(offset(&clocks), 100.0);
        clocks.record("x", sample(Some(5_000.0), 1_000.0, 2_000.0));
        clocks.record("x", sample(Some(f64::NAN), 1_000.0, 2_000.0));
        assert_eq!(offset(&clocks), 100.0);
        clocks.record("x", sample(Some(1_000.0), 1_000.0, 2_000.0));
        assert_eq!(offset(&clocks), 100.0);
        clocks.record("x", sample(Some(2_000.0), 1_000.0, 2_000.0));
        assert_eq!(offset(&clocks), 100.0);
        clocks.record("x", sample(Some(500.0), 1_000.0, 2_000.0));
        assert_eq!(offset(&clocks), -400.0);
        clocks.observe("x", f64::NAN, 10.0);
        assert_eq!(offset(&clocks), -400.0);
        clocks.observe("x", 9_600.0, 10_000.0);
        assert_eq!(offset(&clocks), -300.0);
        clocks.observe("x", 9_601.0, 10_000.0);
        assert_eq!(offset(&clocks), -299.0);
        clocks.observe("x", 20_000.0, f64::INFINITY);
        assert_eq!(offset(&clocks), -299.0);
    }

    #[test]
    fn deadline_cases() {
        assert!(!deadline_passed(None, 0.0));
        assert!(!deadline_passed(Some(f64::NAN), 0.0));
        assert!(!deadline_passed(Some(f64::INFINITY), 1e15));
        assert!(deadline_passed(Some(1.0), 5.0));
        assert!(deadline_passed(Some(5.0), 5.0));
        assert!(!deadline_passed(Some(6.0), 5.0));
        assert_eq!(deadline_after(1_000.0, 250.0), 1_250.0);
    }
}
