#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::result_large_err,
    clippy::unwrap_used
)]

//! `CheckpointRollbackService.taskFolder.test.ts` on real Git, over the services of this server.
//! The checkpoint store is a small one of these tests: the product has none yet.

use std::path::Path;
use std::pin::pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::poll;
use futures::stream::BoxStream;
use ortres_orchestration::checkpoint_rollback_service::service::{
    CheckpointRollbackServiceV2, RollbackCause, RollbackCheckpoints, RollbackServices, layer,
    recreate_checkout,
};
use ortres_orchestration::checkpoint_rollback_service::{
    CheckpointRollbackExecutionError, RollbackFailureReason, RollbackInput,
};
use ortres_orchestration::provider_session_manager::{
    DetachProviderSessionInput, ForgetLoadedProviderThreadInput, OpenProviderSessionInput,
    ProviderSessionManagerV2Result, ProviderSessionManagerV2Shape, ReleaseProviderSessionInput,
    ReleaseUnlessBusyInput,
};
use ortres_orchestration::runtime_policy::{
    ResolvedRuntimePolicy, RuntimePolicyResolveInput, RuntimePolicyV2,
};
use ortres_orchestration::thread_command_executor;
use ortres_provider::adapter_event::ProviderAdapterV2Event;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2SteerInput,
    ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_id_allocator::allocate;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ApplyModelSelectionInput, ProviderAdapterV2ApplyThreadTitleInput,
    ProviderAdapterV2ForkThreadInput, ProviderAdapterV2ReadThreadSnapshotInput,
    ProviderAdapterV2ResumeThreadInput, ProviderAdapterV2RollbackThreadInput,
    ProviderAdapterV2SessionRuntime, ProviderAdapterV2StopSubagentInput,
    ProviderAdapterV2SubagentOutcome, ProviderAdapterV2ThreadSnapshot,
};
use ortres_store::project_store::apply_project_event;
use ortres_store::projection_apply::ProjectionWriter;
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use tokio::sync::{Notify, Semaphore};

use super::*;
use crate::checkpoint_service::{
    CheckpointFolder, CheckpointService, CheckpointServiceDeps, CheckpointStore,
};
use crate::checkpoint_turn_range::checkpoint_ref_for_scope_ordinal;
use crate::git_execute::{GitResult, GitRun};
use crate::project::project_service::test_fixture::{
    Fixture, NoHosts, TestSettings, git, native, temp_directory, until,
};
use crate::test_git_workflow::{TestGitWorkflow, execute};
use crate::vcs_driver_registry;
use crate::workspace::task_folders::TaskFolderServiceDeps;
use crate::workspace::task_folders::store::TaskFolderStore;
use crate::workspace::workspace_folders::{
    HostFolderFileSystem, ProjectFolders, TaskFolderRepository, WorkspaceFolders,
    WorkspaceFoldersDeps,
};
use crate::workspace::workspace_lease::{with_turn_start_reservation, with_workspace_lease};

const NOW: &str = "2026-10-06T14:00:00.000Z";
const THREAD: &str = "thread-rewind";
const PROVIDER_THREAD: &str = "provider-thread-rewind";
const BRANCH: &str = "feature/rewind";

fn write(path: &str, contents: &str) {
    std::fs::create_dir_all(Path::new(path).parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn repository(folder: &str) {
    write(&native(format!("{folder}/README.md")), "start\n");
    git(folder, &["init", "-q", "-b", "main"]);
    git(folder, &["add", "."]);
    git(folder, &["commit", "-q", "-m", "initial"]);
}

// ---- The checkpoint store ----

struct GitCheckpoints {
    indexes: tempfile::TempDir,
    next_index: AtomicUsize,
    /// The folder whose rewind stops before Git runs, and tells `held`.
    hold: Mutex<Option<String>>,
    held: Notify,
    /// Told of each put-back, which then waits for the permit.
    putting_back: Notify,
    put_back: Semaphore,
}

impl GitCheckpoints {
    async fn git(
        &self,
        cwd: &str,
        env: &[(&str, &str)],
        args: &[&str],
        exclude: &[String],
    ) -> Result<GitResult, Value> {
        let mut args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        args.extend(
            exclude
                .iter()
                .map(|path| format!(":(exclude,literal){path}")),
        );
        let mut run = GitRun::new("GitCheckpoints", cwd, args);
        run.env = (env.iter())
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        ended_on_drop(execute("git", run)).await
    }

    async fn has(&self, cwd: &str, checkpoint_ref: &str) -> Result<bool, Value> {
        let listed = ["for-each-ref", "--format=%(refname)", checkpoint_ref];
        let listed = self.git(cwd, &[], &listed, &[]).await?;
        Ok(listed.stdout.trim() == checkpoint_ref)
    }

    async fn capture(&self, folder: &CheckpointFolder) -> Result<(), Value> {
        let name = self.next_index.fetch_add(1, Ordering::Relaxed).to_string();
        let index = self.indexes.path().join(name);
        let env = [
            ("GIT_INDEX_FILE", index.to_str().unwrap()),
            ("GIT_AUTHOR_NAME", "t"),
            ("GIT_AUTHOR_EMAIL", "t@t"),
            ("GIT_COMMITTER_NAME", "t"),
            ("GIT_COMMITTER_EMAIL", "t@t"),
        ];
        let cwd = &folder.cwd;
        self.git(cwd, &env, &["read-tree", "HEAD"], &[]).await?;
        let add = ["add", "-A", "--", "."];
        self.git(cwd, &env, &add, &folder.exclude_paths).await?;
        let tree = self.git(cwd, &env, &["write-tree"], &[]).await?.stdout;
        let commit = ["commit-tree", tree.trim(), "-m", "checkpoint"];
        let commit = self.git(cwd, &env, &commit, &[]).await?.stdout;
        let update = ["update-ref", &folder.checkpoint_ref, commit.trim()];
        self.git(cwd, &env, &update, &[]).await?;
        Ok(())
    }

    async fn restore(&self, folder: &CheckpointFolder) -> Result<bool, Value> {
        if folder.checkpoint_ref.ends_with("/pre-rewind") {
            self.putting_back.notify_one();
            let _permit = self.put_back.acquire().await.unwrap();
        } else if self.hold.lock().unwrap().as_ref() == Some(&folder.cwd) {
            self.held.notify_one();
            std::future::pending::<()>().await;
        }
        if !self.has(&folder.cwd, &folder.checkpoint_ref).await? {
            return Ok(false);
        }
        let source = format!("--source={}", folder.checkpoint_ref);
        let restore = ["restore", &source, "--staged", "--worktree", "--", "."];
        let exclude = &folder.exclude_paths;
        self.git(&folder.cwd, &[], &restore, exclude).await?;
        let clean = ["clean", "-fdq", "--", "."];
        self.git(&folder.cwd, &[], &clean, exclude).await?;
        Ok(true)
    }

    async fn delete(&self, cwd: &str, checkpoint_refs: &[String]) -> Result<(), Value> {
        for checkpoint_ref in checkpoint_refs {
            let delete = ["update-ref", "-d", checkpoint_ref];
            self.git(cwd, &[], &delete, &[]).await?;
        }
        Ok(())
    }
}

impl CheckpointStore for GitCheckpoints {
    fn has_checkpoint_ref<'a>(
        &'a self,
        cwd: &'a str,
        checkpoint_ref: &'a str,
    ) -> BoxFuture<'a, Result<bool, Value>> {
        Box::pin(self.has(cwd, checkpoint_ref))
    }

    fn capture_checkpoint<'a>(
        &'a self,
        folder: &'a CheckpointFolder,
    ) -> BoxFuture<'a, Result<(), Value>> {
        Box::pin(self.capture(folder))
    }

    fn restore_checkpoint<'a>(
        &'a self,
        folder: &'a CheckpointFolder,
    ) -> BoxFuture<'a, Result<bool, Value>> {
        Box::pin(self.restore(folder))
    }

    fn delete_checkpoint_refs<'a>(
        &'a self,
        cwd: &'a str,
        checkpoint_refs: &'a [String],
    ) -> BoxFuture<'a, Result<(), Value>> {
        Box::pin(self.delete(cwd, checkpoint_refs))
    }
}

// ---- The provider ----

type Answer<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;

/// A provider that rolls every conversation back.
struct Provider;

impl ProviderAdapterV2SessionRuntime for Provider {
    fn instance_id(&self) -> &str {
        "codex"
    }

    fn driver(&self) -> &str {
        "codex"
    }

    fn provider_session_id(&self) -> &str {
        "provider-session"
    }

    fn provider_session(&self) -> &Value {
        &Value::Null
    }

    fn events(&self) -> BoxStream<'static, Result<ProviderAdapterV2Event, ProviderAdapterV2Error>> {
        Box::pin(futures::stream::empty())
    }

    fn ensure_thread(&self, _: ProviderAdapterV2EnsureThreadInput) -> Answer<Value> {
        panic!("unused ensureThread")
    }

    fn resume_thread(&self, _: ProviderAdapterV2ResumeThreadInput) -> Answer<Value> {
        panic!("unused resumeThread")
    }

    fn start_turn(&self, _: ProviderAdapterV2TurnInput) -> Answer<()> {
        panic!("unused startTurn")
    }

    fn steer_turn(&self, _: ProviderAdapterV2SteerInput) -> Answer<()> {
        panic!("unused steerTurn")
    }

    fn apply_model_selection(
        &self,
        _: ProviderAdapterV2ApplyModelSelectionInput,
    ) -> Option<Answer<()>> {
        None
    }

    fn apply_thread_title(&self, _: ProviderAdapterV2ApplyThreadTitleInput) -> Option<Answer<()>> {
        None
    }

    fn interrupt_turn(&self, _: ProviderAdapterV2InterruptInput) -> Answer<()> {
        panic!("unused interruptTurn")
    }

    fn stop_subagent(
        &self,
        _: ProviderAdapterV2StopSubagentInput,
    ) -> Option<Answer<Option<ProviderAdapterV2SubagentOutcome>>> {
        None
    }

    fn respond_to_runtime_request(
        &self,
        _: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Answer<()> {
        panic!("unused respondToRuntimeRequest")
    }

    fn read_thread_snapshot(
        &self,
        _: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        panic!("unused readThreadSnapshot")
    }

    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        Box::pin(async move {
            Ok(ProviderAdapterV2ThreadSnapshot {
                provider_thread: input.provider_thread,
                messages: Vec::new(),
                reasoning_message_ids: None,
                runtime_requests: Vec::new(),
                provider_payload: None,
            })
        })
    }

    fn fork_thread(&self, _: ProviderAdapterV2ForkThreadInput) -> Answer<Value> {
        panic!("unused forkThread")
    }
}

type Managed<T> = BoxFuture<'static, ProviderSessionManagerV2Result<T>>;

struct Sessions;

impl ProviderSessionManagerV2Shape for Sessions {
    fn shutdown(&self) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn open(
        &self,
        _: OpenProviderSessionInput,
    ) -> Managed<Arc<dyn ProviderAdapterV2SessionRuntime>> {
        Box::pin(async { Ok(Arc::new(Provider) as Arc<dyn ProviderAdapterV2SessionRuntime>) })
    }

    fn get(&self, _: &str) -> Managed<Option<Arc<dyn ProviderAdapterV2SessionRuntime>>> {
        Box::pin(async { Ok(None) })
    }

    fn is_live(&self, _: &str) -> bool {
        false
    }

    fn close(&self, _: &str) -> Managed<()> {
        Box::pin(async { Ok(()) })
    }

    fn close_instance(&self, _: &str) -> Managed<()> {
        Box::pin(async { Ok(()) })
    }

    fn release(&self, _: ReleaseProviderSessionInput) -> Managed<()> {
        Box::pin(async { Ok(()) })
    }

    fn detach(&self, _: DetachProviderSessionInput) -> Managed<()> {
        Box::pin(async { Ok(()) })
    }

    fn release_unless_busy(&self, _: ReleaseUnlessBusyInput) -> Managed<bool> {
        Box::pin(async { Ok(true) })
    }

    fn other_working_threads(&self, _: &str, _: &str) -> BoxFuture<'static, Vec<String>> {
        Box::pin(async { Vec::new() })
    }

    fn forget_loaded_provider_thread(&self, _: ForgetLoadedProviderThreadInput) {}

    fn subscribe_prompt_suggestion(&self, _: &str) -> BoxStream<'static, Option<Value>> {
        Box::pin(futures::stream::empty())
    }
}

struct Policy;

impl RuntimePolicyV2 for Policy {
    fn resolve(
        &self,
        input: RuntimePolicyResolveInput,
    ) -> BoxFuture<'static, ResolvedRuntimePolicy> {
        let policy = serde_json::from_value(json!({
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "cwd": input.thread.worktree_path,
        }))
        .unwrap();
        Box::pin(async move { Ok(policy) })
    }
}

// ---- The thread ----

/// A worktree thread of a project tracking the `api` and `web` repositories. `api` sits inside the
/// project folder and `web` beside it.
struct World {
    fixture: Fixture,
    store: Arc<GitCheckpoints>,
    checkpoints: CheckpointService,
    git: Arc<RollbackGitWorkflow>,
    task_folders: Arc<TaskFolderService>,
    rollbacks: CheckpointRollbackServiceV2,
    task_folder: TaskFolder,
    root_scope: Value,
    /// The scopes of the project folder and the repositories, by name.
    scopes: Vec<(String, Value)>,
    forgotten: Arc<Mutex<Vec<String>>>,
    /// Removed with the world.
    _folder: tempfile::TempDir,
}

fn git_workflow() -> Arc<RollbackGitWorkflow> {
    git_workflow_with(Arc::new(|_| Box::pin(async { None })))
}

fn git_workflow_with(project_submodules: ProjectSubmodules) -> Arc<RollbackGitWorkflow> {
    let registry = vcs_driver_registry::make(
        vcs_driver_registry::vcs_process(),
        Arc::new(|_| "auto".to_owned()),
    );
    Arc::new(RollbackGitWorkflow {
        registry: Arc::new(registry),
        git: "git".to_owned(),
        project_submodules,
    })
}

fn model() -> Value {
    json!({ "instanceId": "codex", "model": "test" })
}

fn apply(connection: &Connection, event_type: &str, payload: &Value) {
    let event = json!({
        "id": format!("event:{}", uuid::Uuid::new_v4()),
        "type": event_type,
        "threadId": THREAD,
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

fn seed_thread(connection: &Connection, project_root: &str, worktree_path: &str) {
    apply_project_event(
        connection,
        &json!({
            "type": "project.created",
            "payload": {
                "projectId": "project",
                "title": "project",
                "workspaceRoot": project_root,
                "defaultModelSelection": null,
                "scripts": [],
                "createdAt": NOW,
                "updatedAt": NOW,
            },
        }),
    )
    .unwrap();
    let thread = json!({
        "createdBy": "user",
        "creationSource": "web",
        "id": THREAD,
        "projectId": "project",
        "title": "Rewind",
        "providerInstanceId": "codex",
        "modelSelection": model(),
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": BRANCH,
        "worktreePath": worktree_path,
        "activeProviderThreadId": PROVIDER_THREAD,
        "lineage": {
            "parentThreadId": null,
            "relationshipToParent": null,
            "rootThreadId": THREAD,
        },
        "forkedFrom": null,
        "createdAt": NOW,
        "updatedAt": NOW,
        "archivedAt": null,
        "settledOverride": null,
        "settledAt": null,
        "lastVisitedAt": null,
        "deletedAt": null,
    });
    apply(connection, "thread.created", &thread);
    let provider_thread = json!({
        "id": PROVIDER_THREAD,
        "driver": "codex",
        "providerInstanceId": "codex",
        "providerSessionId": "provider-session",
        "appThreadId": THREAD,
        "ownerNodeId": null,
        "nativeThreadRef": null,
        "nativeConversationHeadRef": null,
        "status": "idle",
        "firstRunOrdinal": 1,
        "lastRunOrdinal": 1,
        "handoffIds": [],
        "forkedFrom": null,
        "createdAt": NOW,
        "updatedAt": NOW,
    });
    apply(connection, "provider-thread.updated", &provider_thread);
}

fn seed_run(connection: &Connection, ordinal: i64, scope_id: &str, checkpoint_id: &str) {
    let run = json!({
        "id": format!("run-{ordinal}"),
        "threadId": THREAD,
        "ordinal": ordinal,
        "providerInstanceId": "codex",
        "modelSelection": model(),
        "providerThreadId": PROVIDER_THREAD,
        "userMessageId": format!("message-{ordinal}"),
        "rootNodeId": format!("node-{ordinal}"),
        "activeAttemptId": format!("attempt-{ordinal}"),
        "status": "completed",
        "requestedAt": NOW,
        "startedAt": NOW,
        "completedAt": NOW,
        "checkpointId": checkpoint_id,
        "contextHandoffId": null,
    });
    apply(connection, "run.created", &run);
    let node = json!({
        "id": format!("node-{ordinal}"),
        "threadId": THREAD,
        "runId": format!("run-{ordinal}"),
        "parentNodeId": null,
        "rootNodeId": format!("node-{ordinal}"),
        "kind": "root_turn",
        "status": "completed",
        "countsForRun": true,
        "providerThreadId": PROVIDER_THREAD,
        "providerTurnId": format!("turn-{ordinal}"),
        "nativeItemRef": null,
        "runtimeRequestId": null,
        "checkpointScopeId": scope_id,
        "startedAt": NOW,
        "completedAt": NOW,
    });
    apply(connection, "node.updated", &node);
    let attempt = json!({
        "id": format!("attempt-{ordinal}"),
        "runId": format!("run-{ordinal}"),
        "attemptOrdinal": 1,
        "rootNodeId": format!("node-{ordinal}"),
        "providerInstanceId": "codex",
        "providerThreadId": PROVIDER_THREAD,
        "providerTurnId": format!("turn-{ordinal}"),
        "reason": "initial",
        "status": "completed",
        "startedAt": NOW,
        "completedAt": NOW,
    });
    apply(connection, "run-attempt.created", &attempt);
    let turn = json!({
        "id": format!("turn-{ordinal}"),
        "providerThreadId": PROVIDER_THREAD,
        "nodeId": format!("node-{ordinal}"),
        "runAttemptId": format!("attempt-{ordinal}"),
        "nativeTurnRef": {
            "driver": "codex",
            "nativeId": format!("native-{ordinal}"),
            "strength": "strong",
        },
        "ordinal": ordinal,
        "status": "completed",
        "startedAt": NOW,
        "completedAt": NOW,
    });
    apply(connection, "provider-turn.updated", &turn);
}

impl World {
    async fn new() -> Self {
        let (folder, root) = temp_directory("rollback-live-");
        let path = |relative: &str| native(format!("{root}/{relative}"));
        let (shop, api, web) = (path("shop"), path("shop/api"), path("web"));
        for folder in [&shop, &api, &web] {
            repository(folder);
        }
        let task_root = path("worktrees/project/feature");
        let task_folder = TaskFolder {
            root: task_root.clone(),
            project_id: "project".to_owned(),
            project_root: shop.clone(),
            anchor: root.clone(),
            project_path: native(format!("{task_root}/shop")),
            project_is_worktree: true,
            repositories: vec![
                TaskFolderRepository {
                    repository_path: api.clone(),
                    worktree_path: native(format!("{task_root}/shop/api")),
                    name: "api".to_owned(),
                },
                TaskFolderRepository {
                    repository_path: web.clone(),
                    worktree_path: native(format!("{task_root}/web")),
                    name: "web".to_owned(),
                },
            ],
        };
        let add = |repository: &str, worktree: &str| {
            let add = ["worktree", "add", "-q", "-b", BRANCH, worktree];
            git(repository, &add);
        };
        add(&shop, &task_folder.project_path);
        for repository in &task_folder.repositories {
            add(&repository.repository_path, &repository.worktree_path);
        }

        let fixture = Fixture::new();
        let sql = fixture.deps.sql.clone();
        sql.run(|connection| seed_thread(connection, &shop, &task_folder.project_path))
            .await;
        let folders = ProjectFolders {
            workspace_root: shop,
            tracked_folders: Vec::new(),
        };
        let task_folders = Arc::new(TaskFolderService::new(TaskFolderServiceDeps {
            sql: sql.clone(),
            store: TaskFolderStore {
                sql: sql.clone(),
                owned: None,
                now: Arc::new(|| NOW.to_owned()),
            },
            git: Arc::new(TestGitWorkflow::new("/nonexistent")),
            server_settings: Arc::new(TestSettings::default()),
            worktrees_dir: "/nonexistent".to_owned(),
            home_directory: "/nonexistent".to_owned(),
            layout_commands_off_by: None,
            full_access_off: None,
        }));
        task_folders.store().put(&task_folder).await.unwrap();
        let store = Arc::new(GitCheckpoints {
            indexes: tempfile::tempdir().unwrap(),
            next_index: AtomicUsize::new(0),
            hold: Mutex::default(),
            held: Notify::new(),
            putting_back: Notify::new(),
            put_back: Semaphore::new(1),
        });
        let forgotten: Arc<Mutex<Vec<String>>> = Arc::default();
        let checkpoints = CheckpointService::new(CheckpointServiceDeps {
            store: Arc::clone(&store) as Arc<dyn CheckpointStore>,
            workspace_folders: WorkspaceFolders::new(WorkspaceFoldersDeps {
                home_directory: "/nonexistent".to_owned(),
                file_system: Arc::new(HostFolderFileSystem),
                get_project: Arc::new(move |_| {
                    let folders = folders.clone();
                    Box::pin(async move { Ok(Some(folders)) })
                }),
                find_containing_task_folder: {
                    let task_folders = Arc::clone(&task_folders);
                    Arc::new(move |path| {
                        let task_folders = Arc::clone(&task_folders);
                        Box::pin(async move {
                            let found = task_folders.store().find_containing(&path).await;
                            found.map_err(|error| error.message())
                        })
                    })
                },
            }),
            forget_repository_state: {
                let forgotten = Arc::clone(&forgotten);
                Arc::new(move |scope_id| forgotten.lock().unwrap().push(scope_id.to_owned()))
            },
        });
        let git = git_workflow();
        let event_ids = AtomicUsize::new(0);
        let rollbacks = layer(RollbackServices {
            sql: sql.clone(),
            events: fixture.sink.clone(),
            sessions: Arc::new(Sessions),
            runtime_policy: Arc::new(Policy),
            checkpoints: Arc::new(checkpoints.clone()),
            git: git.clone(),
            task_folders: task_folders.clone(),
            workspace: Arc::new(WorkspaceLeases),
            is_managed_worktree_path: Arc::new(|_| Box::pin(async { true })),
            thread_commands: Arc::new(thread_command_executor::make()),
            allocate_event: Arc::new(move |thread_id| {
                let next = event_ids.fetch_add(1, Ordering::Relaxed);
                Ok(format!("event:thread:{thread_id}:{next}"))
            }),
            now: Arc::new(|| NOW.to_owned()),
        });
        let root_scope = json!({
            "id": allocate::checkpoint_scope(THREAD, "root"),
            "threadId": THREAD,
            "runId": "run-1",
            "nodeId": "node-1",
            "parentScopeId": null,
            "providerThreadId": PROVIDER_THREAD,
            "kind": "root_run",
            "ordinalWithinParent": 0,
            "advancesAppRunCount": true,
            "cwd": task_folder.project_path,
            "createdAt": NOW,
        });
        let repositories = checkpoints
            .repository_scopes_if_readable(
                root_scope.clone(),
                "project".to_owned(),
                Some(task_folder.project_path.clone()),
            )
            .await
            .expect("the repositories are readable");
        let mut scopes = vec![("shop".to_owned(), root_scope.clone())];
        scopes.extend(repositories.into_iter().map(|scope| {
            let name = scope["label"].as_str().unwrap().to_owned();
            (name, scope)
        }));
        for (_, scope) in &scopes {
            sql.run(|connection| apply(connection, "checkpoint-scope.created", scope))
                .await;
        }
        let world = Self {
            fixture,
            store,
            checkpoints,
            git,
            task_folders,
            rollbacks,
            task_folder,
            root_scope,
            scopes,
            forgotten,
            _folder: folder,
        };
        for name in ["shop", "api", "web"] {
            world.capture(name, 0).await;
        }
        world
    }

    fn scope(&self, name: &str) -> &Value {
        let found = self.scopes.iter().find(|(scope, _)| scope == name);
        &found.expect("the folder has a scope").1
    }

    fn cwd(&self, name: &str) -> &str {
        self.scope(name)["cwd"].as_str().unwrap()
    }

    fn file(&self, name: &str) -> String {
        native(format!("{}/a.txt", self.cwd(name)))
    }

    /// What `a.txt` holds in the project folder, `api` and `web`.
    fn contents(&self) -> [Option<String>; 3] {
        ["shop", "api", "web"].map(|name| read(&self.file(name)))
    }

    /// Snapshots a folder after run `ordinal`, or before the first one, and records it.
    async fn capture(&self, name: &str, ordinal: i64) -> Value {
        let scope = self.scope(name);
        let scope_id = scope["id"].as_str().unwrap();
        let checkpoint_ref = checkpoint_ref_for_scope_ordinal(scope_id, ordinal);
        let exclude_paths = match name {
            "shop" => vec!["api".to_owned()],
            _ => Vec::new(),
        };
        self.store
            .capture(&CheckpointFolder {
                cwd: self.cwd(name).to_owned(),
                checkpoint_ref: checkpoint_ref.clone(),
                exclude_paths,
            })
            .await
            .unwrap();
        let run = (ordinal > 0).then(|| format!("run-{ordinal}"));
        let checkpoint = json!({
            "id": allocate::checkpoint(scope_id, &ordinal.to_string()),
            "threadId": THREAD,
            "scopeId": scope_id,
            "runId": run,
            "nodeId": format!("node-{}", ordinal.max(1)),
            "parentCheckpointId": null,
            "ordinalWithinScope": ordinal,
            "appRunOrdinal": (name == "shop" && ordinal > 0).then_some(ordinal),
            "ref": checkpoint_ref,
            "status": "ready",
            "files": [],
            "capturedAt": NOW,
        });
        self.record(&checkpoint).await;
        checkpoint
    }

    async fn record(&self, checkpoint: &Value) {
        let sql = &self.fixture.deps.sql;
        sql.run(|connection| apply(connection, "checkpoint.captured", checkpoint))
            .await;
    }

    /// One turn, which writes its number into the `changed` folders. Answers the project folder's
    /// checkpoint.
    async fn turn(&self, ordinal: i64, changed: &[&str]) -> Value {
        let scope_id = self.root_scope["id"].as_str().unwrap();
        let checkpoint_id = allocate::checkpoint(scope_id, &ordinal.to_string());
        let sql = &self.fixture.deps.sql;
        sql.run(|connection| seed_run(connection, ordinal, scope_id, &checkpoint_id))
            .await;
        for name in changed {
            write(&self.file(name), &ordinal.to_string());
        }
        for name in changed.iter().filter(|name| **name != "shop") {
            self.capture(name, ordinal).await;
        }
        self.capture("shop", ordinal).await
    }

    /// Rewinds to the end of run `ordinal`, restoring files.
    async fn rewind(
        &self,
        ordinal: i64,
    ) -> Result<(), CheckpointRollbackExecutionError<RollbackCause>> {
        let scope_id = self.root_scope["id"].as_str().unwrap().to_owned();
        let input = RollbackInput {
            thread_id: THREAD.to_owned(),
            provider_thread_id: PROVIDER_THREAD.to_owned(),
            checkpoint_id: allocate::checkpoint(&scope_id, &ordinal.to_string()),
            scope_id,
            restore_files: None,
            request_id: None,
        };
        self.rollbacks.execute(&input).await
    }

    async fn refused(&self, ordinal: i64) -> RollbackFailureReason {
        self.rewind(ordinal)
            .await
            .expect_err("it is refused")
            .reason
    }

    async fn run_statuses(&self) -> Vec<Value> {
        let query = "SELECT status FROM orchestration_v2_projection_runs ORDER BY ordinal";
        self.fixture.rows(query).await.concat()
    }

    /// The statuses of a folder's checkpoints, by ordinal.
    async fn checkpoint_statuses(&self, name: &str) -> Vec<Value> {
        let query = format!(
            "SELECT status FROM orchestration_v2_projection_checkpoints
             WHERE scope_id = '{}' ORDER BY ordinal_within_scope",
            self.scope(name)["id"].as_str().unwrap()
        );
        self.fixture.rows(&query).await.concat()
    }

    /// Whether the snapshot of how the folder was before a rewind is still there.
    fn keeps_pre_rewind(&self, name: &str) -> bool {
        let refs = git(self.cwd(name), &["for-each-ref", "--format=%(refname)"]);
        refs.contains("/pre-rewind")
    }
}

fn all(contents: &str) -> [Option<String>; 3] {
    [(); 3].map(|()| Some(contents.to_owned()))
}

#[tokio::test]
async fn rewinds_the_project_folder_and_every_repository_a_discarded_turn_changed() {
    let world = World::new().await;
    world.turn(1, &["shop", "api", "web"]).await;
    world.turn(2, &["shop", "api"]).await;
    let created = native(format!("{}/new.txt", world.cwd("api")));
    write(&created, "3");
    world.turn(3, &["shop", "api", "web"]).await;

    world.rewind(1).await.unwrap();

    assert_eq!(world.contents(), all("1"));
    assert_eq!(read(&created), None);
    // The project folder's restore left the worktree inside it checked out.
    assert_eq!(git(world.cwd("api"), &["branch", "--show-current"]), BRANCH);
    assert_eq!(
        world.run_statuses().await,
        ["completed", "rolled_back", "rolled_back"]
    );
    assert_eq!(
        world.checkpoint_statuses("api").await,
        ["ready", "ready", "stale", "stale"]
    );
    assert_eq!(
        world.checkpoint_statuses("web").await,
        ["ready", "ready", "stale"]
    );
    for name in ["shop", "api", "web"] {
        assert!(!world.keeps_pre_rewind(name), "{name}");
        // The first snapshots stay, and those of the discarded turns are gone.
        let refs = git(world.cwd(name), &["for-each-ref", "refs/t3"]);
        assert_eq!(refs.lines().count(), 2, "{name}: {refs}");
        let id = world.scope(name)["id"].as_str().unwrap().to_owned();
        assert!(world.forgotten.lock().unwrap().contains(&id), "{name}");
    }
}

#[tokio::test]
async fn refuses_a_project_folder_whose_own_snapshot_is_missing_before_any_folder_changes() {
    let world = World::new().await;
    let target = world.turn(1, &["api"]).await;
    world.turn(2, &["api"]).await;
    let untouched = async || {
        assert_eq!(read(&world.file("api")).as_deref(), Some("2"));
        assert_eq!(world.run_statuses().await, ["completed", "completed"]);
        assert!(!world.keeps_pre_rewind("api"));
    };

    // Recorded as present, but the snapshot itself is gone.
    let delete = ["update-ref", "-d", target["ref"].as_str().unwrap()];
    git(world.cwd("shop"), &delete);
    assert_eq!(
        world.refused(1).await,
        RollbackFailureReason::UnexpectedFailure
    );
    untouched().await;

    let mut missing = target;
    missing["status"] = json!("missing");
    world.record(&missing).await;
    assert_eq!(
        world.refused(1).await,
        RollbackFailureReason::RollbackTargetInvalid
    );
    untouched().await;
}

#[tokio::test]
async fn puts_restored_folders_back_when_a_later_folders_restore_fails() {
    let world = World::new().await;
    world.turn(1, &["shop", "api", "web"]).await;
    world.turn(2, &["shop", "api", "web"]).await;
    // Repositories restore in the order the task folder lists them: the last one's fails.
    let last = world.cwd("web");
    let lock = git(last, &["rev-parse", "--git-path", "index.lock"]);
    std::fs::write(Path::new(last).join(lock), "").unwrap();

    let failed = world.rewind(1).await.expect_err("the last folder fails");

    assert_eq!(failed.reason, RollbackFailureReason::UnexpectedFailure);
    let Some(RollbackCause::Restore(RunExecutionCause(cause))) = failed.cause else {
        panic!("the restore failed: {:?}", failed.cause);
    };
    let scope_id = world.scope("web")["id"].as_str().unwrap();
    assert_eq!(cause["_tag"], "CheckpointRestoreError");
    assert_eq!(cause["scopeId"], scope_id);
    assert_eq!(cause["checkpointId"], allocate::checkpoint(scope_id, "1"));
    assert_eq!(world.contents(), all("2"));
    assert_eq!(world.run_statuses().await, ["completed", "completed"]);
    assert_eq!(
        world.checkpoint_statuses("api").await,
        ["ready", "ready", "ready"]
    );
    // The lock kept the last folder from being put back, so its only copy stays.
    assert_eq!(
        ["shop", "api", "web"].map(|name| world.keeps_pre_rewind(name)),
        [false, false, true]
    );
}

#[tokio::test]
async fn an_interrupted_rewind_puts_the_folders_back_before_it_gives_the_folder_up() {
    let world = World::new().await;
    world.turn(1, &["shop", "api", "web"]).await;
    world.turn(2, &["shop", "api", "web"]).await;
    *world.store.hold.lock().unwrap() = Some(world.cwd("web").to_owned());
    let permit = world.store.put_back.acquire().await.unwrap();
    let mut rewind = Box::pin(world.rewind(1));
    tokio::select! {
        done = &mut rewind => panic!("the last folder is held: {done:?}"),
        () = world.store.held.notified() => {}
    }
    let two = || Some("2".to_owned());
    let one = || Some("1".to_owned());
    assert_eq!(world.contents(), [one(), one(), two()]);

    drop(rewind);
    world.store.putting_back.notified().await;

    let worktree = world.task_folder.project_path.as_str();
    let mut lease = pin!(with_workspace_lease(worktree, async { world.contents() }));
    let mut turn = pin!(with_turn_start_reservation(worktree, async {
        world.contents()
    }));
    for _ in 0..100 {
        assert!(poll!(lease.as_mut()).is_pending());
        assert!(poll!(turn.as_mut()).is_pending());
        tokio::task::yield_now().await;
    }
    drop(permit);
    let (leased, started) = tokio::join!(lease, turn);
    assert_eq!(leased, all("2"));
    assert_eq!(started, all("2"));
    assert_eq!(world.run_statuses().await, ["completed", "completed"]);
    assert_eq!(
        ["shop", "api", "web"].map(|name| world.keeps_pre_rewind(name)),
        [false; 3]
    );
}

#[tokio::test]
async fn brings_back_the_checkouts_of_a_task_folder_that_storage_cleanup_removed() {
    let world = World::new().await;
    let worktree_path = world.task_folder.project_path.clone();
    std::fs::remove_dir_all(&world.task_folder.root).unwrap();
    let task_folders: &TaskFolderService = &world.task_folders;
    let found = RollbackTaskFolders::find(task_folders, worktree_path.clone())
        .await
        .unwrap()
        .expect("the thread has a task folder");
    assert!(found.project_is_worktree);
    assert_eq!(
        found.repository_worktree_paths,
        [world.cwd("api"), world.cwd("web")]
    );

    let git_workflow = Arc::clone(&world.git);
    let recreate: RecreateCheckout = Arc::new(move |repository_path, worktree_path| {
        let git = Arc::clone(&git_workflow);
        Box::pin(async move {
            recreate_checkout(&*git, repository_path, worktree_path, BRANCH.to_owned()).await
        })
    });
    let restore = RollbackTaskFolders::restore(
        task_folders,
        found,
        BRANCH.to_owned(),
        Value::Null,
        recreate,
    );
    restore.await.unwrap();

    for name in ["shop", "api", "web"] {
        let cwd = world.cwd(name);
        assert_eq!(git(cwd, &["branch", "--show-current"]), BRANCH, "{name}");
        let readme = read(&native(format!("{cwd}/README.md")));
        // Git for Windows writes its own line ends.
        assert_eq!(
            readme.as_deref().map(str::trim_end),
            Some("start"),
            "{name}"
        );
    }
}

#[tokio::test]
async fn the_orchestrator_reads_the_folder_itself_and_none_for_a_plain_worktree() {
    let world = World::new().await;
    let service: &TaskFolderService = &world.task_folders;
    let task_folders: &dyn OrchestratorTaskFolders = service;
    let inside = native(format!("{}/src", world.cwd("web")));
    let found = task_folders.find_containing(&inside).await.unwrap();
    let recorded = serde_json::to_value(&world.task_folder).unwrap();
    assert_eq!(found, Some(recorded));
    let outside = native(format!("{}-2", world.task_folder.root));
    assert_eq!(task_folders.find_containing(&outside).await.unwrap(), None);
    let missing = RollbackTaskFolders::find(service, outside).await;
    assert_eq!(missing.unwrap(), None);
}

/// Whether the process whose id is in `file` runs.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_running(file: &str) -> bool {
    use rustix::process::{Pid, test_kill_process};
    let pid = read(file).unwrap().trim().parse().unwrap();
    test_kill_process(Pid::from_raw(pid).unwrap()).is_ok()
}

/// A project with a branch whose `a.slow` Git writes through a program that never ends and goes on
/// writing.
struct SlowCheckout {
    service: Arc<RollbackGitWorkflow>,
    root: String,
    project: String,
    worktree: String,
    /// Holds the program's process id once it runs.
    started: String,
    _folder: tempfile::TempDir,
}

impl SlowCheckout {
    fn new(files: &[(&str, &str)]) -> Self {
        let (folder, root) = temp_directory("rollback-dropped-");
        let path = |relative: &str| native(format!("{root}/{relative}"));
        let (project, worktree, started) = (path("project"), path("worktree"), path("started"));
        write(&path("project/.gitattributes"), "*.slow filter=slow\n");
        write(&path("project/a.slow"), "slow\n");
        for (name, contents) in files {
            write(&path(&format!("project/{name}")), contents);
        }
        repository(&project);
        git(&project, &["branch", BRANCH]);
        let pid = started.replace('\\', "/");
        let smudge = format!(
            "echo $$ > '{pid}.new'; mv '{pid}.new' '{pid}'; while [ -e '{pid}' ]; do echo x >> half-way; done"
        );
        git(&project, &["config", "filter.slow.smudge", &smudge]);
        Self {
            service: git_workflow(),
            root,
            project,
            worktree,
            started,
            _folder: folder,
        }
    }

    fn create(&self) -> BoxFuture<'_, Result<(), RunExecutionCause>> {
        let (project, worktree) = (self.project.clone(), self.worktree.clone());
        let git: &dyn RollbackGit = &*self.service;
        git.create_worktree(project, BRANCH.to_owned(), worktree)
    }

    /// Drops the checkout while Git writes files. The next resume would take the folder as it is
    /// then for a complete one.
    async fn drop_half_way(&self) {
        let mut checkout = self.create();
        tokio::select! {
            done = &mut checkout => panic!("the checkout never ends: {done:?}"),
            () = until(|| Path::new(&self.started).exists()) => {}
        }
        assert!(Path::new(&self.worktree).join(".git").exists());
        drop(checkout);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert!(!is_running(&self.started));
        assert!(!Path::new(&self.worktree).exists());
    }

    async fn create_again(&self) {
        git(&self.project, &["config", "--unset", "filter.slow.smudge"]);
        let pruned = self.service.prune_worktrees(self.project.clone());
        pruned.await.unwrap();
        self.create().await.unwrap();
        assert_eq!(git(&self.worktree, &["branch", "--show-current"]), BRANCH);
        let slow = read(&native(format!("{}/worktree/a.slow", self.root)));
        // Git for Windows writes its own line ends.
        assert_eq!(slow.as_deref().map(str::trim_end), Some("slow"));
    }
}

#[tokio::test]
async fn a_checkout_dropped_half_way_is_ended_and_gone_before_the_drop_returns() {
    let checkout = SlowCheckout::new(&[]);
    checkout.drop_half_way().await;
    // Windows ends Git at once, so the registration stays locked there, as it does under Node.
    #[cfg(unix)]
    checkout.create_again().await;
}

#[tokio::test]
async fn a_sparse_checkout_dropped_between_its_steps_leaves_no_folder_that_looks_complete() {
    let checkout = SlowCheckout::new(&[
        ("t3.json", r#"{"worktreeSparsePatternsPath":"sparse"}"#),
        ("sparse", "/a.slow\n"),
    ]);
    checkout.drop_half_way().await;
    checkout.create_again().await;
    let left_out = native(format!("{}/worktree/README.md", checkout.root));
    assert_eq!(read(&left_out), None);
}

/// Drops a checkout into `<root>/worktree` once `<root>/after` exists, which is after its files.
async fn dropped_after_its_files(service: &RollbackGitWorkflow, root: &str) {
    let path = |relative: &str| native(format!("{root}/{relative}"));
    git(path("project"), &["branch", BRANCH]);
    let mut checkout =
        service.create_worktree(path("project"), BRANCH.to_owned(), path("worktree"));
    tokio::select! {
        done = &mut checkout => panic!("the checkout is held: {done:?}"),
        () = until(|| Path::new(&path("after")).exists()) => {}
    }
    write(&path("worktree/mine.txt"), "mine\n");
    drop(checkout);
    let kept = ["mine.txt", "README.md", ".git"].map(|name| path(&format!("worktree/{name}")));
    assert_eq!(kept.map(|file| Path::new(&file).exists()), [true; 3]);
}

/// Holds the first step after `git worktree add`. The program is a shell script, which Windows
/// does not run as `git`.
#[cfg(unix)]
#[tokio::test]
async fn a_checkout_dropped_during_the_steps_after_it_is_kept() {
    let (_folder, root) = temp_directory("rollback-made-");
    repository(&native(format!("{root}/project")));
    let program = format!("{root}/git");
    let script = format!(
        "#!/bin/sh
case \"$*\" in *HEAD:.gitmodules*)
  : > '{root}/after'; while [ -e \"$0\" ]; do sleep 0.01; done; exit 1;;
esac
exec git \"$@\"
"
    );
    crate::test_program::write_program(&program, script);
    let service = RollbackGitWorkflow {
        git: program,
        ..Arc::into_inner(git_workflow()).unwrap()
    };
    dropped_after_its_files(&service, &root).await;
}

#[tokio::test]
async fn a_checkout_dropped_during_its_post_checkout_hook_is_kept() {
    let (_folder, root) = temp_directory("rollback-hook-");
    repository(&native(format!("{root}/project")));
    let after = format!("{root}/after").replace('\\', "/");
    let hooks = native(format!("{root}/project/.git/hooks"));
    std::fs::create_dir_all(&hooks).unwrap();
    crate::test_program::write_program(
        Path::new(&hooks).join("post-checkout"),
        format!("#!/bin/sh\n: > '{after}'\nwhile [ -e '{after}' ]; do sleep 0.01; done\n"),
    );
    dropped_after_its_files(&git_workflow(), &root).await;
}

#[tokio::test]
async fn a_dropped_checkout_takes_away_only_what_was_made_since_it_began() {
    let (_folder, root) = temp_directory("rollback-place-");
    let path = |relative: &str| native(format!("{root}/{relative}"));
    let project = path("project");
    repository(&project);
    git(&project, &["branch", BRANCH]);
    std::fs::create_dir(path("empty")).unwrap();
    write(&path("mine/mine.txt"), "mine\n");
    for name in ["absent", "empty", "mine"] {
        let half_way = path(&format!("{name}/new/half-way"));
        let service = git_workflow_with({
            let half_way = half_way.clone();
            Arc::new(move |_| {
                write(&half_way, "x\n");
                Box::pin(std::future::pending())
            })
        });
        let mut checkout = service.create_worktree(project.clone(), BRANCH.to_owned(), path(name));
        tokio::select! {
            done = &mut checkout => panic!("the checkout is held: {done:?}"),
            () = until(|| Path::new(&half_way).exists()) => {}
        }
        drop(checkout);
        // A folder that held a file is not Git's to make, so nothing in it is touched.
        assert_eq!(Path::new(&half_way).exists(), name == "mine", "{name}");
    }
    assert!(!Path::new(&path("absent")).exists());
    assert_eq!(std::fs::read_dir(path("empty")).unwrap().count(), 0);
    assert_eq!(read(&path("mine/mine.txt")).as_deref(), Some("mine\n"));
}

#[tokio::test]
async fn a_folder_without_a_repository_is_refused_as_node_refuses_it() {
    let (_folder, root) = temp_directory("rollback-plain-");
    let refused = git_workflow().prune_worktrees(root.clone()).await;
    let RunExecutionCause(error) = refused.expect_err("there is no repository");
    assert_eq!(
        error,
        json!({
            "_tag": "GitCommandError",
            "operation": "GitWorkflowService.pruneWorktrees",
            "command": "vcs-route",
            "cwd": root,
            "detail": "Failed to resolve the VCS driver for this Git command.",
            "cause": {
                "_tag": "VcsUnsupportedOperationError",
                "message": error["cause"]["message"],
            },
        })
    );
}
