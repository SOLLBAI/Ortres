//! The threads of the cases, and the services of `makeHarness` as fakes that record their calls.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use futures::{FutureExt, StreamExt};
use ortres_shared::date_parse::date_parse;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::shell_thread_rows::ShellRowOptions;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::super::{
    BranchPullRequestOptions, PullRequestMergeEvent, SettleScriptInput, SettleScripts,
    SettlementFiles, SettlementGit, SettlementProjections, SettlementProjects,
    SettlementPullRequests, SettlementServerSettings, SettlementTerminals,
    ThreadSettlementServiceV2, ThreadSettlementServices,
};
use crate::provider_commit_batch::BoxError;
use crate::provider_session_manager::test_fixture::clock::{Latch, Queue, TestClock, settle};
use crate::pull_request_sync_reactor::test_hosts::TestHosts;
use crate::pull_request_sync_reactor::{
    BackgroundOrchestrator, PullRequestProjections, PullRequestSummaries, SummaryOptions,
};
use crate::run_execution_service::RunExecutionServerSettings;

/// The time of the pure cases.
pub(super) const PURE_NOW: &str = "2026-06-10T12:00:00.000Z";
/// The time of the worker cases.
pub(super) const NOW: &str = "2026-08-28T12:00:00.000Z";
pub(super) const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
pub(super) const MINUTE_MS: i64 = 60 * 1_000;
pub(super) const PROJECT_ID: &str = "settlement-project";

pub(super) fn millis(time: &str) -> i64 {
    date_parse(time).unwrap()
}

/// `at`: a time of the pure cases.
pub(super) fn at(offset_ms: i64) -> String {
    format_iso_millis(millis(PURE_NOW) + offset_ms)
}

/// A time of the worker cases.
pub(super) fn from_now(offset_ms: i64) -> String {
    format_iso_millis(millis(NOW) + offset_ms)
}

/// `{ ...base, ...overrides }`.
pub(super) fn merged(mut base: Value, overrides: Value) -> Value {
    if let (Value::Object(base), Value::Object(overrides)) = (&mut base, overrides) {
        base.extend(overrides);
    }
    base
}

pub(super) fn shell(overrides: Value) -> Value {
    let identity = json!({
        "id": "thread-1",
        "projectId": "project-1",
        "title": "Thread",
        "providerInstanceId": "codex",
        "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "worktreePath": null,
        "activeProviderThreadId": null,
        "lineage": {
            "rootThreadId": "thread-1",
            "parentThreadId": null,
            "relationshipToParent": null,
        },
        "forkedFrom": null,
        "createdBy": "user",
        "creationSource": "web",
    });
    let activity = json!({
        "activeRunId": null,
        "latestVisibleMessage": null,
        "hasActionableProposedPlan": false,
        "itemCount": 0,
        "visibleItemCount": 0,
        "lastVisitedAt": null,
        "deletedAt": null,
        "branch": null,
        "linkedPullRequest": null,
        "status": "idle",
        "activityRunStatus": null,
        "pendingRuntimeRequest": null,
        "pendingBackgroundTasks": [],
        "latestRunId": null,
        "latestRunRequestedAt": null,
        "latestRunStartedAt": null,
        "latestRunCompletedAt": null,
        "latestUserMessageAt": null,
    });
    let resuming = overrides.get("latestUserMessageAt").cloned();
    let lifecycle = json!({
        "latestResumingMessageAt": resuming.unwrap_or_default(),
        "createdAt": at(-30 * DAY_MS),
        "updatedAt": at(-10 * DAY_MS),
        "archivedAt": null,
        "settledOverride": null,
        "settledAt": null,
        "snoozedUntil": null,
        "snoozedAt": null,
        "pinnedAt": null,
    });
    merged(merged(merged(identity, activity), lifecycle), overrides)
}

/// `persistedLink`.
pub(super) fn persisted_link(state: Option<&str>, linked_at: &str) -> Value {
    let snapshot = state.map(|state| {
        json!({
            "state": state,
            "title": "Pull request",
            "headBranch": "feature",
            "baseBranch": "main",
            "isDraft": false,
            "updatedAt": linked_at,
            "syncedAt": linked_at,
        })
    });
    json!({
        "host": "example.test",
        "repository": "owner/repository",
        "number": 42,
        "url": "https://example.test/owner/repository/pull/42",
        "source": "manual",
        "linkedAt": linked_at,
        "snapshot": snapshot,
        "stack": null,
    })
}

/// A persisted link whose pull request merged at `merged_at`.
pub(super) fn merged_link(linked_at: &str, merged_at: &str) -> Value {
    let mut link = persisted_link(Some("open"), linked_at);
    link["snapshot"]["state"] = json!("merged");
    link["snapshot"]["mergedAt"] = json!(merged_at);
    link
}

/// A merged link that was synced at `NOW`.
pub(super) fn synced_merged_link(linked_at: &str) -> Value {
    let mut link = merged_link(linked_at, NOW);
    link["snapshot"]["updatedAt"] = json!(NOW);
    link["snapshot"]["syncedAt"] = json!(NOW);
    link
}

/// `linkedPullRequest` or `branchPullRequest` of a thread.
pub(super) fn reference(repository: &str, number: u64) -> Value {
    json!({
        "projectId": PROJECT_ID,
        "repository": repository,
        "number": number,
        "url": format!("https://example.test/owner/repository/pull/{number}"),
    })
}

pub(super) fn make_project(id: &str, workspace_root: &str) -> Value {
    json!({
        "id": id,
        "title": format!("Project {id}"),
        "workspaceRoot": workspace_root,
        "defaultModelSelection": null,
        "scripts": [],
        "createdAt": "2026-08-01T00:00:00.000Z",
        "updatedAt": NOW,
    })
}

pub(super) fn default_project() -> Value {
    make_project(PROJECT_ID, "/workspace/project")
}

pub(super) fn make_thread(id: &str, overrides: Value) -> Value {
    let defaults = json!({
        "id": id,
        "projectId": PROJECT_ID,
        "title": id,
        "createdAt": "2026-08-01T00:00:00.000Z",
        "updatedAt": "2026-08-20T00:00:00.000Z",
        "latestUserMessageAt": "2026-08-20T00:00:00.000Z",
    });
    shell(merged(defaults, overrides))
}

/// `appThread`.
pub(super) fn app_thread(
    id: &str,
    settled_override: Option<&str>,
    worktree_path: Option<&str>,
) -> Value {
    let settled_at = (settled_override == Some("settled")).then_some(NOW);
    let identity = json!({
        "createdBy": "user",
        "creationSource": "web",
        "id": id,
        "projectId": PROJECT_ID,
        "title": id,
        "providerInstanceId": "codex",
        "modelSelection": { "instanceId": "codex", "model": "gpt-5" },
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": worktree_path,
        "activeProviderThreadId": null,
        "lineage": {
            "parentThreadId": null,
            "relationshipToParent": null,
            "rootThreadId": id,
        },
    });
    let lifecycle = json!({
        "forkedFrom": null,
        "createdAt": NOW,
        "updatedAt": NOW,
        "archivedAt": null,
        "settledOverride": settled_override,
        "settledAt": settled_at,
        "lastVisitedAt": null,
        "deletedAt": null,
    });
    merged(identity, lifecycle)
}

/// `{ ...DEFAULT_SERVER_SETTINGS, ...overrides }`, as far as settlement reads it.
pub(super) fn settings(overrides: Value) -> ServerSettings {
    let defaults = json!({
        "sidebarAutoSettleOnMerge": true,
        "sidebarAutoSettleAfterDays": 3,
        "sidebarAutoSettleKeepPullRequests": false,
        "projectSettingsOverrides": {},
    });
    match merged(defaults, overrides) {
        Value::Object(settings) => settings,
        other => panic!("settings are no object: {other}"),
    }
}

pub(super) fn make_pull_request_summary(reference: &Value, state: &str) -> Value {
    let repository = reference["repository"].as_str().unwrap();
    let number = reference["number"].as_u64().unwrap();
    json!({
        "provider": "github",
        "projectId": reference["projectId"],
        "repository": repository,
        "number": number,
        "title": "Pull request",
        "url": format!("https://example.test/{repository}/pull/{number}"),
        "state": state,
        "headBranch": "feature",
        "baseBranch": "main",
        "updatedAt": NOW,
    })
}

pub(super) fn make_branch_pull_request(state: &str) -> Value {
    json!({
        "number": 42,
        "title": "Pull request",
        "url": "https://example.test/owner/repository/pull/42",
        "baseRef": "main",
        "headRef": "feature",
        "state": state,
        "repositoryKey": "example.test/owner/repository",
        "updatedAt": NOW,
        "closedAt": (state == "closed").then_some(NOW),
        "mergedAt": (state == "merged").then_some(NOW),
    })
}

/// An encoded `OrchestrationV2DomainEvent` of `NOW`.
pub(super) fn domain_event(kind: &str, id: &str, thread_id: &str, payload: Value) -> Value {
    json!({
        "type": kind,
        "id": id,
        "threadId": thread_id,
        "occurredAt": NOW,
        "payload": payload,
    })
}

pub(super) fn settled_event(thread: &Value) -> Value {
    let id = id_of(thread);
    let event_id = format!("event:settled:{id}");
    domain_event("thread.settled", &event_id, id, thread.clone())
}

pub(super) fn background_ended(event_id: &str, thread_id: &str, run_id: &str) -> Value {
    let payload = json!({ "runId": run_id, "restartCancelledBackgroundWork": [] });
    domain_event(
        "run.background-work-cancelled",
        event_id,
        thread_id,
        payload,
    )
}

pub(super) fn id_of(row: &Value) -> &str {
    row["id"].as_str().unwrap()
}

/// The `ProjectionStoreV2` of the cases that run on the SQL store: only what they store.
#[derive(Default)]
pub(super) struct Store {
    threads: Mutex<Vec<Value>>,
    runs: Mutex<Vec<Value>>,
}

fn upsert(rows: &mut Vec<Value>, row: &Value) {
    match rows.iter_mut().find(|stored| stored["id"] == row["id"]) {
        Some(stored) => *stored = row.clone(),
        None => rows.push(row.clone()),
    }
}

impl Store {
    pub(super) fn apply(&self, event: &Value) {
        let is_run = event["type"].as_str().unwrap().starts_with("run.");
        let rows = if is_run { &self.runs } else { &self.threads };
        upsert(&mut rows.lock().unwrap(), &event["payload"]);
    }

    pub(super) fn get_thread(&self, thread_id: &str) -> Option<Value> {
        let threads = self.threads.lock().unwrap();
        threads
            .iter()
            .find(|thread| thread["id"] == thread_id)
            .cloned()
    }

    /// Not deleted, in the order of `updated_at` and id.
    fn live_threads(&self) -> Vec<Value> {
        let mut threads = self.threads.lock().unwrap().clone();
        threads.retain(|thread| thread["deletedAt"].is_null());
        threads.sort_by_key(|thread| {
            let updated_at = thread["updatedAt"].as_str().unwrap().to_owned();
            (updated_at, id_of(thread).to_owned())
        });
        threads
    }

    /// The `WHERE` of `getSettlementCandidates`, without the messages, runtime requests and link
    /// cards that no case stores.
    fn settlement_candidates(&self, thread_id: Option<&str>) -> Vec<Value> {
        let live = self.live_threads();
        let runs = self.runs.lock().unwrap();
        let holds_child = |parent_id: &Value| {
            live.iter().any(|parent| {
                parent["id"] == *parent_id
                    && parent["archivedAt"].is_null()
                    && parent["settledOverride"] != "settled"
            })
        };
        live.iter()
            .filter(|thread| thread_id.is_none_or(|id| thread["id"] == id))
            .filter(|thread| {
                [
                    "archivedAt",
                    "settledOverride",
                    "pinnedAt",
                    "autoSettleDisabledAt",
                ]
                .iter()
                .all(|key| thread[*key].is_null())
            })
            .filter(|thread| {
                thread["lineage"]["relationshipToParent"] != "subagent"
                    || !holds_child(&thread["lineage"]["parentThreadId"])
            })
            .filter(|thread| {
                !runs.iter().any(|run| {
                    run["threadId"] == thread["id"]
                        && matches!(
                            run["status"].as_str(),
                            Some("preparing" | "starting" | "running" | "waiting")
                        )
                })
            })
            .map(|thread| {
                let latest = runs
                    .iter()
                    .filter(|run| run["threadId"] == thread["id"])
                    .max_by_key(|run| run["ordinal"].as_u64());
                let of_latest = |key: &str| latest.map_or(Value::Null, |run| run[key].clone());
                let row = json!({
                    "pinnedAt": null,
                    "autoSettleDisabledAt": null,
                    "snoozedUntil": null,
                    "snoozedAt": null,
                    "status": latest.map_or(json!("idle"), |run| run["status"].clone()),
                    "latestRunId": of_latest("id"),
                    "latestRunRequestedAt": of_latest("requestedAt"),
                    "latestRunStartedAt": of_latest("startedAt"),
                    "latestRunCompletedAt": of_latest("completedAt"),
                    "latestUserMessageAt": null,
                    "latestResumingMessageAt": null,
                    "activityRunStatus": null,
                    "activityRunStartedAt": null,
                    "pendingRuntimeRequest": null,
                    "pendingGuestMessageCount": 0,
                    "pendingBackgroundTasks": [],
                });
                merged(thread.clone(), row)
            })
            .collect()
    }

    fn threads_with_pull_requests(&self, include_archived: bool) -> Vec<Value> {
        self.live_threads()
            .into_iter()
            .filter(|thread| include_archived || thread["archivedAt"].is_null())
            .filter(|thread| {
                thread["pullRequests"]
                    .as_array()
                    .is_some_and(|links| !links.is_empty())
            })
            .collect()
    }
}

/// A `PubSub`. A subscriber gets what is published after it subscribed.
struct PubSub<T>(Mutex<Vec<UnboundedSender<T>>>);

impl<T: Clone + Send + 'static> PubSub<T> {
    fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    fn subscribe(&self) -> BoxStream<'static, T> {
        let (sender, receiver) = unbounded_channel();
        self.0.lock().unwrap().push(sender);
        stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|item| (item, receiver))
        })
        .boxed()
    }

    fn publish(&self, item: T) {
        for subscriber in self.0.lock().unwrap().iter() {
            // A subscriber that ended takes nothing.
            let _ = subscriber.send(item.clone());
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct BranchCall {
    pub(super) cwd: String,
    pub(super) branch: String,
    pub(super) options: BranchPullRequestOptions,
}

#[derive(Debug, Clone)]
pub(super) struct SummaryCall {
    pub(super) reference: Value,
    pub(super) options: SummaryOptions,
}

pub(super) type BranchHook =
    Arc<dyn Fn(BranchCall) -> BoxFuture<'static, Result<Option<Value>, Value>> + Send + Sync>;
pub(super) type SummaryHook =
    Arc<dyn Fn(SummaryCall) -> BoxFuture<'static, Result<Value, Value>> + Send + Sync>;
pub(super) type DispatchHook =
    Arc<dyn Fn(Arc<World>, Value) -> BoxFuture<'static, ()> + Send + Sync>;
pub(super) type ScriptHook = Arc<dyn Fn(SettleScriptInput) -> BoxFuture<'static, ()> + Send + Sync>;
pub(super) type UnitHook = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;
pub(super) type SubprocessHook = Arc<dyn Fn(String) -> BoxFuture<'static, bool> + Send + Sync>;

/// A `branchPullRequest` that answers at once.
pub(super) fn answers_branch(
    answer: impl Fn(&BranchCall) -> Result<Option<Value>, Value> + Send + Sync + 'static,
) -> Option<BranchHook> {
    Some(Arc::new(move |call: BranchCall| {
        std::future::ready(answer(&call)).boxed()
    }))
}

/// A `pullRequestSummary` that answers at once.
pub(super) fn answers_summary(
    answer: impl Fn(&SummaryCall) -> Value + Send + Sync + 'static,
) -> Option<SummaryHook> {
    Some(Arc::new(move |call: SummaryCall| {
        std::future::ready(Ok::<_, Value>(answer(&call))).boxed()
    }))
}

/// An `onDispatch` that opens `latch`.
pub(super) fn opens_on_dispatch(latch: &Latch) -> Option<DispatchHook> {
    let latch = latch.clone();
    Some(Arc::new(move |_: Arc<World>, _: Value| {
        latch.open();
        std::future::ready(()).boxed()
    }))
}

/// `HarnessOptions`.
#[derive(Default)]
pub(super) struct Options {
    /// `TestClock.setTime`; the epoch when the case sets none.
    pub(super) now_ms: i64,
    pub(super) threads: Vec<Value>,
    /// The default project when `None`.
    pub(super) projects: Option<Vec<Value>>,
    pub(super) settings: Option<ServerSettings>,
    pub(super) branch_pull_request: Option<BranchHook>,
    pub(super) pull_request_summary: Option<SummaryHook>,
    pub(super) existing_worktree_paths: Vec<&'static str>,
    pub(super) unreadable_paths: Vec<&'static str>,
    pub(super) on_dispatch: Option<DispatchHook>,
    pub(super) on_script_run: Option<ScriptHook>,
    pub(super) on_close_idle: Option<UnitHook>,
    /// Runs after the candidates are read, before they are answered.
    pub(super) after_candidates: Option<UnitHook>,
    pub(super) has_active_subprocess: Option<SubprocessHook>,
    pub(super) current_threads: Arc<Mutex<Vec<Value>>>,
    pub(super) store: Option<Arc<Store>>,
}

/// `options` of a case at `NOW`.
pub(super) fn at_now(threads: Vec<Value>) -> Options {
    Options {
        now_ms: millis(NOW),
        threads,
        ..Options::default()
    }
}

/// Every service the settlement service takes, and what it was asked.
pub(super) struct World {
    me: Weak<World>,
    options: Options,
    pub(super) clock: Arc<TestClock>,
    pub(super) activation: Latch,
    pub(super) threads: Mutex<Vec<Value>>,
    pub(super) settings: Mutex<ServerSettings>,
    settings_reads: Mutex<usize>,
    settings_changes: PubSub<ServerSettings>,
    merges: PubSub<PullRequestMergeEvent>,
    refreshes: PubSub<()>,
    domain_events: PubSub<Value>,
    pub(super) observed_events: Queue<String>,
    pub(super) snapshot_reads: Queue<()>,
    pub(super) candidate_reads: Mutex<Vec<Option<String>>>,
    commands: Mutex<Vec<Value>>,
    branch_calls: Mutex<Vec<BranchCall>>,
    summary_calls: Mutex<Vec<SummaryCall>>,
    invalidated_cwds: Mutex<Vec<String>>,
    pub(super) closed_idle: Queue<String>,
    pub(super) script_runs: Queue<SettleScriptInput>,
}

impl World {
    fn projects(&self) -> Vec<Value> {
        let projects = self.options.projects.clone();
        projects.unwrap_or_else(|| vec![default_project()])
    }

    pub(super) fn set_threads(&self, threads: Vec<Value>) {
        *self.threads.lock().unwrap() = threads;
    }

    pub(super) fn commands(&self) -> Vec<Value> {
        self.commands.lock().unwrap().clone()
    }

    /// The `threadId` of each command, in order.
    pub(super) fn settled_ids(&self) -> Vec<String> {
        self.commands()
            .iter()
            .map(|command| command["threadId"].as_str().unwrap().to_owned())
            .collect()
    }

    pub(super) fn branch_calls(&self) -> Vec<BranchCall> {
        self.branch_calls.lock().unwrap().clone()
    }

    /// The branch of each call, sorted.
    pub(super) fn sorted_branches(&self) -> Vec<String> {
        let mut branches: Vec<String> = self
            .branch_calls()
            .into_iter()
            .map(|call| call.branch)
            .collect();
        branches.sort();
        branches
    }

    pub(super) fn summary_calls(&self) -> Vec<SummaryCall> {
        self.summary_calls.lock().unwrap().clone()
    }

    pub(super) fn invalidated_cwds(&self) -> Vec<String> {
        self.invalidated_cwds.lock().unwrap().clone()
    }

    pub(super) fn settings_reads(&self) -> usize {
        *self.settings_reads.lock().unwrap()
    }

    /// `updateSettings`.
    pub(super) fn update_settings(&self, patch: Value) {
        let next = {
            let mut settings = self.settings.lock().unwrap();
            if let Value::Object(patch) = patch {
                settings.extend(patch);
            }
            settings.clone()
        };
        self.settings_changes.publish(next);
    }

    pub(super) fn publish_event(&self, event: Value) {
        self.domain_events.publish(event);
    }

    pub(super) fn publish_refresh(&self) {
        self.refreshes.publish(());
    }

    pub(super) fn publish_merge(&self) {
        self.merges.publish(PullRequestMergeEvent {
            project_id: PROJECT_ID.to_owned(),
            repository: "owner/repository".to_owned(),
            number: 42,
            merged_at: NOW.to_owned(),
        });
    }
}

impl BackgroundOrchestrator for World {
    fn dispatch(&self, command: Value) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            assert_eq!(command["type"], "thread.auto-settle", "Unexpected command");
            self.commands.lock().unwrap().push(command.clone());
            if let Some(hook) = &self.options.on_dispatch {
                hook(self.me.upgrade().unwrap(), command).await;
            }
            Ok(())
        })
    }

    fn stream_domain_events(&self) -> BoxStream<'static, Result<Value, BoxError>> {
        let observed = self.observed_events.clone();
        self.domain_events
            .subscribe()
            .map(move |event| {
                observed.offer(event["id"].as_str().unwrap().to_owned());
                Ok(event)
            })
            .boxed()
    }
}

impl PullRequestProjections for World {
    fn get_threads_with_pull_requests<'a>(
        &'a self,
        _thread_id: Option<&'a str>,
        include_archived: bool,
    ) -> BoxFuture<'a, Result<Vec<Value>, BoxError>> {
        Box::pin(async move {
            if let Some(store) = &self.options.store {
                return Ok(store.threads_with_pull_requests(include_archived));
            }
            let threads = self.threads.lock().unwrap().clone();
            Ok(threads
                .into_iter()
                .filter(|thread| include_archived || thread["archivedAt"].is_null())
                .map(|mut thread| {
                    if thread["pullRequests"].is_null() {
                        thread["pullRequests"] = json!([]);
                    }
                    thread
                })
                .collect())
        })
    }
}

impl SettlementProjections for World {
    fn get_settlement_candidates<'a>(
        &'a self,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<Value>, BoxError>> {
        Box::pin(async move {
            let read = thread_id.map(str::to_owned);
            self.candidate_reads.lock().unwrap().push(read);
            self.snapshot_reads.offer(());
            let candidates = match &self.options.store {
                Some(store) => store.settlement_candidates(thread_id),
                None => {
                    let threads = self.threads.lock().unwrap().clone();
                    threads
                        .into_iter()
                        .filter(|thread| thread_id.is_none_or(|id| thread["id"] == id))
                        .collect()
                }
            };
            if let Some(hook) = &self.options.after_candidates {
                hook().await;
            }
            Ok(candidates)
        })
    }

    fn get_thread<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, BoxError>> {
        Box::pin(async move {
            if let Some(store) = &self.options.store {
                return Ok(store.get_thread(thread_id));
            }
            let thread = {
                let threads = self.options.current_threads.lock().unwrap();
                threads
                    .iter()
                    .find(|thread| thread["id"] == thread_id)
                    .cloned()
            };
            assert!(thread.is_some(), "Unexpected thread read: {thread_id}");
            Ok(thread)
        })
    }

    fn get_shell_snapshot<'a>(
        &'a self,
        options: &'a ShellRowOptions,
    ) -> BoxFuture<'a, Result<Value, BoxError>> {
        Box::pin(async move {
            let threads = match &self.options.store {
                Some(store) => store.threads.lock().unwrap().clone(),
                None => self.options.current_threads.lock().unwrap().clone(),
            };
            let (archived_threads, active_threads): (Vec<Value>, Vec<Value>) = threads
                .into_iter()
                .filter(|thread| thread["deletedAt"].is_null())
                .filter(|thread| {
                    options
                        .worktree_path
                        .as_deref()
                        .is_none_or(|path| thread["worktreePath"].as_str() == Some(path))
                })
                .partition(|thread| !thread["archivedAt"].is_null());
            Ok(json!({
                "threads": active_threads,
                "archivedThreads": archived_threads,
            }))
        })
    }
}

impl SettlementProjects for World {
    fn list_shells(&self) -> BoxFuture<'_, Result<Vec<Value>, BoxError>> {
        std::future::ready(Ok(self.projects())).boxed()
    }

    fn get_shell<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, BoxError>> {
        let project = self
            .projects()
            .into_iter()
            .find(|project| project["id"] == project_id);
        std::future::ready(Ok(project)).boxed()
    }
}

impl RunExecutionServerSettings for World {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        Box::pin(async move {
            *self.settings_reads.lock().unwrap() += 1;
            Ok(self.settings.lock().unwrap().clone())
        })
    }
}

impl SettlementServerSettings for World {
    fn subscribe_changes(&self) -> BoxStream<'static, ServerSettings> {
        self.settings_changes.subscribe()
    }
}

impl SettlementGit for World {
    fn branch_pull_request<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
        options: BranchPullRequestOptions,
    ) -> BoxFuture<'a, Result<Option<Value>, Value>> {
        Box::pin(async move {
            let call = BranchCall {
                cwd: cwd.to_owned(),
                branch: branch.to_owned(),
                options,
            };
            self.branch_calls.lock().unwrap().push(call.clone());
            match &self.options.branch_pull_request {
                Some(hook) => hook(call).await,
                None => Ok(None),
            }
        })
    }

    fn invalidate_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, ()> {
        self.invalidated_cwds.lock().unwrap().push(cwd.to_owned());
        std::future::ready(()).boxed()
    }
}

impl PullRequestSummaries for World {
    fn summary(
        &self,
        reference: Value,
        options: SummaryOptions,
    ) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async move {
            let call = SummaryCall { reference, options };
            self.summary_calls.lock().unwrap().push(call.clone());
            match &self.options.pull_request_summary {
                Some(hook) => hook(call).await,
                None => Ok(make_pull_request_summary(&call.reference, "open")),
            }
        })
    }
}

impl SettlementPullRequests for World {
    fn subscribe_merges(&self) -> BoxStream<'static, PullRequestMergeEvent> {
        self.merges.subscribe()
    }

    fn subscribe_refreshes(&self) -> BoxStream<'static, ()> {
        self.refreshes.subscribe()
    }
}

impl SettlementTerminals for World {
    fn has_active_subprocess<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, bool> {
        match &self.options.has_active_subprocess {
            Some(hook) => hook(thread_id.to_owned()),
            None => std::future::ready(false).boxed(),
        }
    }

    fn close_on_settle<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.closed_idle.offer(thread_id.to_owned());
            if let Some(hook) = &self.options.on_close_idle {
                hook().await;
            }
        })
    }
}

impl SettleScripts for World {
    fn run_for_thread(
        &self,
        input: SettleScriptInput,
    ) -> BoxFuture<'_, Result<Option<BoxFuture<'static, ()>>, BoxError>> {
        Box::pin(async move {
            self.script_runs.offer(input.clone());
            if let Some(hook) = &self.options.on_script_run {
                hook(input).await;
            }
            Ok(None)
        })
    }
}

impl SettlementFiles for World {
    fn exists(&self, path: PathBuf) -> BoxFuture<'_, io::Result<bool>> {
        let is_one_of = |paths: &[&str]| paths.iter().any(|known| Path::new(known) == path);
        let exists = if is_one_of(&self.options.unreadable_paths) {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        } else {
            Ok(is_one_of(&self.options.existing_worktree_paths))
        };
        std::future::ready(exists).boxed()
    }
}

/// The service and its world.
pub(super) struct Harness {
    pub(super) world: Arc<World>,
    pub(super) service: ThreadSettlementServiceV2,
}

impl Harness {
    /// `makeHarness`.
    pub(super) async fn new(options: Options) -> Self {
        let clock = Arc::new(TestClock::default());
        clock.adjust(options.now_ms).await;
        let world = Arc::new_cyclic(|me: &Weak<World>| World {
            me: Weak::clone(me),
            clock: Arc::clone(&clock),
            activation: Latch::default(),
            threads: Mutex::new(options.threads.clone()),
            settings: Mutex::new(
                options
                    .settings
                    .clone()
                    .unwrap_or_else(|| settings(json!({}))),
            ),
            settings_reads: Mutex::new(0),
            settings_changes: PubSub::new(),
            merges: PubSub::new(),
            refreshes: PubSub::new(),
            domain_events: PubSub::new(),
            observed_events: Queue::default(),
            snapshot_reads: Queue::default(),
            candidate_reads: Mutex::default(),
            commands: Mutex::default(),
            branch_calls: Mutex::default(),
            summary_calls: Mutex::default(),
            invalidated_cwds: Mutex::default(),
            closed_idle: Queue::default(),
            script_runs: Queue::default(),
            options,
        });
        let activation = world.activation.clone();
        let service = ThreadSettlementServiceV2::new(ThreadSettlementServices {
            orchestrator: world.clone(),
            projections: world.clone(),
            projects: world.clone(),
            settings: world.clone(),
            git: world.clone(),
            pull_requests: world.clone(),
            terminals: world.clone(),
            scripts: world.clone(),
            files: world.clone(),
            source_control: Arc::new(TestHosts),
            random_uuid: Arc::new(|| "01010101-0101-4101-8101-010101010101".to_owned()),
            clock,
            activation: Some(Arc::new(move || activation.wait().boxed())),
        });
        Self { world, service }
    }

    /// `startHarness`.
    pub(super) async fn start(&self) {
        self.service.start().await.unwrap();
        self.world.activation.open();
        self.next_sweep().await;
        settle().await;
    }

    pub(super) async fn started(options: Options) -> Self {
        let harness = Self::new(options).await;
        harness.start().await;
        harness
    }

    /// Takes the next candidate read and waits for its sweep.
    pub(super) async fn next_sweep(&self) {
        self.world.snapshot_reads.take().await;
        self.service.drain().await;
    }

    /// The sweep of the timer, a minute later.
    pub(super) async fn minute_sweep(&self) {
        self.world.clock.adjust(MINUTE_MS).await;
        self.next_sweep().await;
    }
}
