#![allow(dead_code)]
//! `InferenceStops` from `apps/server/src/inference/InferenceStops.ts`.

use serde::Serialize;
use tokio::sync::Mutex;

// Long enough for a harness's automatic retries of the stopped request, short of a user's next turn.
pub const RETRY_REFUSAL_MS: f64 = 60_000.0;
pub const MAX_REMEMBERED: usize = 200;

/// `InferenceStopReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum InferenceStopReason {
    Loop,
    ReasoningLimit,
    Idle,
}

/// `InferenceThreadStop`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InferenceThreadStop {
    pub server_id: String,
    pub model: String,
    pub reason: InferenceStopReason,
    pub at: String,
}

struct State {
    by_thread: Vec<(String, InferenceThreadStop)>,
    by_run: Vec<(String, f64)>,
}

/// Replies T3's gateway stopped, for the thread's notice and to refuse the harness's retries.
pub struct InferenceStops {
    state: Mutex<State>,
}

impl InferenceStops {
    /// `record`: stores the thread's latest stop and remembers the run's stop time.
    pub async fn record(
        &self,
        thread_id: Option<&str>,
        run_id: Option<&str>,
        server_id: &str,
        model: &str,
        reason: InferenceStopReason,
        at_ms: f64,
    ) {
        let Some(at) = crate::iso::format(at_ms) else {
            return;
        };
        let mut state = self.state.lock().await;
        if let Some(thread_id) = thread_id {
            state.by_thread.retain(|(id, _)| id != thread_id);
            state.by_thread.push((
                thread_id.to_owned(),
                InferenceThreadStop {
                    server_id: server_id.to_owned(),
                    model: model.to_owned(),
                    reason,
                    at,
                },
            ));
            while state.by_thread.len() > MAX_REMEMBERED {
                state.by_thread.remove(0);
            }
        }
        if let Some(run_id) = run_id {
            if let Some(entry) = state.by_run.iter_mut().find(|(id, _)| id == run_id) {
                entry.1 = at_ms;
            } else {
                state.by_run.push((run_id.to_owned(), at_ms));
            }
            while state.by_run.len() > MAX_REMEMBERED {
                state.by_run.remove(0);
            }
        }
    }

    /// `latest`: the thread's latest stop, if any.
    pub async fn latest(&self, thread_id: &str) -> Option<InferenceThreadStop> {
        let state = self.state.lock().await;
        state
            .by_thread
            .iter()
            .find(|(id, _)| id == thread_id)
            .map(|(_, stop)| stop.clone())
    }

    /// `refusesRetry`: whether the run had a reply stopped a moment ago, so a retry would only repeat it.
    pub async fn refuses_retry(&self, run_id: &str, now_ms: f64) -> bool {
        let state = self.state.lock().await;
        state
            .by_run
            .iter()
            .find(|(id, _)| id == run_id)
            .is_some_and(|(_, at)| now_ms - at < RETRY_REFUSAL_MS)
    }
}

/// `make`.
pub fn make() -> InferenceStops {
    InferenceStops {
        state: Mutex::new(State {
            by_thread: Vec::new(),
            by_run: Vec::new(),
        }),
    }
}

/// `layer`.
pub fn layer() -> InferenceStops {
    make()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[tokio::test]
    async fn refuses_a_stopped_runs_retries_for_a_minute_and_keeps_the_threads_latest_stop() {
        let stops = make();
        let thread = "thread-1";
        let run = "run-1";
        stops
            .record(
                Some(thread),
                Some(run),
                "rtx",
                "GLM-5.3-Flash",
                InferenceStopReason::Loop,
                1_000.0,
            )
            .await;
        assert!(stops.refuses_retry(run, 30_000.0).await);
        assert!(!stops.refuses_retry(run, 62_000.0).await);
        assert!(!stops.refuses_retry("run-2", 2_000.0).await);
        let latest = stops.latest(thread).await.expect("latest stop");
        assert_eq!(latest.reason, InferenceStopReason::Loop);
        assert_eq!(latest.model, "GLM-5.3-Flash");
        assert_eq!(latest.server_id, "rtx");
        assert_eq!(latest.at, "1970-01-01T00:00:01.000Z");
    }
}
