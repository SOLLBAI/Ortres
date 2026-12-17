use crate::payload_scalars::iso_time;
use crate::shell_thread_rows::ShellThreadRow;
use crate::shell_turn_item::{ProviderFailure, ShellTurnItemDetail, decode_shell_turn_item};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadErrorSummary {
    pub usage_limit_reset_at: Option<String>,
    pub last_error: Option<String>,
    pub last_error_class: Option<String>,
    pub last_error_code: Option<String>,
}

/// `threadErrorSummary`.
pub fn thread_error_summary(
    failure: Option<&ProviderFailure>,
    session_error: Option<&str>,
) -> ThreadErrorSummary {
    let current = match session_error {
        Some(error) if failure.is_none_or(|failure| failure.message != error) => None,
        _ => failure,
    };
    ThreadErrorSummary {
        usage_limit_reset_at: current
            .filter(|failure| failure.class == "usage_limit")
            .and_then(|failure| failure.reset_at.clone()),
        last_error: session_error
            .map(str::to_owned)
            .or_else(|| failure.map(|failure| failure.message.clone())),
        last_error_class: current.map(|failure| failure.class.clone()),
        last_error_code: current.and_then(|failure| failure.code.clone()),
    }
}

/// `shellStatusFromStoredRunStatus`.
pub fn shell_status_from_stored_run_status(status: Option<&str>) -> String {
    match status {
        None => "idle".to_owned(),
        Some(status)
            if matches!(
                status,
                "preparing"
                    | "queued"
                    | "starting"
                    | "running"
                    | "waiting"
                    | "completed"
                    | "interrupted"
                    | "failed"
                    | "cancelled"
                    | "rolled_back"
            ) =>
        {
            status.to_owned()
        }
        Some(_) => "failed".to_owned(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestRunFields {
    pub status: String,
    pub latest_run_id: Option<String>,
    pub latest_run_requested_at: Option<String>,
    pub latest_run_started_at: Option<String>,
    pub latest_run_completed_at: Option<String>,
    pub latest_run_stop_requested: bool,
    pub latest_run_background_wake: bool,
    pub active_run_id: Option<String>,
    pub activity_run_status: Option<String>,
    pub activity_run_started_at: Option<String>,
    pub error: ThreadErrorSummary,
    pub latest_user_message_at: Option<String>,
    pub latest_user_authored_message_at: Option<String>,
    pub has_actionable_proposed_plan: bool,
}

fn nullable_string(value: &Option<String>) -> Value {
    match value {
        Some(value) => Value::String(value.clone()),
        None => Value::Null,
    }
}

impl LatestRunFields {
    /// Keys in the shell wire order: `status`, `latestRunId`, `latestRunRequestedAt`,
    /// `latestRunStartedAt`, `latestRunCompletedAt`, `latestRunStopRequested`, `latestRunBackgroundWake`,
    /// `activeRunId`, `activityRunStatus`, `activityRunStartedAt`, `lastError`, `lastErrorClass`,
    /// `lastErrorCode`, `usageLimitResetAt`, `latestUserMessageAt`, `latestUserAuthoredMessageAt`,
    /// `hasActionableProposedPlan`. `None` becomes `null`.
    pub fn to_shell_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("status".to_owned(), Value::String(self.status.clone()));
        map.insert(
            "latestRunId".to_owned(),
            nullable_string(&self.latest_run_id),
        );
        map.insert(
            "latestRunRequestedAt".to_owned(),
            nullable_string(&self.latest_run_requested_at),
        );
        map.insert(
            "latestRunStartedAt".to_owned(),
            nullable_string(&self.latest_run_started_at),
        );
        map.insert(
            "latestRunCompletedAt".to_owned(),
            nullable_string(&self.latest_run_completed_at),
        );
        map.insert(
            "latestRunStopRequested".to_owned(),
            Value::Bool(self.latest_run_stop_requested),
        );
        map.insert(
            "latestRunBackgroundWake".to_owned(),
            Value::Bool(self.latest_run_background_wake),
        );
        map.insert(
            "activeRunId".to_owned(),
            nullable_string(&self.active_run_id),
        );
        map.insert(
            "activityRunStatus".to_owned(),
            nullable_string(&self.activity_run_status),
        );
        map.insert(
            "activityRunStartedAt".to_owned(),
            nullable_string(&self.activity_run_started_at),
        );
        map.insert(
            "lastError".to_owned(),
            nullable_string(&self.error.last_error),
        );
        map.insert(
            "lastErrorClass".to_owned(),
            nullable_string(&self.error.last_error_class),
        );
        map.insert(
            "lastErrorCode".to_owned(),
            nullable_string(&self.error.last_error_code),
        );
        map.insert(
            "usageLimitResetAt".to_owned(),
            nullable_string(&self.error.usage_limit_reset_at),
        );
        map.insert(
            "latestUserMessageAt".to_owned(),
            nullable_string(&self.latest_user_message_at),
        );
        map.insert(
            "latestUserAuthoredMessageAt".to_owned(),
            nullable_string(&self.latest_user_authored_message_at),
        );
        map.insert(
            "hasActionableProposedPlan".to_owned(),
            Value::Bool(self.has_actionable_proposed_plan),
        );
        Value::Object(map)
    }
}

fn iso_column(value: &Option<String>) -> Option<Option<String>> {
    match value {
        None => Some(None),
        Some(text) => iso_time(&Value::String(text.clone())).map(Some),
    }
}

fn failure_from_item(
    item: Option<&crate::shell_turn_item::ShellTurnItem>,
) -> Option<&ProviderFailure> {
    item.and_then(|item| match &item.detail {
        ShellTurnItemDetail::Error { failure } => Some(failure),
        _ => None,
    })
}

/// `None` when `terminal_failure_payload_json` does not decode or a time column is not a valid time.
pub fn latest_run_fields(row: &ShellThreadRow) -> Option<LatestRunFields> {
    let mut terminal_failure_item = match &row.terminal_failure_payload_json {
        None => None,
        Some(payload) => Some(decode_shell_turn_item(payload)?),
    };
    let mut latest_run_id = row.latest_run_id.clone();
    let mut latest_run_status =
        shell_status_from_stored_run_status(row.latest_run_status.as_deref());
    let mut latest_run_requested_at = iso_column(&row.latest_run_requested_at)?;
    let mut latest_run_started_at = iso_column(&row.latest_run_started_at)?;
    let mut latest_run_completed_at = iso_column(&row.latest_run_completed_at)?;
    let mut latest_run_stop_requested = row.latest_run_stop_requested == 1;
    let mut latest_run_background_wake = row.latest_run_background_wake == 1;

    if row.blocking_run_id.is_some() && row.blocking_failure_payload_json.is_some() {
        let blocking_failure = match &row.blocking_failure_payload_json {
            Some(payload) => decode_shell_turn_item(payload),
            None => None,
        };
        let blocks_queue = thread_error_summary(
            failure_from_item(blocking_failure.as_ref()),
            row.last_error.as_deref(),
        )
        .last_error_class
        .as_deref()
            == Some("usage_limit");
        if blocks_queue && let Some(blocking_failure) = blocking_failure {
            terminal_failure_item = Some(blocking_failure);
            latest_run_id = row.blocking_run_id.clone();
            latest_run_stop_requested = row.blocking_run_stop_requested == 1;
            latest_run_background_wake = row.blocking_run_background_wake == 1;
            latest_run_status = "failed".to_owned();
            latest_run_requested_at = iso_column(&row.blocking_run_requested_at)?;
            latest_run_started_at = iso_column(&row.blocking_run_started_at)?;
            latest_run_completed_at = iso_column(&row.blocking_run_completed_at)?;
        }
    }

    let error = thread_error_summary(
        failure_from_item(terminal_failure_item.as_ref()),
        row.last_error.as_deref(),
    );
    let activity_run_status = row.activity_run_status.clone().filter(|status| {
        matches!(
            status.as_str(),
            "preparing" | "starting" | "running" | "waiting"
        )
    });

    Some(LatestRunFields {
        status: latest_run_status,
        latest_run_id,
        latest_run_requested_at,
        latest_run_started_at,
        latest_run_completed_at,
        latest_run_stop_requested,
        latest_run_background_wake,
        active_run_id: row.active_run_id.clone(),
        activity_run_status,
        activity_run_started_at: iso_column(&row.activity_run_started_at)?,
        error,
        latest_user_message_at: iso_column(&row.latest_user_message_at)?,
        latest_user_authored_message_at: iso_column(&row.latest_user_authored_message_at)?,
        has_actionable_proposed_plan: row.has_actionable_proposed_plan == 1,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn make_row(columns: Value) -> ShellThreadRow {
        let object = columns.as_object().unwrap();
        let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
        let flag = |key: &str| object.get(key).and_then(Value::as_i64).unwrap_or(0);
        ShellThreadRow {
            thread_id: "x".to_owned(),
            payload_json: "{}".to_owned(),
            forked_from_run_source_thread_id: text("forked_from_run_source_thread_id"),
            worktree_path: text("worktree_path"),
            latest_run_id: text("latest_run_id"),
            latest_run_status: text("latest_run_status"),
            latest_run_requested_at: text("latest_run_requested_at"),
            latest_run_started_at: text("latest_run_started_at"),
            latest_run_completed_at: text("latest_run_completed_at"),
            latest_run_stop_requested: flag("latest_run_stop_requested"),
            latest_run_background_wake: flag("latest_run_background_wake"),
            active_run_id: text("active_run_id"),
            active_run_status: text("active_run_status"),
            activity_run_status: text("activity_run_status"),
            activity_run_started_at: text("activity_run_started_at"),
            last_error: text("last_error"),
            terminal_failure_payload_json: text("terminal_failure_payload_json"),
            blocking_run_id: text("blocking_run_id"),
            blocking_run_requested_at: text("blocking_run_requested_at"),
            blocking_run_started_at: text("blocking_run_started_at"),
            blocking_run_completed_at: text("blocking_run_completed_at"),
            blocking_run_stop_requested: flag("blocking_run_stop_requested"),
            blocking_run_background_wake: flag("blocking_run_background_wake"),
            blocking_failure_payload_json: text("blocking_failure_payload_json"),
            pending_request_payload_json: text("pending_request_payload_json"),
            pending_secret_request_payload_json: text("pending_secret_request_payload_json"),
            pending_link_request_payload_json: text("pending_link_request_payload_json"),
            latest_user_message_at: text("latest_user_message_at"),
            latest_user_authored_message_at: text("latest_user_authored_message_at"),
            has_actionable_proposed_plan: flag("has_actionable_proposed_plan"),
        }
    }

    fn shell_json(columns: Value) -> String {
        serde_json::to_string(
            &latest_run_fields(&make_row(columns))
                .unwrap()
                .to_shell_json(),
        )
        .unwrap()
    }

    #[test]
    fn row_a_completed_run() {
        let row = json!({
            "latest_run_id":"ra2","latest_run_status":"completed",
            "latest_run_requested_at":"2026-01-01T00:50:00.000Z",
            "latest_run_started_at":"2026-01-01T00:51:00.000Z",
            "latest_run_completed_at":"2026-01-01T00:55:00.000Z",
            "latest_user_message_at":"2026-01-01T00:50:00.000Z",
            "latest_user_authored_message_at":"2026-01-01T00:10:00.000Z",
            "has_actionable_proposed_plan":1
        });
        let expected = r#"{"status":"completed","latestRunId":"ra2","latestRunRequestedAt":"2026-01-01T00:50:00.000Z","latestRunStartedAt":"2026-01-01T00:51:00.000Z","latestRunCompletedAt":"2026-01-01T00:55:00.000Z","latestRunStopRequested":false,"latestRunBackgroundWake":false,"activeRunId":null,"activityRunStatus":null,"activityRunStartedAt":null,"lastError":null,"lastErrorClass":null,"lastErrorCode":null,"usageLimitResetAt":null,"latestUserMessageAt":"2026-01-01T00:50:00.000Z","latestUserAuthoredMessageAt":"2026-01-01T00:10:00.000Z","hasActionableProposedPlan":true}"#;
        assert_eq!(shell_json(row), expected);
    }

    #[test]
    fn row_b_running_with_activity() {
        let row = json!({
            "latest_run_id":"rb1","latest_run_status":"running",
            "latest_run_requested_at":"2026-01-01T01:10:00.000Z",
            "latest_run_started_at":"2026-01-01T01:11:00.000Z",
            "active_run_id":"rb1","activity_run_status":"running",
            "activity_run_started_at":"2026-01-01T01:12:00.000Z",
            "latest_user_message_at":"2026-01-01T01:10:00.000Z"
        });
        let expected = r#"{"status":"running","latestRunId":"rb1","latestRunRequestedAt":"2026-01-01T01:10:00.000Z","latestRunStartedAt":"2026-01-01T01:11:00.000Z","latestRunCompletedAt":null,"latestRunStopRequested":false,"latestRunBackgroundWake":false,"activeRunId":"rb1","activityRunStatus":"running","activityRunStartedAt":"2026-01-01T01:12:00.000Z","lastError":null,"lastErrorClass":null,"lastErrorCode":null,"usageLimitResetAt":null,"latestUserMessageAt":"2026-01-01T01:10:00.000Z","latestUserAuthoredMessageAt":null,"hasActionableProposedPlan":false}"#;
        assert_eq!(shell_json(row), expected);
    }

    #[test]
    fn row_c_blocked_by_usage_limit_failure() {
        let row: Value = serde_json::from_str(r#"{"latest_run_id":"rc2","latest_run_status":"queued","latest_run_requested_at":"2026-01-01T02:30:00.000Z","last_error":"Rate limited","blocking_run_id":"rc1","blocking_run_requested_at":"2026-01-01T02:10:00.000Z","blocking_run_started_at":"2026-01-01T02:11:00.000Z","blocking_run_completed_at":"2026-01-01T02:20:00.000Z","blocking_failure_payload_json":"{\"threadId\":\"c\",\"runId\":\"rc1\",\"nodeId\":\"nc1\",\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":2,\"status\":\"failed\",\"title\":null,\"startedAt\":null,\"completedAt\":null,\"id\":\"ic2\",\"updatedAt\":\"2026-01-01T02:20:00.000Z\",\"type\":\"error\",\"failure\":{\"class\":\"usage_limit\",\"message\":\"Rate limited\",\"code\":\"rate_limit\",\"retryable\":false,\"resetAt\":\"2026-01-01T07:00:00.000Z\"}}","latest_user_message_at":"2026-01-01T02:30:00.000Z","latest_user_authored_message_at":"2026-01-01T02:30:00.000Z"}"#).unwrap();
        let expected = r#"{"status":"failed","latestRunId":"rc1","latestRunRequestedAt":"2026-01-01T02:10:00.000Z","latestRunStartedAt":"2026-01-01T02:11:00.000Z","latestRunCompletedAt":"2026-01-01T02:20:00.000Z","latestRunStopRequested":false,"latestRunBackgroundWake":false,"activeRunId":null,"activityRunStatus":null,"activityRunStartedAt":null,"lastError":"Rate limited","lastErrorClass":"usage_limit","lastErrorCode":"rate_limit","usageLimitResetAt":"2026-01-01T07:00:00.000Z","latestUserMessageAt":"2026-01-01T02:30:00.000Z","latestUserAuthoredMessageAt":"2026-01-01T02:30:00.000Z","hasActionableProposedPlan":false}"#;
        assert_eq!(shell_json(row), expected);
    }

    #[test]
    fn row_f_background_wake() {
        let row = json!({
            "latest_run_id":"rf2","latest_run_status":"completed",
            "latest_run_requested_at":"2026-01-01T05:30:00.000Z",
            "latest_run_started_at":"2026-01-01T05:30:30.000Z",
            "latest_run_completed_at":"2026-01-01T05:31:00.000Z",
            "latest_run_background_wake":1,
            "latest_user_message_at":"2026-01-01T05:30:00.000Z"
        });
        let expected = r#"{"status":"completed","latestRunId":"rf2","latestRunRequestedAt":"2026-01-01T05:30:00.000Z","latestRunStartedAt":"2026-01-01T05:30:30.000Z","latestRunCompletedAt":"2026-01-01T05:31:00.000Z","latestRunStopRequested":false,"latestRunBackgroundWake":true,"activeRunId":null,"activityRunStatus":null,"activityRunStartedAt":null,"lastError":null,"lastErrorClass":null,"lastErrorCode":null,"usageLimitResetAt":null,"latestUserMessageAt":"2026-01-01T05:30:00.000Z","latestUserAuthoredMessageAt":null,"hasActionableProposedPlan":false}"#;
        assert_eq!(shell_json(row), expected);
    }

    #[test]
    fn row_h_empty_is_idle() {
        let expected = r#"{"status":"idle","latestRunId":null,"latestRunRequestedAt":null,"latestRunStartedAt":null,"latestRunCompletedAt":null,"latestRunStopRequested":false,"latestRunBackgroundWake":false,"activeRunId":null,"activityRunStatus":null,"activityRunStartedAt":null,"lastError":null,"lastErrorClass":null,"lastErrorCode":null,"usageLimitResetAt":null,"latestUserMessageAt":null,"latestUserAuthoredMessageAt":null,"hasActionableProposedPlan":false}"#;
        assert_eq!(shell_json(json!({})), expected);
    }

    #[test]
    fn row_k1_blocked_run_stop_requested() {
        let row: Value = serde_json::from_str(r#"{"latest_run_id":"k1b","latest_run_status":"queued","latest_run_requested_at":"2026-01-01T02:00:00.000Z","blocking_run_id":"k1a","blocking_run_requested_at":"2026-01-01T01:00:00.000Z","blocking_run_started_at":"2026-01-01T01:00:00.000Z","blocking_run_completed_at":"2026-01-01T01:30:00.000Z","blocking_run_stop_requested":1,"blocking_failure_payload_json":"{\"threadId\":\"k1\",\"runId\":\"k1a\",\"nodeId\":\"nk1\",\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":1,\"status\":\"failed\",\"title\":null,\"startedAt\":null,\"completedAt\":null,\"id\":\"e-k1\",\"updatedAt\":\"2026-01-01T01:29:00.000Z\",\"type\":\"error\",\"failure\":{\"class\":\"usage_limit\",\"message\":\"Limit hit\",\"code\":\"rate_limit\",\"retryable\":true,\"resetAt\":\"2026-01-01T09:00:00.000Z\"}}"}"#).unwrap();
        let expected = r#"{"status":"failed","latestRunId":"k1a","latestRunRequestedAt":"2026-01-01T01:00:00.000Z","latestRunStartedAt":"2026-01-01T01:00:00.000Z","latestRunCompletedAt":"2026-01-01T01:30:00.000Z","latestRunStopRequested":true,"latestRunBackgroundWake":false,"activeRunId":null,"activityRunStatus":null,"activityRunStartedAt":null,"lastError":"Limit hit","lastErrorClass":"usage_limit","lastErrorCode":"rate_limit","usageLimitResetAt":"2026-01-01T09:00:00.000Z","latestUserMessageAt":null,"latestUserAuthoredMessageAt":null,"hasActionableProposedPlan":false}"#;
        assert_eq!(shell_json(row), expected);
    }

    #[test]
    fn row_k2_blocking_failure_not_usage_limit_is_ignored() {
        let row: Value = serde_json::from_str(r#"{"latest_run_id":"k2b","latest_run_status":"queued","latest_run_requested_at":"2026-01-01T02:00:00.000Z","blocking_run_id":"k2a","blocking_run_requested_at":"2026-01-01T01:00:00.000Z","blocking_run_started_at":"2026-01-01T01:00:00.000Z","blocking_run_completed_at":"2026-01-01T01:30:00.000Z","blocking_failure_payload_json":"{\"threadId\":\"k2\",\"runId\":\"k2a\",\"nodeId\":\"nk2\",\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":1,\"status\":\"failed\",\"title\":null,\"startedAt\":null,\"completedAt\":null,\"id\":\"e-k2\",\"updatedAt\":\"2026-01-01T01:29:00.000Z\",\"type\":\"error\",\"failure\":{\"class\":\"provider_error\",\"message\":\"Crashed\",\"code\":null,\"retryable\":false}}"}"#).unwrap();
        let expected = r#"{"status":"queued","latestRunId":"k2b","latestRunRequestedAt":"2026-01-01T02:00:00.000Z","latestRunStartedAt":null,"latestRunCompletedAt":null,"latestRunStopRequested":false,"latestRunBackgroundWake":false,"activeRunId":null,"activityRunStatus":null,"activityRunStartedAt":null,"lastError":null,"lastErrorClass":null,"lastErrorCode":null,"usageLimitResetAt":null,"latestUserMessageAt":null,"latestUserAuthoredMessageAt":null,"hasActionableProposedPlan":false}"#;
        assert_eq!(shell_json(row), expected);
    }

    #[test]
    fn row_k3_mismatched_session_error_suppresses_failure_class() {
        let payload = r#"{"threadId":"k3","runId":"k3a","nodeId":"nk3","providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":1,"status":"failed","title":null,"startedAt":null,"completedAt":null,"id":"e-k3","updatedAt":"2026-01-01T01:29:00.000Z","type":"error","failure":{"class":"usage_limit","message":"Limit hit","code":"rate_limit","retryable":true,"resetAt":"2026-01-01T09:00:00.000Z"}}"#;
        let row = json!({
            "latest_run_id":"k3a","latest_run_status":"failed",
            "latest_run_requested_at":"2026-01-01T01:00:00.000Z",
            "latest_run_started_at":"2026-01-01T01:00:00.000Z",
            "latest_run_completed_at":"2026-01-01T01:30:00.000Z",
            "last_error":"Session lost",
            "terminal_failure_payload_json": payload,
            "blocking_run_id":"k3a",
            "blocking_run_requested_at":"2026-01-01T01:00:00.000Z",
            "blocking_run_started_at":"2026-01-01T01:00:00.000Z",
            "blocking_run_completed_at":"2026-01-01T01:30:00.000Z",
            "blocking_failure_payload_json": payload
        });
        let expected = r#"{"status":"failed","latestRunId":"k3a","latestRunRequestedAt":"2026-01-01T01:00:00.000Z","latestRunStartedAt":"2026-01-01T01:00:00.000Z","latestRunCompletedAt":"2026-01-01T01:30:00.000Z","latestRunStopRequested":false,"latestRunBackgroundWake":false,"activeRunId":null,"activityRunStatus":null,"activityRunStartedAt":null,"lastError":"Session lost","lastErrorClass":null,"lastErrorCode":null,"usageLimitResetAt":null,"latestUserMessageAt":null,"latestUserAuthoredMessageAt":null,"hasActionableProposedPlan":false}"#;
        assert_eq!(shell_json(row), expected);
    }

    #[test]
    fn row_k4_interrupted() {
        let row = json!({
            "latest_run_id":"k4a","latest_run_status":"interrupted",
            "latest_run_requested_at":"2026-01-01T01:00:00.000Z",
            "latest_run_started_at":"2026-01-01T01:00:00.000Z",
            "latest_run_completed_at":"2026-01-01T01:30:00.000Z"
        });
        let expected = r#"{"status":"interrupted","latestRunId":"k4a","latestRunRequestedAt":"2026-01-01T01:00:00.000Z","latestRunStartedAt":"2026-01-01T01:00:00.000Z","latestRunCompletedAt":"2026-01-01T01:30:00.000Z","latestRunStopRequested":false,"latestRunBackgroundWake":false,"activeRunId":null,"activityRunStatus":null,"activityRunStartedAt":null,"lastError":null,"lastErrorClass":null,"lastErrorCode":null,"usageLimitResetAt":null,"latestUserMessageAt":null,"latestUserAuthoredMessageAt":null,"hasActionableProposedPlan":false}"#;
        assert_eq!(shell_json(row), expected);
    }

    #[test]
    fn row_k5_blocking_failure_with_unknown_class_does_not_decode() {
        let row: Value = serde_json::from_str(r#"{"latest_run_id":"k5b","latest_run_status":"queued","latest_run_requested_at":"2026-01-01T02:00:00.000Z","blocking_run_id":"k5a","blocking_run_requested_at":"2026-01-01T01:00:00.000Z","blocking_run_started_at":"2026-01-01T01:00:00.000Z","blocking_run_completed_at":"2026-01-01T01:30:00.000Z","blocking_failure_payload_json":"{\"threadId\":\"k5\",\"runId\":\"k5a\",\"nodeId\":\"nk5\",\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":1,\"status\":\"failed\",\"title\":null,\"startedAt\":null,\"completedAt\":null,\"id\":\"e-k5\",\"updatedAt\":\"2026-01-01T01:29:00.000Z\",\"type\":\"error\",\"failure\":{\"class\":\"quota\",\"message\":\"Limit hit\",\"code\":null,\"retryable\":null}}"}"#).unwrap();
        let expected = r#"{"status":"queued","latestRunId":"k5b","latestRunRequestedAt":"2026-01-01T02:00:00.000Z","latestRunStartedAt":null,"latestRunCompletedAt":null,"latestRunStopRequested":false,"latestRunBackgroundWake":false,"activeRunId":null,"activityRunStatus":null,"activityRunStartedAt":null,"lastError":null,"lastErrorClass":null,"lastErrorCode":null,"usageLimitResetAt":null,"latestUserMessageAt":null,"latestUserAuthoredMessageAt":null,"hasActionableProposedPlan":false}"#;
        assert_eq!(shell_json(row), expected);
    }

    #[test]
    fn row_k6_invalid_terminal_failure_payload_returns_none() {
        let row: Value = serde_json::from_str(r#"{"latest_run_id":"k6a","latest_run_status":"failed","latest_run_requested_at":"2026-01-01T01:00:00.000Z","latest_run_started_at":"2026-01-01T01:00:00.000Z","latest_run_completed_at":"2026-01-01T01:30:00.000Z","terminal_failure_payload_json":"{\"threadId\":\"k6\",\"runId\":\"k6a\",\"nodeId\":\"nk6\",\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":1,\"status\":\"failed\",\"title\":null,\"startedAt\":null,\"completedAt\":null,\"id\":\"e-k6\",\"updatedAt\":\"2026-01-01T01:29:00.000Z\",\"type\":\"error\",\"failure\":{\"class\":\"quota\",\"message\":\"Limit hit\",\"code\":null,\"retryable\":null}}","blocking_run_id":"k6a","blocking_run_requested_at":"2026-01-01T01:00:00.000Z","blocking_run_started_at":"2026-01-01T01:00:00.000Z","blocking_run_completed_at":"2026-01-01T01:30:00.000Z","blocking_failure_payload_json":"{\"threadId\":\"k6\",\"runId\":\"k6a\",\"nodeId\":\"nk6\",\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":1,\"status\":\"failed\",\"title\":null,\"startedAt\":null,\"completedAt\":null,\"id\":\"e-k6\",\"updatedAt\":\"2026-01-01T01:29:00.000Z\",\"type\":\"error\",\"failure\":{\"class\":\"quota\",\"message\":\"Limit hit\",\"code\":null,\"retryable\":null}}"}"#).unwrap();
        assert_eq!(latest_run_fields(&make_row(row)), None);
    }

    #[test]
    fn thread_error_summary_cases() {
        let failure = ProviderFailure {
            class: "usage_limit".to_owned(),
            message: "Boom".to_owned(),
            code: Some("c".to_owned()),
            retryable: Some(false),
            reset_at: Some("2026-01-01T07:00:00.000Z".to_owned()),
        };
        assert_eq!(
            thread_error_summary(None, None),
            ThreadErrorSummary {
                usage_limit_reset_at: None,
                last_error: None,
                last_error_class: None,
                last_error_code: None,
            }
        );
        assert_eq!(
            thread_error_summary(Some(&failure), Some("Boom")),
            ThreadErrorSummary {
                usage_limit_reset_at: Some("2026-01-01T07:00:00.000Z".to_owned()),
                last_error: Some("Boom".to_owned()),
                last_error_class: Some("usage_limit".to_owned()),
                last_error_code: Some("c".to_owned()),
            }
        );
        assert_eq!(
            thread_error_summary(Some(&failure), Some("Other")),
            ThreadErrorSummary {
                usage_limit_reset_at: None,
                last_error: Some("Other".to_owned()),
                last_error_class: None,
                last_error_code: None,
            }
        );
        assert_eq!(
            thread_error_summary(None, Some("Session died")),
            ThreadErrorSummary {
                usage_limit_reset_at: None,
                last_error: Some("Session died".to_owned()),
                last_error_class: None,
                last_error_code: None,
            }
        );
        let provider_error = ProviderFailure {
            class: "provider_error".to_owned(),
            message: "Boom".to_owned(),
            code: None,
            retryable: None,
            reset_at: None,
        };
        assert_eq!(
            thread_error_summary(Some(&provider_error), None),
            ThreadErrorSummary {
                usage_limit_reset_at: None,
                last_error: Some("Boom".to_owned()),
                last_error_class: Some("provider_error".to_owned()),
                last_error_code: None,
            }
        );
    }

    #[test]
    fn shell_status_cases() {
        assert_eq!(shell_status_from_stored_run_status(None), "idle");
        for status in [
            "preparing",
            "queued",
            "starting",
            "running",
            "waiting",
            "completed",
            "interrupted",
            "failed",
            "cancelled",
            "rolled_back",
        ] {
            assert_eq!(shell_status_from_stored_run_status(Some(status)), status);
        }
        assert_eq!(shell_status_from_stored_run_status(Some("weird")), "failed");
        assert_eq!(shell_status_from_stored_run_status(Some("")), "failed");
    }
}
