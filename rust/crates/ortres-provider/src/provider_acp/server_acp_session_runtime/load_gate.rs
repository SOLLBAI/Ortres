#![allow(dead_code)]

//! Port of `SessionLoadGate` and `waitForSessionLoadReplayIdle` in
//! `packages/provider-acp/src/server/runtimeModel.ts`.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tokio::time::Instant;

use crate::acp_session_config::synthetic_load_session_response_from_initialize;

const POLL_INTERVAL: Duration = Duration::from_millis(25);

/// `SessionLoadGate`.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionLoadGate {
    pub active: bool,
    pub session_id: String,
    /// The TypeScript `lastActivityAtMillis`.
    pub last_activity_at: Option<Instant>,
    pub idle_gap: Duration,
    pub initialize_result: Value,
    pub candidate_config_options: Option<Vec<Value>>,
}

/// The TypeScript `gateRef`.
pub type SessionLoadGateRef = Arc<Mutex<Option<SessionLoadGate>>>;

fn is_replay_idle(gate: &SessionLoadGate, now: Instant) -> bool {
    gate.active
        && gate
            .last_activity_at
            .is_some_and(|last| now.saturating_duration_since(last) >= gate.idle_gap)
}

/// `waitForSessionLoadReplayIdle`. Never ends while the replay sends nothing at all, so the caller
/// sets the time limit.
pub async fn wait_for_session_load_replay_idle(gate_ref: SessionLoadGateRef) -> Value {
    loop {
        let response = gate_ref
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|gate| is_replay_idle(gate, Instant::now()))
            .map(|gate| synthetic_load_session_response_from_initialize(&gate.initialize_result));
        if let Some(response) = response {
            return response;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::FutureExt;
    use serde_json::json;

    use super::*;

    const IDLE_GAP: Duration = Duration::from_millis(50);

    fn gate(last_activity_at: Option<Instant>) -> SessionLoadGate {
        SessionLoadGate {
            active: true,
            session_id: "mock-session-1".to_owned(),
            last_activity_at,
            idle_gap: IDLE_GAP,
            initialize_result: json!({ "protocolVersion": 1 }),
            candidate_config_options: None,
        }
    }

    fn gate_ref(gate: Option<SessionLoadGate>) -> SessionLoadGateRef {
        Arc::new(Mutex::new(gate))
    }

    // apps/server/src/provider/acp/AcpJsonRpcConnection.test.ts:1457 (timing)
    #[test]
    fn is_not_idle_until_the_gap_has_passed_since_the_last_activity() {
        let last = Instant::now();
        let gate = gate(Some(last));
        assert!(!is_replay_idle(&gate, last));
        assert!(!is_replay_idle(&gate, last + Duration::from_millis(49)));
        assert!(is_replay_idle(&gate, last + IDLE_GAP));
    }

    #[test]
    fn later_activity_starts_the_gap_again() {
        let first = Instant::now();
        let second = first + Duration::from_millis(40);
        let gate = gate(Some(second));
        assert!(!is_replay_idle(&gate, first + Duration::from_millis(60)));
        assert!(is_replay_idle(&gate, second + IDLE_GAP));
    }

    #[test]
    fn is_never_idle_without_activity_or_when_inactive() {
        let now = Instant::now();
        let late = now + Duration::from_secs(3600);
        assert!(!is_replay_idle(&gate(None), late));
        let mut inactive = gate(Some(now));
        inactive.active = false;
        assert!(!is_replay_idle(&inactive, late));
    }

    // apps/server/src/provider/acp/AcpJsonRpcConnection.test.ts:1490 (timing)
    #[tokio::test]
    async fn treats_replay_idle_as_loaded() {
        let mut idle = gate(Some(Instant::now()));
        idle.idle_gap = Duration::ZERO;
        let response = wait_for_session_load_replay_idle(gate_ref(Some(idle)))
            .now_or_never()
            .unwrap();
        assert_eq!(response["_meta"]["t3SessionLoadReady"], "replay_idle");
    }

    #[tokio::test]
    async fn keeps_waiting_without_a_gate_and_sees_a_gate_set_later() {
        let gate_ref = gate_ref(None);
        let mut wait = Box::pin(wait_for_session_load_replay_idle(gate_ref.clone()));
        assert!(wait.as_mut().now_or_never().is_none());

        let mut idle = gate(Some(Instant::now()));
        idle.idle_gap = Duration::ZERO;
        *gate_ref.lock().unwrap() = Some(idle);
        let response = wait.await;
        assert_eq!(response["_meta"]["t3SessionLoadReady"], "replay_idle");
    }
}
