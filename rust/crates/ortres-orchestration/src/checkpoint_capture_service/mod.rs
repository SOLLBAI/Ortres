#![allow(dead_code, clippy::type_complexity)]

//! Port of `apps/server/src/orchestration-v2/CheckpointCaptureService.ts` (456 lines).
//!
//! Declarations: `REPOSITORY_CAPTURE_CONCURRENCY`,
//! `CheckpointCaptureExecutionError`, `isCheckpointCaptureExecutionError`,
//! `CheckpointCaptureServiceV2Shape`, `CheckpointCaptureServiceV2`, `layer`,
//! `makeCheckpointTurnItem`. Depends on the `EventSink` (#2377/#2480/#2481),
//! `CheckpointService` (#1123/#1125), `ProjectionStore` (#1512/#1513),
//! `runInterruptResult` (#1815), `ThreadCommandExecutor`, and
//! `IdAllocator` (#1216) ports. Effects become futures over injected slices.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

// Git processes are already capped server-wide; this keeps one thread from taking every slot.
pub const REPOSITORY_CAPTURE_CONCURRENCY: usize = 6;

/// `CheckpointCaptureExecutionError` (lines 30–38).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointCaptureExecutionError {
    pub thread_id: String,
    pub run_id: String,
    pub scope_id: String,
    pub cause: Option<String>,
}

impl CheckpointCaptureExecutionError {
    pub fn new(thread_id: &str, run_id: &str, scope_id: &str, cause: impl Into<String>) -> Self {
        Self {
            thread_id: thread_id.to_string(),
            run_id: run_id.to_string(),
            scope_id: scope_id.to_string(),
            cause: Some(cause.into()),
        }
    }

    pub fn tag(&self) -> &'static str {
        "CheckpointCaptureExecutionError"
    }

    pub fn message(&self) -> String {
        "Checkpoint capture failed.".to_string()
    }
}

impl std::fmt::Display for CheckpointCaptureExecutionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for CheckpointCaptureExecutionError {}

/// `isCheckpointCaptureExecutionError` (`Schema.is`).
pub fn is_checkpoint_capture_execution_error(value: &Value) -> bool {
    value.get("_tag").and_then(Value::as_str) == Some("CheckpointCaptureExecutionError")
}

/// `OrchestrationV2Run` subset this service reads.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    #[serde(rename = "threadId", default)]
    pub thread_id: String,
    pub ordinal: i64,
    pub status: String,
    #[serde(rename = "requestedAt", default)]
    pub requested_at: String,
    #[serde(rename = "providerInstanceId", default)]
    pub provider_instance_id: String,
    #[serde(
        rename = "activeAttemptId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub active_attempt_id: Option<String>,
    #[serde(rename = "checkpointId", default)]
    pub checkpoint_id: Option<String>,
    #[serde(rename = "completedAt", default)]
    pub completed_at: Option<String>,
}

/// `OrchestrationV2ExecutionNode` subset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionNode {
    pub id: String,
    #[serde(rename = "checkpointScopeId")]
    pub checkpoint_scope_id: String,
    #[serde(rename = "providerTurnId", default)]
    pub provider_turn_id: Option<String>,
    pub status: String,
    #[serde(rename = "completedAt", default)]
    pub completed_at: Option<String>,
}

/// `OrchestrationV2CheckpointScope` subset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointScope {
    pub id: String,
    pub cwd: String,
    pub label: String,
    #[serde(rename = "runId", default)]
    pub run_id: String,
    #[serde(rename = "nodeId", default)]
    pub node_id: String,
    #[serde(rename = "createdAt", default)]
    pub created_at: String,
}

/// `OrchestrationV2ProviderThread` subset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderThread {
    pub id: String,
    pub driver: String,
}

/// `OrchestrationV2Checkpoint` subset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: String,
    #[serde(rename = "scopeId")]
    pub scope_id: String,
    #[serde(rename = "nodeId", default)]
    pub node_id: String,
    #[serde(rename = "runId", default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default)]
    pub files: Vec<Value>,
}

/// `CheckpointCaptureContext` (`ProjectionStore.getCheckpointCaptureContext` return).
#[derive(Debug, Clone, PartialEq)]
pub struct CheckpointCaptureContext {
    pub thread: Option<Value>,
    pub run: Option<Run>,
    pub root_node: Option<ExecutionNode>,
    pub scope: Option<CheckpointScope>,
    pub provider_thread: Option<ProviderThread>,
    pub preserved_checkpoint_ordinals: Vec<i64>,
    pub side_chat: bool,
    pub repository_scopes: Vec<CheckpointScope>,
    pub repository_scopes_with_baseline: HashSet<String>,
}

/// `CapturedRepository` (checkpoints.captureRepository return).
#[derive(Debug, Clone, PartialEq)]
pub struct CapturedRepository {
    pub baseline: Option<Checkpoint>,
    pub checkpoint: Checkpoint,
}

/// Injected checkpoint/projection/event slices (`layer` dependencies).
pub struct CaptureDeps {
    pub get_capture_context: Arc<
        dyn Fn(
                String,
            )
                -> Pin<Box<dyn Future<Output = Result<CheckpointCaptureContext, String>> + Send>>
            + Send
            + Sync,
    >,
    pub captures_so_far: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, String>> + Send>>
            + Send
            + Sync,
    >,
    pub materialize_baseline_checkpoint: Arc<
        dyn Fn(
                CheckpointScope,
                i64,
                String,
                String,
                bool,
            )
                -> Pin<Box<dyn Future<Output = Result<Option<Checkpoint>, String>> + Send>>
            + Send
            + Sync,
    >,
    pub capture: Arc<
        dyn Fn(
                CheckpointScope,
                String,
                String,
                i64,
                String,
                bool,
                serde_json::Value,
                Option<Vec<String>>,
            ) -> Pin<Box<dyn Future<Output = Result<Checkpoint, String>> + Send>>
            + Send
            + Sync,
    >,
    pub capture_repository: Arc<
        dyn Fn(
                CheckpointScope,
                String,
                String,
                i64,
                String,
                String,
                bool,
                Option<Vec<String>>,
            )
                -> Pin<Box<dyn Future<Output = Result<Option<CapturedRepository>, String>> + Send>>
            + Send
            + Sync,
    >,
    pub repository_scopes: Arc<
        dyn Fn(
                CheckpointScope,
            )
                -> Pin<Box<dyn Future<Output = Result<Vec<CheckpointScope>, String>> + Send>>
            + Send
            + Sync,
    >,
    pub nested_scope_paths: Arc<
        dyn Fn(
                Vec<CheckpointScope>,
            )
                -> Pin<Box<dyn Future<Output = Result<HashMap<String, Vec<String>>, String>> + Send>>
            + Send
            + Sync,
    >,
    pub get_thread_records_runs: Arc<
        dyn Fn(
                String,
                Vec<String>,
            ) -> Pin<Box<dyn Future<Output = Result<Vec<Run>, String>> + Send>>
            + Send
            + Sync,
    >,
    pub get_thread_turn_items: Arc<
        dyn Fn(
                String,
                Vec<String>,
                &str,
            )
                -> Pin<Box<dyn Future<Output = Result<Vec<TurnItemSignal>, String>> + Send>>
            + Send
            + Sync,
    >,
    pub allocate_event: Arc<
        dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
            + Send
            + Sync,
    >,
    pub with_thread_lock: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync,
    >,
    pub commit_events: Arc<
        dyn Fn(Vec<serde_json::Value>) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
            + Send
            + Sync,
    >,
    pub make_interrupt_result_turn_item: Arc<
        dyn Fn(
                String,
                String,
                String,
                String,
            ) -> Pin<Box<dyn Future<Output = serde_json::Value> + Send>>
            + Send
            + Sync,
    >,
    pub now_iso: Arc<dyn Fn() -> String + Send + Sync>,
}

/// Turn-item signals read during finalization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnItemSignal {
    pub item_type: String,
    pub message: String,
}

/// `CheckpointCaptureServiceV2Shape` (line 42–48): the service surface.
pub trait CheckpointCaptureServiceV2Shape: Send + Sync {
    fn execute<'a>(
        &'a self,
        input: &'a CaptureExecuteInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), CheckpointCaptureExecutionError>> + Send + 'a>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureExecuteInput {
    pub thread_id: String,
    pub run_id: String,
    pub scope_id: String,
}

/// `CheckpointCaptureServiceV2` (`Context.Service`): constructed by `layer`.
pub struct CheckpointCaptureServiceV2 {
    deps: Arc<CaptureDeps>,
    platform: String,
    architecture: String,
    platform_target: Option<String>,
    runtime_temp_dir: Option<String>,
    host_environment: HashMap<String, String>,
}

/// `layer` (lines 55–423).
impl CheckpointCaptureServiceV2 {
    pub fn layer(
        deps: CaptureDeps,
        platform: String,
        architecture: String,
        platform_target: Option<String>,
        runtime_temp_dir: Option<String>,
        host_environment: HashMap<String, String>,
    ) -> Self {
        Self {
            deps: Arc::new(deps),
            platform,
            architecture,
            platform_target,
            runtime_temp_dir,
            host_environment,
        }
    }

    /// `execute` (lines 72–409).
    pub async fn execute(
        &self,
        input: &CaptureExecuteInput,
    ) -> Result<(), CheckpointCaptureExecutionError> {
        let context = match (self.deps.get_capture_context)(input.thread_id.clone()).await {
            Ok(context) => context,
            Err(cause) => {
                return Err(CheckpointCaptureExecutionError::new(
                    &input.thread_id,
                    &input.run_id,
                    &input.scope_id,
                    cause,
                ));
            }
        };
        let run = context.run.clone();
        let root_node = context.root_node.clone();
        let scope = context.scope.clone();
        let provider_thread = context.provider_thread.clone();
        // Runs settle before capture; `waiting` is a run persisted before captures ran after settling.
        let settled = run.as_ref().is_some_and(|run| {
            matches!(
                run.status.as_str(),
                "completed" | "interrupted" | "cancelled"
            )
        });

        // A checkpoint on a settled run proves this at-least-once effect already committed.
        if let Some(run) = &run
            && run.checkpoint_id.is_some()
            && settled
        {
            return Ok(());
        }
        // Rollback uses the same lane and can precede a capture retry.
        if run.as_ref().is_some_and(|run| run.status == "rolled_back") {
            return Ok(());
        }

        let incomplete = run.is_none()
            || run
                .as_ref()
                .is_some_and(|run| run.status != "waiting" && !settled)
            || root_node.is_none()
            || scope.is_none()
            || root_node.as_ref().is_some_and(|node| {
                scope
                    .as_ref()
                    .is_some_and(|scope| node.checkpoint_scope_id != scope.id)
            })
            || provider_thread.is_none();
        if incomplete {
            return Err(CheckpointCaptureExecutionError::new(
                &input.thread_id,
                &input.run_id,
                &input.scope_id,
                "The persisted checkpoint capture target is incomplete or was discarded.",
            ));
        }
        let (Some(run), Some(root_node), Some(scope), Some(provider_thread)) =
            (run, root_node, scope, provider_thread)
        else {
            return Err(CheckpointCaptureExecutionError::new(
                &input.thread_id,
                &input.run_id,
                &input.scope_id,
                "The persisted checkpoint capture target is incomplete or was discarded.",
            ));
        };

        let captured_at = (self.deps.now_iso)();
        let baseline_ordinal_within_scope = i64::max(0, run.ordinal - 1);
        let is_preserved = |ordinal: i64| context.preserved_checkpoint_ordinals.contains(&ordinal);

        // The tracked Git folders the thread reaches now. One added since the turn began has no
        // baseline, so its first checkpoint lists no files; one removed is simply not captured.
        let repository_scopes: Vec<CheckpointScope> =
            if context.side_chat || context.thread.is_none() {
                Vec::new()
            } else {
                (self.deps.repository_scopes)(scope.clone())
                    .await
                    .map_err(|cause| wrap_execution_error(input, cause))?
            };
        let nested: Option<HashMap<String, Vec<String>>> = if repository_scopes.is_empty() {
            None
        } else {
            let mut all = vec![scope.clone()];
            all.extend(repository_scopes.iter().cloned());
            Some(
                (self.deps.nested_scope_paths)(all)
                    .await
                    .map_err(|cause| wrap_execution_error(input, cause))?,
            )
        };
        let excluded = |target: &CheckpointScope| -> Option<Vec<String>> {
            nested.as_ref().and_then(|map| map.get(&target.id).cloned())
        };

        // Each scope is checked on its own, so a retried capture fills only what is missing.
        let captures_before_lock = (self.deps.captures_so_far)(scope.cwd.clone())
            .await
            .map_err(|cause| wrap_execution_error(input, cause))?;
        // Materializing a baseline waits on the folder's lock before the capture does.
        let thread_start_checkpoint = if baseline_ordinal_within_scope == 0 || is_preserved(0) {
            None
        } else {
            Some(
                self.materialize_baseline(&scope, &root_node, &run, &context, 0)
                    .await?,
            )
        };
        let baseline_checkpoint = if is_preserved(baseline_ordinal_within_scope) {
            None
        } else {
            Some(
                self.materialize_baseline(
                    &scope,
                    &root_node,
                    &run,
                    &context,
                    baseline_ordinal_within_scope,
                )
                .await?,
            )
        };
        let checkpoint = (self.deps.capture)(
            scope.clone(),
            run.id.clone(),
            root_node.id.clone(),
            run.ordinal,
            captured_at.clone(),
            context.side_chat,
            captures_before_lock,
            excluded(&scope),
        )
        .await
        .map_err(|cause| wrap_execution_error(input, cause))?;

        let recorded_scopes: HashMap<String, CheckpointScope> = context
            .repository_scopes
            .iter()
            .map(|recorded| (recorded.id.clone(), recorded.clone()))
            .collect();
        let mut repository_captures: Vec<RepositoryCaptureEvent> = Vec::new();
        for prepared in &repository_scopes {
            let captured_events = self
                .capture_repository(
                    input,
                    &context,
                    &recorded_scopes,
                    prepared,
                    &run,
                    &root_node,
                    &provider_thread,
                    &captured_at,
                    &excluded(prepared),
                    &nested,
                )
                .await?;
            repository_captures.extend(captured_events);
        }

        let command_id = format!("command:effect:checkpoint.capture:{}", run.id);
        let checkpoint_event = |payload: &Checkpoint| -> serde_json::Value {
            let mut event = serde_json::json!({
                "type": "checkpoint.captured",
                "threadId": input.thread_id,
                "nodeId": payload.node_id,
                "driver": provider_thread.driver,
                "providerInstanceId": run.provider_instance_id,
                "occurredAt": captured_at,
                "payload": payload,
            });
            if let Some(run_id) = &payload.run_id {
                event["runId"] = serde_json::json!(run_id);
            }
            event
        };

        // Repository events (scope-created + baseline + checkpoint per capture).
        let mut repository_events: Vec<serde_json::Value> = Vec::new();
        for capture in &repository_captures {
            if let Some(scope_payload) = &capture.scope {
                repository_events.push(serde_json::json!({
                    "type": "checkpoint-scope.created",
                    "threadId": input.thread_id,
                    "runId": run.id,
                    "nodeId": root_node.id,
                    "providerInstanceId": run.provider_instance_id,
                    "occurredAt": captured_at,
                    "payload": scope_payload,
                }));
            }
            if let Some(baseline) = &capture.baseline {
                let id = self.allocate_event_id(input, &command_id).await?;
                let mut event = checkpoint_event(baseline);
                event["id"] = serde_json::json!(id);
                repository_events.push(event);
            }
            let id = self.allocate_event_id(input, &command_id).await?;
            let mut event = checkpoint_event(&capture.checkpoint);
            event["id"] = serde_json::json!(id);
            repository_events.push(event);
        }

        // Stop and deletion may commit while Git captures; reread under their lock before finalizing.
        let finalize = async {
            let runs =
                (self.deps.get_thread_records_runs)(input.thread_id.clone(), vec![run.id.clone()])
                    .await
                    .map_err(|cause| wrap_execution_error(input, cause))?;
            let Some(current_run) = runs.into_iter().next() else {
                return Ok::<(), CheckpointCaptureExecutionError>(());
            };
            if current_run.active_attempt_id != run.active_attempt_id {
                return Ok(());
            }
            let legacy_waiting = current_run.status == "waiting";
            if !legacy_waiting
                && !matches!(
                    current_run.status.as_str(),
                    "completed" | "interrupted" | "cancelled"
                )
            {
                return Ok(());
            }
            // A Stop accepted once the provider's turn had ended stored only its request: the
            // terminal already wrote `completed` (or legacy `waiting`). That Stop still wins here.
            let stop_signals: Vec<TurnItemSignal> =
                if !legacy_waiting && current_run.status != "completed" {
                    Vec::new()
                } else {
                    (self.deps.get_thread_turn_items)(
                        input.thread_id.clone(),
                        vec![
                            "run_interrupt_request".to_string(),
                            "run_interrupt_result".to_string(),
                        ],
                        &run.id,
                    )
                    .await
                    .map_err(|cause| wrap_execution_error(input, cause))?
                };
            let stop_request = if stop_signals
                .iter()
                .any(|item| item.item_type == "run_interrupt_result")
            {
                None
            } else {
                stop_signals
                    .iter()
                    .find(|item| item.item_type == "run_interrupt_request")
                    .cloned()
            };
            let settled_status = if stop_request.is_none() {
                "completed"
            } else {
                "interrupted"
            };
            let settles_run = legacy_waiting || stop_request.is_some();
            // Omit delegatedCompletion to preserve cohort writes made after capture loaded the run.
            let mut run_payload =
                serde_json::to_value(&current_run).unwrap_or(serde_json::Value::Null);
            if let Some(object) = run_payload.as_object_mut() {
                object.remove("delegatedCompletion");
                if settles_run {
                    object.insert("status".to_string(), serde_json::json!(settled_status));
                    object.insert("completedAt".to_string(), serde_json::json!(captured_at));
                }
                object.insert("checkpointId".to_string(), serde_json::json!(checkpoint.id));
            }

            let mut events: Vec<serde_json::Value> = Vec::new();
            // Root records come last: a client that takes the latest ordinal-0 baseline gets the thread's.
            events.extend(repository_events.clone());
            if let Some(thread_start) = &thread_start_checkpoint {
                let id = self.allocate_event_id(input, &command_id).await?;
                events.push(serde_json::json!({
                    "id": id,
                    "type": "checkpoint.captured",
                    "threadId": input.thread_id,
                    "nodeId": thread_start.node_id,
                    "driver": provider_thread.driver,
                    "providerInstanceId": run.provider_instance_id,
                    "occurredAt": captured_at,
                    "payload": thread_start,
                }));
            }
            if let Some(baseline) = &baseline_checkpoint {
                let id = self.allocate_event_id(input, &command_id).await?;
                events.push(serde_json::json!({
                    "id": id,
                    "type": "checkpoint.captured",
                    "threadId": input.thread_id,
                    "nodeId": baseline.node_id,
                    "driver": provider_thread.driver,
                    "providerInstanceId": run.provider_instance_id,
                    "occurredAt": captured_at,
                    "payload": baseline,
                }));
            }
            events.push(serde_json::json!({
                "id": self.allocate_event_id(input, &command_id).await?,
                "type": "checkpoint.captured",
                "threadId": input.thread_id,
                "runId": run.id,
                "nodeId": root_node.id,
                "driver": provider_thread.driver,
                "providerInstanceId": run.provider_instance_id,
                "occurredAt": captured_at,
                "payload": checkpoint,
            }));
            events.push(serde_json::json!({
                "id": self.allocate_event_id(input, &command_id).await?,
                "type": "turn-item.updated",
                "threadId": input.thread_id,
                "runId": run.id,
                "nodeId": root_node.id,
                "driver": provider_thread.driver,
                "providerInstanceId": run.provider_instance_id,
                "occurredAt": captured_at,
                "payload": make_checkpoint_turn_item(&self.deps, &run, &root_node, &provider_thread, &checkpoint, &captured_at),
            }));
            if let Some(stop_request) = &stop_request {
                events.push(serde_json::json!({
                    "id": self.allocate_event_id(input, &command_id).await?,
                    "type": "turn-item.updated",
                    "threadId": input.thread_id,
                    "runId": run.id,
                    "nodeId": root_node.id,
                    "driver": provider_thread.driver,
                    "providerInstanceId": run.provider_instance_id,
                    "occurredAt": captured_at,
                    "payload": (self.deps.make_interrupt_result_turn_item)(
                        run.id.clone(),
                        stop_request.message.clone(),
                        root_node.id.clone(),
                        captured_at.clone(),
                    )
                    .await,
                }));
            }
            events.push(serde_json::json!({
                "id": self.allocate_event_id(input, &command_id).await?,
                "type": "run.updated",
                "threadId": input.thread_id,
                "runId": run.id,
                "nodeId": root_node.id,
                "driver": provider_thread.driver,
                "providerInstanceId": run.provider_instance_id,
                "occurredAt": captured_at,
                "payload": run_payload,
            }));
            if settles_run {
                let mut node_payload =
                    serde_json::to_value(&root_node).unwrap_or(serde_json::Value::Null);
                if let Some(object) = node_payload.as_object_mut() {
                    object.insert("status".to_string(), serde_json::json!(settled_status));
                    object.insert("completedAt".to_string(), serde_json::json!(captured_at));
                    object.insert("checkpointScopeId".to_string(), serde_json::json!(scope.id));
                }
                events.push(serde_json::json!({
                    "id": self.allocate_event_id(input, &command_id).await?,
                    "type": "node.updated",
                    "threadId": input.thread_id,
                    "runId": run.id,
                    "nodeId": root_node.id,
                    "driver": provider_thread.driver,
                    "providerInstanceId": run.provider_instance_id,
                    "occurredAt": captured_at,
                    "payload": node_payload,
                }));
            }
            (self.deps.commit_events)(events)
                .await
                .map_err(|cause| wrap_execution_error(input, cause))?;
            Ok(())
        };
        (self.deps.with_thread_lock)(input.thread_id.clone())
            .await
            .map_err(|cause| wrap_execution_error(input, cause))?;
        finalize.await?;
        let _ = (
            self.platform.as_str(),
            self.architecture.as_str(),
            self.runtime_temp_dir.as_deref(),
        );
        Ok(())
    }

    async fn allocate_event_id(
        &self,
        input: &CaptureExecuteInput,
        command_id: &str,
    ) -> Result<String, CheckpointCaptureExecutionError> {
        (self.deps.allocate_event)(input.thread_id.clone(), command_id.to_string())
            .await
            .map_err(|cause| wrap_execution_error(input, cause))
    }

    async fn materialize_baseline(
        &self,
        scope: &CheckpointScope,
        root_node: &ExecutionNode,
        run: &Run,
        context: &CheckpointCaptureContext,
        ordinal_within_scope: i64,
    ) -> Result<Checkpoint, CheckpointCaptureExecutionError> {
        let checkpoint = (self.deps.materialize_baseline_checkpoint)(
            scope.clone(),
            ordinal_within_scope,
            root_node.id.clone(),
            run.requested_at.clone(),
            context.side_chat,
        )
        .await
        .map_err(|cause| CheckpointCaptureExecutionError::new("", "", "", cause))?;
        checkpoint.ok_or_else(|| {
            CheckpointCaptureExecutionError::new(
                "",
                "",
                "",
                "baseline checkpoint was not materialized",
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn capture_repository(
        &self,
        input: &CaptureExecuteInput,
        context: &CheckpointCaptureContext,
        recorded_scopes: &HashMap<String, CheckpointScope>,
        prepared: &CheckpointScope,
        run: &Run,
        root_node: &ExecutionNode,
        provider_thread: &ProviderThread,
        captured_at: &str,
        exclude_paths: &Option<Vec<String>>,
        _nested: &Option<HashMap<String, Vec<String>>>,
    ) -> Result<Vec<RepositoryCaptureEvent>, CheckpointCaptureExecutionError> {
        let recorded = recorded_scopes.get(&prepared.id);
        // A recorded scope keeps the run that first used it; only a renamed folder rewrites it.
        let changed = recorded.is_none()
            || recorded.is_some_and(|recorded| {
                recorded.cwd != prepared.cwd || recorded.label != prepared.label
            });
        let target = match recorded {
            None => prepared.clone(),
            Some(recorded) if changed => CheckpointScope {
                run_id: recorded.run_id.clone(),
                node_id: recorded.node_id.clone(),
                created_at: recorded.created_at.clone(),
                ..prepared.clone()
            },
            Some(recorded) => recorded.clone(),
        };
        let captured = (self.deps.capture_repository)(
            target.clone(),
            run.id.clone(),
            root_node.id.clone(),
            run.ordinal,
            captured_at.to_string(),
            run.requested_at.clone(),
            context.repository_scopes_with_baseline.contains(&target.id),
            exclude_paths.clone(),
        )
        .await
        .map_err(|cause| wrap_execution_error(input, cause))?;
        let _ = provider_thread;
        Ok(match captured {
            None => Vec::new(),
            Some(capture) => vec![RepositoryCaptureEvent {
                scope: if changed { Some(target) } else { None },
                baseline: capture.baseline,
                checkpoint: capture.checkpoint,
            }],
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
struct RepositoryCaptureEvent {
    scope: Option<CheckpointScope>,
    baseline: Option<Checkpoint>,
    checkpoint: Checkpoint,
}

fn wrap_execution_error(
    input: &CaptureExecuteInput,
    cause: String,
) -> CheckpointCaptureExecutionError {
    CheckpointCaptureExecutionError::new(&input.thread_id, &input.run_id, &input.scope_id, cause)
}

/// `makeCheckpointTurnItem` (lines 425–456).
#[allow(clippy::too_many_arguments)]
pub fn make_checkpoint_turn_item(
    deps: &CaptureDeps,
    run: &Run,
    root_node: &ExecutionNode,
    provider_thread: &ProviderThread,
    checkpoint: &Checkpoint,
    completed_at: &str,
) -> serde_json::Value {
    let _ = deps;
    serde_json::json!({
        "id": format!("cp:{}:{}", provider_thread.driver, checkpoint.id),
        "threadId": run.thread_id,
        "runId": run.id,
        "nodeId": root_node.id,
        "providerThreadId": provider_thread.id,
        "providerTurnId": root_node.provider_turn_id,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": run.ordinal * 100 + 99,
        "status": "completed",
        "title": null,
        "startedAt": completed_at,
        "completedAt": completed_at,
        "updatedAt": completed_at,
        "type": "checkpoint",
        "checkpointId": checkpoint.id,
        "scopeId": checkpoint.scope_id,
        "files": checkpoint.files,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS: execute gates (settled/rolled_back/incomplete) and turn-item shape (part-6 slice)
    fn context_with(run_status: &str, checkpoint_id: Option<&str>) -> CheckpointCaptureContext {
        CheckpointCaptureContext {
            thread: Some(serde_json::json!({})),
            run: Some(Run {
                id: "run-1".to_string(),
                thread_id: "thread-1".to_string(),
                ordinal: 3,
                status: run_status.to_string(),
                requested_at: "2026-01-01T00:00:00Z".to_string(),
                provider_instance_id: "codex".to_string(),
                active_attempt_id: Some("attempt-1".to_string()),
                checkpoint_id: checkpoint_id.map(str::to_string),
                completed_at: None,
            }),
            root_node: Some(ExecutionNode {
                id: "node-1".to_string(),
                checkpoint_scope_id: "scope-1".to_string(),
                provider_turn_id: Some("turn-1".to_string()),
                status: "running".to_string(),
                completed_at: None,
            }),
            scope: Some(CheckpointScope {
                id: "scope-1".to_string(),
                cwd: "/ws".to_string(),
                label: "ws".to_string(),
                run_id: "run-1".to_string(),
                node_id: "node-1".to_string(),
                created_at: "2026-01-01T00:00:00Z".to_string(),
            }),
            provider_thread: Some(ProviderThread {
                id: "pth-1".to_string(),
                driver: "codex".to_string(),
            }),
            preserved_checkpoint_ordinals: Vec::new(),
            side_chat: false,
            repository_scopes: Vec::new(),
            repository_scopes_with_baseline: HashSet::new(),
        }
    }

    fn deps_for(context: CheckpointCaptureContext) -> CaptureDeps {
        CaptureDeps {
            get_capture_context: Arc::new(move |_| {
                let context = context.clone();
                Box::pin(async move { Ok(context) })
            }),
            captures_so_far: Arc::new(|_| Box::pin(async { Ok(serde_json::json!(0)) })),
            materialize_baseline_checkpoint: Arc::new(|scope, ordinal, node_id, _at, _force| {
                Box::pin(async move {
                    Ok(Some(Checkpoint {
                        id: format!("cp-{ordinal}"),
                        scope_id: scope.id,
                        node_id,
                        run_id: None,
                        files: Vec::new(),
                    }))
                })
            }),
            capture: Arc::new(
                |scope, run_id, node_id, _ordinal, _at, _force, _before, _exclude| {
                    Box::pin(async move {
                        Ok(Checkpoint {
                            id: "cp-final".to_string(),
                            scope_id: scope.id,
                            node_id,
                            run_id: Some(run_id),
                            files: vec![serde_json::json!({ "path": "a.txt" })],
                        })
                    })
                },
            ),
            capture_repository: Arc::new(|_, _, _, _, _, _, _, _| Box::pin(async { Ok(None) })),
            repository_scopes: Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
            nested_scope_paths: Arc::new(|_| Box::pin(async { Ok(HashMap::new()) })),
            get_thread_records_runs: Arc::new(|_, _| {
                Box::pin(async {
                    Ok(vec![Run {
                        id: "run-1".to_string(),
                        thread_id: "thread-1".to_string(),
                        ordinal: 3,
                        status: "waiting".to_string(),
                        requested_at: "2026-01-01T00:00:00Z".to_string(),
                        provider_instance_id: "codex".to_string(),
                        active_attempt_id: Some("attempt-1".to_string()),
                        checkpoint_id: None,
                        completed_at: None,
                    }])
                })
            }),
            get_thread_turn_items: Arc::new(|_, _, _| Box::pin(async { Ok(Vec::new()) })),
            allocate_event: Arc::new(|_thread, _command| {
                Box::pin(async { Ok("evt-1".to_string()) })
            }),
            with_thread_lock: Arc::new(|_| Box::pin(async { Ok(()) })),
            commit_events: Arc::new(|_events| Box::pin(async { Ok(()) })),
            make_interrupt_result_turn_item: Arc::new(|_, _, _, _| {
                Box::pin(async { serde_json::json!({ "type": "run_interrupt_result" }) })
            }),
            now_iso: Arc::new(|| "2026-01-01T01:00:00Z".to_string()),
        }
    }

    fn service(context: CheckpointCaptureContext) -> CheckpointCaptureServiceV2 {
        CheckpointCaptureServiceV2::layer(
            deps_for(context),
            "linux".to_string(),
            "x64".to_string(),
            None,
            None,
            HashMap::new(),
        )
    }

    fn input() -> CaptureExecuteInput {
        CaptureExecuteInput {
            thread_id: "thread-1".to_string(),
            run_id: "run-1".to_string(),
            scope_id: "scope-1".to_string(),
        }
    }

    #[tokio::test]
    async fn settled_run_with_checkpoint_is_a_noop() {
        let service = service(context_with("completed", Some("cp-x")));
        service.execute(&input()).await.expect("noop");
    }

    #[tokio::test]
    async fn rolled_back_runs_are_preserved() {
        let service = service(context_with("rolled_back", None));
        service.execute(&input()).await.expect("noop");
    }

    #[tokio::test]
    async fn incomplete_targets_report_execution_error() {
        let mut context = context_with("waiting", None);
        context.scope = None;
        let service = service(context);
        let error = service.execute(&input()).await.expect_err("incomplete");
        assert_eq!(
            error.cause.as_deref(),
            Some("The persisted checkpoint capture target is incomplete or was discarded.")
        );
        assert_eq!(error.tag(), "CheckpointCaptureExecutionError");
        assert!(is_checkpoint_capture_execution_error(&serde_json::json!({
            "_tag": "CheckpointCaptureExecutionError",
        })));
        assert!(!is_checkpoint_capture_execution_error(&serde_json::json!(
            {}
        )));
    }

    #[tokio::test]
    async fn waiting_run_captures_and_commits_checkpoint_events() {
        let service = service(context_with("waiting", None));
        service.execute(&input()).await.expect("capture");
    }

    #[test]
    fn checkpoint_turn_item_shape_matches_ts() {
        let deps = deps_for(context_with("waiting", None));
        let run = Run {
            id: "run-1".to_string(),
            thread_id: "thread-1".to_string(),
            ordinal: 3,
            ..Default::default()
        };
        let node = ExecutionNode {
            id: "node-1".to_string(),
            checkpoint_scope_id: "scope-1".to_string(),
            provider_turn_id: Some("turn-1".to_string()),
            status: "running".to_string(),
            completed_at: None,
        };
        let thread = ProviderThread {
            id: "pth-1".to_string(),
            driver: "codex".to_string(),
        };
        let checkpoint = Checkpoint {
            id: "cp-9".to_string(),
            scope_id: "scope-1".to_string(),
            node_id: "node-1".to_string(),
            run_id: Some("run-1".to_string()),
            files: vec![serde_json::json!({ "path": "a.txt" })],
        };
        let item = make_checkpoint_turn_item(
            &deps,
            &run,
            &node,
            &thread,
            &checkpoint,
            "2026-01-01T01:00:00Z",
        );
        assert_eq!(item["ordinal"], serde_json::json!(399));
        assert_eq!(item["type"], serde_json::json!("checkpoint"));
        assert_eq!(item["checkpointId"], serde_json::json!("cp-9"));
        assert_eq!(item["scopeId"], serde_json::json!("scope-1"));
        assert_eq!(item["status"], serde_json::json!("completed"));
        assert_eq!(REPOSITORY_CAPTURE_CONCURRENCY, 6);
    }
}
