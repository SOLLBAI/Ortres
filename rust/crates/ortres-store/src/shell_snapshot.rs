//! Thread shell snapshots, ported from `getShellSnapshot`, `getThreadShell`,
//! `readShellSnapshotRows`, `decodeShellSnapshot`, `shellThreadStateFromRow` and `shellFromState`
//! in `apps/server/src/orchestration-v2/ProjectionStore.ts`. Shells are encoded as
//! `Schema.encodeSync(Schema.toCodecJson(OrchestrationV2ThreadShellSnapshot))` does: keys in the
//! schema's field order, optional keys only where `shellFromState` sets them.

use std::collections::{HashMap, HashSet};

use ortres_shared::js_json;
use rusqlite::Connection;
use serde_json::{Map, Value};

use crate::payload_scalars::iso_time;
use crate::pending_background_work::{
    PendingTurnItem, PendingWorkInput, derive_pending_background_work,
};
use crate::provider_thread_payload::{ShellProviderThread, decode_shell_provider_thread};
use crate::pull_request_links::thread_pull_requests_of;
use crate::shell_count_rows::{
    ShellItemCountRow, ShellRunItemCountRow, ShellRunRow, select_shell_item_counts,
    select_shell_run_item_counts, select_shell_run_rows,
};
use crate::shell_latest_run::{LatestRunFields, latest_run_fields};
use crate::shell_pending_request::pending_runtime_request;
use crate::shell_provider_fields::{active_provider_goal, provider_instance_history};
use crate::shell_thread_rows::{
    ShellLocation, ShellRowOptions, ShellThreadRow, select_shell_thread_rows,
};
use crate::shell_turn_item::{ShellTurnItem, decode_shell_turn_item};
use crate::shell_work_rows::{
    ShellPendingTurnItemRow, ShellProviderThreadRow, select_shell_pending_turn_item_rows,
    select_shell_provider_thread_rows, select_shell_snapshot_sequence,
};
use crate::thread_issues_guest_share::pending_guest_message_count;
use crate::thread_payload::decode_thread_payload;
use crate::thread_wait::derive_blocked_on_thread_wait;
use crate::visible_item_count::{
    CountRun, VisibleCountState, shell_fork_source_ids, visible_item_count,
};

/// `ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION`.
pub const ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION: i64 = 2;

const SAVEPOINT: &str = "ortres_shell_snapshot";

/// The rows one snapshot or thread shell read decodes.
struct ShellRows {
    thread_rows: Vec<ShellThreadRow>,
    run_rows: Vec<ShellRunRow>,
    item_count_rows: Vec<ShellRunItemCountRow>,
    shell_item_count_rows: Vec<ShellItemCountRow>,
    provider_thread_rows: Vec<ShellProviderThreadRow>,
    pending_turn_item_rows: Vec<ShellPendingTurnItemRow>,
}

impl ShellRows {
    /// The rows for a caller that reads their values: half an emoji, which serde_json cannot read,
    /// is U+FFFD. An answer that must have Node's bytes decodes the rows as they are stored.
    fn by_value(mut self) -> Self {
        let threads = self.thread_rows.iter_mut().flat_map(|row| {
            [
                Some(&mut row.payload_json),
                row.terminal_failure_payload_json.as_mut(),
                row.blocking_failure_payload_json.as_mut(),
                row.pending_request_payload_json.as_mut(),
                row.pending_secret_request_payload_json.as_mut(),
                row.pending_link_request_payload_json.as_mut(),
            ]
            .into_iter()
            .flatten()
        });
        let provider_threads = self.provider_thread_rows.iter_mut();
        let turn_items = self.pending_turn_item_rows.iter_mut();
        let payloads = threads
            .chain(provider_threads.map(|row| &mut row.payload_json))
            .chain(turn_items.map(|row| &mut row.payload_json));
        for payload in payloads {
            let has_surrogate = payload.contains(r"\ud") || payload.contains(r"\uD");
            if has_surrogate && let Some(value) = js_json::parse(payload) {
                *payload = value.to_string();
            }
        }
        self
    }
}

/// `ShellThreadState`, holding what `shellFromState` and `visibleItemCountForShell` read.
struct ShellThreadState {
    thread: Value,
    thread_id: String,
    latest: LatestRunFields,
    blocked_on_thread_wait: bool,
    pending_runtime_request: Value,
    pending_background_tasks: Vec<Value>,
    provider_instance_history: Vec<String>,
    goal: Value,
    count: VisibleCountState,
}

/// Runs `read` inside one savepoint, so every statement sees the same database state, like
/// `sql.withTransaction`. Nests inside a transaction the caller already holds.
fn in_read_transaction<T>(connection: &Connection, read: impl FnOnce() -> Option<T>) -> Option<T> {
    connection
        .execute_batch(&format!("SAVEPOINT {SAVEPOINT}"))
        .ok()?;
    let result = read();
    let released = connection
        .execute_batch(&format!("RELEASE {SAVEPOINT}"))
        .is_ok();
    if released { result } else { None }
}

fn active_running_run_ids(thread_rows: &[ShellThreadRow]) -> Vec<String> {
    thread_rows
        .iter()
        .filter(|row| row.active_run_status.as_deref() == Some("running"))
        .filter_map(|row| row.active_run_id.clone())
        .collect()
}

/// The reads after the thread rows: run and run-count rows for the fork sources, then item
/// counts, provider threads and pending turn items for every thread.
fn read_work_rows(connection: &Connection, thread_rows: Vec<ShellThreadRow>) -> Option<ShellRows> {
    let thread_ids: Vec<String> = thread_rows
        .iter()
        .map(|row| row.thread_id.clone())
        .collect();
    let fork_sources: Vec<Option<String>> = thread_rows
        .iter()
        .map(|row| row.forked_from_run_source_thread_id.clone())
        .collect();
    let fork_source_ids = shell_fork_source_ids(&fork_sources);
    let run_rows = select_shell_run_rows(connection, &fork_source_ids)?;
    let item_count_rows = select_shell_run_item_counts(connection, &fork_source_ids)?;
    let shell_item_count_rows = select_shell_item_counts(connection, &thread_ids)?;
    let provider_thread_rows = select_shell_provider_thread_rows(connection, &thread_ids)?;
    let pending_turn_item_rows = select_shell_pending_turn_item_rows(
        connection,
        &thread_ids,
        &active_running_run_ids(&thread_rows),
    )?;
    Some(ShellRows {
        thread_rows,
        run_rows,
        item_count_rows,
        shell_item_count_rows,
        provider_thread_rows,
        pending_turn_item_rows,
    })
}

/// Adds each fork source not read yet, popping from the end of the stack like Node.
fn read_fork_sources(
    connection: &Connection,
    rows_by_thread_id: &mut Vec<(String, ShellThreadRow)>,
    mut pending: Vec<String>,
    is_target: impl Fn(&str) -> bool,
) -> Option<()> {
    while let Some(source_id) = pending.pop() {
        if rows_by_thread_id.iter().any(|(id, _)| *id == source_id) {
            continue;
        }
        let options = ShellRowOptions {
            thread_id: Some(source_id.clone()),
            include_deleted: !is_target(&source_id),
            ..ShellRowOptions::default()
        };
        let Some(source) = select_shell_thread_rows(connection, &options)?
            .into_iter()
            .next()
        else {
            continue;
        };
        if let Some(next) = &source.forked_from_run_source_thread_id {
            pending.push(next.clone());
        }
        rows_by_thread_id.push((source_id, source));
    }
    Some(())
}

/// `readShellSnapshotRows`, plus the ids of the threads the snapshot lists.
fn read_shell_snapshot_rows(
    connection: &Connection,
    options: &ShellRowOptions,
) -> Option<(HashSet<String>, ShellRows, i64)> {
    let worktree_key = options
        .worktree_path
        .as_deref()
        .map(ortres_paths::normalize_project_path_for_comparison);
    let target_rows: Vec<ShellThreadRow> = select_shell_thread_rows(connection, options)?
        .into_iter()
        .filter(|row| match &worktree_key {
            None => true,
            Some(key) => row.worktree_path.as_deref().is_some_and(|path| {
                ortres_paths::normalize_project_path_for_comparison(path) == *key
            }),
        })
        .collect();
    let target_ids: HashSet<String> = target_rows
        .iter()
        .map(|row| row.thread_id.clone())
        .collect();
    let pending: Vec<String> = target_rows
        .iter()
        .filter_map(|row| row.forked_from_run_source_thread_id.clone())
        .collect();
    // A Map keyed by thread id keeps the first row of a duplicated id at its first position.
    let mut rows_by_thread_id: Vec<(String, ShellThreadRow)> = Vec::new();
    for row in target_rows {
        if let Some(existing) = rows_by_thread_id
            .iter_mut()
            .find(|(id, _)| *id == row.thread_id)
        {
            existing.1 = row;
        } else {
            rows_by_thread_id.push((row.thread_id.clone(), row));
        }
    }
    read_fork_sources(connection, &mut rows_by_thread_id, pending, |_| false)?;
    let thread_rows: Vec<ShellThreadRow> =
        rows_by_thread_id.into_iter().map(|(_, row)| row).collect();
    let rows = read_work_rows(connection, thread_rows)?;
    let snapshot_sequence = select_shell_snapshot_sequence(connection)?;
    Some((target_ids, rows, snapshot_sequence))
}

/// `listedThreadStatus` of each row of `select_shell_thread_rows`, without building its shell.
pub fn read_listed_statuses(
    connection: &Connection,
    options: &ShellRowOptions,
) -> Option<Vec<(String, String)>> {
    in_read_transaction(connection, || {
        let thread_rows = select_shell_thread_rows(connection, options)?;
        let thread_ids: Vec<String> = thread_rows
            .iter()
            .map(|row| row.thread_id.clone())
            .collect();
        let provider_thread_rows = select_shell_provider_thread_rows(connection, &thread_ids)?;
        let pending_turn_item_rows = select_shell_pending_turn_item_rows(
            connection,
            &thread_ids,
            &active_running_run_ids(&thread_rows),
        )?;
        let rows = ShellRows {
            thread_rows,
            run_rows: Vec::new(),
            item_count_rows: Vec::new(),
            shell_item_count_rows: Vec::new(),
            provider_thread_rows,
            pending_turn_item_rows,
        };
        let (provider_threads, turn_items) = pending_background_data(&rows)?;
        let mut statuses = Vec::with_capacity(rows.thread_rows.len());
        for row in &rows.thread_rows {
            let thread = decode_thread_payload(&row.payload_json)?;
            let latest = latest_run_fields(row)?;
            let thread_id = string_field(&thread, "id")?.to_owned();
            let latest_run_status = if latest.latest_run_id.is_none() || latest.status == "idle" {
                None
            } else {
                Some(latest.status.as_str())
            };
            let raw_pull_requests = thread
                .get("pullRequests")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice);
            let pending_background_tasks = derive_pending_background_work(&PendingWorkInput {
                latest_run_status,
                has_active_run: row.active_run_id.is_some(),
                active_provider_thread_id: string_field(&thread, "activeProviderThreadId"),
                provider_threads: provider_threads.get(&thread_id).map_or(&[], Vec::as_slice),
                turn_items: turn_items.get(&thread_id).map_or(&[], Vec::as_slice),
                pull_requests: raw_pull_requests,
            });
            let status = if let Some(active) = latest.activity_run_status.as_deref() {
                active
            } else if latest.status != "failed"
                && ortres_shared::agent_awareness::background_work_holds_completion(
                    &pending_background_tasks,
                )
            {
                "waiting"
            } else {
                latest.status.as_str()
            };
            statuses.push((row.thread_id.clone(), status.to_owned()));
        }
        Some(statuses)
    })
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `runMapsByThreadId`, keyed by the rows' thread ids.
type RunMaps = (
    HashMap<String, HashMap<String, CountRun>>,
    HashMap<String, HashMap<String, i64>>,
);

fn run_maps_by_thread_id(rows: &ShellRows) -> Option<RunMaps> {
    let mut runs: HashMap<String, HashMap<String, CountRun>> = HashMap::new();
    for row in &rows.run_rows {
        let rolled_back_at = match &row.rolled_back_at {
            None => None,
            Some(text) => Some(iso_time(&Value::String(text.clone()))?),
        };
        runs.entry(row.thread_id.clone()).or_default().insert(
            row.run_id.clone(),
            CountRun {
                ordinal: row.ordinal,
                rolled_back_at,
            },
        );
    }
    let mut item_counts: HashMap<String, HashMap<String, i64>> = HashMap::new();
    for row in &rows.item_count_rows {
        item_counts
            .entry(row.thread_id.clone())
            .or_default()
            .insert(row.run_id.clone(), row.item_count);
    }
    Some((runs, item_counts))
}

/// `pendingBackgroundDataByThreadId`.
type PendingData = (
    HashMap<String, Vec<ShellProviderThread>>,
    HashMap<String, Vec<PendingTurnItem>>,
);

fn pending_background_data(rows: &ShellRows) -> Option<PendingData> {
    let mut provider_threads: HashMap<String, Vec<ShellProviderThread>> = HashMap::new();
    for row in &rows.provider_thread_rows {
        let provider_thread = decode_shell_provider_thread(&row.payload_json)?;
        let thread_id = if row.thread_id.is_empty() {
            match &provider_thread.app_thread_id {
                Some(id) => id.clone(),
                None => continue,
            }
        } else {
            row.thread_id.clone()
        };
        provider_threads
            .entry(thread_id)
            .or_default()
            .push(provider_thread);
    }
    let mut turn_items: HashMap<String, Vec<PendingTurnItem>> = HashMap::new();
    for row in &rows.pending_turn_item_rows {
        let item = decode_shell_turn_item(&row.payload_json)?;
        turn_items
            .entry(row.thread_id.clone())
            .or_default()
            .push(PendingTurnItem {
                item,
                owning_provider_instance_id: row.owning_provider_instance_id.clone(),
            });
    }
    Some((provider_threads, turn_items))
}

/// `inheritedRunFork`: a run fork that is not a side chat.
fn inherited_run_fork(thread: &Value) -> Option<(String, String)> {
    let forked_from = thread.get("forkedFrom")?;
    if string_field(forked_from, "type") != Some("run") {
        return None;
    }
    let side_chat = thread
        .get("lineage")
        .and_then(|lineage| lineage.get("sideChat"))
        .and_then(Value::as_bool)
        == Some(true);
    if side_chat {
        return None;
    }
    Some((
        string_field(forked_from, "threadId")?.to_owned(),
        string_field(forked_from, "runId")?.to_owned(),
    ))
}

struct StateInputs<'a> {
    runs: &'a HashMap<String, HashMap<String, CountRun>>,
    run_item_counts: &'a HashMap<String, HashMap<String, i64>>,
    item_counts: &'a HashMap<String, (i64, i64)>,
    provider_threads: &'a HashMap<String, Vec<ShellProviderThread>>,
    turn_items: &'a HashMap<String, Vec<PendingTurnItem>>,
}

/// `shellThreadStateFromRow`. `None` when a payload or time does not decode.
fn shell_thread_state(row: &ShellThreadRow, inputs: &StateInputs<'_>) -> Option<ShellThreadState> {
    let thread = decode_thread_payload(&row.payload_json)?;
    let thread_id = string_field(&thread, "id")?.to_owned();
    let pending_request = pending_runtime_request(row)?;
    let latest = latest_run_fields(row)?;
    let active_provider_thread_id = string_field(&thread, "activeProviderThreadId");
    let provider_threads: &[ShellProviderThread] = inputs
        .provider_threads
        .get(&thread_id)
        .map_or(&[], Vec::as_slice);
    let turn_items: &[PendingTurnItem] =
        inputs.turn_items.get(&thread_id).map_or(&[], Vec::as_slice);
    let raw_pull_requests: &[Value] = thread
        .get("pullRequests")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice);
    let latest_run_status = if latest.latest_run_id.is_none() || latest.status == "idle" {
        None
    } else {
        Some(latest.status.as_str())
    };
    let pending_background_tasks = derive_pending_background_work(&PendingWorkInput {
        latest_run_status,
        has_active_run: row.active_run_id.is_some(),
        active_provider_thread_id,
        provider_threads,
        turn_items,
        pull_requests: raw_pull_requests,
    });
    let active_run = match (&row.active_run_id, row.active_run_status.as_deref()) {
        (Some(id), Some("running")) => Some((id.as_str(), "running")),
        _ => None,
    };
    let items: Vec<ShellTurnItem> = turn_items.iter().map(|item| item.item.clone()).collect();
    let blocked_on_thread_wait = derive_blocked_on_thread_wait(active_run, &items);
    let (item_count, runless_item_count) = inputs
        .item_counts
        .get(&thread_id)
        .copied()
        .unwrap_or((0, 0));
    let count = VisibleCountState {
        thread_id: thread_id.clone(),
        created_at: string_field(&thread, "createdAt")?.to_owned(),
        inherited_run_fork: inherited_run_fork(&thread),
        v1_import: string_field(&thread, "historyOrigin") == Some("v1_import"),
        item_count,
        runless_item_count,
        runs_by_id: inputs.runs.get(&row.thread_id).cloned().unwrap_or_default(),
        item_count_by_run_id: inputs
            .run_item_counts
            .get(&row.thread_id)
            .cloned()
            .unwrap_or_default(),
    };
    Some(ShellThreadState {
        provider_instance_history: provider_instance_history(&thread_id, provider_threads),
        goal: active_provider_goal(provider_threads, active_provider_thread_id),
        thread,
        thread_id,
        latest,
        blocked_on_thread_wait,
        pending_runtime_request: pending_request,
        pending_background_tasks,
        count,
    })
}

fn nullable(value: &Option<String>) -> Value {
    value.clone().map_or(Value::Null, Value::String)
}

/// `shellFromState`, encoded with `OrchestrationV2ThreadShell`: keys in the schema's order.
/// `None` when the thread holds only a legacy `linkedPullRequest`, which
/// `thread_pull_requests_of` does not turn into a link.
fn shell_from_state(
    state: &ShellThreadState,
    visible_item_count: i64,
    legacy: LegacyLink,
) -> Option<Value> {
    let thread = &state.thread;
    let pull_requests = match (thread_pull_requests_of(thread), legacy) {
        (Some(pull_requests), _) => pull_requests,
        (None, LegacyLink::Omit) => Value::Array(Vec::new()),
        (None, LegacyLink::Refuse) => return None,
    };
    let latest = &state.latest;
    let field = |key: &str| thread.get(key).cloned().unwrap_or(Value::Null);
    let or_null = |key: &str| match thread.get(key) {
        None | Some(Value::Null) => Value::Null,
        Some(value) => value.clone(),
    };
    let mut shell = Map::new();
    let mut put = |key: &str, value: Value| {
        shell.insert(key.to_owned(), value);
    };
    for key in [
        "createdBy",
        "creationSource",
        "id",
        "projectId",
        "title",
        "providerInstanceId",
        "modelSelection",
        "runtimeMode",
        "interactionMode",
        "branch",
        "worktreePath",
    ] {
        put(key, field(key));
    }
    if let Some(value) = thread.get("linkedPullRequest") {
        put("linkedPullRequest", value.clone());
    }
    put("pullRequests", pull_requests);
    for key in ["branchPullRequest", "issues"] {
        if let Some(value) = thread.get(key) {
            put(key, value.clone());
        }
    }
    for key in ["lineage", "forkedFrom", "activeProviderThreadId"] {
        put(key, field(key));
    }
    for key in [
        "historyOrigin",
        "linkOrigin",
        "delegatedFrom",
        "workflowRun",
        "agentProfileId",
    ] {
        if let Some(value) = thread.get(key) {
            put(key, value.clone());
        }
    }
    put("latestRunId", nullable(&latest.latest_run_id));
    put(
        "latestRunRequestedAt",
        nullable(&latest.latest_run_requested_at),
    );
    put(
        "latestRunStartedAt",
        nullable(&latest.latest_run_started_at),
    );
    put(
        "latestRunCompletedAt",
        nullable(&latest.latest_run_completed_at),
    );
    put(
        "latestRunStopRequested",
        Value::Bool(latest.latest_run_stop_requested),
    );
    put(
        "latestRunBackgroundWake",
        Value::Bool(latest.latest_run_background_wake),
    );
    put("activeRunId", nullable(&latest.active_run_id));
    put(
        "activityRunStartedAt",
        nullable(&latest.activity_run_started_at),
    );
    put("activityRunStatus", nullable(&latest.activity_run_status));
    put(
        "blockedOnThreadWait",
        Value::Bool(state.blocked_on_thread_wait),
    );
    put("status", Value::String(latest.status.clone()));
    put("lastError", nullable(&latest.error.last_error));
    put("lastErrorClass", nullable(&latest.error.last_error_class));
    put("lastErrorCode", nullable(&latest.error.last_error_code));
    put(
        "usageLimitResetAt",
        nullable(&latest.error.usage_limit_reset_at),
    );
    put(
        "pendingRuntimeRequest",
        state.pending_runtime_request.clone(),
    );
    put(
        "pendingGuestMessageCount",
        Value::from(pending_guest_message_count(thread.get("guestShare"))),
    );
    put("latestVisibleMessage", Value::Null);
    put(
        "latestUserMessageAt",
        nullable(&latest.latest_user_message_at),
    );
    put(
        "latestUserAuthoredMessageAt",
        nullable(&latest.latest_user_authored_message_at),
    );
    put(
        "hasActionableProposedPlan",
        Value::Bool(latest.has_actionable_proposed_plan),
    );
    put(
        "pendingBackgroundTasks",
        Value::Array(state.pending_background_tasks.clone()),
    );
    put(
        "providerInstanceHistory",
        Value::Array(
            state
                .provider_instance_history
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    put("goal", state.goal.clone());
    put("itemCount", Value::from(state.count.item_count));
    put("visibleItemCount", Value::from(visible_item_count));
    for key in [
        "createdAt",
        "updatedAt",
        "archivedAt",
        "settledOverride",
        "settledAt",
    ] {
        put(key, field(key));
    }
    for key in [
        "unsettledAt",
        "snoozedUntil",
        "snoozedAt",
        "limitRecovery",
        "pinnedAt",
        "autoSettleDisabledAt",
        "pinOrderKey",
    ] {
        put(key, or_null(key));
    }
    if let Some(value) = thread.get("snoozedIndefinitely") {
        put("snoozedIndefinitely", value.clone());
    }
    if let Some(value) = thread.get("activeOrderKey") {
        put("activeOrderKey", value.clone());
    }
    if let Some(tags) = thread.get("tags").and_then(Value::as_array)
        && !tags.is_empty()
    {
        put("tags", Value::Array(tags.clone()));
    }
    if let Some(group) = thread.get("group").filter(|group| !group.is_null()) {
        put("group", group.clone());
    }
    put("lastVisitedAt", field("lastVisitedAt"));
    for key in ["opens", "titleRegeneration", "lastTitleRegeneration"] {
        put(key, or_null(key));
    }
    put("deletedAt", field("deletedAt"));
    Some(Value::Object(shell))
}

/// Decodes every row into a state, keyed by the decoded thread id like `statesByThreadId`.
fn decode_states(rows: &ShellRows) -> Option<Vec<ShellThreadState>> {
    let (runs, run_item_counts) = run_maps_by_thread_id(rows)?;
    let item_counts: HashMap<String, (i64, i64)> = rows
        .shell_item_count_rows
        .iter()
        .map(|row| {
            (
                row.thread_id.clone(),
                (row.item_count, row.runless_item_count),
            )
        })
        .collect();
    let (provider_threads, turn_items) = pending_background_data(rows)?;
    let inputs = StateInputs {
        runs: &runs,
        run_item_counts: &run_item_counts,
        item_counts: &item_counts,
        provider_threads: &provider_threads,
        turn_items: &turn_items,
    };
    rows.thread_rows
        .iter()
        .map(|row| shell_thread_state(row, &inputs))
        .collect()
}

fn count_states(states: &[ShellThreadState]) -> HashMap<String, VisibleCountState> {
    states
        .iter()
        .map(|state| (state.thread_id.clone(), state.count.clone()))
        .collect()
}

/// What to do with a thread that holds only a legacy `linkedPullRequest`, which
/// `thread_pull_requests_of` does not turn into a link.
#[derive(Clone, Copy)]
enum LegacyLink {
    Refuse,
    Omit,
}

/// The rows of one snapshot, read and not yet decoded.
pub struct ShellSnapshotRead {
    target_ids: HashSet<String>,
    rows: ShellRows,
    snapshot_sequence: i64,
}

impl ShellSnapshotRead {
    /// These rows with half an emoji as U+FFFD, for a caller that reads their values.
    pub fn by_value(self) -> Self {
        Self {
            rows: self.rows.by_value(),
            ..self
        }
    }

    /// `decodeShellSnapshot`: the `OrchestrationV2ThreadShellSnapshot` JSON, or `None` when a
    /// stored payload does not decode (Node fails the read then).
    pub fn decode(self) -> Option<Value> {
        self.decode_with(LegacyLink::Refuse)
    }

    /// [`decode`](Self::decode) for a reader that ignores pull requests: a thread that holds only
    /// the legacy `linkedPullRequest` gets an empty `pullRequests` instead of failing the read.
    pub fn decode_ignoring_pull_requests(self) -> Option<Value> {
        self.decode_with(LegacyLink::Omit)
    }

    fn decode_with(self, legacy: LegacyLink) -> Option<Value> {
        let states = decode_states(&self.rows)?;
        let counts = count_states(&states);
        let mut threads = Vec::new();
        let mut archived_threads = Vec::new();
        for state in states
            .iter()
            .filter(|state| self.target_ids.contains(&state.thread_id))
        {
            let visible = visible_item_count(&state.thread_id, &counts);
            let shell = shell_from_state(state, visible, legacy)?;
            if shell.get("archivedAt").is_none_or(Value::is_null) {
                threads.push(shell);
            } else {
                archived_threads.push(shell);
            }
        }
        let mut snapshot = Map::new();
        snapshot.insert(
            "schemaVersion".to_owned(),
            Value::from(ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION),
        );
        snapshot.insert(
            "snapshotSequence".to_owned(),
            Value::from(self.snapshot_sequence),
        );
        snapshot.insert("threads".to_owned(), Value::Array(threads));
        snapshot.insert("archivedThreads".to_owned(), Value::Array(archived_threads));
        Some(Value::Object(snapshot))
    }
}

/// `readShellSnapshot`: reads the rows in one transaction. The caller decodes them after it has
/// released the connection. `options.thread_id`, `listed_only` and `include_deleted` pass through
/// to the thread row read. `None` when SQLite fails.
pub fn read_shell_snapshot(
    connection: &Connection,
    options: &ShellRowOptions,
) -> Option<ShellSnapshotRead> {
    let (target_ids, rows, snapshot_sequence) =
        in_read_transaction(connection, || read_shell_snapshot_rows(connection, options))?;
    Some(ShellSnapshotRead {
        target_ids,
        rows,
        snapshot_sequence,
    })
}

/// `getShellSnapshot`: [`read_shell_snapshot`], decoded.
pub fn get_shell_snapshot(connection: &Connection, options: &ShellRowOptions) -> Option<Value> {
    read_shell_snapshot(connection, options)?.decode()
}

/// `AgentAwarenessThread`. Awareness reads no timeline counts and no inherited fork history.
fn awareness_thread(state: &ShellThreadState) -> Value {
    let field = |key: &str| state.thread.get(key).cloned().unwrap_or(Value::Null);
    let latest = &state.latest;
    serde_json::json!({
        "id": field("id"),
        "projectId": field("projectId"),
        "creationSource": field("creationSource"),
        "archivedAt": field("archivedAt"),
        "snoozedUntil": field("snoozedUntil"),
        "snoozedAt": field("snoozedAt"),
        "pendingGuestMessageCount": pending_guest_message_count(state.thread.get("guestShare")),
        "activeRunId": nullable(&latest.active_run_id),
        "latestRunId": nullable(&latest.latest_run_id),
        "hasActionableProposedPlan": latest.has_actionable_proposed_plan,
        "title": field("title"),
        "lineage": field("lineage"),
        "modelSelection": field("modelSelection"),
        "settledOverride": field("settledOverride"),
        "updatedAt": field("updatedAt"),
        "status": latest.status,
        "activityRunStatus": nullable(&latest.activity_run_status),
        "latestRunCompletedAt": nullable(&latest.latest_run_completed_at),
        "latestRunStopRequested": latest.latest_run_stop_requested,
        "latestRunBackgroundWake": latest.latest_run_background_wake,
        "pendingRuntimeRequest": state.pending_runtime_request,
        "pendingBackgroundTasks": state.pending_background_tasks,
    })
}

/// `getAgentAwarenessSnapshot`: `{ snapshotSequence, threads }` of the listed active threads, or of
/// `thread_id` alone, by value. `None` as [`get_shell_snapshot`].
pub fn get_agent_awareness_snapshot(
    connection: &Connection,
    thread_id: Option<&str>,
) -> Option<Value> {
    let options = match thread_id {
        Some(thread_id) => ShellRowOptions {
            thread_id: Some(thread_id.to_owned()),
            ..ShellRowOptions::default()
        },
        None => ShellRowOptions {
            location: Some(ShellLocation::Active),
            listed_only: true,
            ..ShellRowOptions::default()
        },
    };
    let (rows, snapshot_sequence) = in_read_transaction(connection, || {
        let thread_rows = select_shell_thread_rows(connection, &options)?;
        let ids: Vec<String> = thread_rows
            .iter()
            .map(|row| row.thread_id.clone())
            .collect();
        let provider_thread_rows = select_shell_provider_thread_rows(connection, &ids)?;
        let pending_turn_item_rows = select_shell_pending_turn_item_rows(
            connection,
            &ids,
            &active_running_run_ids(&thread_rows),
        )?;
        let rows = ShellRows {
            thread_rows,
            run_rows: Vec::new(),
            item_count_rows: Vec::new(),
            shell_item_count_rows: Vec::new(),
            provider_thread_rows,
            pending_turn_item_rows,
        };
        Some((rows, select_shell_snapshot_sequence(connection)?))
    })?;
    let states = decode_states(&rows.by_value())?;
    let threads: Vec<Value> = states.iter().map(awareness_thread).collect();
    Some(serde_json::json!({
        "snapshotSequence": snapshot_sequence,
        "threads": threads,
    }))
}

/// `getThreadShell`: `Some(Some(shell))`, `Some(None)` when the thread is not stored or is deleted,
/// and `None` when SQLite fails or a payload does not decode.
pub fn get_thread_shell(connection: &Connection, thread_id: &str) -> Option<Option<Value>> {
    let Some(rows) = read_thread_shell_rows(connection, thread_id)? else {
        return Some(None);
    };
    decode_thread_shell(&rows, thread_id)
}

/// [`get_thread_shell`] with half an emoji as U+FFFD, for a caller that reads its values.
pub fn get_thread_shell_by_value(
    connection: &Connection,
    thread_id: &str,
) -> Option<Option<Value>> {
    let Some(rows) = read_thread_shell_rows(connection, thread_id)? else {
        return Some(None);
    };
    decode_thread_shell(&rows.by_value(), thread_id)
}

fn read_thread_shell_rows(connection: &Connection, thread_id: &str) -> Option<Option<ShellRows>> {
    in_read_transaction(connection, || {
        let mut rows_by_thread_id: Vec<(String, ShellThreadRow)> = Vec::new();
        read_fork_sources(
            connection,
            &mut rows_by_thread_id,
            vec![thread_id.to_owned()],
            |id| id == thread_id,
        )?;
        if !rows_by_thread_id.iter().any(|(id, _)| id == thread_id) {
            return Some(None);
        }
        let thread_rows = rows_by_thread_id.into_iter().map(|(_, row)| row).collect();
        read_work_rows(connection, thread_rows).map(Some)
    })
}

fn decode_thread_shell(rows: &ShellRows, thread_id: &str) -> Option<Option<Value>> {
    let states = decode_states(rows)?;
    let counts = count_states(&states);
    match states.iter().find(|state| state.thread_id == thread_id) {
        None => Some(None),
        Some(state) => {
            let visible = visible_item_count(thread_id, &counts);
            shell_from_state(state, visible, LegacyLink::Refuse).map(Some)
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::shell_thread_rows::ShellLocation;
    use pretty_assertions::assert_eq;

    // Recorded by `rust/fixtures/golden/shell_snapshot/generate.mts`: the DDL of a database built
    // by the real migrations, each world's rows, and Node's encoded `getShellSnapshot` output.
    const SCHEMA: &str = include_str!("../../../fixtures/golden/shell_snapshot/schema.sql");
    const WORLD: &str = include_str!("../../../fixtures/golden/shell_snapshot/world.sql");
    const WORLD2: &str = include_str!("../../../fixtures/golden/shell_snapshot/world2.sql");

    fn open(world: &str) -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection.execute_batch(world).unwrap();
        connection
    }

    fn golden(name: &str) -> String {
        let path = format!(
            "{}/../../fixtures/golden/shell_snapshot/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        // The files are formatted by `vp fmt`; parsing keeps their key order (`preserve_order`),
        // so the comparison is still exact JSON text.
        let text = std::fs::read_to_string(path).unwrap();
        render(&serde_json::from_str::<Value>(&text).unwrap())
    }

    fn render(value: &Value) -> String {
        serde_json::to_string(value).unwrap()
    }

    fn cases(
        family_of: &str,
        worktree: &str,
        thread_ids: &[&str],
    ) -> Vec<(&'static str, ShellRowOptions)> {
        vec![
            ("default", ShellRowOptions::default()),
            (
                "active",
                ShellRowOptions {
                    location: Some(ShellLocation::Active),
                    ..ShellRowOptions::default()
                },
            ),
            (
                "archive",
                ShellRowOptions {
                    location: Some(ShellLocation::Archive),
                    ..ShellRowOptions::default()
                },
            ),
            (
                "project",
                ShellRowOptions {
                    project_id: Some("project:two".to_owned()),
                    ..ShellRowOptions::default()
                },
            ),
            (
                "family",
                ShellRowOptions {
                    family_of: Some(family_of.to_owned()),
                    ..ShellRowOptions::default()
                },
            ),
            (
                "worktree",
                ShellRowOptions {
                    worktree_path: Some(worktree.to_owned()),
                    ..ShellRowOptions::default()
                },
            ),
            (
                "thread_ids",
                ShellRowOptions {
                    thread_ids: Some(thread_ids.iter().map(|id| (*id).to_owned()).collect()),
                    ..ShellRowOptions::default()
                },
            ),
        ]
    }

    fn check_world(name: &str, world: &str, options: Vec<(&str, ShellRowOptions)>) {
        let connection = open(world);
        for (case, options) in options {
            let snapshot = get_shell_snapshot(&connection, &options).unwrap();
            assert_eq!(
                render(&snapshot),
                golden(&format!("{name}_{case}")),
                "{name} {case}"
            );
        }
    }

    #[test]
    fn shell_snapshot_world_matches_node() {
        check_world(
            "world",
            WORLD,
            cases("b", "c:/repo/wt-a", &["h", "a", "g", "zz"]),
        );
    }

    #[test]
    fn shell_snapshot_world2_matches_node() {
        check_world("world2", WORLD2, cases("p3", "/srv/p", &["p3", "k4"]));
    }

    #[test]
    fn shell_snapshot_world_spot_checks() {
        let connection = open(WORLD);
        let snapshot = get_shell_snapshot(&connection, &ShellRowOptions::default()).unwrap();
        assert_eq!(snapshot["schemaVersion"], 2);
        assert_eq!(snapshot["snapshotSequence"], 12);
        let ids = |key: &str| -> Vec<String> {
            snapshot[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|shell| shell["id"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(ids("threads"), ["a", "b", "c", "d", "e", "h"]);
        assert_eq!(ids("archivedThreads"), ["f"]);
        let shell = |id: &str| -> Value {
            snapshot["threads"]
                .as_array()
                .unwrap()
                .iter()
                .chain(snapshot["archivedThreads"].as_array().unwrap())
                .find(|shell| shell["id"] == id)
                .unwrap()
                .clone()
        };
        let c = shell("c");
        assert_eq!(c["status"], "failed");
        assert_eq!(c["lastErrorClass"], "usage_limit");
        assert_eq!(c["usageLimitResetAt"], "2026-01-01T07:00:00.000Z");
        let d = shell("d");
        assert_eq!(d["pendingRuntimeRequest"]["id"], "id1");
        assert_eq!(d["pendingRuntimeRequest"]["userOnly"], true);
        assert_eq!(
            render(&d["pendingBackgroundTasks"]),
            r#"[{"taskId":"bg-9","description":"Indexing repo","kind":"background_task"},{"taskId":"bash-7","description":"Dev server","kind":"command"},{"taskId":"sa-x","description":"Look into the flaky test","kind":"subagent","providerInstanceId":"claudeAgent","childThreadId":"b"}]"#
        );
        let f = shell("f");
        assert_eq!(f["pendingGuestMessageCount"], 2);
        assert_eq!(f["latestRunBackgroundWake"], true);
        for (id, count) in [
            ("a", 3),
            ("b", 1),
            ("c", 2),
            ("d", 6),
            ("e", 0),
            ("f", 2),
            ("h", 6),
        ] {
            assert_eq!(shell(id)["visibleItemCount"], count, "{id}");
        }
        assert_eq!(
            render(&shell("a")["providerInstanceHistory"]),
            r#"["claudeAgent","codex"]"#
        );
        assert_eq!(
            render(&shell("d")["providerInstanceHistory"]),
            r#"["codex","claudeAgent"]"#
        );
        assert_eq!(
            render(&shell("a")["goal"]),
            r#"{"objective":"Ship the fix","status":"active","tokensUsed":120}"#
        );
    }

    fn check_thread_shells(name: &str, world: &str) {
        let connection = open(world);
        let expected: Value =
            serde_json::from_str(&golden(&format!("{name}_thread_shells"))).unwrap();
        let snapshot = get_shell_snapshot(&connection, &ShellRowOptions::default()).unwrap();
        for (id, shell) in expected.as_object().unwrap() {
            let actual = get_thread_shell(&connection, id).unwrap();
            assert_eq!(
                render(&actual.clone().unwrap_or(Value::Null)),
                render(shell),
                "{name} {id}"
            );
            // Every listed thread's shell equals its shell in the default snapshot.
            if let Some(actual) = actual {
                let listed = snapshot["threads"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .chain(snapshot["archivedThreads"].as_array().unwrap())
                    .find(|listed| listed["id"] == actual["id"]);
                if let Some(listed) = listed {
                    assert_eq!(render(&actual), render(listed), "{name} {id} in snapshot");
                }
            }
        }
        assert_eq!(get_thread_shell(&connection, "unknown"), Some(None));
    }

    #[test]
    fn shell_snapshot_thread_shells_match_node() {
        check_thread_shells("world", WORLD);
        check_thread_shells("world2", WORLD2);
    }

    #[test]
    fn shell_snapshot_deleted_thread_has_no_shell() {
        let connection = open(WORLD);
        assert_eq!(get_thread_shell(&connection, "g"), Some(None));
    }

    #[test]
    fn shell_snapshot_reads_inside_a_caller_transaction() {
        let connection = open(WORLD);
        connection.execute_batch("BEGIN").unwrap();
        let snapshot = get_shell_snapshot(&connection, &ShellRowOptions::default()).unwrap();
        connection.execute_batch("COMMIT").unwrap();
        assert_eq!(render(&snapshot), golden("world_default"));
    }

    #[test]
    fn shell_snapshot_provider_thread_without_thread_id_uses_app_thread_id() {
        let rows = ShellRows {
            thread_rows: Vec::new(),
            run_rows: Vec::new(),
            item_count_rows: Vec::new(),
            shell_item_count_rows: Vec::new(),
            provider_thread_rows: vec![
                ShellProviderThreadRow {
                    thread_id: String::new(),
                    payload_json: provider_thread_payload("pt-1", r#""a""#),
                },
                ShellProviderThreadRow {
                    thread_id: String::new(),
                    payload_json: provider_thread_payload("pt-2", "null"),
                },
            ],
            pending_turn_item_rows: Vec::new(),
        };
        let (provider_threads, _) = pending_background_data(&rows).unwrap();
        assert_eq!(provider_threads.len(), 1);
        assert_eq!(provider_threads["a"][0].id, "pt-1");
    }

    fn provider_thread_payload(id: &str, app_thread_id: &str) -> String {
        format!(
            r#"{{"id":"{id}","driver":"codex","providerInstanceId":"codex","providerSessionId":null,"appThreadId":{app_thread_id},"ownerNodeId":null,"nativeThreadRef":null,"nativeConversationHeadRef":null,"status":"idle","firstRunOrdinal":null,"lastRunOrdinal":null,"handoffIds":[],"forkedFrom":null,"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:00:00.000Z"}}"#
        )
    }

    fn edit(connection: &Connection, from: &str, to: &str) {
        for table in [
            "threads",
            "provider_threads",
            "turn_items",
            "provider_sessions",
        ] {
            connection
                .execute(
                    &format!(
                        "UPDATE orchestration_v2_projection_{table}
                         SET payload_json = replace(payload_json, ?1, ?2)"
                    ),
                    [from, to],
                )
                .unwrap();
        }
    }

    /// Node answers these rows too, with the half where U+FFFD stands here.
    #[test]
    fn half_an_emoji_in_any_row_is_read_by_value() {
        let thread_row = "Thread d";
        let provider_thread_row = "Indexing repo";
        let pending_request_row = "Link the build box";
        let running_item_row = "Dev server";
        for text in [
            thread_row,
            provider_thread_row,
            pending_request_row,
            running_item_row,
        ] {
            let connection = open(WORLD);
            let read = || read_shell_snapshot(&connection, &ShellRowOptions::default()).unwrap();
            edit(&connection, text, r"cut \ud83d");
            assert_eq!(read().decode(), None, "{text}");
            assert_eq!(get_thread_shell(&connection, "d"), None, "{text}");
            let list = read().by_value().decode();
            let shell = get_thread_shell_by_value(&connection, "d");
            let awareness = get_agent_awareness_snapshot(&connection, None);

            edit(&connection, r"\ud83d", "\u{fffd}");
            assert!(list.is_some() && list == read().decode(), "{text}");
            assert_eq!(shell, get_thread_shell(&connection, "d"), "{text}");
            assert_eq!(awareness, get_agent_awareness_snapshot(&connection, None));
        }
    }

    /// The column is not JSON any more, and each byte of the half is U+FFFD. Compared by hand with
    /// Node's shell of this row; no fixture records it.
    #[test]
    fn a_session_error_cut_inside_an_emoji_is_shown() {
        let connection = open(WORLD);
        connection
            .execute_batch(
                r#"INSERT INTO orchestration_v2_projection_provider_sessions
                     (provider_session_id, provider, provider_instance_id, status, updated_at,
                      payload_json)
                   VALUES ('ps', 'codex', 'codex', 'error', '2026-01-01T00:00:00.000Z',
                     '{"lastError":"cut \ud83d"}');
                   INSERT INTO orchestration_v2_projection_provider_session_bindings
                     (provider_session_id, thread_id) VALUES ('ps', 'a');"#,
            )
            .unwrap();
        let shell = get_thread_shell(&connection, "a").unwrap().unwrap();
        assert_eq!(shell["lastError"], "cut \u{fffd}\u{fffd}\u{fffd}");
    }
}
