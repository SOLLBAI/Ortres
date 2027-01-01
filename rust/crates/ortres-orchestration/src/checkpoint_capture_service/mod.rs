//! Port of `apps/server/src/orchestration-v2/CheckpointCaptureService.ts`: snapshots the folders of
//! a run that has settled and records their checkpoints. Records are in their stored form.

use std::collections::HashMap;
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt, stream};
use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use ortres_store::control_reads::ProjectionStoreV2Error;
use ortres_store::control_reads::capture_context::{
    CheckpointCaptureContext, get_checkpoint_capture_context,
};
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_records::records::{ThreadRecords, get_thread_records};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use crate::event_sink::EventSinkWriteError;
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::CommitCommandInput;
use crate::run_execution_service::RunExecutionCause;
use crate::run_interrupt_result::{
    InterruptResultTurnItemInput, OrchestrationV2ExecutionNode, OrchestrationV2ProviderThread,
    OrchestrationV2Run, make_interrupt_result_turn_item,
};
use crate::sql_client::{Clock, SqlClient};
use crate::thread_command_executor::ThreadCommandExecutor;

/// Git processes are already capped server-wide; this keeps one thread from taking every slot.
const REPOSITORY_CAPTURE_CONCURRENCY: usize = 6;

const INCOMPLETE_TARGET: &str =
    "The persisted checkpoint capture target is incomplete or was discarded.";

#[derive(Debug, Clone, PartialEq)]
pub struct CheckpointCaptureExecutionError {
    pub thread_id: String,
    pub run_id: String,
    pub scope_id: String,
    pub cause: RunExecutionCause,
}

impl CheckpointCaptureExecutionError {
    pub fn new(thread_id: &str, run_id: &str, scope_id: &str, cause: RunExecutionCause) -> Self {
        Self {
            thread_id: thread_id.to_owned(),
            run_id: run_id.to_owned(),
            scope_id: scope_id.to_owned(),
            cause,
        }
    }
}

impl fmt::Display for CheckpointCaptureExecutionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Checkpoint capture failed.")
    }
}

impl std::error::Error for CheckpointCaptureExecutionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

/// The input of `CheckpointService.materializeBaselineCheckpoint`.
#[derive(Debug, Clone, PartialEq)]
pub struct MaterializeBaselineInput {
    pub scope: Value,
    pub ordinal_within_scope: i64,
    /// The run materializing the baseline: its root node, and when it was requested.
    pub node_id: String,
    pub captured_at: String,
    /// Records a missing checkpoint without touching Git, for side chats sharing a parent's
    /// worktree.
    pub force_missing: bool,
}

/// The input of `CheckpointService.capture`.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureInput {
    pub scope: Value,
    pub run_id: Option<String>,
    pub node_id: String,
    pub ordinal_within_scope: i64,
    pub app_run_ordinal: Option<i64>,
    pub captured_at: String,
    pub force_missing: bool,
    pub exclude_paths: Vec<String>,
    /// `captures_so_far` from before an earlier wait on the folder's lock, when there was one.
    pub captures_before_lock: Option<u64>,
}

/// The input of `CheckpointService.captureRepository`.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureRepositoryInput {
    pub scope: Value,
    pub run_id: String,
    pub node_id: String,
    pub ordinal_within_scope: i64,
    pub captured_at: String,
    pub baseline_captured_at: String,
    pub baseline_recorded: bool,
    pub exclude_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CapturedRepository {
    pub baseline: Option<Value>,
    pub checkpoint: Value,
    /// Untracked paths the checkpoint's size limit left out.
    pub skipped_paths: Vec<String>,
}

/// The members of `CheckpointServiceV2` a capture uses. A folder that cannot be captured has a
/// checkpoint with the status `missing` or `error`, so none of them fails.
pub trait CaptureCheckpoints: Send + Sync {
    fn repository_scopes(
        &self,
        root_scope: Value,
        project_id: String,
        worktree_path: Option<String>,
    ) -> BoxFuture<'_, Vec<Value>>;

    /// Per scope id, the folders inside the scope's own that other scopes capture.
    fn nested_scope_paths(&self, scopes: Vec<Value>)
    -> BoxFuture<'_, HashMap<String, Vec<String>>>;

    /// How many captures have finished in a folder, for a caller that waits on it before
    /// `capture`.
    fn captures_so_far(&self, cwd: &str) -> u64;

    fn materialize_baseline_checkpoint(
        &self,
        input: MaterializeBaselineInput,
    ) -> BoxFuture<'_, Value>;

    fn capture(&self, input: CaptureInput) -> BoxFuture<'_, Value>;

    /// Like `capture`, also naming the untracked paths left out for their size.
    fn capture_with_skipped(&self, input: CaptureInput) -> BoxFuture<'_, (Value, Vec<String>)> {
        Box::pin(async move { (self.capture(input).await, Vec::new()) })
    }

    /// `None` when the run left the repository as it found it.
    fn capture_repository(
        &self,
        input: CaptureRepositoryInput,
    ) -> BoxFuture<'_, Option<CapturedRepository>>;
}

/// The member of `EventSinkV2` a capture uses.
pub trait CaptureEvents: Send + Sync {
    fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> BoxFuture<'_, Result<(), EventSinkWriteError>>;
}

impl CaptureEvents for SqlEventSink {
    fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> BoxFuture<'_, Result<(), EventSinkWriteError>> {
        Box::pin(async move { SqlEventSink::commit_command(self, input).await.map(|_| ()) })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureExecuteInput {
    pub thread_id: String,
    pub run_id: String,
    pub scope_id: String,
}

pub trait CheckpointCaptureServiceV2Shape: Send + Sync {
    fn execute<'a>(
        &'a self,
        input: &'a CaptureExecuteInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), CheckpointCaptureExecutionError>> + Send + 'a>>;
}

/// What the layer is built from.
pub struct CaptureServices {
    pub sql: SqlClient,
    pub events: Arc<dyn CaptureEvents>,
    pub checkpoints: Arc<dyn CaptureCheckpoints>,
    pub thread_commands: Arc<ThreadCommandExecutor>,
    pub now: Clock,
}

pub struct CheckpointCaptureServiceV2 {
    services: CaptureServices,
}

/// `layer`.
pub fn layer(services: CaptureServices) -> CheckpointCaptureServiceV2 {
    CheckpointCaptureServiceV2 { services }
}

/// The records of a run that can be captured.
struct Target {
    run: Value,
    root_node: Value,
    scope: Value,
    provider_thread: Value,
}

struct RootCapture {
    thread_start: Option<Value>,
    baseline: Option<Value>,
    checkpoint: Value,
    skipped_paths: Vec<String>,
}

struct RepositoryCapture {
    /// The scope, when it is new or changed.
    scope: Option<Value>,
    captured: CapturedRepository,
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn owned(value: &Value) -> String {
    text(value).to_owned()
}

/// Runs settle before capture; `waiting` is a run persisted before captures ran after settling.
fn is_settled(run: &Value) -> bool {
    matches!(
        text(&run["status"]),
        "completed" | "interrupted" | "cancelled"
    )
}

/// `None` when there is nothing to capture.
fn target_of(context: &CheckpointCaptureContext) -> Result<Option<Target>, RunExecutionCause> {
    if let Some(run) = &context.run {
        // A checkpoint on a settled run proves this at-least-once effect already committed.
        let committed = is_settled(run) && !run["checkpointId"].is_null();
        // Rollback uses the same lane and can precede a capture retry; preserve the restored
        // workspace and discarded run.
        if committed || run["status"] == "rolled_back" {
            return Ok(None);
        }
    }
    if let (Some(run), Some(root_node), Some(scope), Some(provider_thread)) = (
        &context.run,
        &context.root_node,
        &context.scope,
        &context.provider_thread,
    ) && (run["status"] == "waiting" || is_settled(run))
        && root_node["checkpointScopeId"] == scope["id"]
    {
        return Ok(Some(Target {
            run: run.clone(),
            root_node: root_node.clone(),
            scope: scope.clone(),
            provider_thread: provider_thread.clone(),
        }));
    }
    Err(RunExecutionCause(INCOMPLETE_TARGET.into()))
}

/// One capture while it is written down.
struct Recording<'a> {
    input: &'a CaptureExecuteInput,
    target: &'a Target,
    command_id: &'a str,
    captured_at: &'a str,
}

impl Recording<'_> {
    fn event(&self, event_type: &str, payload: Value) -> Value {
        json!({
            "id": allocate::event(allocate::EventInput {
                thread_id: Some(&self.input.thread_id),
                command_id: Some(self.command_id),
                ..allocate::EventInput::default()
            }),
            "type": event_type,
            "threadId": self.input.thread_id,
            "runId": self.target.run["id"],
            "nodeId": self.target.root_node["id"],
            "providerInstanceId": self.target.run["providerInstanceId"],
            "occurredAt": self.captured_at,
            "payload": payload,
        })
    }

    fn driver_event(&self, event_type: &str, payload: Value) -> Value {
        let mut event = self.event(event_type, payload);
        event["driver"] = self.target.provider_thread["driver"].clone();
        event
    }

    fn checkpoint(&self, checkpoint: Value) -> Value {
        let (run_id, node_id) = (checkpoint["runId"].clone(), checkpoint["nodeId"].clone());
        let mut event = self.driver_event("checkpoint.captured", checkpoint);
        event["nodeId"] = node_id;
        if run_id.is_null() {
            if let Some(event) = event.as_object_mut() {
                event.remove("runId");
            }
        } else {
            event["runId"] = run_id;
        }
        event
    }

    /// `makeCheckpointTurnItem`.
    fn checkpoint_turn_item(&self, checkpoint: &Value) -> Value {
        let Target {
            run,
            root_node,
            provider_thread,
            ..
        } = self.target;
        let native_item_id = format!("checkpoint:{}", text(&checkpoint["id"]));
        json!({
            "id": derive::turn_item_from_provider_item(
                text(&provider_thread["driver"]),
                &native_item_id,
            ),
            "threadId": run["threadId"],
            "runId": run["id"],
            "nodeId": root_node["id"],
            "providerThreadId": provider_thread["id"],
            "providerTurnId": root_node["providerTurnId"],
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": run["ordinal"].as_i64().unwrap_or_default() * 100 + 99,
            "status": "completed",
            "title": null,
            "startedAt": self.captured_at,
            "completedAt": self.captured_at,
            "updatedAt": self.captured_at,
            "type": "checkpoint",
            "checkpointId": checkpoint["id"],
            "scopeId": checkpoint["scopeId"],
            "files": checkpoint["files"],
        })
    }

    fn skipped_paths_notice(&self, skipped_paths: &[String]) -> Option<Value> {
        if skipped_paths.is_empty() {
            return None;
        }
        let Target {
            run,
            root_node,
            provider_thread,
            ..
        } = self.target;
        Some(json!({
            "id": derive::run_signal_turn_item(text(&run["id"]), "checkpoint-skipped-paths"),
            "threadId": run["threadId"],
            "runId": run["id"],
            "nodeId": root_node["id"],
            "providerThreadId": provider_thread["id"],
            "providerTurnId": root_node["providerTurnId"],
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": run["ordinal"].as_i64().unwrap_or_default() * 100 + 98,
            "type": "system_notice",
            "status": "completed",
            "title": "Checkpoint skipped large untracked files",
            "message": format!(
                "These untracked paths were larger than the checkpoint size limit and were left out: {}",
                skipped_paths.join(", ")
            ),
            "startedAt": self.captured_at,
            "completedAt": self.captured_at,
            "updatedAt": self.captured_at,
        }))
    }

    fn interrupt_result(&self, reason: Option<&str>) -> Value {
        let Target {
            run,
            root_node,
            provider_thread,
            ..
        } = self.target;
        make_interrupt_result_turn_item(&InterruptResultTurnItemInput {
            run: &OrchestrationV2Run {
                id: owned(&run["id"]),
                thread_id: owned(&run["threadId"]),
                ordinal: run["ordinal"].as_i64().unwrap_or_default(),
            },
            root_node: &OrchestrationV2ExecutionNode {
                id: owned(&root_node["id"]),
                provider_turn_id: root_node["providerTurnId"].as_str().map(str::to_owned),
            },
            provider_thread: &OrchestrationV2ProviderThread {
                id: owned(&provider_thread["id"]),
            },
            reason,
            completed_at: self.captured_at,
        })
    }

    fn repository_events(&self, captures: impl Iterator<Item = RepositoryCapture>) -> Vec<Value> {
        let mut events = Vec::new();
        for RepositoryCapture { scope, captured } in captures {
            events.extend(scope.map(|scope| self.event("checkpoint-scope.created", scope)));
            events.extend(captured.baseline.map(|baseline| self.checkpoint(baseline)));
            events.push(self.checkpoint(captured.checkpoint));
        }
        events
    }
}

impl CaptureServices {
    /// Each is checked on its own, so a retried capture fills only what is missing.
    async fn materialize_baseline(
        &self,
        target: &Target,
        context: &CheckpointCaptureContext,
        ordinal_within_scope: i64,
    ) -> Option<Value> {
        if (context.preserved_checkpoint_ordinals).contains(&ordinal_within_scope) {
            return None;
        }
        // Attributed to the run materializing it. The thread's scope may already be a later run's:
        // one queued meanwhile, or sent after Stop.
        let baseline = MaterializeBaselineInput {
            scope: target.scope.clone(),
            ordinal_within_scope,
            node_id: owned(&target.root_node["id"]),
            captured_at: owned(&target.run["requestedAt"]),
            force_missing: context.side_chat,
        };
        let baseline = self.checkpoints.materialize_baseline_checkpoint(baseline);
        Some(baseline.await)
    }

    async fn capture_root(
        &self,
        target: &Target,
        context: &CheckpointCaptureContext,
        captured_at: &str,
        exclude_paths: Vec<String>,
    ) -> RootCapture {
        let Target {
            run,
            root_node,
            scope,
            ..
        } = target;
        let ordinal = run["ordinal"].as_i64().unwrap_or_default();
        let baseline_ordinal = (ordinal - 1).max(0);
        // Materializing a baseline waits on the folder's lock before the capture does.
        let captures_before_lock = self.checkpoints.captures_so_far(text(&scope["cwd"]));
        let thread_start = match baseline_ordinal {
            0 => None,
            _ => self.materialize_baseline(target, context, 0).await,
        };
        let baseline = self
            .materialize_baseline(target, context, baseline_ordinal)
            .await;
        let (checkpoint, skipped_paths) = self
            .checkpoints
            .capture_with_skipped(CaptureInput {
                scope: scope.clone(),
                run_id: run["id"].as_str().map(str::to_owned),
                node_id: owned(&root_node["id"]),
                ordinal_within_scope: ordinal,
                app_run_ordinal: Some(ordinal),
                captured_at: captured_at.to_owned(),
                force_missing: context.side_chat,
                exclude_paths,
                captures_before_lock: Some(captures_before_lock),
            })
            .await;
        RootCapture {
            thread_start,
            baseline,
            checkpoint,
            skipped_paths,
        }
    }

    /// Only a repository with something to show is recorded, so the rest cost no events, rows or
    /// bytes on the wire.
    async fn capture_repository(
        &self,
        target: &Target,
        context: &CheckpointCaptureContext,
        captured_at: &str,
        nested: &HashMap<String, Vec<String>>,
        mut scope: Value,
    ) -> Option<RepositoryCapture> {
        let recorded = (context.repository_scopes.iter()).find(|known| known["id"] == scope["id"]);
        // A recorded scope keeps the run that first used it; only a renamed folder rewrites it.
        let changed = recorded
            .is_none_or(|known| known["cwd"] != scope["cwd"] || known["label"] != scope["label"]);
        if let Some(recorded) = recorded {
            if changed {
                for key in ["runId", "nodeId", "createdAt"] {
                    scope[key] = recorded[key].clone();
                }
            } else {
                scope = recorded.clone();
            }
        }
        let id = owned(&scope["id"]);
        let run = &target.run;
        let captured = self.checkpoints.capture_repository(CaptureRepositoryInput {
            scope: scope.clone(),
            run_id: owned(&run["id"]),
            node_id: owned(&target.root_node["id"]),
            ordinal_within_scope: run["ordinal"].as_i64().unwrap_or_default(),
            captured_at: captured_at.to_owned(),
            baseline_captured_at: owned(&run["requestedAt"]),
            baseline_recorded: context.repository_scopes_with_baseline.contains(&id),
            exclude_paths: nested.get(&id).cloned().unwrap_or_default(),
        });
        let captured = captured.await?;
        Some(RepositoryCapture {
            scope: changed.then_some(scope),
            captured,
        })
    }

    /// Whether the run had a Stop that nothing answered, and what it said.
    async fn unanswered_stop(
        &self,
        thread_id: &str,
        run_id: &str,
    ) -> Result<Option<Value>, RunExecutionCause> {
        let filter = ProjectionRecordFilter {
            turn_item_types: Some(vec![
                "run_interrupt_request".to_owned(),
                "run_interrupt_result".to_owned(),
            ]),
            turn_item_run_ids: Some(vec![Some(run_id.to_owned())]),
            ..ProjectionRecordFilter::default()
        };
        let signals = self
            .records(thread_id, ProjectionRecordField::TurnItems, filter)
            .await?
            .turn_items;
        if (signals.iter()).any(|item| item["type"] == "run_interrupt_result") {
            return Ok(None);
        }
        Ok((signals.into_iter()).find(|item| item["type"] == "run_interrupt_request"))
    }

    async fn records(
        &self,
        thread_id: &str,
        field: ProjectionRecordField,
        filter: ProjectionRecordFilter,
    ) -> Result<ThreadRecords, RunExecutionCause> {
        let records = self
            .sql
            .read(|connection| get_thread_records(connection, thread_id, &[field], &filter))
            .await;
        records.map_err(|error| ProjectionStoreV2Error::from(error).into())
    }

    async fn commit(
        &self,
        recording: &Recording<'_>,
        root: RootCapture,
        mut events: Vec<Value>,
        skipped_paths: Vec<String>,
    ) -> Result<(), RunExecutionCause> {
        let Recording {
            input,
            target:
                Target {
                    run,
                    root_node,
                    scope,
                    ..
                },
            command_id,
            captured_at,
        } = *recording;
        let run_id = text(&run["id"]);
        let filter = ProjectionRecordFilter {
            run_ids: Some(vec![run_id.to_owned()]),
            ..ProjectionRecordFilter::default()
        };
        let runs = self
            .records(&input.thread_id, ProjectionRecordField::Runs, filter)
            .await?
            .runs;
        let Some(mut current) = runs.into_iter().next() else {
            return Ok(());
        };
        let legacy_waiting = current["status"] == "waiting";
        if current["activeAttemptId"] != run["activeAttemptId"]
            || !(legacy_waiting || is_settled(&current))
        {
            return Ok(());
        }
        // A Stop accepted once the provider's turn had ended stored only its request: the terminal
        // already wrote `completed` (or legacy `waiting`). That Stop still wins here.
        let stop_request = if legacy_waiting || current["status"] == "completed" {
            self.unanswered_stop(&input.thread_id, run_id).await?
        } else {
            None
        };
        let settled_status = match stop_request {
            Some(_) => "interrupted",
            None => "completed",
        };
        let settles_run = legacy_waiting || stop_request.is_some();
        // Omitted to preserve cohort writes made after capture loaded the run.
        if let Some(current) = current.as_object_mut() {
            current.remove("delegatedCompletion");
        }
        let settle = |record: &mut Value| {
            record["status"] = settled_status.into();
            record["completedAt"] = captured_at.into();
        };

        // Root records come last: a client that takes the latest ordinal-0 baseline gets the
        // thread's.
        events.extend((root.thread_start).map(|baseline| recording.checkpoint(baseline)));
        events.extend((root.baseline).map(|baseline| recording.checkpoint(baseline)));
        let turn_item = recording.checkpoint_turn_item(&root.checkpoint);
        current["checkpointId"] = root.checkpoint["id"].clone();
        events.push(recording.checkpoint(root.checkpoint));
        events.push(recording.driver_event("turn-item.updated", turn_item));
        if let Some(notice) = recording.skipped_paths_notice(&skipped_paths) {
            events.push(recording.event("turn-item.updated", notice));
        }
        if let Some(stop_request) = &stop_request {
            let result = recording.interrupt_result(stop_request["message"].as_str());
            events.push(recording.event("turn-item.updated", result));
        }
        if settles_run {
            settle(&mut current);
        }
        events.push(recording.event("run.updated", current));
        if settles_run {
            let mut root_node = root_node.clone();
            settle(&mut root_node);
            root_node["checkpointScopeId"] = scope["id"].clone();
            events.push(recording.event("node.updated", root_node));
        }
        let command = CommitCommandInput {
            command_id: command_id.to_owned(),
            thread_id: input.thread_id.clone(),
            command_type: "checkpoint.capture".to_owned(),
            accepted_at: captured_at.to_owned(),
            events,
            effects: Vec::new(),
            cancel_unsettled_effects: None,
            update_delegated_completion_only_run_id: None,
        };
        self.events.commit_command(command).await?;
        Ok(())
    }

    async fn execute(&self, input: &CaptureExecuteInput) -> Result<(), RunExecutionCause> {
        let CaptureExecuteInput {
            thread_id,
            run_id,
            scope_id,
        } = input;
        let context = self
            .sql
            .read(|connection| {
                get_checkpoint_capture_context(connection, thread_id, run_id, scope_id)
            })
            .await
            .map_err(ProjectionStoreV2Error::from)?;
        let Some(target) = target_of(&context)? else {
            return Ok(());
        };
        let captured_at = format_iso_millis((self.now)());

        // The tracked Git folders the thread reaches now. One added since the turn began has no
        // baseline, so its first checkpoint lists no files; one removed is simply not captured.
        let repositories = if context.side_chat {
            Vec::new()
        } else {
            let project_id = context.project_id.clone();
            let worktree_path = context.worktree_path.clone();
            (self.checkpoints)
                .repository_scopes(target.scope.clone(), project_id, worktree_path)
                .await
        };
        let nested = if repositories.is_empty() {
            HashMap::new()
        } else {
            let mut scopes = vec![target.scope.clone()];
            scopes.extend(repositories.iter().cloned());
            self.checkpoints.nested_scope_paths(scopes).await
        };
        let excluded = nested.get(text(&target.scope["id"])).cloned();
        let root = self.capture_root(
            &target,
            &context,
            &captured_at,
            excluded.unwrap_or_default(),
        );
        let repositories = stream::iter(repositories.into_iter().enumerate())
            .map(|(index, scope)| {
                self.capture_repository(&target, &context, &captured_at, &nested, scope)
                    .map(move |captured| (index, captured))
            })
            .buffer_unordered(REPOSITORY_CAPTURE_CONCURRENCY)
            .collect::<Vec<_>>();
        let (root, mut repositories) = futures::join!(root, repositories);
        repositories.sort_by_key(|(index, _)| *index);
        let repositories: Vec<RepositoryCapture> = (repositories.into_iter())
            .filter_map(|(_, captured)| captured)
            .collect();
        let mut skipped_paths = root.skipped_paths.clone();
        for capture in &repositories {
            skipped_paths.extend(capture.captured.skipped_paths.iter().cloned());
        }
        skipped_paths.sort();
        skipped_paths.dedup();

        let recording = Recording {
            input,
            target: &target,
            command_id: &format!(
                "command:effect:checkpoint.capture:{}",
                text(&target.run["id"])
            ),
            captured_at: &captured_at,
        };
        let events = recording.repository_events(repositories.into_iter());
        // Stop and deletion may commit while Git captures; reread under their lock before
        // finalizing.
        let commit = self.commit(&recording, root, events, skipped_paths);
        self.thread_commands
            .with_lock(thread_id.clone(), commit)
            .await
    }
}

impl CheckpointCaptureServiceV2Shape for CheckpointCaptureServiceV2 {
    fn execute<'a>(
        &'a self,
        input: &'a CaptureExecuteInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), CheckpointCaptureExecutionError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.services.execute(input).await.map_err(|cause| {
                CheckpointCaptureExecutionError::new(
                    &input.thread_id,
                    &input.run_id,
                    &input.scope_id,
                    cause,
                )
            })
        })
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::panic,
    clippy::result_large_err,
    clippy::unwrap_used
)]
mod tests;
