#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! Port of `apps/server/src/orchestration-v2/ProviderEventIngestor.ts` lines 215–894 (part 2:
//! `layer`, with `normalize` and `ingestNormalized`).

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use ortres_provider::adapter_event::{
    OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass,
    OrchestrationV2ProviderRetry,
};
use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use ortres_provider::provider_failure::{
    ProviderFailureTurnItemInput, make_provider_failure_turn_item,
};
use ortres_shared::agent_scope::AgentScopeShape;
use ortres_store::control_reads::ControlReadError;
use ortres_store::control_reads::single_records::{
    find_thread, get_pending_native_user_inputs, get_plan, get_run, get_thread, get_turn_item,
    is_node_stored,
};
use ortres_store::domain_event::normalize_domain_event;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_projection_wire::bound_file_change_for_storage;
use ortres_store::thread_records::rewind::get_rewind_records;
use rusqlite::Connection;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use tokio::task::JoinSet;

use super::{
    BoxFuture, ProviderEventIngestInput, ProviderEventIngestorV2Error,
    ProviderEventIngestorV2Shape, ProviderEventNormalizeError, ProviderEventPublishError,
    RunsOffNativeBranchInput, TodoListPlan, retry_lock_timeout, runs_off_native_branch,
    with_plan_step_durations,
};
use crate::event_sink::EventSinkWriteError;
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::{
    ConditionalWriteResult, WriteIfProviderThreadOwnerInput, WriteIfRunCurrentInput,
    WriteWithEffectsInput,
};
use crate::model_switch::{ModelSelection, model_selections_equal};
use crate::sql_client::{Clock, SqlClient};
use crate::thread_command_executor::ThreadCommandExecutor;
use crate::tool_output_image_bytes::strip_unserved_tool_output_image_bytes;

/// An error as the `cause` of the ingestor's errors holds it.
type Caused<T> = Result<T, Value>;
type Written<'a, T> = futures::future::BoxFuture<'a, Result<T, EventSinkWriteError>>;

/// The writes of `EventSinkV2` the ingestor makes.
pub trait ProviderEventSink: Send + Sync {
    fn write(&self, input: WriteWithEffectsInput) -> Written<'_, Vec<Value>>;
    fn write_if_run_current(
        &self,
        input: WriteIfRunCurrentInput,
    ) -> Written<'_, ConditionalWriteResult>;
    fn write_if_provider_thread_owner(
        &self,
        input: WriteIfProviderThreadOwnerInput,
    ) -> Written<'_, ConditionalWriteResult>;
}

impl ProviderEventSink for SqlEventSink {
    fn write(&self, input: WriteWithEffectsInput) -> Written<'_, Vec<Value>> {
        Box::pin(SqlEventSink::write(self, input))
    }

    fn write_if_run_current(
        &self,
        input: WriteIfRunCurrentInput,
    ) -> Written<'_, ConditionalWriteResult> {
        Box::pin(SqlEventSink::write_if_run_current(self, input))
    }

    fn write_if_provider_thread_owner(
        &self,
        input: WriteIfProviderThreadOwnerInput,
    ) -> Written<'_, ConditionalWriteResult> {
        Box::pin(SqlEventSink::write_if_provider_thread_owner(self, input))
    }
}

/// `snapshot` of a `ProviderInstance`, as far as the ingestor reads it.
#[derive(Clone)]
pub struct ProviderInstanceSnapshot {
    /// `getSnapshot`: the encoded `ServerProvider`.
    pub get_snapshot: Arc<dyn Fn() -> BoxFuture<Value> + Send + Sync>,
    /// `refreshUsage`; `None` where the provider has no usage refresh.
    pub refresh_usage: Option<Arc<dyn Fn() -> BoxFuture<Result<(), String>> + Send + Sync>>,
}

/// `ProviderInstanceRegistry.getInstance`.
pub type GetInstance =
    Arc<dyn Fn(String) -> BoxFuture<Option<ProviderInstanceSnapshot>> + Send + Sync>;
/// `GitVcsDriver.resolveBranchName(cwd, refName)`.
pub type ResolveBranchName =
    Arc<dyn Fn(String, String) -> BoxFuture<Result<Option<String>, String>> + Send + Sync>;
/// `UsageLimitResetFallback.resetAt(driver, endpoint, model)`.
pub type UsageLimitResetAt =
    Arc<dyn Fn(String, String, Option<String>) -> BoxFuture<Option<String>> + Send + Sync>;

/// The default of the `UsageLimitResetFallback` reference.
pub fn no_usage_limit_reset() -> UsageLimitResetAt {
    Arc::new(|_, _, _| Box::pin(async { None }))
}

/// What `layer` reads from its environment.
#[derive(Clone)]
pub struct ProviderEventIngestorServices {
    pub event_sink: Arc<dyn ProviderEventSink>,
    /// The projections, on the connection `event_sink` writes to.
    pub projections: SqlClient,
    pub resolve_branch_name: ResolveBranchName,
    pub thread_commands: Arc<ThreadCommandExecutor>,
    pub agent_scope: Arc<dyn AgentScopeShape>,
    pub get_instance: GetInstance,
    pub usage_limit_reset_at: UsageLimitResetAt,
    pub now: Clock,
}

/// `ProviderEventIngestorV2`. Dropping the last clone ends the usage refreshes it started.
#[derive(Clone)]
pub struct ProviderEventIngestorV2 {
    services: Arc<ProviderEventIngestorServices>,
    refreshes: Arc<Mutex<JoinSet<()>>>,
}

/// `layer`.
pub fn layer(services: ProviderEventIngestorServices) -> ProviderEventIngestorV2 {
    ProviderEventIngestorV2 {
        services: Arc::new(services),
        refreshes: Arc::default(),
    }
}

/// `payloadInput` of `makeDomainEvent`.
#[derive(Default)]
struct DomainEventInput<'a> {
    event_type: &'a str,
    payload: Value,
    thread_id: Option<&'a str>,
    run_id: Option<&'a str>,
    node_id: Option<&'a str>,
    occurred_at: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunCurrentGuard {
    run_id: String,
    active_attempt_id: String,
    expected_status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderThreadOwnerGuard {
    provider_thread_id: String,
    run_id: String,
    active_attempt_id: String,
    expected_last_run_ordinal: i64,
}

pub(crate) fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `{ ...value, ...fields }`.
pub(crate) fn with<const N: usize>(mut value: Value, fields: [(&str, Value); N]) -> Value {
    if let Some(object) = value.as_object_mut() {
        for (key, field) in fields {
            object.insert(key.to_owned(), field);
        }
    }
    value
}

fn schema_error(message: impl std::fmt::Display) -> Value {
    json!({ "_tag": "SchemaError", "message": message.to_string() })
}

fn decode<T: DeserializeOwned>(value: &Value) -> Caused<T> {
    T::deserialize(value).map_err(schema_error)
}

fn required<'a>(value: &'a Value, key: &str) -> Caused<&'a str> {
    text(value, key).ok_or_else(|| schema_error(format!("Missing key at [\"{key}\"]")))
}

pub(crate) fn read_error(error: ControlReadError) -> Value {
    let (tag, thread_id) = match &error {
        ControlReadError::ThreadNotFound(error) => {
            ("ProjectionStoreThreadNotFoundError", &error.thread_id)
        }
        ControlReadError::Read(error) => ("ProjectionStoreReadError", &error.thread_id),
    };
    json!({ "_tag": tag, "threadId": thread_id, "message": error.to_string() })
}

/// The sink reports SQLite's own code; `retryLockTimeout` reads the reason Effect's
/// `classifySqliteError` gives it.
pub(crate) fn write_error(error: EventSinkWriteError) -> Value {
    const SQLITE_BUSY: i64 = 5;
    const SQLITE_LOCKED: i64 = 6;
    let message = error.message();
    let mut cause = error.cause;
    let code = (cause.as_ref())
        .and_then(|cause| cause.get("errcode"))
        .and_then(Value::as_i64)
        .map(|code| code & 0xff);
    if matches!(code, Some(SQLITE_BUSY | SQLITE_LOCKED)) {
        cause = cause.map(|cause| with(cause, [("reason", json!({ "_tag": "LockTimeoutError" }))]));
    }
    let mut value = json!({
        "_tag": "EventSinkWriteError",
        "eventCount": error.event_count,
        "message": message,
    });
    if let Some(command_id) = error.command_id {
        value["commandId"] = Value::String(command_id);
    }
    if let Some(cause) = cause {
        value["cause"] = cause;
    }
    value
}

/// `modelSelectionsEqual` on encoded selections.
fn selections_equal(left: Option<&Value>, right: Option<&Value>) -> bool {
    let selection = |value: Option<&Value>| ModelSelection::deserialize(value?).ok();
    match (selection(left), selection(right)) {
        (Some(left), Some(right)) => model_selections_equal(&left, &right),
        _ => false,
    }
}

/// `reportedSelection`: the selection a subagent reports for `thread`.
fn reported_selection(subagent: &Value, thread: &Value) -> Value {
    if let Some(selection) = subagent.get("modelSelection") {
        return selection.clone();
    }
    let current = &thread["modelSelection"];
    match text(subagent, "model") {
        Some(model) if text(current, "model") != Some(model) => {
            json!({ "instanceId": current["instanceId"], "model": model })
        }
        _ => current.clone(),
    }
}

fn retained_ids(event: &Value) -> HashSet<&str> {
    (event.get("retainedRuntimeRequestIds"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn publish_error(
    input: &ProviderEventIngestInput,
    event_count: usize,
) -> impl Fn(Value) -> ProviderEventIngestorV2Error + '_ {
    move |cause| {
        ProviderEventIngestorV2Error::Publish(ProviderEventPublishError::new(
            &input.provider_session_id,
            event_count as f64,
            Some(cause),
        ))
    }
}

impl ProviderEventIngestorV2 {
    fn now_iso(&self) -> String {
        format_iso_millis((self.services.now)())
    }

    async fn read<T: Send>(
        &self,
        read: impl FnOnce(&Connection) -> Result<T, ControlReadError> + Send,
    ) -> Caused<T> {
        self.services
            .projections
            .run(read)
            .await
            .map_err(read_error)
    }

    /// `getThread` with `ProjectionStoreThreadNotFoundError` caught.
    async fn thread(&self, thread_id: &str) -> Caused<Option<Value>> {
        self.read(|connection| find_thread(connection, thread_id))
            .await
    }

    fn make_domain_event(
        &self,
        input: &ProviderEventIngestInput,
        event: DomainEventInput<'_>,
    ) -> Caused<Value> {
        let thread_id = event.thread_id.unwrap_or(&input.thread_id);
        let id = allocate::event(allocate::EventInput {
            thread_id: Some(thread_id),
            provider_session_id: Some(&input.provider_session_id),
            ..Default::default()
        });
        let occurred_at = match event.occurred_at {
            Some(occurred_at) => occurred_at.to_owned(),
            None => self.now_iso(),
        };
        let fields = [
            ("id", Some(id.as_str())),
            ("type", Some(event.event_type)),
            ("threadId", Some(thread_id)),
            ("runId", event.run_id.or(input.run_id.as_deref())),
            ("nodeId", event.node_id.or(input.node_id.as_deref())),
            ("driver", text(&input.event, "driver")),
            ("providerInstanceId", Some(&input.provider_instance_id)),
            ("rawEventId", input.raw_event_id.as_deref()),
            ("occurredAt", Some(&occurred_at)),
        ];
        let mut encoded: Map<String, Value> = (fields.into_iter())
            .filter_map(|(key, value)| Some((key.to_owned(), Value::from(value?))))
            .collect();
        encoded.insert("payload".to_owned(), event.payload);
        normalize_domain_event(&Value::Object(encoded)).map_err(schema_error)
    }

    /// `dismissNativeUserInputs`.
    async fn dismiss_native_user_inputs(
        &self,
        input: &ProviderEventIngestInput,
        provider_turn_id: &str,
        thread_id: &str,
        kept: &HashSet<&str>,
    ) -> Caused<Vec<Value>> {
        let pending = self
            .read(|connection| {
                get_pending_native_user_inputs(connection, thread_id, provider_turn_id)
            })
            .await?;
        let now = self.now_iso();
        let is_kept = |id: Option<&str>| id.is_some_and(|id| kept.contains(id));
        let mut events = Vec::new();
        for request in pending.runtime_requests {
            if is_kept(text(&request, "id")) {
                continue;
            }
            let node_id = text(&request, "nodeId").map(str::to_owned);
            events.push(self.make_domain_event(
                input,
                DomainEventInput {
                    event_type: "runtime-request.updated",
                    thread_id: Some(thread_id),
                    node_id: node_id.as_deref(),
                    payload: with(
                        request,
                        [("status", json!("cancelled")), ("resolvedAt", json!(now))],
                    ),
                    ..Default::default()
                },
            )?);
        }
        for node in pending.nodes {
            if is_kept(text(&node, "runtimeRequestId")) {
                continue;
            }
            let node_id = text(&node, "id").map(str::to_owned);
            let run_id = text(&node, "runId").map(str::to_owned);
            events.push(self.make_domain_event(
                input,
                DomainEventInput {
                    event_type: "node.updated",
                    thread_id: Some(thread_id),
                    node_id: node_id.as_deref(),
                    run_id: run_id.as_deref(),
                    payload: with(
                        node,
                        [("status", json!("cancelled")), ("completedAt", json!(now))],
                    ),
                    ..Default::default()
                },
            )?);
        }
        for item in pending.turn_items {
            if item["type"] == "user_input_request" && is_kept(text(&item, "requestId")) {
                continue;
            }
            let node_id = text(&item, "nodeId").map(str::to_owned);
            let run_id = text(&item, "runId").map(str::to_owned);
            events.push(self.make_domain_event(
                input,
                DomainEventInput {
                    event_type: "turn-item.updated",
                    thread_id: Some(thread_id),
                    node_id: node_id.as_deref(),
                    run_id: run_id.as_deref(),
                    payload: with(
                        item,
                        [
                            ("status", json!("cancelled")),
                            ("completedAt", json!(now)),
                            ("updatedAt", json!(now)),
                        ],
                    ),
                    ..Default::default()
                },
            )?);
        }
        Ok(events)
    }

    async fn write(
        &self,
        input: impl Fn() -> WriteWithEffectsInput + Send + Sync,
    ) -> Caused<Vec<Value>> {
        let sink = &self.services.event_sink;
        retry_lock_timeout(|| {
            let written = sink.write(input());
            async move { written.await.map_err(write_error) }
        })
        .await
    }

    /// The thread, unless its selection is already the one `subagent` reports.
    async fn stale_thread(&self, thread_id: &str, subagent: &Value) -> Caused<Option<Value>> {
        Ok(self.thread(thread_id).await?.filter(|thread| {
            !selections_equal(
                thread.get("modelSelection"),
                Some(&reported_selection(subagent, thread)),
            )
        }))
    }

    /// The part of `syncSubagentThreadModel` that runs under the thread's lock.
    async fn write_reported_selection(
        &self,
        input: &ProviderEventIngestInput,
        subagent: &Value,
        child_thread_id: &str,
    ) -> Caused<Vec<Value>> {
        let Some(thread) = self.stale_thread(child_thread_id, subagent).await? else {
            return Ok(Vec::new());
        };
        let now = self.now_iso();
        let selection = reported_selection(subagent, &thread);
        let event = self.make_domain_event(
            input,
            DomainEventInput {
                event_type: "thread.model-selection-updated",
                thread_id: Some(child_thread_id),
                payload: with(
                    thread,
                    [("modelSelection", selection), ("updatedAt", json!(now))],
                ),
                occurred_at: Some(&now),
                ..Default::default()
            },
        )?;
        self.write(|| WriteWithEffectsInput {
            events: vec![event.clone()],
            ..Default::default()
        })
        .await
    }

    /// `syncSubagentThreadModel`. Providers may reveal native subagent models late; the lock guards
    /// full-row updates against concurrent thread commands.
    async fn sync_subagent_thread_model(
        &self,
        input: &ProviderEventIngestInput,
        subagent: &Value,
    ) -> Caused<Vec<Value>> {
        let Some(child_thread_id) = text(subagent, "childThreadId") else {
            return Ok(Vec::new());
        };
        if text(subagent, "origin") != Some("provider_native")
            || (text(subagent, "model").is_none() && subagent.get("modelSelection").is_none())
            || (self.stale_thread(child_thread_id, subagent).await?).is_none()
        {
            return Ok(Vec::new());
        }
        self.services
            .thread_commands
            .with_lock(
                child_thread_id.to_owned(),
                self.write_reported_selection(input, subagent, child_thread_id),
            )
            .await
    }

    /// `rollBackRewoundRuns`. Retires rewound runs like the checkpoint rollback service; keeps the
    /// reporting run and its `lastRunOrdinal`.
    async fn roll_back_rewound_runs(
        &self,
        input: &ProviderEventIngestInput,
        thread_id: &str,
        provider_thread_id: &str,
        retained_native_turn_ids: &HashSet<String>,
    ) -> Caused<Vec<Value>> {
        let projection = self
            .read(|connection| get_rewind_records(connection, thread_id))
            .await?;
        let runs = runs_off_native_branch(RunsOffNativeBranchInput {
            projection: &projection,
            provider_thread_id,
            retained_native_turn_ids,
            reporting_run_id: input.run_id.as_deref(),
        });
        if runs.is_empty() {
            return Ok(Vec::new());
        }
        let now = self.now_iso();
        let rows = |field: &str| (projection[field].as_array()).map_or(&[][..], Vec::as_slice);
        let event = |event_type: &str,
                     run_id: &Value,
                     node_id: Option<&Value>,
                     provider_instance_id: &Value,
                     payload: Value| {
            let mut event = json!({
                "id": allocate::event(allocate::EventInput {
                    thread_id: Some(thread_id),
                    provider_session_id: Some(&input.provider_session_id),
                    ..Default::default()
                }),
                "type": event_type,
                "threadId": thread_id,
                "runId": run_id,
            });
            if let Some(node_id) = node_id {
                event["nodeId"] = node_id.clone();
            }
            with(
                event,
                [
                    ("providerInstanceId", provider_instance_id.clone()),
                    ("occurredAt", json!(now)),
                    ("payload", payload),
                ],
            )
        };
        let ids: HashSet<&str> = runs.iter().filter_map(|run| text(run, "id")).collect();
        let mut events = Vec::new();
        for checkpoint in rows("checkpoints") {
            if checkpoint["status"] != "ready"
                || !text(checkpoint, "runId").is_some_and(|run_id| ids.contains(run_id))
            {
                continue;
            }
            events.push(event(
                "checkpoint.captured",
                &checkpoint["runId"],
                Some(&checkpoint["nodeId"]),
                &json!(input.provider_instance_id),
                with(checkpoint.clone(), [("status", json!("stale"))]),
            ));
        }
        let rolled_back = |value: &Value| {
            with(
                value.clone(),
                [
                    ("status", json!("rolled_back")),
                    ("completedAt", json!(now)),
                ],
            )
        };
        for run in &runs {
            let root_node = (rows("nodes").iter()).find(|node| node["id"] == run["rootNodeId"]);
            events.push(event(
                "run.updated",
                &run["id"],
                root_node.map(|node| &node["id"]),
                &run["providerInstanceId"],
                rolled_back(run),
            ));
            if let Some(node) = root_node {
                events.push(event(
                    "node.updated",
                    &run["id"],
                    Some(&node["id"]),
                    &run["providerInstanceId"],
                    rolled_back(node),
                ));
            }
        }
        Ok(events)
    }

    async fn normalize_app_thread(&self, input: &ProviderEventIngestInput) -> Caused<Vec<Value>> {
        let offered = &input.event["appThread"];
        let thread_id = required(offered, "id")?;
        let existing = self.thread(thread_id).await?;
        let now = self.now_iso();
        let (event_type, payload) = match existing {
            None => ("thread.created", offered.clone()),
            Some(existing) => {
                if input.event["createOnly"] == true
                    || (existing["title"] == offered["title"]
                        && selections_equal(
                            existing.get("modelSelection"),
                            offered.get("modelSelection"),
                        ))
                {
                    return Ok(Vec::new());
                }
                let fields = [
                    ("title", offered["title"].clone()),
                    ("modelSelection", offered["modelSelection"].clone()),
                    ("updatedAt", json!(now)),
                ];
                ("thread.metadata-updated", with(existing, fields))
            }
        };
        let event = DomainEventInput {
            event_type,
            thread_id: Some(thread_id),
            payload,
            occurred_at: Some(&now),
            ..Default::default()
        };
        Ok(vec![self.make_domain_event(input, event)?])
    }

    async fn normalize_thread_model_selection(
        &self,
        input: &ProviderEventIngestInput,
    ) -> Caused<Vec<Value>> {
        let event = &input.event;
        let thread_id = required(event, "threadId")?;
        let Some(mut thread) = self.thread(thread_id).await? else {
            return Ok(Vec::new());
        };
        let current = &mut thread["modelSelection"];
        if current["instanceId"] != event["instanceId"] {
            return Ok(Vec::new());
        }
        let changes = event["changes"].as_array().map_or(&[][..], Vec::as_slice);
        let mut changed = false;
        for option in (current.get_mut("options").and_then(Value::as_array_mut))
            .into_iter()
            .flatten()
        {
            let change = (changes.iter())
                .find(|change| change["id"] == option["id"] && change["from"] == option["value"]);
            if let Some(change) = change {
                changed = true;
                option["value"] = change["to"].clone();
            }
        }
        if !changed {
            return Ok(Vec::new());
        }
        let now = self.now_iso();
        let event = DomainEventInput {
            event_type: "thread.model-selection-updated",
            thread_id: Some(thread_id),
            payload: with(thread, [("updatedAt", json!(now))]),
            occurred_at: Some(&now),
            ..Default::default()
        };
        Ok(vec![self.make_domain_event(input, event)?])
    }

    async fn normalize_provider_thread(
        &self,
        input: &ProviderEventIngestInput,
    ) -> Caused<Vec<Value>> {
        let provider_thread = &input.event["providerThread"];
        let thread_id = text(provider_thread, "appThreadId").unwrap_or(&input.thread_id);
        let updated = DomainEventInput {
            event_type: "provider-thread.updated",
            thread_id: Some(thread_id),
            payload: provider_thread.clone(),
            ..Default::default()
        };
        let mut events = vec![self.make_domain_event(input, updated)?];
        if let Some(retained) = input.event.get("retainedNativeTurnIds") {
            let retained: HashSet<String> = decode(retained)?;
            let provider_thread_id = required(provider_thread, "id")?;
            events.extend(
                self.roll_back_rewound_runs(input, thread_id, provider_thread_id, &retained)
                    .await?,
            );
        }
        Ok(events)
    }

    async fn normalize_provider_turn(
        &self,
        input: &ProviderEventIngestInput,
    ) -> Caused<Vec<Value>> {
        let event = &input.event;
        let turn = &event["providerTurn"];
        let thread_id = text(event, "threadId");
        let mut events = match text(turn, "status") {
            Some("completed" | "interrupted" | "failed" | "cancelled") => {
                self.dismiss_native_user_inputs(
                    input,
                    required(turn, "id")?,
                    thread_id.unwrap_or(&input.thread_id),
                    &retained_ids(event),
                )
                .await?
            }
            _ => Vec::new(),
        };
        let updated = DomainEventInput {
            event_type: "provider-turn.updated",
            thread_id,
            node_id: text(turn, "nodeId"),
            payload: turn.clone(),
            ..Default::default()
        };
        events.push(self.make_domain_event(input, updated)?);
        Ok(events)
    }

    async fn normalize_plan(&self, input: &ProviderEventIngestInput) -> Caused<Vec<Value>> {
        const TODO_LIST: &str = "todo_list";
        let now_ms = (self.services.now)();
        let occurred_at = format_iso_millis(now_ms);
        let plan = &input.event["plan"];
        let thread_id = required(plan, "threadId")?;
        let payload = if plan["kind"] == TODO_LIST {
            let plan_id = required(plan, "id")?;
            let previous: Option<TodoListPlan> = self
                .read(|connection| get_plan(connection, thread_id, plan_id))
                .await?
                .filter(|previous| previous["kind"] == TODO_LIST)
                .map(|previous| decode(&previous))
                .transpose()?;
            let at = OffsetDateTime::from_unix_timestamp_nanos(i128::from(now_ms) * 1_000_000)
                .map_err(schema_error)?;
            let plan = with_plan_step_durations(&decode(plan)?, previous.as_ref(), at);
            serde_json::to_value(plan).map_err(schema_error)?
        } else {
            plan.clone()
        };
        let event = DomainEventInput {
            event_type: "plan.updated",
            thread_id: Some(thread_id),
            run_id: text(plan, "runId"),
            node_id: text(plan, "nodeId"),
            payload,
            occurred_at: Some(&occurred_at),
        };
        Ok(vec![self.make_domain_event(input, event)?])
    }

    async fn normalize_steer(&self, input: &ProviderEventIngestInput) -> Caused<Vec<Value>> {
        let thread_id = required(&input.event, "threadId")?;
        let status = required(&input.event, "status")?;
        let item_id = derive::user_turn_item(required(&input.event, "messageId")?);
        let item = self
            .read(|connection| get_turn_item(connection, thread_id, &item_id))
            .await?;
        let Some(item) = item.filter(|item| {
            item["type"] == "user_message"
                && item["status"] != status
                && matches!(text(item, "status"), Some("pending" | "completed"))
        }) else {
            return Ok(Vec::new());
        };
        let now = self.now_iso();
        let completed_at = if status == "pending" {
            Value::Null
        } else {
            json!(now)
        };
        let run_id = text(&item, "runId").map(str::to_owned);
        let node_id = text(&item, "nodeId").map(str::to_owned);
        let event = DomainEventInput {
            event_type: "turn-item.updated",
            thread_id: Some(thread_id),
            run_id: run_id.as_deref(),
            node_id: node_id.as_deref(),
            payload: with(
                item,
                [
                    ("status", json!(status)),
                    ("completedAt", completed_at),
                    ("updatedAt", json!(now)),
                ],
            ),
            occurred_at: Some(&now),
        };
        Ok(vec![self.make_domain_event(input, event)?])
    }

    /// The failing run's model, which may differ from a selection changed mid-turn.
    async fn failing_model(&self, input: &ProviderEventIngestInput) -> Caused<Option<String>> {
        let thread_id = &input.thread_id;
        let run = match &input.run_id {
            Some(run_id) => {
                self.read(|connection| get_run(connection, thread_id, run_id))
                    .await?
            }
            None => None,
        };
        let owner = match run {
            Some(run) => run,
            None => {
                self.read(|connection| get_thread(connection, thread_id))
                    .await?
            }
        };
        Ok(text(&owner["modelSelection"], "model").map(str::to_owned))
    }

    /// A proxied CLI can drop the reset time; the hub still knows when its pool refills.
    async fn hub_reset_at(&self, input: &ProviderEventIngestInput) -> Option<String> {
        let services = &self.services;
        let instance = (services.get_instance)(input.provider_instance_id.clone()).await?;
        let snapshot = (instance.get_snapshot)().await;
        let endpoint = text(&snapshot["auth"], "endpoint")?.to_owned();
        let model = self.failing_model(input).await.ok().flatten();
        let driver = text(&input.event, "driver")?.to_owned();
        (services.usage_limit_reset_at)(driver, endpoint, model).await
    }

    async fn normalize_terminal(&self, input: &ProviderEventIngestInput) -> Caused<Vec<Value>> {
        let event = &input.event;
        let provider_turn_id = required(event, "providerTurnId")?;
        let mut events = self
            .dismiss_native_user_inputs(
                input,
                provider_turn_id,
                &input.thread_id,
                &retained_ids(event),
            )
            .await?;
        if event["status"] != "failed" {
            return Ok(events);
        }
        let occurred_at = self.now_iso();
        let mut failure: OrchestrationV2ProviderFailure = decode(&event["failure"])?;
        if (self.services.agent_scope)
            .oom_killed(input.thread_id.clone())
            .await
        {
            failure.message = "Killed: out of memory.".to_owned();
            failure.code = Some("oom_kill".to_owned());
        }
        if failure.class == OrchestrationV2ProviderFailureClass::UsageLimit
            && matches!(failure.reset_at, None | Some(None))
            && let Some(reset_at) = self.hub_reset_at(input).await
        {
            failure.reset_at = Some(Some(reset_at));
        }
        let retry: Option<OrchestrationV2ProviderRetry> =
            event.get("retry").map(decode).transpose()?;
        let item_ordinal = (event["failureItemOrdinal"].as_u64())
            .ok_or_else(|| schema_error("Missing key at [\"failureItemOrdinal\"]"))?;
        let payload = make_provider_failure_turn_item(&ProviderFailureTurnItemInput {
            id: text(event, "failureItemId"),
            driver: required(event, "driver")?,
            thread_id: &input.thread_id,
            run_id: input.run_id.as_deref(),
            node_id: input.node_id.as_deref(),
            provider_thread_id: required(event, "providerThreadId")?,
            provider_turn_id,
            item_ordinal,
            failure: &failure,
            retry: retry.as_ref(),
            retry_started_at: text(event, "retryStartedAt"),
            occurred_at: &occurred_at,
        });
        let item = DomainEventInput {
            event_type: "turn-item.updated",
            payload,
            ..Default::default()
        };
        events.push(self.make_domain_event(input, item)?);
        Ok(events)
    }

    async fn normalize_event(&self, input: &ProviderEventIngestInput) -> Caused<Vec<Value>> {
        let event = &input.event;
        // An event whose payload names its own thread, run and node.
        let owned = |event_type: &'static str, key: &str, node_key: &str| -> Caused<Vec<Value>> {
            let payload = &event[key];
            let event = DomainEventInput {
                event_type,
                thread_id: Some(required(payload, "threadId")?),
                run_id: text(payload, "runId"),
                node_id: text(payload, node_key),
                payload: payload.clone(),
                ..Default::default()
            };
            Ok(vec![self.make_domain_event(input, event)?])
        };
        match text(event, "type").unwrap_or_default() {
            "app_thread.created" => self.normalize_app_thread(input).await,
            "thread_model_selection.updated" => self.normalize_thread_model_selection(input).await,
            "provider_session.updated" => {
                let updated = DomainEventInput {
                    event_type: "provider-session.updated",
                    payload: event["providerSession"].clone(),
                    ..Default::default()
                };
                Ok(vec![self.make_domain_event(input, updated)?])
            }
            "provider_thread.updated" => self.normalize_provider_thread(input).await,
            "provider_turn.updated" => self.normalize_provider_turn(input).await,
            "node.updated" => {
                // Adapters send an unchanged node again with each text delta. Compare with the
                // stored node, not the last one sent, because the server also writes nodes.
                let node = &event["node"];
                if (self.read(|connection| is_node_stored(connection, node))).await? {
                    return Ok(Vec::new());
                }
                owned("node.updated", "node", "id")
            }
            "subagent.updated" => owned("subagent.updated", "subagent", "id"),
            "message.updated" => owned("message.updated", "message", "nodeId"),
            "turn_item.updated" => {
                let item = &event["turnItem"];
                let updated = DomainEventInput {
                    event_type: "turn-item.updated",
                    thread_id: Some(required(item, "threadId")?),
                    run_id: text(item, "runId"),
                    node_id: text(item, "nodeId"),
                    payload: bound_file_change_for_storage(strip_unserved_tool_output_image_bytes(
                        item,
                    )),
                    ..Default::default()
                };
                Ok(vec![self.make_domain_event(input, updated)?])
            }
            "runtime_request.updated" => {
                let request = &event["runtimeRequest"];
                let updated = DomainEventInput {
                    event_type: "runtime-request.updated",
                    thread_id: text(event, "threadId"),
                    node_id: text(request, "nodeId"),
                    payload: request.clone(),
                    ..Default::default()
                };
                Ok(vec![self.make_domain_event(input, updated)?])
            }
            "plan.updated" => self.normalize_plan(input).await,
            "steer.updated" => self.normalize_steer(input).await,
            // The session manager handles the last three before ingestion.
            "background_work.updated"
            | "background_work.lost"
            | "command_output.delta"
            | "prompt_suggestion.updated" => Ok(Vec::new()),
            "turn.terminal" => self.normalize_terminal(input).await,
            unknown => Err(schema_error(format!("Unknown provider event {unknown}"))),
        }
    }

    async fn normalize_input(
        &self,
        input: &ProviderEventIngestInput,
    ) -> Result<Vec<Value>, ProviderEventIngestorV2Error> {
        Box::pin(self.normalize_event(input))
            .await
            .map_err(|cause| {
                ProviderEventIngestorV2Error::Normalize(ProviderEventNormalizeError::new(
                    &input.provider_session_id,
                    &input.thread_id,
                    text(&input.event, "type").unwrap_or_default(),
                    Some(cause),
                ))
            })
    }

    async fn write_events(
        &self,
        input: &ProviderEventIngestInput,
        events: &[Value],
    ) -> Caused<Vec<Value>> {
        let sink = &self.services.event_sink;
        if let Some(owner) = &input.write_if_provider_thread_owner {
            let owner: ProviderThreadOwnerGuard = decode(owner)?;
            let result = retry_lock_timeout(|| {
                let written =
                    sink.write_if_provider_thread_owner(WriteIfProviderThreadOwnerInput {
                        guard_pending_user_input_cancellations: true,
                        command_id: input.command_id.clone(),
                        provider_thread_id: owner.provider_thread_id.clone(),
                        run_id: owner.run_id.clone(),
                        active_attempt_id: owner.active_attempt_id.clone(),
                        expected_last_run_ordinal: owner.expected_last_run_ordinal,
                        events: events.to_vec(),
                    });
                async move { written.await.map_err(write_error) }
            });
            return Ok(result.await?.stored_events);
        }
        let Some(current) = &input.write_if_run_current else {
            return self
                .write(|| WriteWithEffectsInput {
                    guard_pending_user_input_cancellations: true,
                    command_id: input.command_id.clone(),
                    events: events.to_vec(),
                    ..Default::default()
                })
                .await;
        };
        let current: RunCurrentGuard = decode(current)?;
        let result = retry_lock_timeout(|| {
            let written = sink.write_if_run_current(WriteIfRunCurrentInput {
                guard_pending_user_input_cancellations: true,
                command_id: input.command_id.clone(),
                thread_id: input.thread_id.clone(),
                run_id: current.run_id.clone(),
                active_attempt_id: current.active_attempt_id.clone(),
                expected_status: current.expected_status.clone(),
                unless_interrupt_requested: None,
                events: events.to_vec(),
                effects: Vec::new(),
            });
            async move { written.await.map_err(write_error) }
        });
        Ok(result.await?.stored_events)
    }

    async fn refresh_limited_usage(&self, input: &ProviderEventIngestInput) {
        let event = &input.event;
        if event["type"] != "turn.terminal"
            || event["status"] != "failed"
            || event["failure"]["class"] != "usage_limit"
        {
            return;
        }
        let instance = (self.services.get_instance)(input.provider_instance_id.clone()).await;
        let Some(refresh) = instance.and_then(|instance| instance.refresh_usage) else {
            return;
        };
        let refresh = refresh();
        let mut refreshes = (self.refreshes.lock()).unwrap_or_else(PoisonError::into_inner);
        while refreshes.try_join_next().is_some() {}
        refreshes.spawn(async move {
            if let Err(error) = refresh.await {
                tracing::warn!(%error, "Provider usage refresh failed");
            }
        });
    }

    /// Git renames before scanning committed threads. If that scan missed this creation, HEAD
    /// already has the new name, even if the parent moved away.
    async fn recheck_worktree_branch(
        &self,
        input: &ProviderEventIngestInput,
        stored: &[Value],
    ) -> Caused<Vec<Value>> {
        let created = (stored.iter())
            .map(|stored| &stored["event"])
            .find(|event| event["type"] == "thread.created");
        let Some(child) = created.map(|created| &created["payload"]) else {
            return Ok(Vec::new());
        };
        let (Some(worktree_path), Some(child_branch)) =
            (text(child, "worktreePath"), text(child, "branch"))
        else {
            return Ok(Vec::new());
        };
        let resolved =
            (self.services.resolve_branch_name)(worktree_path.to_owned(), "HEAD".to_owned());
        let Some(branch) = resolved
            .await
            .map_err(|message| json!({ "message": message }))?
            .filter(|branch| branch != child_branch)
        else {
            return Ok(Vec::new());
        };
        let now = self.now_iso();
        let event = DomainEventInput {
            event_type: "thread.metadata-updated",
            thread_id: Some(required(child, "id")?),
            payload: with(
                child.clone(),
                [("branch", json!(branch)), ("updatedAt", json!(now))],
            ),
            occurred_at: Some(&now),
            ..Default::default()
        };
        let events = vec![self.make_domain_event(input, event)?];
        (self.services.event_sink)
            .write(WriteWithEffectsInput {
                events,
                ..Default::default()
            })
            .await
            .map_err(write_error)
    }

    async fn ingest(
        &self,
        input: &ProviderEventIngestInput,
    ) -> Result<Vec<Value>, ProviderEventIngestorV2Error> {
        let events = self.normalize_input(input).await?;
        if events.is_empty() {
            return Ok(events);
        }
        let mut stored = Box::pin(self.write_events(input, &events))
            .await
            .map_err(publish_error(input, events.len()))?;
        if stored.is_empty() {
            return Ok(stored);
        }
        self.refresh_limited_usage(input).await;
        match text(&input.event, "type") {
            Some("app_thread.created") => {
                match Box::pin(self.recheck_worktree_branch(input, &stored)).await {
                    Ok(synced) => stored.extend(synced),
                    Err(cause) => tracing::warn!(
                        thread_id = text(&input.event["appThread"], "id"),
                        %cause,
                        "Native thread worktree branch recheck failed"
                    ),
                }
            }
            Some("subagent.updated") => stored.extend(
                Box::pin(self.sync_subagent_thread_model(input, &input.event["subagent"]))
                    .await
                    .map_err(publish_error(input, 1))?,
            ),
            _ => {}
        }
        Ok(stored)
    }
}

impl ProviderEventIngestorV2Shape for ProviderEventIngestorV2 {
    fn normalize(
        &self,
        input: &ProviderEventIngestInput,
    ) -> BoxFuture<Result<Vec<Value>, ProviderEventIngestorV2Error>> {
        let (ingestor, input) = (self.clone(), input.clone());
        Box::pin(async move { ingestor.normalize_input(&input).await })
    }

    fn ingest_normalized(
        &self,
        input: &ProviderEventIngestInput,
    ) -> BoxFuture<Result<Vec<Value>, ProviderEventIngestorV2Error>> {
        let (ingestor, input) = (self.clone(), input.clone());
        Box::pin(async move {
            let locked = match text(&input.event, "type") {
                Some("app_thread.created") => text(&input.event["appThread"], "id"),
                Some("thread_model_selection.updated") => text(&input.event, "threadId"),
                _ => None,
            };
            match locked.map(str::to_owned) {
                Some(thread_id) => {
                    (ingestor.services.thread_commands)
                        .with_lock(thread_id, ingestor.ingest(&input))
                        .await
                }
                None => ingestor.ingest(&input).await,
            }
        })
    }
}

#[cfg(test)]
#[path = "normalize_tests.rs"]
mod normalize_tests;
