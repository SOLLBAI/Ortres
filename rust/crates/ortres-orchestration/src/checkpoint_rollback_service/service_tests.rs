#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! The cases of `CheckpointRollbackService.test.ts`, and the service's part of
//! `CheckpointRollbackService.taskFolder.test.ts`, on a migrated database and the real event sink.
//! The checkpoint service, Git, task folders and the workspace lease stand in.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures::{FutureExt, poll};
use ortres_provider::provider_adapter_input::ProviderAdapterV2RuntimePolicy;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2ThreadSnapshot;
use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use ortres_store::project_store::apply_project_event;
use ortres_store::projection_apply::ProjectionWriter;
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use tokio::sync::Notify;

use super::*;
use crate::checkpoint_restore_safety::SHARED_WORKSPACE_RESTORE_MESSAGE;
use crate::event_sink::sql_context::{EventSinkOptions, layer as event_sink_layer};
use crate::event_sink::test_fixture::NoHosts;
use crate::provider_session_manager::ProviderWorkspaceMissingError;
use crate::runtime_request_service::tests::{FakeRuntime, FakeSessions};
use crate::thread_command_executor;

const NOW: &str = "2026-10-06T14:00:00.000Z";
const LATER: &str = "2026-10-06T15:00:00.000Z";
const THREAD: &str = "history";
const PROVIDER_THREAD: &str = "history-provider";
const SCOPE: &str = "history-root";
const REPOSITORY: &str = "history-repository";
const BRANCH: &str = "feature/rollback";

type Calls = Arc<Mutex<Vec<String>>>;

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ortres-rollback-{}", random_uuid_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(std::fs::canonicalize(path).unwrap())
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn path_text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

/// What the stand-ins answer, and what they were asked.
#[derive(Default)]
struct Config {
    repositories: Option<Vec<Value>>,
    restore_error: Option<Value>,
    task_folder: Option<RollbackTaskFolder>,
    unmanaged: bool,
    create_fails: bool,
    create_hangs: bool,
    /// Holds the only blocking thread from the moment the checkout fails.
    create_occupies_pool: Option<std::sync::mpsc::Receiver<()>>,
}

#[derive(Default)]
struct Fakes {
    config: Mutex<Config>,
    calls: Calls,
    restored: Mutex<Vec<(String, i64)>>,
    deleted_refs: Mutex<Vec<String>>,
    discarded: Mutex<Vec<i64>>,
    /// The folder each lease and reservation was taken for.
    locked: Mutex<Vec<String>>,
    restored_scopes: Mutex<Vec<String>>,
    events: Mutex<Vec<Value>>,
    lease: tokio::sync::Mutex<()>,
}

impl Fakes {
    fn call(&self, name: impl Into<String>) {
        self.calls.lock().unwrap().push(name.into());
    }

    fn calls(&self) -> Vec<String> {
        std::mem::take(&mut self.calls.lock().unwrap())
    }
}

impl RollbackCheckpoints for Fakes {
    fn repository_scopes_if_readable(
        &self,
        _: Value,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, Option<Vec<Value>>> {
        let repositories = self.config.lock().unwrap().repositories.clone();
        Box::pin(async move { repositories })
    }

    fn restore(&self, targets: Vec<(Value, Value)>, scopes: Vec<Value>) -> Called<'_, ()> {
        self.call("files");
        let scopes = scopes.iter().map(|scope| text(&scope["id"]));
        self.restored_scopes.lock().unwrap().extend(scopes);
        let error = self.config.lock().unwrap().restore_error.clone();
        self.restored
            .lock()
            .unwrap()
            .extend(targets.iter().map(|(scope, checkpoint)| {
                (
                    text(&scope["id"]),
                    checkpoint["ordinalWithinScope"].as_i64().unwrap(),
                )
            }));
        Box::pin(async move { error.map_or(Ok(()), |error| Err(RunExecutionCause(error))) })
    }

    fn delete_stale_refs(&self, _: Value, checkpoints: Vec<Value>) -> Called<'_, ()> {
        self.deleted_refs
            .lock()
            .unwrap()
            .extend(checkpoints.iter().map(|checkpoint| text(&checkpoint["id"])));
        Box::pin(async { Ok(()) })
    }

    fn discard_repository_snapshots(
        &self,
        _: Value,
        _: Value,
        ordinals: Vec<i64>,
    ) -> BoxFuture<'_, ()> {
        self.discarded.lock().unwrap().extend(ordinals);
        Box::pin(async {})
    }
}

impl RollbackGit for Fakes {
    fn prune_worktrees(&self, _: String) -> Called<'_, ()> {
        self.call("prune");
        Box::pin(async { Ok(()) })
    }

    fn create_worktree(&self, _: String, ref_name: String, path: String) -> Called<'_, ()> {
        assert_eq!(ref_name, BRANCH);
        self.call("create");
        let mut config = self.config.lock().unwrap();
        if let Some(release) = config.create_occupies_pool.take() {
            tokio::task::spawn_blocking(move || release.recv());
        }
        let (fails, hangs) = (config.create_fails, config.create_hangs);
        Box::pin(async move {
            // A task folder's checkout is made up, and nothing looks at it.
            if Path::new(&path).parent().is_some_and(Path::exists) {
                std::fs::create_dir_all(Path::new(&path).join(".git")).unwrap();
            }
            if hangs {
                std::future::pending::<()>().await;
            }
            match fails {
                true => Err(RunExecutionCause("the branch is gone".into())),
                false => Ok(()),
            }
        })
    }
}

impl RollbackTaskFolders for Fakes {
    fn find(&self, _: String) -> Called<'_, Option<RollbackTaskFolder>> {
        let folder = self.config.lock().unwrap().task_folder.clone();
        Box::pin(async move { Ok(folder) })
    }

    fn restore(
        &self,
        _: RollbackTaskFolder,
        branch: String,
        link_origin: Value,
        recreate: RecreateCheckout,
    ) -> Called<'_, ()> {
        assert_eq!(branch, BRANCH);
        assert_eq!(link_origin, Value::Null);
        self.call("restore folder");
        recreate("/repository".to_owned(), "/nonexistent/checkout".to_owned())
    }
}

impl RollbackWorkspace for Fakes {
    fn with_workspace_lease<'a>(&'a self, cwd: &'a str, effect: Rollback<'a>) -> Rollback<'a> {
        self.locked.lock().unwrap().push(cwd.to_owned());
        Box::pin(async move {
            let _lease = self.lease.lock().await;
            self.call("lease");
            let done = effect.await;
            self.call("leased");
            done
        })
    }

    fn with_checkpoint_restore_reservation<'a>(
        &'a self,
        cwd: &'a str,
        effect: Rollback<'a>,
    ) -> Rollback<'a> {
        self.locked.lock().unwrap().push(cwd.to_owned());
        Box::pin(async move {
            self.call("reserve");
            let done = effect.await;
            self.call("reserved");
            done
        })
    }
}

/// The real sink, keeping what it was given.
struct Recorded {
    sink: SqlEventSink,
    fakes: Arc<Fakes>,
}

impl RollbackEvents for Recorded {
    fn write(&self, events: Vec<Value>) -> BoxFuture<'_, Result<(), EventSinkWriteError>> {
        self.fakes.call("projection");
        self.fakes.events.lock().unwrap().extend(events.clone());
        RollbackEvents::write(&self.sink, events)
    }
}

struct Policy;

impl RuntimePolicyV2 for Policy {
    fn resolve(
        &self,
        input: RuntimePolicyResolveInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2RuntimePolicy, RuntimePolicyV2Error>> {
        let policy = serde_json::from_value(json!({
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "cwd": input.thread.worktree_path,
        }))
        .unwrap();
        async move { Ok(policy) }.boxed()
    }
}

struct World {
    service: CheckpointRollbackServiceV2,
    fakes: Arc<Fakes>,
    sql: SqlClient,
    /// Turns each provider rollback dropped.
    rolled_back_turns: Arc<Mutex<Vec<usize>>>,
    worktree: PathBuf,
    /// Removed with the world.
    _folder: Folder,
}

fn model() -> Value {
    json!({ "instanceId": "codex", "model": "test" })
}

fn apply(connection: &Connection, event_type: &str, thread_id: &str, payload: Value) {
    let event = json!({
        "id": format!("event:{}", random_uuid_v4()),
        "type": event_type,
        "threadId": thread_id,
        "occurredAt": NOW,
        "payload": payload,
    });
    ProjectionWriter {
        connection,
        hosts: &NoHosts,
    }
    .apply(&event, None)
    .unwrap();
}

fn thread(id: &str, worktree: &str) -> Value {
    json!({
        "createdBy": "user",
        "creationSource": "web",
        "id": id,
        "projectId": "project",
        "title": id,
        "providerInstanceId": "codex",
        "modelSelection": model(),
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": BRANCH,
        "worktreePath": worktree,
        "activeProviderThreadId": PROVIDER_THREAD,
        "lineage": { "parentThreadId": null, "relationshipToParent": null, "rootThreadId": id },
        "forkedFrom": null,
        "createdAt": NOW,
        "updatedAt": NOW,
        "archivedAt": null,
        "settledOverride": null,
        "settledAt": null,
        "lastVisitedAt": null,
        "deletedAt": null,
    })
}

fn scope(id: &str, kind: &str, cwd: &str) -> Value {
    let mut scope = json!({
        "id": id,
        "threadId": THREAD,
        "runId": "run-1",
        "nodeId": "node-1",
        "parentScopeId": if id == SCOPE { Value::Null } else { json!(SCOPE) },
        "providerThreadId": PROVIDER_THREAD,
        "kind": kind,
        "ordinalWithinParent": 0,
        "advancesAppRunCount": id == SCOPE,
        "cwd": cwd,
        "createdAt": NOW,
    });
    if kind == "manual" {
        scope["label"] = json!("api");
        scope["repositoryPath"] = json!(cwd);
    }
    scope
}

fn checkpoint(id: &str, scope_id: &str, ordinal: i64, run: Option<i64>, status: &str) -> Value {
    json!({
        "id": id,
        "threadId": THREAD,
        "scopeId": scope_id,
        "runId": run.map(|run| format!("run-{}", run.min(7))),
        "nodeId": format!("node-{}", run.unwrap_or(1).clamp(1, 7)),
        "parentCheckpointId": null,
        "ordinalWithinScope": ordinal,
        "appRunOrdinal": if scope_id == REPOSITORY { None } else { run },
        "ref": format!("refs/t3/{scope_id}/{ordinal}"),
        "status": status,
        "files": [],
        "capturedAt": NOW,
    })
}

/// `seedRollbackHistory`.
fn seed(connection: &Connection, worktree: &str) {
    apply(
        connection,
        "thread.created",
        THREAD,
        thread(THREAD, worktree),
    );
    let provider_thread = json!({
        "id": PROVIDER_THREAD,
        "driver": "codex",
        "providerInstanceId": "codex",
        "providerSessionId": "history-session",
        "appThreadId": THREAD,
        "ownerNodeId": null,
        "nativeThreadRef": null,
        "nativeConversationHeadRef": null,
        "status": "idle",
        "firstRunOrdinal": 1,
        "lastRunOrdinal": 6,
        "handoffIds": [],
        "forkedFrom": null,
        "createdAt": NOW,
        "updatedAt": NOW,
    });
    apply(
        connection,
        "provider-thread.updated",
        THREAD,
        provider_thread,
    );
    for (id, kind) in [(SCOPE, "root_run"), ("history-child", "subagent")] {
        apply(
            connection,
            "checkpoint-scope.created",
            THREAD,
            scope(id, kind, worktree),
        );
    }
    let statuses = [
        "completed",
        "completed",
        "completed",
        "interrupted",
        "failed",
        "cancelled",
        "rolled_back",
    ];
    let turn = |id: &str, run: i64, ordinal: i64, status: &str| {
        json!({
            "id": format!("turn-{id}"),
            "providerThreadId": PROVIDER_THREAD,
            "nodeId": format!("node-{run}"),
            "runAttemptId": format!("attempt-{}", if id == "2.5" { "2" } else { id }),
            "nativeTurnRef": { "driver": "codex", "nativeId": format!("native-{id}"), "strength": "strong" },
            "ordinal": ordinal,
            "status": if status == "rolled_back" { "completed" } else { status },
            "startedAt": NOW,
            "completedAt": NOW,
        })
    };
    for (ordinal, status) in (1..).zip(statuses) {
        apply(
            connection,
            "run.created",
            THREAD,
            json!({
                "id": format!("run-{ordinal}"),
                "threadId": THREAD,
                "ordinal": ordinal,
                "providerInstanceId": "codex",
                "modelSelection": model(),
                "providerThreadId": PROVIDER_THREAD,
                "userMessageId": format!("message-{ordinal}"),
                "rootNodeId": format!("node-{ordinal}"),
                "activeAttemptId": format!("attempt-{ordinal}"),
                "status": status,
                "requestedAt": NOW,
                "startedAt": NOW,
                "completedAt": NOW,
                "checkpointId": format!("checkpoint-{ordinal}"),
                "contextHandoffId": null,
            }),
        );
        apply(
            connection,
            "node.updated",
            THREAD,
            json!({
                "id": format!("node-{ordinal}"),
                "threadId": THREAD,
                "runId": format!("run-{ordinal}"),
                "parentNodeId": null,
                "rootNodeId": format!("node-{ordinal}"),
                "kind": "root_turn",
                "status": status,
                "countsForRun": true,
                "providerThreadId": PROVIDER_THREAD,
                "providerTurnId": format!("turn-{ordinal}"),
                "nativeItemRef": null,
                "runtimeRequestId": null,
                "checkpointScopeId": SCOPE,
                "startedAt": NOW,
                "completedAt": NOW,
            }),
        );
        // Every attempt of a discarded run is excluded, including an inactive retry.
        let attempts: &[(&str, i64)] = match ordinal {
            7 => &[("6.5", 13), ("7", 14)],
            _ => &[],
        };
        let own = ordinal.to_string();
        let attempts = match attempts {
            [] => vec![(own.as_str(), ordinal * 2)],
            attempts => attempts.to_vec(),
        };
        for (attempt, turn_ordinal) in attempts {
            apply(
                connection,
                "run-attempt.created",
                THREAD,
                json!({
                    "id": format!("attempt-{attempt}"),
                    "runId": format!("run-{ordinal}"),
                    "attemptOrdinal": if attempt == own { 2 } else { 1 },
                    "rootNodeId": format!("node-{ordinal}"),
                    "providerInstanceId": "codex",
                    "providerThreadId": PROVIDER_THREAD,
                    "providerTurnId": format!("turn-{attempt}"),
                    "reason": "initial",
                    "status": "completed",
                    "startedAt": NOW,
                    "completedAt": NOW,
                }),
            );
            apply(
                connection,
                "provider-turn.updated",
                THREAD,
                turn(attempt, ordinal, turn_ordinal, status),
            );
        }
    }
    // A continuation shares the target attempt; its first turn is no longer the boundary.
    apply(
        connection,
        "provider-turn.updated",
        THREAD,
        turn("2.5", 2, 5, "completed"),
    );
    for ordinal in 0..=8 {
        let scope_id = if ordinal == 8 { "history-child" } else { SCOPE };
        let status = if ordinal == 7 { "stale" } else { "ready" };
        let run = (ordinal > 0).then_some(ordinal);
        apply(
            connection,
            "checkpoint.captured",
            THREAD,
            checkpoint(
                &format!("checkpoint-{ordinal}"),
                scope_id,
                ordinal,
                run,
                status,
            ),
        );
    }
    // A tracked repository records only the turns that changed it: runs 2 and 4.
    apply(
        connection,
        "checkpoint-scope.created",
        THREAD,
        scope(REPOSITORY, "manual", worktree),
    );
    for ordinal in [2, 4] {
        let id = format!("repository-{ordinal}");
        let record = checkpoint(&id, REPOSITORY, ordinal, Some(ordinal), "ready");
        apply(connection, "checkpoint.captured", THREAD, record);
    }
}

fn world() -> World {
    let folder = Folder::new();
    let worktree = folder.0.join("worktrees").join("feature");
    std::fs::create_dir_all(worktree.join(".git")).unwrap();
    let connection = Connection::open_in_memory().unwrap();
    run_migrations(
        &connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    apply_project_event(
        &connection,
        &json!({
            "type": "project.created",
            "payload": {
                "projectId": "project",
                "title": "project",
                "workspaceRoot": path_text(&folder.0),
                "defaultModelSelection": null,
                "scripts": [],
                "createdAt": NOW,
                "updatedAt": NOW,
            },
        }),
    )
    .unwrap();
    seed(&connection, &path_text(&worktree));
    let sql = SqlClient::new(connection);
    let sink = event_sink_layer(
        sql.clone(),
        EventSinkOptions {
            hosts: Arc::new(NoHosts),
            now: Arc::new(|| 1_791_295_200_000),
            batch_provider_commits: false,
            is_viewed: Arc::new(|_| false),
        },
    );
    let fakes = Arc::new(Fakes::default());
    let rolled_back_turns: Arc<Mutex<Vec<usize>>> = Arc::default();
    let counted = Arc::clone(&rolled_back_turns);
    let called = Arc::clone(&fakes);
    let runtime = FakeRuntime {
        on_rollback: Some(Box::new(move |input| {
            let after = match &input.target {
                ProviderAdapterV2RollbackTarget::ThreadStart { .. } => 0.0,
                ProviderAdapterV2RollbackTarget::ProviderTurn { provider_turn, .. } => {
                    serde_json::to_value(provider_turn).unwrap()["ordinal"]
                        .as_f64()
                        .unwrap()
                }
            };
            let dropped = (input.provider_thread_turns.iter())
                .filter(|turn| {
                    serde_json::to_value(turn).unwrap()["ordinal"].as_f64() > Some(after)
                })
                .count();
            counted.lock().unwrap().push(dropped);
            called.call("provider");
            let snapshot = ProviderAdapterV2ThreadSnapshot {
                provider_thread: input.provider_thread,
                messages: Vec::new(),
                reasoning_message_ids: None,
                runtime_requests: Vec::new(),
                provider_payload: None,
            };
            Box::pin(async move { Ok(snapshot) })
        })),
        ..FakeRuntime::default()
    };
    let sessions = FakeSessions::new("history-session", runtime);
    let opened = Arc::clone(&fakes);
    let cwd = worktree.clone();
    *sessions.on_open.lock().unwrap() = Some(Box::new(move |input| {
        assert_eq!(input.provider_session_id, "history-session");
        assert_eq!(input.runtime_policy.cwd.as_deref(), cwd.to_str());
        if !cwd.exists() {
            return Err(ProviderSessionManagerV2Error::WorkspaceMissing(
                ProviderWorkspaceMissingError {
                    thread_id: THREAD.to_owned(),
                    cwd: path_text(&cwd),
                },
            ));
        }
        opened.call("session");
        Ok(())
    }));
    let managed = Arc::clone(&fakes);
    let event_ids = std::sync::atomic::AtomicUsize::new(0);
    let service = layer(RollbackServices {
        sql: sql.clone(),
        events: Arc::new(Recorded {
            sink,
            fakes: Arc::clone(&fakes),
        }),
        sessions,
        runtime_policy: Arc::new(Policy),
        checkpoints: fakes.clone(),
        git: fakes.clone(),
        task_folders: fakes.clone(),
        workspace: fakes.clone(),
        is_managed_worktree_path: Arc::new(move |_| {
            let managed = !managed.config.lock().unwrap().unmanaged;
            Box::pin(async move { managed })
        }),
        thread_commands: Arc::new(thread_command_executor::make()),
        allocate_event: Arc::new(move |thread_id| {
            let next = event_ids.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(format!("event:thread:{thread_id}:{next}"))
        }),
        now: Arc::new(|| LATER.to_owned()),
    });
    World {
        service,
        fakes,
        sql,
        rolled_back_turns,
        worktree,
        _folder: folder,
    }
}

fn input(ordinal: i64) -> RollbackInput {
    RollbackInput {
        thread_id: THREAD.to_owned(),
        provider_thread_id: PROVIDER_THREAD.to_owned(),
        checkpoint_id: format!("checkpoint-{ordinal}"),
        scope_id: SCOPE.to_owned(),
        restore_files: None,
        request_id: None,
    }
}

impl World {
    async fn rewind(
        &self,
        ordinal: i64,
    ) -> Result<(), CheckpointRollbackExecutionError<RollbackCause>> {
        self.service.execute(&input(ordinal)).await
    }

    async fn texts(&self, sql: &'static str) -> Vec<String> {
        self.sql
            .read(|connection| {
                let mut statement = connection.prepare(sql).unwrap();
                let rows = statement.query_map([], |row| row.get(0)).unwrap();
                rows.map(Result::unwrap).collect()
            })
            .await
    }

    async fn execute_sql(&self, sql: &'static str) {
        self.sql
            .run(|connection| connection.execute_batch(sql).unwrap())
            .await;
    }

    async fn run_statuses(&self) -> Vec<String> {
        self.texts("SELECT status FROM orchestration_v2_projection_runs ORDER BY ordinal")
            .await
    }
}

fn reason(
    result: Result<(), CheckpointRollbackExecutionError<RollbackCause>>,
) -> RollbackFailureReason {
    result.unwrap_err().reason
}

#[tokio::test]
async fn rolls_back_later_terminal_runs_despite_obsolete_unrelated_payloads() {
    let world = world();
    world
        .execute_sql(
            r#"UPDATE orchestration_v2_projection_runs
                 SET payload_json = '{"obsolete":"run"}' WHERE run_id = 'run-1';
               UPDATE orchestration_v2_projection_nodes
                 SET payload_json = '{"obsolete":"node"}' WHERE node_id = 'node-1';
               UPDATE orchestration_v2_projection_checkpoints
                 SET payload_json = json_set(payload_json, '$.files', 'obsolete file summary')
                 WHERE checkpoint_id IN
                   ('checkpoint-0', 'checkpoint-1', 'checkpoint-7', 'checkpoint-8')"#,
        )
        .await;
    world.rewind(2).await.unwrap();
    assert_eq!(*world.rolled_back_turns.lock().unwrap(), [4]);
    assert_eq!(
        *world.fakes.restored.lock().unwrap(),
        [(SCOPE.to_owned(), 2)]
    );
    let deleted: Vec<_> = (3..=6).map(|n| format!("checkpoint-{n}")).collect();
    assert_eq!(*world.fakes.deleted_refs.lock().unwrap(), deleted);
    assert_eq!(*world.fakes.discarded.lock().unwrap(), [3, 4, 5, 6]);
    let mut statuses = vec!["completed"; 2];
    statuses.extend(["rolled_back"; 5]);
    assert_eq!(world.run_statuses().await, statuses);
    let nodes = "SELECT status FROM orchestration_v2_projection_nodes ORDER BY node_id";
    assert_eq!(world.texts(nodes).await, statuses);
    let checkpoints = "SELECT status FROM orchestration_v2_projection_checkpoints
         WHERE scope_id != 'history-repository' ORDER BY ordinal_within_scope";
    assert_eq!(
        world.texts(checkpoints).await,
        [
            "ready", "ready", "ready", "stale", "stale", "stale", "stale", "stale", "ready"
        ]
    );
    let repository = "SELECT status FROM orchestration_v2_projection_checkpoints
         WHERE scope_id = 'history-repository' ORDER BY ordinal_within_scope";
    assert_eq!(world.texts(repository).await, ["ready", "stale"]);
    assert_eq!(*world.fakes.restored_scopes.lock().unwrap(), [SCOPE]);
    let worktree = path_text(&world.worktree);
    // The reservation, then the lease.
    assert_eq!(
        *world.fakes.locked.lock().unwrap(),
        [worktree.clone(), worktree]
    );
    assert_eq!(
        world.fakes.calls(),
        [
            "reserve",
            "lease",
            "session",
            "provider",
            "files",
            "projection",
            "leased",
            "reserved"
        ]
    );
}

#[tokio::test]
async fn rewinds_the_conversation_to_a_run_whose_snapshot_capture_failed() {
    let world = world();
    world
        .execute_sql(
            "UPDATE orchestration_v2_projection_checkpoints
               SET status = 'error', payload_json = json_set(payload_json, '$.status', 'error')
               WHERE checkpoint_id = 'checkpoint-2'",
        )
        .await;
    assert_eq!(
        reason(world.rewind(2).await),
        RollbackFailureReason::RollbackTargetInvalid
    );
    world.fakes.calls();
    let conversation = RollbackInput {
        restore_files: Some(false),
        ..input(2)
    };
    world.service.execute(&conversation).await.unwrap();
    assert_eq!(*world.rolled_back_turns.lock().unwrap(), [4]);
    assert!(world.fakes.restored.lock().unwrap().is_empty());
    // Nothing is rewritten, so no turn start has to wait for the provider.
    assert_eq!(
        world.fakes.calls(),
        ["lease", "session", "provider", "projection", "leased"]
    );
}

#[tokio::test]
async fn rewinds_stopped_runs_repeatedly_without_counting_discarded_turns_again() {
    let world = world();
    for ordinal in [5, 2, 0, 0] {
        world.rewind(ordinal).await.unwrap();
    }
    assert_eq!(*world.rolled_back_turns.lock().unwrap(), [1, 3, 3]);
    assert_eq!(world.run_statuses().await, ["rolled_back"; 7]);
    let ready = "SELECT checkpoint_id FROM orchestration_v2_projection_checkpoints
         WHERE status = 'ready' AND scope_id != 'history-repository' ORDER BY checkpoint_id";
    assert_eq!(world.texts(ready).await, ["checkpoint-0", "checkpoint-8"]);
    let last = "SELECT COALESCE(json_extract(payload_json, '$.lastRunOrdinal'), 'null')
         FROM orchestration_v2_projection_provider_threads";
    assert_eq!(world.texts(last).await, ["null"]);
}

#[tokio::test]
async fn skips_a_pending_rollback_once_the_thread_is_deleted() {
    let world = world();
    world
        .execute_sql(
            "UPDATE orchestration_v2_projection_threads
               SET payload_json = json_set(payload_json, '$.deletedAt', '2026-10-06T14:00:00.000Z')",
        )
        .await;
    // `getThread` still answers a deleted thread, as Node's does.
    world.rewind(2).await.unwrap();
    assert!(world.rolled_back_turns.lock().unwrap().is_empty());
    assert!(world.fakes.events.lock().unwrap().is_empty());
}

#[tokio::test]
async fn rejects_a_checkpoint_that_went_stale_while_the_workspace_was_leased() {
    let world = world();
    let held = world.fakes.lease.lock().await;
    let mut rewind = std::pin::pin!(world.rewind(2));
    let waiting = || !(world.fakes.calls.lock().unwrap()).contains(&"reserve".to_owned());
    // Bounded, so a rollback that never gets there fails the test instead of hanging it.
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if !waiting() {
            break;
        }
        assert!(poll!(rewind.as_mut()).is_pending());
        tokio::task::yield_now().await;
    }
    assert!(!waiting());
    world
        .execute_sql(
            "UPDATE orchestration_v2_projection_checkpoints
               SET status = 'stale', payload_json = json_set(payload_json, '$.status', 'stale')
               WHERE checkpoint_id = 'checkpoint-2'",
        )
        .await;
    drop(held);
    let error = rewind.await.unwrap_err();
    assert_eq!(error.reason, RollbackFailureReason::RollbackTargetInvalid);
    assert!(error.cause.is_none());
    assert_eq!(
        error.message(),
        "Rollback target checkpoint-2 for provider thread history-provider on thread history is incomplete or invalid."
    );
    assert_eq!(
        world.fakes.calls(),
        ["reserve", "lease", "leased", "reserved"]
    );
}

fn kept(world: &World) -> String {
    std::fs::read_to_string(world.worktree.join("unsaved.txt")).unwrap()
}

/// What a failed `git worktree remove` leaves: the folder without its checkout.
fn leftover(world: &World) {
    std::fs::remove_dir_all(&world.worktree).unwrap();
    std::fs::create_dir(&world.worktree).unwrap();
    std::fs::write(world.worktree.join("unsaved.txt"), "keep").unwrap();
}

fn siblings(world: &World) -> usize {
    let parent = world.worktree.parent().unwrap();
    std::fs::read_dir(parent).unwrap().count()
}

#[tokio::test]
async fn recreates_a_removed_worktree_before_opening_the_session() {
    for restore_files in [None, Some(false)] {
        let world = world();
        std::fs::remove_dir_all(&world.worktree).unwrap();
        let rewind = RollbackInput {
            restore_files,
            ..input(2)
        };
        world.service.execute(&rewind).await.unwrap();
        let calls = world.fakes.calls();
        let created: Vec<_> = (calls.iter())
            .filter(|call| ["prune", "create", "session"].contains(&call.as_str()))
            .collect();
        assert_eq!(created, ["prune", "create", "session"]);
    }
}

#[tokio::test]
async fn replaces_a_leftover_folder_only_for_a_file_restore() {
    let world_without_files = world();
    leftover(&world_without_files);
    let conversation = RollbackInput {
        restore_files: Some(false),
        ..input(2)
    };
    world_without_files
        .service
        .execute(&conversation)
        .await
        .unwrap();
    assert_eq!(kept(&world_without_files), "keep");
    assert!(
        !world_without_files
            .fakes
            .calls()
            .contains(&"create".to_owned())
    );

    let world = world();
    leftover(&world);
    world.rewind(2).await.unwrap();
    assert!(world.fakes.calls().contains(&"create".to_owned()));
    assert!(!world.worktree.join("unsaved.txt").exists());
    assert_eq!(siblings(&world), 1);
}

#[tokio::test]
async fn puts_a_leftover_folder_back_when_its_checkout_fails() {
    let world = world();
    leftover(&world);
    world.fakes.config.lock().unwrap().create_fails = true;
    assert_eq!(
        reason(world.rewind(2).await),
        RollbackFailureReason::UnexpectedFailure
    );
    assert_eq!(kept(&world), "keep");
    assert!(!world.worktree.join(".git").exists());
    assert_eq!(siblings(&world), 1);
    assert!(world.fakes.events.lock().unwrap().is_empty());
}

#[tokio::test]
async fn puts_a_leftover_folder_back_when_the_rollback_is_interrupted() {
    let world = world();
    leftover(&world);
    world.fakes.config.lock().unwrap().create_hangs = true;
    {
        let mut rewind = std::pin::pin!(world.rewind(2));
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if world.worktree.join(".git").exists() {
                break;
            }
            assert!(poll!(rewind.as_mut()).is_pending());
            tokio::task::yield_now().await;
        }
        assert_eq!(siblings(&world), 2);
    }
    assert_eq!(kept(&world), "keep");
    assert!(!world.worktree.join(".git").exists());
    assert_eq!(siblings(&world), 1);
}

#[test]
fn keeps_the_new_checkout_when_the_server_stops_before_the_old_folder_is_removed() {
    let folder = Folder::new();
    let worktree = folder.0.join("worktree");
    std::fs::create_dir(&worktree).unwrap();
    std::fs::write(worktree.join("old.txt"), "old").unwrap();
    let mut aside = SetAside::open(&path_text(&worktree)).unwrap();
    std::fs::create_dir(&worktree).unwrap();
    std::fs::write(worktree.join("new.txt"), "new").unwrap();
    aside.recreated = true;
    // What a runtime that shuts down does with the closure it never ran.
    drop(aside);
    assert!(worktree.join("new.txt").exists());
    assert!(!worktree.join("old.txt").exists());
    assert_eq!(std::fs::read_dir(&folder.0).unwrap().count(), 1);
}

#[tokio::test]
async fn refuses_to_replace_a_leftover_folder_another_thread_shares() {
    let world = world();
    leftover(&world);
    let shared = path_text(&world.worktree);
    world
        .sql
        .run(|connection| {
            apply(
                connection,
                "thread.created",
                "sharer",
                thread("sharer", &shared),
            )
        })
        .await;
    let error = world.rewind(2).await.unwrap_err();
    assert_eq!(error.reason, RollbackFailureReason::SharedWorkspace);
    assert_eq!(error.message(), SHARED_WORKSPACE_RESTORE_MESSAGE);
    assert_eq!(kept(&world), "keep");
    assert!(!world.fakes.calls().contains(&"create".to_owned()));
}

#[tokio::test]
async fn does_not_recreate_a_worktree_it_would_not_have_made() {
    let world = world();
    world.fakes.config.lock().unwrap().unmanaged = true;
    std::fs::remove_dir_all(&world.worktree).unwrap();
    let conversation = RollbackInput {
        restore_files: Some(false),
        ..input(2)
    };
    let error = world.service.execute(&conversation).await.unwrap_err();
    assert!(matches!(error.cause, Some(RollbackCause::Session(_))));
    assert!(!world.fakes.calls().contains(&"create".to_owned()));
}

fn task_folder(project_is_worktree: bool) -> RollbackTaskFolder {
    RollbackTaskFolder {
        project_is_worktree,
        ..RollbackTaskFolder::default()
    }
}

/// A linked project folder: the thread's own scope has no snapshot, its repositories do.
async fn linked_folder() -> World {
    let world = world();
    world
        .execute_sql(
            "UPDATE orchestration_v2_projection_checkpoints
               SET status = 'missing', payload_json = json_set(payload_json, '$.status', 'missing')
               WHERE scope_id = 'history-root'",
        )
        .await;
    let repositories = "SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes
         WHERE scope_id = 'history-repository'";
    let repositories: Vec<Value> = (world.texts(repositories).await.iter())
        .map(|scope| serde_json::from_str(scope).unwrap())
        .collect();
    {
        let mut config = world.fakes.config.lock().unwrap();
        config.task_folder = Some(task_folder(false));
        config.repositories = Some(repositories);
    }
    world
}

#[tokio::test]
async fn restores_each_repository_to_how_it_was_before_the_turn() {
    let world = linked_folder().await;
    world.rewind(2).await.unwrap();
    assert_eq!(
        *world.fakes.restored.lock().unwrap(),
        [(REPOSITORY.to_owned(), 2)]
    );
    assert_eq!(
        *world.fakes.restored_scopes.lock().unwrap(),
        [SCOPE, REPOSITORY]
    );
    let calls = world.fakes.calls();
    assert_eq!(&calls[2..5], ["restore folder", "prune", "create"]);
}

#[tokio::test]
async fn names_the_repositories_a_rewind_could_not_restore() {
    // The repository's only record of how it was before run 4 is lost, whether or not the run's
    // own snapshot worked.
    for run_snapshot in ["ready", "error"] {
        let world = linked_folder().await;
        world
            .execute_sql(
                "UPDATE orchestration_v2_projection_checkpoints
                   SET status = 'missing', payload_json = json_set(payload_json, '$.status', 'missing')
                   WHERE checkpoint_id = 'repository-2'",
            )
            .await;
        if run_snapshot == "error" {
            world
                .execute_sql(
                    "UPDATE orchestration_v2_projection_checkpoints
                       SET status = 'error', payload_json = json_set(payload_json, '$.status', 'error')
                       WHERE checkpoint_id = 'repository-4'",
                )
                .await;
        }
        let rewind = RollbackInput {
            request_id: Some("command:rewind".to_owned()),
            restore_files: Some(false),
            ..input(1)
        };
        // A conversation rewind reads no repositories.
        world.service.execute(&rewind).await.unwrap();
        assert_ne_first(&world, "thread.metadata-updated");

        let world = linked_folder().await;
        world
            .execute_sql(
                "UPDATE orchestration_v2_projection_checkpoints
                   SET status = 'missing', payload_json = json_set(payload_json, '$.status', 'missing')
                   WHERE checkpoint_id = 'repository-2'",
            )
            .await;
        if run_snapshot == "error" {
            world
                .execute_sql(
                    "UPDATE orchestration_v2_projection_checkpoints
                       SET status = 'error', payload_json = json_set(payload_json, '$.status', 'error')
                       WHERE checkpoint_id = 'repository-4'",
                )
                .await;
        }
        // The thread's own snapshot of the target is there, so something is left to restore.
        world
            .execute_sql(
                "UPDATE orchestration_v2_projection_checkpoints
                   SET status = 'ready', payload_json = json_set(payload_json, '$.status', 'ready')
                   WHERE checkpoint_id = 'checkpoint-1'",
            )
            .await;
        let rewind = RollbackInput {
            request_id: Some("command:rewind".to_owned()),
            ..input(1)
        };
        world.service.execute(&rewind).await.unwrap();
        let first = world.fakes.events.lock().unwrap()[0].clone();
        assert_eq!(first["type"], "thread.metadata-updated");
        assert_eq!(
            first["payload"]["rollbackUnrestored"],
            json!({ "requestId": "command:rewind", "repositories": ["api"] })
        );
        let stored = "SELECT json_extract(payload_json, '$.rollbackUnrestored.requestId')
             FROM orchestration_v2_projection_threads";
        assert_eq!(world.texts(stored).await, ["command:rewind"]);
    }
}

fn assert_ne_first(world: &World, event_type: &str) {
    let events = world.fakes.events.lock().unwrap();
    assert!(events.iter().all(|event| event["type"] != event_type));
}

#[tokio::test]
async fn refuses_a_file_restore_with_nothing_to_restore() {
    let world = linked_folder().await;
    world.fakes.config.lock().unwrap().repositories = Some(Vec::new());
    assert_eq!(
        reason(world.rewind(2).await),
        RollbackFailureReason::RollbackTargetInvalid
    );
    assert!(!world.fakes.calls().contains(&"session".to_owned()));
}

#[tokio::test]
async fn refuses_a_rewind_when_the_repositories_cannot_be_read() {
    let world = world();
    world.fakes.config.lock().unwrap().task_folder = Some(task_folder(true));
    let error = world.rewind(2).await.unwrap_err();
    assert_eq!(error.reason, RollbackFailureReason::UnexpectedFailure);
    assert_eq!(
        rollback_failure_client_message(&error),
        ROLLBACK_FAILED_MESSAGE
    );
    assert!(!world.fakes.calls().contains(&"session".to_owned()));
}

#[tokio::test]
async fn records_nothing_when_the_files_cannot_be_restored() {
    let world = world();
    world.fakes.config.lock().unwrap().restore_error = Some(json!({
        "_tag": "CheckpointRestoreError",
        "cause": { "_tag": "VcsProcessExitError", "detail": GIT_INDEX_LOCKED_DETAIL },
    }));
    let error = world.rewind(2).await.unwrap_err();
    assert_eq!(error.reason, RollbackFailureReason::UnexpectedFailure);
    assert_eq!(
        rollback_failure_client_message(&error),
        GIT_INDEX_LOCKED_DETAIL
    );
    assert!(world.fakes.events.lock().unwrap().is_empty());
    assert!(world.fakes.discarded.lock().unwrap().is_empty());
    assert_eq!(world.run_statuses().await[2], "completed");
}

#[test]
fn a_mode_above_the_ceiling_keeps_its_own_message() {
    let policy = serde_json::from_value(json!("full-access")).unwrap();
    let above = RuntimePolicyV2Error::AboveCeiling {
        thread_id: THREAD.to_owned(),
        runtime_mode: policy,
        max_runtime_mode: serde_json::from_value(json!("approval-required")).unwrap(),
        organization: "Acme".to_owned(),
    };
    let error = failed(&input(0), RollbackCause::Policy(above.clone()));
    assert_eq!(rollback_failure_client_message(&error), above.to_string());
}

#[tokio::test]
async fn locks_the_worktree_under_its_resolved_path() {
    let world = world();
    let roundabout = path_text(&world.worktree.join("..").join("feature"));
    world
        .sql
        .run(|connection| {
            connection
                .execute(
                    "UPDATE orchestration_v2_projection_threads
                       SET payload_json = json_set(payload_json, '$.worktreePath', ?1)",
                    [&roundabout],
                )
                .unwrap()
        })
        .await;
    // The session stand-in expects the stored path, so stop before it.
    world.fakes.config.lock().unwrap().task_folder = Some(task_folder(true));
    world.rewind(2).await.unwrap_err();
    let worktree = path_text(&world.worktree);
    assert_eq!(
        *world.fakes.locked.lock().unwrap(),
        [worktree.clone(), worktree]
    );
}

#[test]
fn puts_a_leftover_folder_back_before_the_lease_can_be_dropped() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let world = world();
        leftover(&world);
        let (release, held) = std::sync::mpsc::channel();
        {
            let mut config = world.fakes.config.lock().unwrap();
            config.create_fails = true;
            config.create_occupies_pool = Some(held);
        }
        {
            let mut rewind = std::pin::pin!(world.rewind(2));
            let created = || (world.fakes.calls.lock().unwrap()).contains(&"create".to_owned());
            let deadline = Instant::now() + Duration::from_secs(10);
            while !created() && Instant::now() < deadline {
                let _ = poll!(rewind.as_mut());
                tokio::task::yield_now().await;
            }
            assert!(created());
            // Dropped here, as an interrupt would.
        }
        let restored = std::fs::read_to_string(world.worktree.join("unsaved.txt"));
        release.send(()).unwrap();
        assert_eq!(restored.ok().as_deref(), Some("keep"));
    });
}

#[tokio::test]
async fn writes_the_rollback_under_the_thread_lock() {
    let world = world();
    let commands = Arc::clone(&world.service.services.thread_commands);
    let release = Notify::new();
    let mut holder = std::pin::pin!(commands.with_lock(THREAD.to_owned(), release.notified()));
    assert!(poll!(holder.as_mut()).is_pending());
    let mut rewind = std::pin::pin!(world.rewind(2));
    let restored = || (world.fakes.calls.lock().unwrap()).contains(&"files".to_owned());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !restored() && Instant::now() < deadline {
        assert!(poll!(rewind.as_mut()).is_pending());
        tokio::task::yield_now().await;
    }
    assert!(restored());
    assert!(world.fakes.events.lock().unwrap().is_empty());
    release.notify_one();
    let ((), rewound) = tokio::join!(holder, rewind);
    rewound.unwrap();
    assert!(!world.fakes.events.lock().unwrap().is_empty());
}
