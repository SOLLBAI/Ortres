#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/ProviderEventIngestor.ts` lines 1–459 (part 1: types and pure helpers).

pub mod normalize;
use std::collections::{HashMap, HashSet};
use std::future::Future;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use time::OffsetDateTime;

pub const CONVERSATION_RUN_STATUSES: [&str; 3] = ["completed", "interrupted", "failed"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderEventNormalizeError {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub provider_session_id: String,
    pub thread_id: String,
    pub event_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl ProviderEventNormalizeError {
    pub fn new(
        provider_session_id: &str,
        thread_id: &str,
        event_type: &str,
        cause: Option<Value>,
    ) -> Self {
        Self {
            tag: "ProviderEventNormalizeError".to_owned(),
            provider_session_id: provider_session_id.to_owned(),
            thread_id: thread_id.to_owned(),
            event_type: event_type.to_owned(),
            cause,
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Failed to normalize provider event {} for thread {}.",
            self.event_type, self.thread_id
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderEventPublishError {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub provider_session_id: String,
    pub event_count: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

fn format_event_count(count: f64) -> String {
    if count.fract() == 0.0 && count.abs() < 9_007_199_254_740_991.0 {
        format!("{}", count as i64)
    } else {
        count.to_string()
    }
}

impl ProviderEventPublishError {
    pub fn new(provider_session_id: &str, event_count: f64, cause: Option<Value>) -> Self {
        Self {
            tag: "ProviderEventPublishError".to_owned(),
            provider_session_id: provider_session_id.to_owned(),
            event_count,
            cause,
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Failed to publish {} normalized provider event(s).",
            format_event_count(self.event_count)
        )
    }
}

impl std::fmt::Display for ProviderEventPublishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for ProviderEventPublishError {}

impl std::fmt::Display for ProviderEventNormalizeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for ProviderEventNormalizeError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProviderEventIngestorV2Error {
    Normalize(ProviderEventNormalizeError),
    Publish(ProviderEventPublishError),
}

impl ProviderEventIngestorV2Error {
    pub fn tag(&self) -> &str {
        match self {
            Self::Normalize(error) => &error.tag,
            Self::Publish(error) => &error.tag,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Normalize(error) => error.message(),
            Self::Publish(error) => error.message(),
        }
    }
}

impl std::fmt::Display for ProviderEventIngestorV2Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for ProviderEventIngestorV2Error {}

pub fn is_lock_timeout(error: &Value) -> bool {
    error
        .get("cause")
        .and_then(|cause| cause.get("reason"))
        .and_then(|reason| reason.get("_tag"))
        .and_then(Value::as_str)
        == Some("LockTimeoutError")
}

pub async fn retry_lock_timeout<A, F, Fut>(mut write: F) -> Result<A, Value>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<A, Value>>,
{
    let mut retries_left = 2u8;
    loop {
        match write().await {
            Ok(value) => return Ok(value),
            Err(error) if retries_left > 0 && is_lock_timeout(&error) => {
                retries_left -= 1;
            }
            Err(error) => return Err(error),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoListPlanStep {
    pub id: String,
    pub text: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_anchor_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TodoListPlan {
    #[serde(flatten)]
    pub fields: Map<String, Value>,
    pub steps: Vec<TodoListPlanStep>,
}

fn format_iso_millis(at: OffsetDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        at.millisecond()
    )
}

fn parse_iso_millis(text: &str) -> Option<i64> {
    OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(|at| at.unix_timestamp_nanos() as i64 / 1_000_000)
}

pub fn with_plan_step_durations(
    plan: &TodoListPlan,
    previous: Option<&TodoListPlan>,
    occurred_at: OffsetDateTime,
) -> TodoListPlan {
    let occurred_at_iso = format_iso_millis(occurred_at);
    let occurred_at_ms = occurred_at.unix_timestamp_nanos() as i64 / 1_000_000;
    let previous_by_id: HashMap<&str, &TodoListPlanStep> = previous
        .map(|previous| {
            previous
                .steps
                .iter()
                .map(|step| (step.id.as_str(), step))
                .collect()
        })
        .unwrap_or_default();
    let previous_step = |step: &TodoListPlanStep| -> Option<&TodoListPlanStep> {
        let prior = previous_by_id.get(step.id.as_str())?;
        (prior.text == step.text).then_some(*prior)
    };
    let has_new_completion = plan.steps.iter().any(|step| {
        let prior = previous_step(step);
        step.status == "completed" && prior.map(|prior| prior.status.as_str()) != Some("completed")
    });
    let mut fallback_completion_consumed = false;

    let steps = plan
        .steps
        .iter()
        .map(|step| {
            let prior = previous_step(step);
            if step.status == "completed" {
                if prior.map(|prior| prior.status.as_str()) == Some("completed") {
                    return TodoListPlanStep {
                        id: step.id.clone(),
                        text: step.text.clone(),
                        status: step.status.clone(),
                        duration_ms: prior.and_then(|prior| prior.duration_ms),
                        duration_anchor_at: None,
                    };
                }
                let duration_anchor_at = if prior.map(|prior| prior.status.as_str())
                    == Some("running")
                    || !fallback_completion_consumed
                {
                    prior.and_then(|prior| prior.duration_anchor_at.clone())
                } else {
                    Some(occurred_at_iso.clone())
                };
                fallback_completion_consumed = true;
                let anchor_ms = duration_anchor_at
                    .as_deref()
                    .map_or(occurred_at_ms, |anchor| {
                        parse_iso_millis(anchor).unwrap_or(occurred_at_ms)
                    });
                let duration_ms = (occurred_at_ms - anchor_ms).max(0) as f64;
                return TodoListPlanStep {
                    id: step.id.clone(),
                    text: step.text.clone(),
                    status: step.status.clone(),
                    duration_ms: (duration_ms > 0.0).then_some(duration_ms),
                    duration_anchor_at: None,
                };
            }
            if step.status == "running" {
                let duration_anchor_at =
                    if prior.map(|prior| prior.status.as_str()) == Some("running") {
                        prior
                            .and_then(|prior| prior.duration_anchor_at.clone())
                            .unwrap_or_else(|| occurred_at_iso.clone())
                    } else {
                        occurred_at_iso.clone()
                    };
                return TodoListPlanStep {
                    id: step.id.clone(),
                    text: step.text.clone(),
                    status: step.status.clone(),
                    duration_ms: None,
                    duration_anchor_at: Some(duration_anchor_at),
                };
            }
            let duration_anchor_at = if has_new_completion
                || prior.map(|prior| prior.status.as_str()) != Some("pending")
            {
                occurred_at_iso.clone()
            } else {
                prior
                    .and_then(|prior| prior.duration_anchor_at.clone())
                    .unwrap_or_else(|| occurred_at_iso.clone())
            };
            TodoListPlanStep {
                id: step.id.clone(),
                text: step.text.clone(),
                status: step.status.clone(),
                duration_ms: None,
                duration_anchor_at: Some(duration_anchor_at),
            }
        })
        .collect();
    TodoListPlan {
        fields: plan.fields.clone(),
        steps,
    }
}

pub struct RunsOffNativeBranchInput<'a> {
    pub projection: &'a Value,
    pub provider_thread_id: &'a str,
    pub retained_native_turn_ids: &'a HashSet<String>,
    pub reporting_run_id: Option<&'a str>,
}

fn string_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn ordinal_of(run: &Value) -> i64 {
    run.get("ordinal")
        .and_then(Value::as_i64)
        .or_else(|| run.get("ordinal").and_then(Value::as_f64).map(|n| n as i64))
        .unwrap_or(0)
}

pub fn runs_off_native_branch(input: RunsOffNativeBranchInput<'_>) -> Vec<Value> {
    let empty: Vec<Value> = Vec::new();
    let projection = input.projection;
    let attempts = projection
        .get("attempts")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let provider_turns = projection
        .get("providerTurns")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let runs = projection
        .get("runs")
        .and_then(Value::as_array)
        .unwrap_or(&empty);

    let native_turn_id = |run: &Value| -> Option<String> {
        let active_attempt_id = run.get("activeAttemptId").and_then(Value::as_str)?;
        let attempt = attempts.iter().find(|candidate| {
            candidate.get("id").and_then(Value::as_str) == Some(active_attempt_id)
        })?;
        let attempt_id = attempt.get("id").and_then(Value::as_str).unwrap_or("");
        let provider_turn_id = attempt
            .get("providerTurnId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let turn = provider_turns.iter().find(|turn| {
            string_field(turn, "id") == provider_turn_id
                || string_field(turn, "runAttemptId") == attempt_id
        })?;
        let reference = turn.get("nativeTurnRef")?;
        (reference.get("strength").and_then(Value::as_str) == Some("strong"))
            .then(|| {
                reference
                    .get("nativeId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .flatten()
    };

    let settled: Vec<(&Value, Option<String>)> = runs
        .iter()
        .filter(|run| {
            string_field(run, "providerThreadId") == input.provider_thread_id
                && input.reporting_run_id != run.get("id").and_then(Value::as_str)
                && CONVERSATION_RUN_STATUSES.contains(&string_field(run, "status"))
        })
        .map(|run| (run, native_turn_id(run)))
        .collect();
    let last_retained_ordinal =
        settled
            .iter()
            .fold(0i64, |last, (run, native_turn_id)| match native_turn_id {
                Some(native_turn_id) if input.retained_native_turn_ids.contains(native_turn_id) => {
                    last.max(ordinal_of(run))
                }
                _ => last,
            });
    settled
        .into_iter()
        .filter(|(run, native_turn_id)| match native_turn_id {
            None => ordinal_of(run) > last_retained_ordinal,
            Some(native_turn_id) => !input.retained_native_turn_ids.contains(native_turn_id),
        })
        .map(|(run, _)| run.clone())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderEventIngestInput {
    pub provider_session_id: String,
    pub provider_instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_event_id: Option<String>,
    pub event: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_if_run_current: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_if_provider_thread_owner: Option<Value>,
}

pub type BoxFuture<T> = std::pin::Pin<Box<dyn Future<Output = T> + Send>>;

pub trait ProviderEventIngestorV2Shape: Send + Sync {
    fn normalize(
        &self,
        input: &ProviderEventIngestInput,
    ) -> BoxFuture<Result<Vec<Value>, ProviderEventIngestorV2Error>>;
    fn ingest_normalized(
        &self,
        input: &ProviderEventIngestInput,
    ) -> BoxFuture<Result<Vec<Value>, ProviderEventIngestorV2Error>>;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    fn at(iso: &str) -> OffsetDateTime {
        OffsetDateTime::parse(iso, &time::format_description::well_known::Rfc3339).unwrap()
    }

    fn step(id: &str, text: &str, status: &str) -> TodoListPlanStep {
        TodoListPlanStep {
            id: id.to_owned(),
            text: text.to_owned(),
            status: status.to_owned(),
            duration_ms: None,
            duration_anchor_at: None,
        }
    }

    fn plan(steps: Vec<TodoListPlanStep>) -> TodoListPlan {
        TodoListPlan {
            fields: Map::new(),
            steps,
        }
    }

    #[test]
    fn formats_the_normalize_and_publish_error_messages() {
        let normalize =
            ProviderEventNormalizeError::new("session-1", "thread-1", "turn.started", None);
        assert_eq!(
            normalize.message(),
            "Failed to normalize provider event turn.started for thread thread-1."
        );
        assert_eq!(
            serde_json::to_string(&normalize).unwrap(),
            r#"{"_tag":"ProviderEventNormalizeError","providerSessionId":"session-1","threadId":"thread-1","eventType":"turn.started"}"#
        );
        let publish =
            ProviderEventPublishError::new("session-1", 3.0, Some(json!({"name": "SqlError"})));
        assert_eq!(
            publish.message(),
            "Failed to publish 3 normalized provider event(s)."
        );
        assert_eq!(
            serde_json::to_string(&publish).unwrap(),
            r#"{"_tag":"ProviderEventPublishError","providerSessionId":"session-1","eventCount":3.0,"cause":{"name":"SqlError"}}"#
        );
        let union = ProviderEventIngestorV2Error::Normalize(normalize.clone());
        assert_eq!(union.tag(), "ProviderEventNormalizeError");
        assert_eq!(
            union.message(),
            "Failed to normalize provider event turn.started for thread thread-1."
        );
        let publish_union = ProviderEventIngestorV2Error::Publish(ProviderEventPublishError::new(
            "session-1",
            1.0,
            None,
        ));
        assert_eq!(publish_union.tag(), "ProviderEventPublishError");
        assert_eq!(
            publish_union.message(),
            "Failed to publish 1 normalized provider event(s)."
        );
    }

    #[test]
    fn recognises_lock_timeouts_and_retries_twice() {
        let timeout = json!({"_tag": "EventSinkWriteError", "eventCount": 1.0, "cause": {"reason": {"_tag": "LockTimeoutError"}}});
        let constraint = json!({"_tag": "EventSinkWriteError", "eventCount": 1.0, "cause": {"reason": {"_tag": "ConstraintError"}}});
        assert!(is_lock_timeout(&timeout));
        assert!(!is_lock_timeout(&constraint));

        let attempts = Mutex::new(0usize);
        let result: Result<&str, Value> = futures::executor::block_on(retry_lock_timeout(|| {
            let mut attempts = attempts.lock().unwrap();
            *attempts += 1;
            let current = *attempts;
            let timeout = timeout.clone();
            async move {
                if current <= 2 {
                    Err(timeout)
                } else {
                    Ok("written")
                }
            }
        }));
        assert_eq!(result, Ok("written"));
        assert_eq!(*attempts.lock().unwrap(), 3);

        let always = || {
            let constraint = constraint.clone();
            async move { Err::<(), Value>(constraint) }
        };
        let failed = futures::executor::block_on(retry_lock_timeout(always));
        assert_eq!(
            failed,
            Err(
                json!({"_tag": "EventSinkWriteError", "eventCount": 1.0, "cause": {"reason": {"_tag": "ConstraintError"}}})
            )
        );
    }

    #[test]
    fn tracks_plan_step_durations_across_transitions() {
        let t0 = at("2026-01-01T00:00:00Z");
        let t1 = at("2026-01-01T00:02:00Z");
        let running =
            with_plan_step_durations(&plan(vec![step("one", "First task", "running")]), None, t0);
        assert_eq!(
            running.steps[0].duration_anchor_at.as_deref(),
            Some("2026-01-01T00:00:00.000Z")
        );

        let completed = with_plan_step_durations(
            &plan(vec![step("one", "First task", "completed")]),
            Some(&running),
            t1,
        );
        assert_eq!(completed.steps[0].duration_ms, Some(120_000.0));
        assert_eq!(completed.steps[0].duration_anchor_at, None);

        let again = with_plan_step_durations(
            &plan(vec![step("one", "First task", "completed")]),
            Some(&completed),
            at("2026-01-01T00:05:00Z"),
        );
        assert_eq!(again.steps[0].duration_ms, Some(120_000.0));

        let changed_text = with_plan_step_durations(
            &plan(vec![step("one", "Another task", "completed")]),
            Some(&completed),
            t1,
        );
        assert_eq!(changed_text.steps[0].duration_ms, None);

        let first = with_plan_step_durations(
            &plan(vec![
                step("a", "A", "completed"),
                step("b", "B", "completed"),
            ]),
            None,
            t1,
        );
        assert_eq!(first.steps[0].duration_ms, None);
        assert_eq!(first.steps[1].duration_ms, None);
    }

    #[test]
    fn resets_pending_and_running_anchors_when_a_step_newly_completes() {
        let running = TodoListPlan {
            fields: Map::new(),
            steps: vec![TodoListPlanStep {
                id: "pending".to_owned(),
                text: "Wait".to_owned(),
                status: "pending".to_owned(),
                duration_ms: None,
                duration_anchor_at: Some("2026-01-01T00:00:00.000Z".to_owned()),
            }],
        };
        let still_pending = with_plan_step_durations(
            &plan(vec![step("pending", "Wait", "pending")]),
            Some(&running),
            at("2026-01-01T00:02:00Z"),
        );
        assert_eq!(
            still_pending.steps[0].duration_anchor_at.as_deref(),
            Some("2026-01-01T00:00:00.000Z")
        );
        let after_completion = with_plan_step_durations(
            &plan(vec![
                step("done", "Done", "completed"),
                step("pending", "Wait", "pending"),
            ]),
            None,
            at("2026-01-01T00:02:00Z"),
        );
        assert_eq!(
            after_completion.steps[1].duration_anchor_at.as_deref(),
            Some("2026-01-01T00:02:00.000Z")
        );
    }

    #[test]
    fn selects_runs_off_the_native_branch() {
        let projection = json!({
            "attempts": [
                {"id": "attempt-1", "providerTurnId": "turn-1"},
                {"id": "attempt-2", "providerTurnId": "turn-2"}
            ],
            "providerTurns": [
                {"id": "turn-1", "nativeTurnRef": {"strength": "strong", "nativeId": "native-1"}},
                {"id": "turn-2", "nativeTurnRef": {"strength": "weak", "nativeId": "native-2"}}
            ],
            "runs": [
                {"id": "run-1", "providerThreadId": "pt", "ordinal": 1, "status": "completed", "activeAttemptId": "attempt-1"},
                {"id": "run-2", "providerThreadId": "pt", "ordinal": 2, "status": "failed", "activeAttemptId": "attempt-2"},
                {"id": "run-3", "providerThreadId": "pt", "ordinal": 3, "status": "completed", "activeAttemptId": "attempt-1"},
                {"id": "run-4", "providerThreadId": "pt", "ordinal": 4, "status": "interrupted", "activeAttemptId": "attempt-1"},
                {"id": "run-5", "providerThreadId": "other", "ordinal": 5, "status": "completed", "activeAttemptId": "attempt-1"},
                {"id": "run-6", "providerThreadId": "pt", "ordinal": 6, "status": "running", "activeAttemptId": "attempt-1"},
                {"id": "run-7", "providerThreadId": "pt", "ordinal": 5, "status": "interrupted", "activeAttemptId": "attempt-2"}
            ]
        });
        let retained: HashSet<String> = ["native-1".to_owned()].into_iter().collect();
        let selected = runs_off_native_branch(RunsOffNativeBranchInput {
            projection: &projection,
            provider_thread_id: "pt",
            retained_native_turn_ids: &retained,
            reporting_run_id: Some("run-3"),
        });
        let ids: Vec<&str> = selected
            .iter()
            .map(|run| run["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["run-7"]);

        let none_retained: HashSet<String> = HashSet::new();
        let all = runs_off_native_branch(RunsOffNativeBranchInput {
            projection: &projection,
            provider_thread_id: "pt",
            retained_native_turn_ids: &none_retained,
            reporting_run_id: Some("run-3"),
        });
        let all_ids: Vec<&str> = all.iter().map(|run| run["id"].as_str().unwrap()).collect();
        assert_eq!(all_ids, vec!["run-1", "run-2", "run-4", "run-7"]);
    }
}
