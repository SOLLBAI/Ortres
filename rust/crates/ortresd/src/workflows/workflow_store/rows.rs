//! The rows of `WorkflowStore.ts`. None of them prints: inputs, results and wait tokens can hold
//! secrets.

use std::ops::Deref;

use rusqlite::Row;
use serde_json::Value;

use super::json_value;

/// `waitColumns`.
pub(super) const WAIT_COLUMNS: &str =
    "run_id, name, token, schema_json, request_json, watch_json, deadline, opened_at, woke_json";
/// `summaryColumns`.
pub(super) const SUMMARY_COLUMNS: &str = "run_id, workflow, idempotency_key, version, engine_tag, title, status, detail, result_json, parent_run_id, parent_wait, pauses, held, tags_json, started_at, updated_at, ended_at";

/// A run as lists show it: everything but what it was started with, which can be a whole payload.
#[derive(Clone, PartialEq)]
pub struct RunSummaryRow {
    pub run_id: String,
    pub workflow: String,
    pub idempotency_key: String,
    /// The TypeScript server also ran versions such as 1.5.
    pub version: f64,
    pub engine_tag: String,
    pub title: String,
    /// The run's tags, as a JSON list of text.
    pub tags_json: String,
    /// `running`, `waiting`, `paused`, `completed`, `stopped`, `skipped` or `cancelled`.
    pub status: String,
    pub detail: Option<String>,
    pub result_json: Option<String>,
    pub parent_run_id: Option<String>,
    pub parent_wait: Option<String>,
    pub pauses: i64,
    /// Paused until a person resumes it, whatever the workflow's `resumeAfter` says.
    pub held: i64,
    pub started_at: String,
    pub updated_at: String,
    pub ended_at: Option<String>,
}

impl RunSummaryRow {
    pub(super) fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            run_id: row.get("run_id")?,
            workflow: row.get("workflow")?,
            idempotency_key: row.get("idempotency_key")?,
            version: row.get("version")?,
            engine_tag: row.get("engine_tag")?,
            title: row.get("title")?,
            tags_json: row.get("tags_json")?,
            status: row.get("status")?,
            detail: row.get("detail")?,
            result_json: row.get("result_json")?,
            parent_run_id: row.get("parent_run_id")?,
            parent_wait: row.get("parent_wait")?,
            pauses: row.get("pauses")?,
            held: row.get("held")?,
            started_at: row.get("started_at")?,
            updated_at: row.get("updated_at")?,
            ended_at: row.get("ended_at")?,
        })
    }
}

#[derive(Clone, PartialEq)]
pub struct RunRow {
    pub summary: RunSummaryRow,
    pub input_json: Option<String>,
}

impl RunRow {
    pub(super) fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            summary: RunSummaryRow::read(row)?,
            input_json: row.get("input_json")?,
        })
    }
}

impl Deref for RunRow {
    type Target = RunSummaryRow;

    fn deref(&self) -> &Self::Target {
        &self.summary
    }
}

/// A cancelled run whose cleanup step may still be tried, with that step's tries.
#[derive(Clone, PartialEq)]
pub struct RunToEnd {
    pub run: RunRow,
    pub end_attempts: Option<i64>,
    pub end_ended_at: Option<String>,
}

impl RunToEnd {
    pub(super) fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            run: RunRow::read(row)?,
            end_attempts: row.get("end_attempts")?,
            end_ended_at: row.get("end_ended_at")?,
        })
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct StepRow {
    pub name: String,
    /// `step`, `wait`, `agent`, `ask` or `sleep`.
    pub kind: String,
    /// `running`, `completed` or `failed`.
    pub status: String,
    pub attempts: i64,
    pub detail: Option<String>,
    pub thread_id: Option<String>,
    pub environment_id: Option<String>,
    pub result_json: Option<String>,
    pub said: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
}

impl StepRow {
    pub(super) fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            name: row.get("name")?,
            kind: row.get("kind")?,
            status: row.get("status")?,
            attempts: row.get("attempts")?,
            detail: row.get("detail")?,
            thread_id: row.get("thread_id")?,
            environment_id: row.get("environment_id")?,
            result_json: row.get("result_json")?,
            said: row.get("said")?,
            started_at: row.get("started_at")?,
            ended_at: row.get("ended_at")?,
        })
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct WaitRow {
    pub run_id: String,
    pub name: String,
    pub token: String,
    pub schema_json: String,
    pub request_json: Option<String>,
    pub watch_json: Option<String>,
    pub deadline: Option<String>,
    pub opened_at: String,
    /// What it was woken with, once it has been.
    pub woke_json: Option<String>,
}

impl WaitRow {
    pub(super) fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            run_id: row.get("run_id")?,
            name: row.get("name")?,
            token: row.get("token")?,
            schema_json: row.get("schema_json")?,
            request_json: row.get("request_json")?,
            watch_json: row.get("watch_json")?,
            deadline: row.get("deadline")?,
            opened_at: row.get("opened_at")?,
            woke_json: row.get("woke_json")?,
        })
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ReferenceRow {
    pub kind: String,
    pub key: String,
    pub address_json: String,
    pub title: String,
    pub url: Option<String>,
    pub state: Option<String>,
    pub steps_json: String,
    /// `trigger` or `step`.
    pub origin: String,
}

impl ReferenceRow {
    pub(super) fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            kind: row.get("kind")?,
            key: row.get("key")?,
            address_json: row.get("address_json")?,
            title: row.get("title")?,
            url: row.get("url")?,
            state: row.get("state")?,
            steps_json: row.get("steps_json")?,
            origin: row.get("origin")?,
        })
    }

    pub(super) fn steps(&self) -> rusqlite::Result<Vec<String>> {
        let steps = json_value(&self.steps_json)?;
        let steps = steps.as_array().map(Vec::as_slice).unwrap_or_default();
        Ok(steps
            .iter()
            .filter_map(|step| step.as_str().map(str::to_owned))
            .collect())
    }
}

/// `WorkflowRunReference` of the contracts.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowRunReference {
    pub kind: String,
    pub key: String,
    pub address: Value,
    pub title: String,
    pub url: Option<String>,
    pub state: Option<String>,
    pub steps: Vec<String>,
    pub origin: String,
}

/// `WorkflowCounts` of the contracts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkflowCounts {
    pub needs_you: i64,
    pub active: i64,
    pub total: i64,
}

/// What `latestThread` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestThread {
    pub thread_id: String,
    pub environment_id: Option<String>,
}

/// What `runningThreads` lists: a thread with the step's own turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningThread {
    pub name: String,
    pub thread_id: String,
    pub environment: Option<String>,
    pub turn_id: Option<String>,
}
